//! Standard LSP type/implementation & MyBatis Mapper <-> XML navigation plugin for Winc.

mod mybatis;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use winc_plugin_rpc::{
    RemoteRef, RpcTransport, ThreadPool, apply_folders, apply_workspace_ref, display_rel_path,
    is_in_workspace, norm_path_cmp, run_stdio_loop, uri_to_path,
};

use mybatis::{MyBatisIndex, MyBatisMapperXml, extract_mapper_locations, read_package_name};

const MAX_CONCURRENT_LSP: usize = 6;
const MAX_PICK_ITEMS: usize = 1000;
const RETRY_DELAYS_MS: &[u64] = &[1000, 2000, 3500, 5000, 8000, 12000];

fn is_type_kind(kind: u64) -> bool {
    matches!(kind, 5 | 10 | 11 | 23)
}

fn is_method_kind(kind: u64) -> bool {
    matches!(kind, 6 | 9 | 12)
}

#[derive(Debug, Clone)]
struct JumpTarget {
    path: String,
    line_1: usize,
    col_1: usize,
    name: String,
    detail: String,
}

#[derive(Debug, Clone)]
struct SymbolCandidate {
    name: String,
    is_type: bool,
    line_0: usize,
    col_0: usize,
    container: String,
}

#[derive(Debug, Clone)]
struct DocState {
    #[allow(dead_code)]
    doc_id: u64,
    revision: u64,
    path: String,
    remote: Option<RemoteRef>,
    language: String,
    epoch: u64,
    retry_count: usize,
}

#[derive(Debug, Clone)]
struct Settings {
    show_implementations: bool,
    show_supertypes: bool,
    show_mybatis_xml: bool,
    ignore_root_object: bool,
    debounce_ms: u64,
    max_symbols: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            show_implementations: true,
            show_supertypes: true,
            show_mybatis_xml: true,
            ignore_root_object: true,
            debounce_ms: 350,
            max_symbols: 80,
        }
    }
}

impl Settings {
    fn update_from(&mut self, v: &Value) {
        let Some(obj) = v.as_object() else { return };
        if let Some(b) = obj.get("showImplementations").and_then(|x| x.as_bool()) {
            self.show_implementations = b;
        }
        if let Some(b) = obj.get("showSupertypes").and_then(|x| x.as_bool()) {
            self.show_supertypes = b;
        }
        if let Some(b) = obj.get("showMyBatisXml").and_then(|x| x.as_bool()) {
            self.show_mybatis_xml = b;
        }
        if let Some(b) = obj.get("ignoreRootObject").and_then(|x| x.as_bool()) {
            self.ignore_root_object = b;
        }
        if let Some(n) = obj.get("debounceMs").and_then(|x| x.as_u64()) {
            self.debounce_ms = n.clamp(50, 3000);
        }
        if let Some(n) = obj.get("maxSymbols").and_then(|x| x.as_u64()) {
            self.max_symbols = (n as usize).clamp(10, 300);
        }
    }
}

#[derive(Clone, Copy)]
struct Strings {
    impl_tip_title: &'static str,
    sup_tip_title: &'static str,
    mybatis_xml_tip_title: &'static str,
    mybatis_java_tip_title: &'static str,
    pick_impl_title: &'static str,
    pick_sup_title: &'static str,
    pick_mybatis_xml_title: &'static str,
    pick_mybatis_java_title: &'static str,
    pick_placeholder: &'static str,
}

fn loc_strings(locale: &str) -> Strings {
    if locale.to_ascii_lowercase().starts_with("zh") {
        Strings {
            impl_tip_title: "实现类 / 重写 (↓ {count})",
            sup_tip_title: "接口 / 父类型 (↑ {count})",
            mybatis_xml_tip_title: "MyBatis Mapper XML ({count})",
            mybatis_java_tip_title: "MyBatis Mapper 接口 ({count})",
            pick_impl_title: "选择要跳转的实现",
            pick_sup_title: "选择要跳转的接口 / 父类",
            pick_mybatis_xml_title: "选择 MyBatis XML 语句",
            pick_mybatis_java_title: "选择 Mapper 接口方法",
            pick_placeholder: "输入类名或路径过滤…",
        }
    } else {
        Strings {
            impl_tip_title: "Implementations (↓ {count})",
            sup_tip_title: "Supertypes / Interfaces (↑ {count})",
            mybatis_xml_tip_title: "MyBatis Mapper XML ({count})",
            mybatis_java_tip_title: "MyBatis Mapper Interface ({count})",
            pick_impl_title: "Choose Implementation",
            pick_sup_title: "Choose Interface / Supertype",
            pick_mybatis_xml_title: "Choose MyBatis Mapper XML",
            pick_mybatis_java_title: "Choose Mapper Method",
            pick_placeholder: "Filter by type or file...",
        }
    }
}

fn fmt_count(template: &str, count: usize) -> String {
    template.replace("{count}", &count.to_string())
}

fn is_root_object_item(item: &Value) -> bool {
    let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
    let detail = item
        .get("detail")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if detail == "java.lang" && name == "Object" {
        return true;
    }
    if name == "java.lang.Object" {
        return true;
    }
    let uri = item.get("uri").and_then(|v| v.as_str()).unwrap_or("");
    uri.ends_with("/java/lang/Object.java") || uri.ends_with("/java/lang/Object.class")
}

fn parse_locations(raw: &Value, doc_path_cmp: &str, origin_line_0: usize) -> Vec<JumpTarget> {
    let items: Vec<&Value> = if let Some(arr) = raw.as_array() {
        arr.iter().collect()
    } else if raw.is_object() {
        vec![raw]
    } else {
        return Vec::new();
    };

    let mut targets = Vec::new();
    let mut seen: HashSet<(String, usize, usize)> = HashSet::new();

    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let uri = obj
            .get("targetUri")
            .or_else(|| obj.get("uri"))
            .and_then(|v| v.as_str());
        let Some(uri) = uri else { continue };
        let Some(path) = uri_to_path(uri) else {
            continue;
        };
        let rng = obj
            .get("targetSelectionRange")
            .or_else(|| obj.get("targetRange"))
            .or_else(|| obj.get("range"));
        let Some(start) = rng.and_then(|r| r.get("start")).and_then(|s| s.as_object()) else {
            continue;
        };
        let Some(line_0) = start.get("line").and_then(|v| v.as_u64()) else {
            continue;
        };
        let col_0 = start.get("character").and_then(|v| v.as_u64()).unwrap_or(0);
        let line_0 = line_0 as usize;
        let col_0 = col_0 as usize;

        if norm_path_cmp(&path) == doc_path_cmp && line_0 == origin_line_0 {
            continue;
        }
        let key = (norm_path_cmp(&path), line_0, col_0);
        if seen.insert(key) {
            targets.push(JumpTarget {
                path,
                line_1: line_0 + 1,
                col_1: col_0 + 1,
                name: String::new(),
                detail: String::new(),
            });
        }
    }
    targets
}

fn parse_type_hierarchy_items(
    raw: &Value,
    doc_path_cmp: &str,
    origin_line_0: usize,
    ignore_root_object: bool,
) -> Vec<JumpTarget> {
    let Some(arr) = raw.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen: HashSet<(String, usize, usize)> = HashSet::new();

    for item in arr {
        if !item.is_object() {
            continue;
        }
        if ignore_root_object && is_root_object_item(item) {
            continue;
        }
        let Some(uri) = item.get("uri").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(path) = uri_to_path(uri) else {
            continue;
        };
        let rng = item
            .get("selectionRange")
            .or_else(|| item.get("range"));
        let Some(start) = rng.and_then(|r| r.get("start")).and_then(|s| s.as_object()) else {
            continue;
        };
        let Some(line_0) = start.get("line").and_then(|v| v.as_u64()) else {
            continue;
        };
        let col_0 = start.get("character").and_then(|v| v.as_u64()).unwrap_or(0);
        let line_0 = line_0 as usize;
        let col_0 = col_0 as usize;

        if norm_path_cmp(&path) == doc_path_cmp && line_0 == origin_line_0 {
            continue;
        }
        let key = (norm_path_cmp(&path), line_0, col_0);
        if seen.insert(key) {
            out.push(JumpTarget {
                path,
                line_1: line_0 + 1,
                col_1: col_0 + 1,
                name: item
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned(),
                detail: item
                    .get("detail")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned(),
            });
        }
    }
    out
}

fn extract_document_symbols(
    raw: &Value,
    doc_path_cmp: &str,
    max_symbols: usize,
) -> Vec<SymbolCandidate> {
    let Some(arr) = raw.as_array() else {
        return Vec::new();
    };
    let mut types = Vec::new();
    let mut methods = Vec::new();
    let mut seen_lines: HashSet<(usize, bool)> = HashSet::new();

    fn visit(
        item: &Value,
        container: &str,
        doc_path_cmp: &str,
        types: &mut Vec<SymbolCandidate>,
        methods: &mut Vec<SymbolCandidate>,
        seen_lines: &mut HashSet<(usize, bool)>,
    ) {
        let Some(obj) = item.as_object() else {
            return;
        };
        let kind = obj.get("kind").and_then(|v| v.as_u64()).unwrap_or(0);
        let name = obj
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();

        let sel_rng = if let Some(sr) = obj.get("selectionRange").or_else(|| obj.get("range")) {
            Some(sr)
        } else if let Some(loc) = obj.get("location").and_then(|l| l.as_object()) {
            if let Some(uri) = loc.get("uri").and_then(|u| u.as_str())
                && let Some(loc_path) = uri_to_path(uri)
                && !doc_path_cmp.is_empty()
                && norm_path_cmp(&loc_path) != doc_path_cmp
            {
                return;
            }
            loc.get("range")
        } else {
            None
        };

        if let Some(start) = sel_rng.and_then(|r| r.get("start")).and_then(|s| s.as_object())
            && let Some(line_0) = start.get("line").and_then(|v| v.as_u64())
        {
            let col_0 = start.get("character").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let line_0 = line_0 as usize;
            if is_type_kind(kind) {
                if seen_lines.insert((line_0, true)) {
                    types.push(SymbolCandidate {
                        name: name.clone(),
                        is_type: true,
                        line_0,
                        col_0,
                        container: container.to_owned(),
                    });
                }
            } else if is_method_kind(kind) && seen_lines.insert((line_0, false)) {
                methods.push(SymbolCandidate {
                    name: name.clone(),
                    is_type: false,
                    line_0,
                    col_0,
                    container: container.to_owned(),
                });
            }
        }

        if let Some(children) = obj.get("children").and_then(|c| c.as_array()) {
            let next_container = if name.is_empty() { container } else { &name };
            for child in children {
                visit(
                    child,
                    next_container,
                    doc_path_cmp,
                    types,
                    methods,
                    seen_lines,
                );
            }
        }
    }

    for entry in arr {
        let top_container = entry
            .get("containerName")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        visit(
            entry,
            top_container,
            doc_path_cmp,
            &mut types,
            &mut methods,
            &mut seen_lines,
        );
    }

    types.extend(methods);
    types.truncate(max_symbols);
    types
}

fn read_single_line(path: &str, line_1: usize) -> String {
    if line_1 == 0 {
        return String::new();
    }
    let Ok(file) = File::open(path) else {
        return String::new();
    };
    let reader = BufReader::new(file);
    for (idx, line) in reader.lines().enumerate() {
        let Ok(text) = line else { break };
        if idx + 1 == line_1 {
            return text.trim().to_owned();
        }
    }
    String::new()
}

fn find_ident_col_0(line_text: &str, sym_name: &str) -> Option<usize> {
    let base = sym_name
        .split('(')
        .next()
        .unwrap_or("")
        .split('<')
        .next()
        .unwrap_or("")
        .trim();
    if base.is_empty() {
        return None;
    }
    let mut search_from = 0;
    while let Some(rel_idx) = line_text[search_from..].find(base) {
        let start = search_from + rel_idx;
        let end = start + base.len();
        let prev_ok = line_text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        let next_ok = line_text[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        if prev_ok && next_ok {
            return Some(line_text[..start].encode_utf16().count());
        }
        let step = line_text[start..]
            .chars()
            .next()
            .map_or(1, char::len_utf8);
        search_from = start + step;
    }
    None
}

struct State {
    locale: String,
    settings: Settings,
    workspace_root: Option<String>,
    workspace_remote: Option<RemoteRef>,
    extra_folders: Vec<String>,
    docs: HashMap<u64, DocState>,
    doc_targets: HashMap<u64, (u64, HashMap<(String, usize), Vec<JumpTarget>>)>,
}

struct Semaphore {
    inner: Mutex<usize>,
    cvar: std::sync::Condvar,
}

impl Semaphore {
    fn new(permits: usize) -> Self {
        Self {
            inner: Mutex::new(permits),
            cvar: std::sync::Condvar::new(),
        }
    }

    fn acquire(&self) -> SemaphoreGuard<'_> {
        let mut count = self.inner.lock().unwrap();
        while *count == 0 {
            count = self.cvar.wait(count).unwrap();
        }
        *count -= 1;
        SemaphoreGuard { sem: self }
    }
}

struct SemaphoreGuard<'a> {
    sem: &'a Semaphore,
}

impl Drop for SemaphoreGuard<'_> {
    fn drop(&mut self) {
        let mut count = self.sem.inner.lock().unwrap();
        *count += 1;
        self.sem.cvar.notify_one();
    }
}

pub struct TypeNavApp {
    rpc: RpcTransport,
    pool: ThreadPool,
    lsp_sem: Semaphore,
    state: RwLock<State>,
    mybatis: MyBatisIndex,
}

impl TypeNavApp {
    pub fn new(rpc: RpcTransport) -> Arc<Self> {
        Arc::new(Self {
            rpc,
            pool: ThreadPool::new(MAX_CONCURRENT_LSP * 2),
            lsp_sem: Semaphore::new(MAX_CONCURRENT_LSP),
            state: RwLock::new(State {
                locale: "en-US".to_owned(),
                settings: Settings::default(),
                workspace_root: None,
                workspace_remote: None,
                extra_folders: Vec::new(),
                docs: HashMap::new(),
                doc_targets: HashMap::new(),
            }),
            mybatis: MyBatisIndex::new(),
        })
    }

    fn all_roots(&self) -> Vec<String> {
        let st = self.state.read().unwrap();
        let mut roots = Vec::new();
        if let Some(r) = &st.workspace_root {
            roots.push(r.clone());
        } else if let Some(rem) = &st.workspace_remote
            && !rem.path.is_empty()
        {
            roots.push(rem.path.clone());
        }
        for folder in &st.extra_folders {
            if !folder.is_empty() && !roots.contains(folder) {
                roots.push(folder.clone());
            }
        }
        roots
    }

    fn is_current(&self, doc_id: u64, epoch: u64) -> bool {
        let st = self.state.read().unwrap();
        st.docs
            .get(&doc_id)
            .is_some_and(|d| d.epoch == epoch)
    }

    fn schedule_refresh(self: &Arc<Self>, doc_id: u64, delay_ms: u64) {
        let epoch = {
            let st = self.state.read().unwrap();
            let Some(doc) = st.docs.get(&doc_id) else {
                return;
            };
            doc.epoch
        };
        let app = Arc::clone(self);
        thread::spawn(move || {
            if delay_ms > 0 {
                thread::sleep(Duration::from_millis(delay_ms));
            }
            if app.is_current(doc_id, epoch) {
                let app_run = Arc::clone(&app);
                app.pool.spawn(move || app_run.refresh_doc(doc_id, epoch));
            }
        });
    }

    fn lsp_call(
        &self,
        doc_id: u64,
        revision: u64,
        epoch: u64,
        method: &str,
        extra_params: Value,
    ) -> Value {
        if !self.is_current(doc_id, epoch) {
            return json!({"error": "cancelled"});
        }
        let _permit = self.lsp_sem.acquire();
        if !self.is_current(doc_id, epoch) {
            return json!({"error": "cancelled"});
        }
        self.rpc.request(
            "winc/lspRequest",
            json!({
                "document": doc_id,
                "revision": revision,
                "method": method,
                "params": extra_params,
            }),
            Duration::from_secs(10),
        )
    }

    fn query_symbol_targets(
        &self,
        doc_id: u64,
        revision: u64,
        epoch: u64,
        doc_path_cmp: &str,
        sym: &SymbolCandidate,
        show_impl: bool,
        show_sup: bool,
        ignore_root: bool,
    ) -> (Vec<JumpTarget>, Vec<JumpTarget>) {
        let mut impls = Vec::new();
        let mut sups = Vec::new();
        let pos = json!({"line": sym.line_0, "character": sym.col_0});

        if !self.is_current(doc_id, epoch) {
            return (impls, sups);
        }

        if show_impl {
            let resp = self.lsp_call(
                doc_id,
                revision,
                epoch,
                "textDocument/implementation",
                json!({"position": pos}),
            );
            if resp.get("error").is_none()
                && let Some(raw_res) = resp.get("result").and_then(|r| r.get("result"))
            {
                impls = parse_locations(raw_res, doc_path_cmp, sym.line_0);
            }
        }

        if show_sup && self.is_current(doc_id, epoch) {
            if sym.is_type {
                let prep = self.lsp_call(
                    doc_id,
                    revision,
                    epoch,
                    "textDocument/prepareTypeHierarchy",
                    json!({"position": pos}),
                );
                if prep.get("error").is_none()
                    && let Some(prep_items) = prep
                        .get("result")
                        .and_then(|r| r.get("result"))
                        .and_then(|r| r.as_array())
                {
                    let mut seen_sup: HashSet<(String, usize, usize)> = HashSet::new();
                    for item in prep_items.iter().take(2) {
                        if !item.is_object() || !self.is_current(doc_id, epoch) {
                            break;
                        }
                        let sup_resp = self.lsp_call(
                            doc_id,
                            revision,
                            epoch,
                            "typeHierarchy/supertypes",
                            json!({"item": item}),
                        );
                        if sup_resp.get("error").is_some() {
                            continue;
                        }
                        if let Some(raw_sup) =
                            sup_resp.get("result").and_then(|r| r.get("result"))
                        {
                            let parsed = parse_type_hierarchy_items(
                                raw_sup,
                                doc_path_cmp,
                                sym.line_0,
                                ignore_root,
                            );
                            for tgt in parsed {
                                let k = (norm_path_cmp(&tgt.path), tgt.line_1, tgt.col_1);
                                if seen_sup.insert(k) {
                                    sups.push(tgt);
                                }
                            }
                        }
                    }
                }
            } else {
                let decl = self.lsp_call(
                    doc_id,
                    revision,
                    epoch,
                    "textDocument/declaration",
                    json!({"position": pos}),
                );
                if decl.get("error").is_none()
                    && let Some(raw_decl) = decl.get("result").and_then(|r| r.get("result"))
                {
                    sups = parse_locations(raw_decl, doc_path_cmp, sym.line_0);
                }
            }
        }

        (impls, sups)
    }

    fn append_mybatis_decoration(
        line_1: usize,
        targets: Vec<JumpTarget>,
        line_targets: &mut HashMap<(String, usize), Vec<JumpTarget>>,
        deco_items: &mut Vec<Value>,
        loc: &Strings,
        is_xml_source: bool,
    ) {
        if targets.is_empty() {
            return;
        }
        let (kind, icon, color, tip_title) = if is_xml_source {
            (
                "mybatis",
                "icons/mybatis-xml.svg",
                "modified",
                loc.mybatis_xml_tip_title,
            )
        } else {
            (
                "xmljava",
                "icons/mybatis-java.svg",
                "accent",
                loc.mybatis_java_tip_title,
            )
        };
        let mut tip_lines = vec![fmt_count(tip_title, targets.len())];
        for tgt in targets.iter().take(5) {
            let fname = Path::new(&tgt.path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&tgt.path);
            let label = if tgt.name.is_empty() {
                fname
            } else {
                &tgt.name
            };
            tip_lines.push(format!("• {label} ({fname}:{})", tgt.line_1));
        }
        if targets.len() > 5 {
            tip_lines.push(format!("… (+{})", targets.len() - 5));
        }
        line_targets.insert((kind.to_owned(), line_1), targets);
        deco_items.push(json!({
            "line": line_1,
            "icon": icon,
            "color": color,
            "id": format!("{kind}:{line_1}"),
            "tooltip": tip_lines.join("\n"),
            "tooltipIcon": icon,
        }));
    }

    fn mybatis_xml_targets_for_symbols(
        &self,
        doc_path: &str,
        candidates: &[SymbolCandidate],
    ) -> HashMap<usize, Vec<JumpTarget>> {
        let Ok(java_text) = fs::read_to_string(doc_path) else {
            return HashMap::new();
        };
        let pkg = read_package_name(&java_text);
        let mut roots = self.all_roots();
        if roots.is_empty()
            && let Some(parent) = Path::new(doc_path).parent()
        {
            roots.push(parent.to_string_lossy().into_owned());
        }

        let mut out: HashMap<usize, Vec<JumpTarget>> = HashMap::new();
        let mut ns_cache: HashMap<String, Vec<MyBatisMapperXml>> = HashMap::new();

        for sym in candidates {
            let line_1 = sym.line_0 + 1;
            if sym.is_type {
                let simple_name = sym.name.split('<').next().unwrap_or("").trim();
                let fqcn = if pkg.is_empty() {
                    simple_name.to_owned()
                } else {
                    format!("{pkg}.{simple_name}")
                };
                let xmls = ns_cache
                    .entry(fqcn)
                    .or_insert_with_key(|k| self.mybatis.lookup_namespace(k, &roots));
                if !xmls.is_empty() {
                    let targets = xmls
                        .iter()
                        .map(|xml| JumpTarget {
                            path: xml.path.clone(),
                            line_1: xml.line_1,
                            col_1: xml.col_1,
                            name: format!("<mapper namespace=\"{}\">", xml.namespace),
                            detail: Path::new(&xml.path)
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("")
                                .to_owned(),
                        })
                        .collect();
                    out.insert(line_1, targets);
                }
            } else if !sym.container.is_empty() {
                let parent_simple = sym.container.split('<').next().unwrap_or("").trim();
                let parent_fqcn = if pkg.is_empty() {
                    parent_simple.to_owned()
                } else {
                    format!("{pkg}.{parent_simple}")
                };
                let meth_name = sym
                    .name
                    .split('(')
                    .next()
                    .unwrap_or("")
                    .split('<')
                    .next()
                    .unwrap_or("")
                    .trim();
                if meth_name.is_empty() {
                    continue;
                }
                let xmls = ns_cache
                    .entry(parent_fqcn)
                    .or_insert_with_key(|k| self.mybatis.lookup_namespace(k, &roots));
                let mut targets = Vec::new();
                for xml in xmls.iter() {
                    if let Some(refs) = xml.statements.get(meth_name) {
                        for stmt in refs {
                            targets.push(JumpTarget {
                                path: xml.path.clone(),
                                line_1: stmt.line_1,
                                col_1: stmt.col_1,
                                name: format!("<{} id=\"{}\">", stmt.tag, stmt.stmt_id),
                                detail: Path::new(&xml.path)
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("")
                                    .to_owned(),
                            });
                        }
                    }
                }
                if !targets.is_empty() {
                    out.insert(line_1, targets);
                }
            }
        }
        out
    }

    fn emit_fallback_mybatis_decorations(
        &self,
        doc_id: u64,
        revision: u64,
        epoch: u64,
        doc_path: &str,
        locale: &str,
    ) {
        let Ok(java_text) = fs::read_to_string(doc_path) else {
            return;
        };
        let pkg = read_package_name(&java_text);
        let Some(stem) = Path::new(doc_path).file_stem().and_then(|s| s.to_str()) else {
            return;
        };
        let fqcn = if pkg.is_empty() {
            stem.to_owned()
        } else {
            format!("{pkg}.{stem}")
        };
        let mut roots = self.all_roots();
        if roots.is_empty()
            && let Some(parent) = Path::new(doc_path).parent()
        {
            roots.push(parent.to_string_lossy().into_owned());
        }
        let xmls = self.mybatis.lookup_namespace(&fqcn, &roots);
        if xmls.is_empty() {
            self.state.write().unwrap().doc_targets.insert(doc_id, (revision, HashMap::new()));
            self.rpc.send_notification(
                "winc/setDecorations",
                json!({"document": doc_id, "revision": revision, "items": []}),
            );
            return;
        }

        let (type_loc, methods) = extract_mapper_locations(&java_text, stem);
        let mut candidates = Vec::new();
        if let Some((line_1, col_1)) = type_loc {
            candidates.push(SymbolCandidate {
                name: stem.to_owned(),
                is_type: true,
                line_0: line_1 - 1,
                col_0: col_1 - 1,
                container: String::new(),
            });
        }
        for (m_name, (m_line, m_col)) in methods {
            candidates.push(SymbolCandidate {
                name: m_name,
                is_type: false,
                line_0: m_line - 1,
                col_0: m_col - 1,
                container: stem.to_owned(),
            });
        }
        if !self.is_current(doc_id, epoch) {
            return;
        }
        let mybatis_by_line = self.mybatis_xml_targets_for_symbols(doc_path, &candidates);
        let mut line_targets = HashMap::new();
        let mut deco_items = Vec::new();
        let loc = loc_strings(locale);
        let mut sorted_lines: Vec<usize> = mybatis_by_line.keys().copied().collect();
        sorted_lines.sort_unstable();
        for line_1 in sorted_lines {
            if let Some(tgts) = mybatis_by_line.get(&line_1) {
                Self::append_mybatis_decoration(
                    line_1,
                    tgts.clone(),
                    &mut line_targets,
                    &mut deco_items,
                    &loc,
                    true,
                );
            }
        }
        self.state
            .write()
            .unwrap()
            .doc_targets
            .insert(doc_id, (revision, line_targets));
        self.rpc.send_notification(
            "winc/setDecorations",
            json!({"document": doc_id, "revision": revision, "items": deco_items}),
        );
    }

    fn refresh_mybatis_xml_doc(
        &self,
        doc_id: u64,
        revision: u64,
        epoch: u64,
        doc_path: &str,
        locale: &str,
    ) {
        let Some(parsed) = self.mybatis.update_xml_file(doc_path) else {
            self.state.write().unwrap().doc_targets.insert(doc_id, (revision, HashMap::new()));
            self.rpc.send_notification(
                "winc/setDecorations",
                json!({"document": doc_id, "revision": revision, "items": []}),
            );
            return;
        };
        if !self.is_current(doc_id, epoch) {
            return;
        }
        let roots = self.all_roots();
        let Some(java_path) = self.mybatis.find_mapper_source(&parsed.namespace, &roots) else {
            self.state.write().unwrap().doc_targets.insert(doc_id, (revision, HashMap::new()));
            self.rpc.send_notification(
                "winc/setDecorations",
                json!({"document": doc_id, "revision": revision, "items": []}),
            );
            return;
        };
        if !self.is_current(doc_id, epoch) {
            return;
        }
        let Ok(java_text) = fs::read_to_string(&java_path) else {
            return;
        };

        let simple_name = parsed
            .namespace
            .rsplit('.')
            .next()
            .unwrap_or(&parsed.namespace);
        let (type_loc, methods) = extract_mapper_locations(&java_text, simple_name);
        let mut line_targets = HashMap::new();
        let mut deco_items = Vec::new();
        let loc = loc_strings(locale);

        if let Some((t_line, t_col)) = type_loc {
            let tgt = JumpTarget {
                path: java_path.clone(),
                line_1: t_line,
                col_1: t_col,
                name: simple_name.to_owned(),
                detail: parsed.namespace.clone(),
            };
            Self::append_mybatis_decoration(
                parsed.line_1,
                vec![tgt],
                &mut line_targets,
                &mut deco_items,
                &loc,
                false,
            );
        }

        let mut seen_lines: HashSet<usize> = HashSet::new();
        let mut stmt_entries: Vec<(&String, &Vec<mybatis::StatementRef>)> =
            parsed.statements.iter().collect();
        stmt_entries.sort_by_key(|(k, _)| k.as_str());
        for (stmt_id, refs) in stmt_entries {
            let Some(&(m_line, m_col)) = methods.get(stmt_id) else {
                continue;
            };
            for ref_item in refs {
                if !seen_lines.insert(ref_item.line_1) {
                    continue;
                }
                let tgt = JumpTarget {
                    path: java_path.clone(),
                    line_1: m_line,
                    col_1: m_col,
                    name: format!("{simple_name}#{stmt_id}"),
                    detail: parsed.namespace.clone(),
                };
                Self::append_mybatis_decoration(
                    ref_item.line_1,
                    vec![tgt],
                    &mut line_targets,
                    &mut deco_items,
                    &loc,
                    false,
                );
            }
        }

        if !self.is_current(doc_id, epoch) {
            return;
        }
        self.state
            .write()
            .unwrap()
            .doc_targets
            .insert(doc_id, (revision, line_targets));
        self.rpc.send_notification(
            "winc/setDecorations",
            json!({"document": doc_id, "revision": revision, "items": deco_items}),
        );
    }

    fn refresh_doc(self: &Arc<Self>, doc_id: u64, epoch: u64) {
        let (revision, doc_path, doc_lang, retry_count, settings, locale) = {
            let st = self.state.read().unwrap();
            let Some(doc) = st.docs.get(&doc_id) else {
                return;
            };
            if doc.epoch != epoch {
                return;
            }
            (
                doc.revision,
                doc.path.clone(),
                doc.language.clone(),
                doc.retry_count,
                st.settings.clone(),
                st.locale.clone(),
            )
        };
        let doc_path_cmp = norm_path_cmp(&doc_path);

        if doc_lang == "xml" || doc_path.to_ascii_lowercase().ends_with(".xml") {
            if settings.show_mybatis_xml {
                self.refresh_mybatis_xml_doc(doc_id, revision, epoch, &doc_path, &locale);
            } else {
                self.state.write().unwrap().doc_targets.remove(&doc_id);
                self.rpc.send_notification(
                    "winc/setDecorations",
                    json!({"document": doc_id, "revision": revision, "items": []}),
                );
            }
            return;
        }

        if !settings.show_implementations && !settings.show_supertypes && !settings.show_mybatis_xml
        {
            self.state.write().unwrap().doc_targets.remove(&doc_id);
            self.rpc.send_notification(
                "winc/setDecorations",
                json!({"document": doc_id, "revision": revision, "items": []}),
            );
            return;
        }

        let is_jvm = matches!(doc_lang.as_str(), "java" | "kotlin")
            || doc_path.to_ascii_lowercase().ends_with(".java")
            || doc_path.to_ascii_lowercase().ends_with(".kt");
        let need_lsp = settings.show_implementations || settings.show_supertypes;
        let has_lsp = if need_lsp {
            let srv = self.rpc.request(
                "winc/lspServers",
                json!({"document": doc_id}),
                Duration::from_secs(4),
            );
            srv.get("result")
                .and_then(|r| r.get("servers"))
                .and_then(|s| s.as_array())
                .is_some_and(|a| !a.is_empty())
        } else {
            false
        };

        if need_lsp && !has_lsp {
            if settings.show_mybatis_xml && is_jvm {
                self.emit_fallback_mybatis_decorations(doc_id, revision, epoch, &doc_path, &locale);
            }
            self.maybe_schedule_retry(doc_id, epoch, retry_count);
            return;
        }

        let mut candidates = Vec::new();
        if has_lsp {
            let sym_resp = self.lsp_call(
                doc_id,
                revision,
                epoch,
                "textDocument/documentSymbol",
                json!({}),
            );
            if !self.is_current(doc_id, epoch) {
                return;
            }
            if sym_resp.get("error").is_none()
                && let Some(res) = sym_resp.get("result").and_then(|r| r.get("result"))
            {
                candidates = extract_document_symbols(res, &doc_path_cmp, settings.max_symbols);
            }
        }

        if candidates.is_empty() && has_lsp {
            let gs_resp = self.rpc.request(
                "winc/getSymbols",
                json!({"document": doc_id, "revision": revision}),
                Duration::from_secs(5),
            );
            if let Some(raw_syms) = gs_resp
                .get("result")
                .and_then(|r| r.get("symbols"))
                .and_then(|s| s.as_array())
            {
                let file_lines: Vec<String> = fs::read_to_string(&doc_path)
                    .map(|text| text.lines().map(str::to_owned).collect())
                    .unwrap_or_default();
                for s in raw_syms {
                    let Some(skind) = s.get("kind").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    if !matches!(skind, "type" | "method" | "function") {
                        continue;
                    }
                    let Some(line_1) = s.get("line").and_then(|v| v.as_u64()) else {
                        continue;
                    };
                    let name = s
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let col_1 = s.get("column").and_then(|v| v.as_u64()).unwrap_or(1);
                    if line_1 >= 1 && col_1 >= 1 {
                        let line_0 = (line_1 - 1) as usize;
                        let col_0 = file_lines
                            .get(line_0)
                            .and_then(|lt| find_ident_col_0(lt, &name))
                            .unwrap_or((col_1 - 1) as usize);
                        candidates.push(SymbolCandidate {
                            name,
                            is_type: skind == "type",
                            line_0,
                            col_0,
                            container: s
                                .get("container")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_owned(),
                        });
                    }
                }
                candidates.truncate(settings.max_symbols);
            }
        }

        if !self.is_current(doc_id, epoch) {
            return;
        }

        if candidates.is_empty() {
            if settings.show_mybatis_xml && is_jvm {
                self.emit_fallback_mybatis_decorations(doc_id, revision, epoch, &doc_path, &locale);
            } else {
                self.state
                    .write()
                    .unwrap()
                    .doc_targets
                    .insert(doc_id, (revision, HashMap::new()));
                self.rpc.send_notification(
                    "winc/setDecorations",
                    json!({"document": doc_id, "revision": revision, "items": []}),
                );
            }
            if need_lsp {
                self.maybe_schedule_retry(doc_id, epoch, retry_count);
            }
            return;
        }

        let results: Vec<(SymbolCandidate, Vec<JumpTarget>, Vec<JumpTarget>)> = if need_lsp {
            let mut handles = Vec::with_capacity(candidates.len());
            for sym in &candidates {
                if !self.is_current(doc_id, epoch) {
                    return;
                }
                let app = Arc::clone(self);
                let dpc = doc_path_cmp.clone();
                let sc = sym.clone();
                let si = settings.show_implementations;
                let ss = settings.show_supertypes;
                let ir = settings.ignore_root_object;
                handles.push(thread::spawn(move || {
                    let (impls, sups) =
                        app.query_symbol_targets(doc_id, revision, epoch, &dpc, &sc, si, ss, ir);
                    (sc, impls, sups)
                }));
            }
            let mut out = Vec::with_capacity(handles.len());
            for h in handles {
                if let Ok(item) = h.join() {
                    out.push(item);
                }
            }
            out
        } else {
            candidates
                .iter()
                .cloned()
                .map(|c| (c, Vec::new(), Vec::new()))
                .collect()
        };

        let mybatis_by_line = if settings.show_mybatis_xml && is_jvm {
            self.mybatis_xml_targets_for_symbols(&doc_path, &candidates)
        } else {
            HashMap::new()
        };

        let mut line_targets: HashMap<(String, usize), Vec<JumpTarget>> = HashMap::new();
        let mut deco_items: Vec<Value> = Vec::new();
        let loc = loc_strings(&locale);
        let mut emitted_mybatis: HashSet<usize> = HashSet::new();

        for (sym, impls, sups) in results {
            if !self.is_current(doc_id, epoch) {
                return;
            }
            let line_1 = sym.line_0 + 1;
            if !impls.is_empty() {
                let mut tip_lines = vec![fmt_count(loc.impl_tip_title, impls.len())];
                for tgt in impls.iter().take(5) {
                    let fname = Path::new(&tgt.path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&tgt.path);
                    let preview = if tgt.name.is_empty() {
                        let line_text = read_single_line(&tgt.path, tgt.line_1);
                        if line_text.is_empty() {
                            fname.to_owned()
                        } else {
                            line_text.chars().take(100).collect()
                        }
                    } else {
                        tgt.name.clone()
                    };
                    tip_lines.push(format!("• {preview} ({fname}:{})", tgt.line_1));
                }
                if impls.len() > 5 {
                    tip_lines.push(format!("… (+{})", impls.len() - 5));
                }
                line_targets.insert(("impl".to_owned(), line_1), impls);
                deco_items.push(json!({
                    "line": line_1,
                    "icon": "icons/impl.svg",
                    "color": "added",
                    "id": format!("impl:{line_1}"),
                    "tooltip": tip_lines.join("\n"),
                    "tooltipIcon": "icons/impl.svg",
                }));
            }
            if !sups.is_empty() {
                let mut tip_lines = vec![fmt_count(loc.sup_tip_title, sups.len())];
                for tgt in sups.iter().take(5) {
                    let fname = Path::new(&tgt.path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&tgt.path);
                    let label = if tgt.name.is_empty() {
                        fname
                    } else {
                        &tgt.name
                    };
                    tip_lines.push(format!("• {label} ({fname}:{})", tgt.line_1));
                }
                if sups.len() > 5 {
                    tip_lines.push(format!("… (+{})", sups.len() - 5));
                }
                line_targets.insert(("sup".to_owned(), line_1), sups);
                deco_items.push(json!({
                    "line": line_1,
                    "icon": "icons/super.svg",
                    "color": "accent",
                    "id": format!("sup:{line_1}"),
                    "tooltip": tip_lines.join("\n"),
                    "tooltipIcon": "icons/super.svg",
                }));
            }
            if let Some(m_tgts) = mybatis_by_line.get(&line_1)
                && emitted_mybatis.insert(line_1)
            {
                Self::append_mybatis_decoration(
                    line_1,
                    m_tgts.clone(),
                    &mut line_targets,
                    &mut deco_items,
                    &loc,
                    true,
                );
            }
        }

        if !self.is_current(doc_id, epoch) {
            return;
        }

        let has_lsp_targets = line_targets
            .keys()
            .any(|(kind, _)| kind == "impl" || kind == "sup");

        self.state
            .write()
            .unwrap()
            .doc_targets
            .insert(doc_id, (revision, line_targets));
        self.rpc.send_notification(
            "winc/setDecorations",
            json!({"document": doc_id, "revision": revision, "items": deco_items}),
        );

        if need_lsp && !has_lsp_targets {
            self.maybe_schedule_retry(doc_id, epoch, retry_count);
        }
    }

    fn maybe_schedule_retry(self: &Arc<Self>, doc_id: u64, epoch: u64, retry_count: usize) {
        if retry_count < RETRY_DELAYS_MS.len() && self.is_current(doc_id, epoch) {
            let delay = RETRY_DELAYS_MS[retry_count];
            {
                let mut st = self.state.write().unwrap();
                if let Some(cur) = st.docs.get_mut(&doc_id)
                    && cur.epoch == epoch
                {
                    cur.retry_count += 1;
                }
            }
            self.schedule_refresh(doc_id, delay);
        }
    }

    fn open_target(&self, target: &JumpTarget, doc_remote: Option<&RemoteRef>) {
        let roots = self.all_roots();
        let in_ws = is_in_workspace(&target.path, &roots);
        let mut params = serde_json::Map::new();
        params.insert("line".to_owned(), json!(target.line_1));
        params.insert("column".to_owned(), json!(target.col_1));
        params.insert("view".to_owned(), json!("text"));
        if let Some(rem) = doc_remote {
            params.insert(
                "remote".to_owned(),
                json!({"host": rem.host, "path": target.path}),
            );
        } else {
            params.insert("path".to_owned(), json!(target.path));
        }
        if !in_ws {
            params.insert("origin".to_owned(), json!("workspace"));
            params.insert("readOnly".to_owned(), json!(true));
        }
        self.rpc
            .send_notification("winc/openFile", Value::Object(params));
    }

    fn handle_decoration_click(&self, params: &Value) {
        let Some(doc_id) = params.get("document").and_then(|v| v.as_u64()) else {
            return;
        };
        let Some(deco_id) = params.get("id").and_then(|v| v.as_str()) else {
            return;
        };
        let Some((kind, line_raw)) = deco_id.split_once(':') else {
            return;
        };
        let Ok(line_1) = line_raw.parse::<usize>() else {
            return;
        };

        let (doc_remote, targets, locale) = {
            let st = self.state.read().unwrap();
            let remote = st.docs.get(&doc_id).and_then(|d| d.remote.clone());
            let tgts = st
                .doc_targets
                .get(&doc_id)
                .and_then(|(_, map)| map.get(&(kind.to_owned(), line_1)).cloned())
                .unwrap_or_default();
            (remote, tgts, st.locale.clone())
        };

        if targets.is_empty() {
            return;
        }
        if targets.len() == 1 {
            self.open_target(&targets[0], doc_remote.as_ref());
            return;
        }

        let loc = loc_strings(&locale);
        let roots = self.all_roots();
        let shown: Vec<&JumpTarget> = targets.iter().take(MAX_PICK_ITEMS).collect();
        let pick_items: Vec<Value> = shown
            .iter()
            .map(|tgt| {
                let fname = Path::new(&tgt.path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&tgt.path);
                let label = if tgt.name.is_empty() {
                    let lt = read_single_line(&tgt.path, tgt.line_1);
                    if lt.is_empty() {
                        fname.to_owned()
                    } else {
                        lt.chars().take(100).collect()
                    }
                } else {
                    tgt.name.clone()
                };
                let rel = display_rel_path(&tgt.path, &roots);
                let detail = if tgt.detail.is_empty() {
                    format!("{rel}:{}", tgt.line_1)
                } else {
                    format!("{} — {rel}:{}", tgt.detail, tgt.line_1)
                };
                json!({"label": label, "detail": detail})
            })
            .collect();

        let title = match kind {
            "impl" => loc.pick_impl_title,
            "sup" => loc.pick_sup_title,
            "mybatis" => loc.pick_mybatis_xml_title,
            "xmljava" => loc.pick_mybatis_java_title,
            _ => loc.pick_impl_title,
        };
        let resp = self.rpc.request(
            "winc/showPick",
            json!({
                "title": title,
                "placeholder": loc.pick_placeholder,
                "items": pick_items,
            }),
            Duration::from_secs(60),
        );
        if let Some(idx) = resp
            .get("result")
            .and_then(|r| r.get("index"))
            .and_then(|v| v.as_u64())
            && let Some(chosen) = shown.get(idx as usize)
        {
            self.open_target(chosen, doc_remote.as_ref());
        }
    }

    fn handle_message(self: &Arc<Self>, msg: Value) -> bool {
        if msg.get("method").is_none() {
            self.rpc.resolve_rpc(&msg);
            return true;
        }
        let method = msg
            .get("method")
            .and_then(|m| m.as_str())
            .unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        match method {
            "winc/exit" => false,
            "winc/initialize" => {
                let mut st = self.state.write().unwrap();
                st.locale = params
                    .get("locale")
                    .and_then(|v| v.as_str())
                    .unwrap_or("en-US")
                    .to_owned();
                if let Some(s) = params.get("settings") {
                    st.settings.update_from(s);
                }
                if let Some(ws) = params.get("workspace") {
                    (st.workspace_root, st.workspace_remote) = apply_workspace_ref(ws);
                }
                if let Some(folders) = params.get("folders") {
                    st.extra_folders = apply_folders(folders);
                }
                true
            }
            "winc/settingsChanged" => {
                let doc_ids: Vec<u64> = {
                    let mut st = self.state.write().unwrap();
                    if let Some(s) = params.get("settings") {
                        st.settings.update_from(s);
                    }
                    for doc in st.docs.values_mut() {
                        doc.epoch += 1;
                        doc.retry_count = 0;
                    }
                    st.docs.keys().copied().collect()
                };
                for did in doc_ids {
                    self.schedule_refresh(did, 50);
                }
                true
            }
            "winc/workspaceChanged" => {
                let ids: Vec<u64> = {
                    let mut st = self.state.write().unwrap();
                    (st.workspace_root, st.workspace_remote) = apply_workspace_ref(&params);
                    for doc in st.docs.values_mut() {
                        doc.epoch += 1;
                        doc.retry_count = 0;
                    }
                    st.docs.keys().copied().collect()
                };
                self.mybatis.invalidate_all();
                for did in ids {
                    self.schedule_refresh(did, 150);
                }
                true
            }
            "winc/foldersChanged" => {
                let ids: Vec<u64> = {
                    let mut st = self.state.write().unwrap();
                    if let Some(folders) = params.get("folders") {
                        st.extra_folders = apply_folders(folders);
                    }
                    for doc in st.docs.values_mut() {
                        doc.epoch += 1;
                        doc.retry_count = 0;
                    }
                    st.docs.keys().copied().collect()
                };
                self.mybatis.invalidate_all();
                for did in ids {
                    self.schedule_refresh(did, 150);
                }
                true
            }
            "winc/documentSaved" => {
                if let Some(saved_path) = params.get("path").and_then(|v| v.as_str()) {
                    let lower = saved_path.to_ascii_lowercase();
                    if lower.ends_with(".xml") {
                        self.mybatis.update_xml_file(saved_path);
                        let ids: Vec<u64> =
                            self.state.read().unwrap().docs.keys().copied().collect();
                        for did in ids {
                            self.schedule_refresh(did, 80);
                        }
                    } else if lower.ends_with(".java")
                        || lower.ends_with(".kt")
                        || lower.ends_with(".kts")
                    {
                        let ids: Vec<u64> = {
                            let mut st = self.state.write().unwrap();
                            for doc in st.docs.values_mut() {
                                doc.epoch += 1;
                                doc.retry_count = 0;
                            }
                            st.docs.keys().copied().collect()
                        };
                        for did in ids {
                            self.schedule_refresh(did, 150);
                        }
                    }
                }
                true
            }
            "winc/documentOpened" => {
                if let (Some(doc_id), Some(revision)) = (
                    params.get("document").and_then(|v| v.as_u64()),
                    params.get("revision").and_then(|v| v.as_u64()),
                ) {
                    let (path_opt, remote) = apply_workspace_ref(&params);
                    let path = path_opt.unwrap_or_else(|| {
                        remote.as_ref().map(|r| r.path.clone()).unwrap_or_default()
                    });
                    let language = params
                        .get("language")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    self.state.write().unwrap().docs.insert(
                        doc_id,
                        DocState {
                            doc_id,
                            revision,
                            path,
                            remote,
                            language,
                            epoch: 1,
                            retry_count: 0,
                        },
                    );
                    self.schedule_refresh(doc_id, 100);
                }
                true
            }
            "winc/documentChanged" => {
                if let (Some(doc_id), Some(revision)) = (
                    params.get("document").and_then(|v| v.as_u64()),
                    params.get("revision").and_then(|v| v.as_u64()),
                ) {
                    let delay_ms = {
                        let mut st = self.state.write().unwrap();
                        let dms = st.settings.debounce_ms;
                        if let Some(doc) = st.docs.get_mut(&doc_id) {
                            doc.revision = revision;
                            doc.epoch += 1;
                            doc.retry_count = 0;
                            Some(dms)
                        } else {
                            None
                        }
                    };
                    if let Some(dms) = delay_ms {
                        self.schedule_refresh(doc_id, dms);
                    }
                }
                true
            }
            "winc/documentClosed" => {
                if let Some(doc_id) = params.get("document").and_then(|v| v.as_u64()) {
                    let mut st = self.state.write().unwrap();
                    st.docs.remove(&doc_id);
                    st.doc_targets.remove(&doc_id);
                }
                true
            }
            "winc/activeEditorChanged" => {
                if let Some(doc_id) = params.get("document").and_then(|v| v.as_u64()) {
                    let should_run = {
                        let mut st = self.state.write().unwrap();
                        let need_lsp = st.settings.show_implementations || st.settings.show_supertypes;
                        let is_jvm = st.docs.get(&doc_id).is_some_and(|d| {
                            matches!(d.language.as_str(), "java" | "kotlin")
                                || d.path.to_ascii_lowercase().ends_with(".java")
                                || d.path.to_ascii_lowercase().ends_with(".kt")
                        });
                        let has_targets = st.doc_targets.get(&doc_id).is_some_and(|(_, map)| {
                            if is_jvm && need_lsp {
                                map.keys().any(|(k, _)| k == "impl" || k == "sup")
                            } else {
                                !map.is_empty()
                            }
                        });
                        if let Some(doc) = st.docs.get_mut(&doc_id)
                            && !has_targets
                        {
                            doc.retry_count = 0;
                            true
                        } else {
                            false
                        }
                    };
                    if should_run {
                        self.schedule_refresh(doc_id, 100);
                    }
                }
                true
            }
            "winc/decorationClicked" => {
                let app = Arc::clone(self);
                self.pool.spawn(move || app.handle_decoration_click(&params));
                true
            }
            _ => true,
        }
    }
}

fn main() {
    let rpc = RpcTransport::new();
    let app = TypeNavApp::new(rpc);
    run_stdio_loop(|msg| app.handle_message(msg));
    app.pool.shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_and_location_helpers_work() {
        let raw_syms = json!([
            {
                "name": "FooImpl",
                "kind": 5,
                "selectionRange": {"start": {"line": 0, "character": 13}, "end": {"line": 0, "character": 20}},
                "children": [
                    {
                        "name": "hello",
                        "kind": 6,
                        "selectionRange": {"start": {"line": 2, "character": 16}, "end": {"line": 2, "character": 21}}
                    }
                ]
            }
        ]);
        let syms = extract_document_symbols(&raw_syms, "/tmp/FooImpl.java", 80);
        assert_eq!(syms.len(), 2);
        assert!(syms[0].is_type);
        assert_eq!((syms[0].line_0, syms[0].col_0), (0, 13));
        assert!(!syms[1].is_type);
        assert_eq!((syms[1].line_0, syms[1].col_0), (2, 16));

        let raw_locs = json!([
            {"uri": "file:///tmp/FooImpl.java", "range": {"start": {"line": 0, "character": 13}}},
            {"uri": "file:///tmp/BarImpl.java", "range": {"start": {"line": 4, "character": 13}}},
            {"uri": "file:///tmp/BarImpl.java", "range": {"start": {"line": 4, "character": 13}}}
        ]);
        let locs = parse_locations(&raw_locs, &norm_path_cmp("/tmp/FooImpl.java"), 0);
        assert_eq!(locs.len(), 1);
    }

    #[test]
    fn mybatis_xml_and_java_parsing_works() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE mapper PUBLIC "-//mybatis.org//DTD Mapper 3.0//EN" "http://mybatis.org/dtd/mybatis-3-mapper.dtd">
<!-- 中文多字节注释：根据主键查询数据，避免按字节截断越界 <select id="ignoredCommented"/> -->
<mapper namespace="com.example.dao.ContractMapper">
    <!-- 查询合约数据 -->
    <select id="selectById" resultType="string">
        SELECT * FROM contract WHERE id = #{id}
    </select>
    <insert
        id="insertOne">
        INSERT INTO contract(id) VALUES (#{id})
    </insert>
</mapper>
"#;
        let parsed = mybatis::parse_mybatis_xml(xml, "/tmp/ContractMapper.xml").unwrap();
        assert_eq!(parsed.namespace, "com.example.dao.ContractMapper");
        assert_eq!(parsed.line_1, 4);
        assert_eq!(parsed.statements["selectById"][0].line_1, 6);
        assert_eq!(parsed.statements["insertOne"][0].line_1, 10);

        let java = "package com.example.dao;\n/** 中文多字节类注释 */\npublic interface ContractMapper {\n    String selectById(Long id);\n    int insertOne(String x);\n}\n";
        assert_eq!(read_package_name(java), "com.example.dao");
        let (tloc, meths) = extract_mapper_locations(java, "ContractMapper");
        assert_eq!(tloc, Some((3, 18)));
        assert_eq!(meths["selectById"].0, 4);
        assert_eq!(meths["insertOne"].0, 5);
        assert_eq!(
            find_ident_col_0("public class GreeterImpl implements Greeter {", "GreeterImpl"),
            Some(13)
        );
    }
}

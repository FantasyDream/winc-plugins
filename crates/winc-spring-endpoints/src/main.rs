//! LSP-powered Spring Endpoints plugin for Winc with module grouping, URL matching, and native `.http` generation.

mod matcher;
mod resolver;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Value, json};
use winc_plugin_rpc::{
    RemoteRef, RpcTransport, ThreadPool, apply_folders, apply_workspace_ref, clip_text,
    display_rel_path, is_in_workspace, norm_path_cmp, run_stdio_loop, short_id, uri_to_path,
};

use matcher::{EndpointRecord, MatchResult, match_endpoints, normalize_url_path};
use resolver::{
    EndpointDetail, SourceEnricher, detail_key, format_http_file_content, format_request_line,
};

const PAGE_ID: &str = "endpoints";
const TOOLBAR_ROW1_ID: &str = "toolbar_row1";
const FILTER_ID: &str = "filter";
const MODULE_ID: &str = "module_select";
const METHOD_ID: &str = "method";
const RESULTS_BOX_ID: &str = "results_box";
const DETAIL_BOX_ID: &str = "detail_box";
const TREE_ID: &str = "endpoints_tree";
const METHODS: &[&str] = &["ALL", "GET", "POST", "PUT", "DELETE", "PATCH"];
const MAX_PICK_ITEMS: usize = 1000;
const MAX_TREE_RENDER_ITEMS: usize = 2500;
const MAX_CONCURRENT_LSP: usize = 6;
const RETRY_DELAYS_MS: &[u64] = &[1500, 3000, 6000];
const SPRING_PREFIX_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_-";

fn spring_url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:([A-Z][A-Z0-9,/_|-]*)\s+)?(/(?:[^*\s]\S*)?)$").unwrap())
}

#[derive(Clone, Copy)]
struct Strings {
    all_modules: &'static str,
    filter_placeholder: &'static str,
    collapse_tip: &'static str,
    expand_tip: &'static str,
    navigate_tip: &'static str,
    popup_tip: &'static str,
    refresh_tip: &'static str,
    scanning: &'static str,
    no_workspace: &'static str,
    need_java: &'static str,
    summary: &'static str,
    ctx_suffix: &'static str,
    empty_results: &'static str,
    no_match: &'static str,
    input_title: &'static str,
    input_placeholder: &'static str,
    pick_title: &'static str,
    pick_placeholder: &'static str,
    match_exact: &'static str,
    match_template: &'static str,
    match_wildcard: &'static str,
    match_contains: &'static str,
    match_controller: &'static str,
    external_tag: &'static str,
    no_selection: &'static str,
    open_http_btn: &'static str,
    open_btn: &'static str,
    open_http_failed: &'static str,
}

fn loc_strings(locale: &str) -> Strings {
    if locale.to_ascii_lowercase().starts_with("zh") {
        Strings {
            all_modules: "全部模块",
            filter_placeholder: "搜索端点（URL、路径或 Controller）…",
            collapse_tip: "全部折叠",
            expand_tip: "全部展开",
            navigate_tip: "单击跳转源码（开/关）",
            popup_tip: "弹窗按 URL 查询 Spring 端点 (Ctrl+Alt+U)",
            refresh_tip: "从 LSP 刷新端点列表",
            scanning: "正在从语言服务器查询 Spring 端点…",
            no_workspace: "请先打开项目目录并打开任意 Java/Kotlin 文件。",
            need_java: "请先打开任意 Java/Kotlin 文件以启动语言服务器索引 Spring 端点。",
            summary: "{eps} 个端点 · {mods} 个模块{ctx}",
            ctx_suffix: " · 前缀: {ctx}",
            empty_results: "暂未获取到 Spring URL（打开 Java 文件待 LSP 就绪后点击刷新）",
            no_match: "未找到与「{query}」匹配的 Spring 端点",
            input_title: "按 URL 查询 Spring 端点",
            input_placeholder: "如 https://host/api/users/42、POST /contract/add 或类名",
            pick_title: "匹配的 Spring 端点 ({count})",
            pick_placeholder: "继续筛选匹配到的端点…",
            match_exact: "精确匹配",
            match_template: "路径模板",
            match_wildcard: "通配符",
            match_contains: "路径包含",
            match_controller: "Controller",
            external_tag: "外部依赖",
            no_selection: "选中上方端点后，可一键生成 .http 在编辑器中调试或跳转源码。",
            open_http_btn: "打开 .http 调试",
            open_btn: "打开源码",
            open_http_failed: "生成临时 .http 文件失败：{err}",
        }
    } else {
        Strings {
            all_modules: "All Modules",
            filter_placeholder: "Search endpoints (URL, path, or controller)...",
            collapse_tip: "Collapse All",
            expand_tip: "Expand All",
            navigate_tip: "Navigate with Single Click",
            popup_tip: "Query Spring endpoint by URL (Ctrl+Alt+U)",
            refresh_tip: "Refresh endpoints from LSP",
            scanning: "Querying Spring endpoints from language server...",
            no_workspace: "Open a project folder and any Java/Kotlin file first.",
            need_java: "Open any Java/Kotlin file so the Java language server can index Spring endpoints.",
            summary: "{eps} endpoints · {mods} modules{ctx}",
            ctx_suffix: " · ctx: {ctx}",
            empty_results: "No Spring URLs indexed yet (open a Java file or click Refresh once LSP is ready).",
            no_match: "No matching Spring endpoint for \"{query}\"",
            input_title: "Query Spring Endpoint by URL",
            input_placeholder: "https://host/api/users/42, POST /contract/add, or controller",
            pick_title: "Matching Spring Endpoints ({count})",
            pick_placeholder: "Filter matched Spring endpoints...",
            match_exact: "Exact",
            match_template: "Path Template",
            match_wildcard: "Wildcard",
            match_contains: "Partial Path",
            match_controller: "Controller",
            external_tag: "External",
            no_selection: "Select an endpoint above to open a .http request in Winc or jump to source.",
            open_http_btn: "Open .http",
            open_btn: "Open Source",
            open_http_failed: "Failed to create temporary .http file: {err}",
        }
    }
}

#[derive(Debug, Clone)]
struct DocState {
    doc_id: u64,
    revision: u64,
    remote: Option<RemoteRef>,
    language: String,
}

struct State {
    locale: String,
    extra_base_paths: String,
    auto_jump_single: bool,
    auto_navigate: bool,
    workspace_root: Option<String>,
    workspace_remote: Option<RemoteRef>,
    extra_folders: Vec<String>,
    docs: HashMap<u64, DocState>,
    active_doc_id: Option<u64>,
    open_tabs: HashSet<u64>,
    filter_text: String,
    method_idx: usize,
    module_options: Vec<String>,
    module_idx: usize,
    collapsed_modules: HashSet<String>,
    selected_item_id: Option<String>,
    item_targets: HashMap<String, EndpointRecord>,
    endpoint_details: HashMap<String, EndpointDetail>,
    last_popup_query: String,
    endpoints: Vec<EndpointRecord>,
    scan_epoch: u64,
    scanning: bool,
    has_lsp_ready: bool,
    retry_count: usize,
}

pub struct SpringApp {
    rpc: RpcTransport,
    pool: ThreadPool,
    enricher: SourceEnricher,
    state: RwLock<State>,
    scan_done: (Mutex<bool>, Condvar),
}

impl SpringApp {
    pub fn new(rpc: RpcTransport) -> Arc<Self> {
        Arc::new(Self {
            rpc,
            pool: ThreadPool::new(MAX_CONCURRENT_LSP * 2),
            enricher: SourceEnricher::new(),
            state: RwLock::new(State {
                locale: "en-US".to_owned(),
                extra_base_paths: String::new(),
                auto_jump_single: true,
                auto_navigate: true,
                workspace_root: None,
                workspace_remote: None,
                extra_folders: Vec::new(),
                docs: HashMap::new(),
                active_doc_id: None,
                open_tabs: HashSet::new(),
                filter_text: String::new(),
                method_idx: 0,
                module_options: vec!["ALL".to_owned()],
                module_idx: 0,
                collapsed_modules: HashSet::new(),
                selected_item_id: None,
                item_targets: HashMap::new(),
                endpoint_details: HashMap::new(),
                last_popup_query: String::new(),
                endpoints: Vec::new(),
                scan_epoch: 0,
                scanning: false,
                has_lsp_ready: false,
                retry_count: 0,
            }),
            scan_done: (Mutex::new(true), Condvar::new()),
        })
    }

    fn set_scan_done(&self, done: bool) {
        let mut g = self.scan_done.0.lock().unwrap();
        *g = done;
        if done {
            self.scan_done.1.notify_all();
        }
    }

    fn wait_scan_done(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut g = self.scan_done.0.lock().unwrap();
        while !*g {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (ng, res) = self.scan_done.1.wait_timeout(g, deadline - now).unwrap();
            g = ng;
            if res.timed_out() {
                break;
            }
        }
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

    fn effective_context_paths(&self) -> Vec<String> {
        let raw = self.state.read().unwrap().extra_base_paths.clone();
        let mut out = Vec::new();
        for part in raw.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let norm = normalize_url_path(trimmed);
            if norm != "/" && !out.contains(&norm) {
                out.push(norm);
            }
        }
        out
    }

    fn open_endpoint(&self, ep: &EndpointRecord) {
        let (doc_remote, roots) = {
            let st = self.state.read().unwrap();
            let rem = st
                .active_doc_id
                .and_then(|id| st.docs.get(&id))
                .and_then(|d| d.remote.clone())
                .or_else(|| st.workspace_remote.clone());
            drop(st);
            (rem, self.all_roots())
        };

        let mut params = serde_json::Map::new();
        params.insert("line".to_owned(), json!(ep.line.max(1)));
        params.insert("column".to_owned(), json!(ep.column.max(1)));
        params.insert("view".to_owned(), json!("text"));
        if let Some(rem) = doc_remote {
            params.insert(
                "remote".to_owned(),
                json!({"host": rem.host, "path": ep.file_path}),
            );
        } else {
            params.insert("path".to_owned(), json!(ep.file_path));
        }
        if ep.is_external || !is_in_workspace(&ep.file_path, &roots) {
            params.insert("origin".to_owned(), json!("workspace"));
            params.insert("readOnly".to_owned(), json!(true));
        }
        self.rpc
            .send_notification("winc/openFile", Value::Object(params));
    }

    fn find_java_lsp_doc(&self) -> (Option<DocState>, bool) {
        let (mut candidates, active_id) = {
            let st = self.state.read().unwrap();
            (
                st.docs.values().cloned().collect::<Vec<_>>(),
                st.active_doc_id,
            )
        };
        if candidates.is_empty() {
            return (None, false);
        }
        candidates.sort_by_key(|d| {
            let is_jvm = usize::from(!matches!(
                d.language.as_str(),
                "java" | "kotlin" | "scala" | "groovy"
            ));
            let is_active = usize::from(Some(d.doc_id) != active_id);
            (is_jvm, is_active)
        });

        for doc in &candidates {
            let resp = self.rpc.request(
                "winc/lspServers",
                json!({"document": doc.doc_id}),
                Duration::from_secs(2),
            );
            if let Some(servers) = resp
                .get("result")
                .and_then(|r| r.get("servers"))
                .and_then(|s| s.as_array())
                && !servers.is_empty()
            {
                let is_jvm = matches!(
                    doc.language.as_str(),
                    "java" | "kotlin" | "scala" | "groovy"
                ) || servers.iter().any(|s| {
                    s.get("name")
                        .and_then(|n| n.as_str())
                        .is_some_and(|n| n.to_ascii_lowercase().contains("java"))
                });
                if is_jvm {
                    return (Some(doc.clone()), true);
                }
            }
        }
        (candidates.into_iter().next(), false)
    }

    fn query_workspace_symbols(
        &self,
        doc_id: u64,
        revision: u64,
        query: &str,
        timeout: Duration,
    ) -> Vec<Value> {
        let resp = self.rpc.request(
            "winc/lspRequest",
            json!({
                "document": doc_id,
                "revision": revision,
                "method": "workspace/symbol",
                "params": {"query": query},
            }),
            timeout,
        );
        if resp.get("error").is_some() {
            return Vec::new();
        }
        resp.get("result")
            .and_then(|r| r.get("result"))
            .and_then(|r| r.as_array())
            .cloned()
            .unwrap_or_default()
    }

    fn parse_spring_symbols(&self, raw: &[Value], roots: &[String]) -> Vec<EndpointRecord> {
        let mut out = Vec::new();
        for item in raw {
            let Some(name) = item.get("name").and_then(|v| v.as_str()).map(str::trim) else {
                continue;
            };
            let Some(caps) = spring_url_re().captures(name) else {
                continue;
            };
            let Some(loc) = item.get("location").and_then(|v| v.as_object()) else {
                continue;
            };
            let Some(uri) = loc.get("uri").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(path) = uri_to_path(uri) else {
                continue;
            };
            let Some(start) = loc
                .get("range")
                .and_then(|r| r.get("start"))
                .and_then(|s| s.as_object())
            else {
                continue;
            };
            let Some(line_0) = start.get("line").and_then(|v| v.as_u64()) else {
                continue;
            };
            let col_0 = start.get("character").and_then(|v| v.as_u64()).unwrap_or(0);

            let method_raw = caps
                .get(1)
                .map(|m| m.as_str().to_ascii_uppercase())
                .unwrap_or_else(|| "REQUEST".to_owned());
            let primary_method = method_raw
                .split(&[',', '|'][..])
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("REQUEST")
                .to_owned();
            let url_path = normalize_url_path(caps.get(2).map(|m| m.as_str()).unwrap_or("/"));
            let container = item
                .get("containerName")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            let is_external = !is_in_workspace(&path, roots);
            out.push(EndpointRecord {
                http_method: primary_method,
                path: url_path,
                file_path: path,
                line: line_0 as usize + 1,
                column: col_0 as usize + 1,
                class_name: container,
                is_external,
            });
        }
        out
    }

    fn collect_spring_endpoints(
        self: &Arc<Self>,
        doc: &DocState,
        budget: Duration,
    ) -> (Vec<EndpointRecord>, HashMap<String, EndpointDetail>) {
        let roots = self.all_roots();
        let deadline = Instant::now() + budget;
        let root_raw = self.query_workspace_symbols(
            doc.doc_id,
            doc.revision,
            "/",
            budget.min(Duration::from_millis(2500)),
        );
        let mut all_eps = self.parse_spring_symbols(&root_raw, &roots);

        if root_raw.len() >= 120 && Instant::now() < deadline {
            let next_idx = Arc::new(AtomicUsize::new(0));
            let mut handles = Vec::with_capacity(MAX_CONCURRENT_LSP);
            for _ in 0..MAX_CONCURRENT_LSP {
                let app = Arc::clone(self);
                let cursor = Arc::clone(&next_idx);
                let doc_id = doc.doc_id;
                let rev = doc.revision;
                handles.push(thread::spawn(move || {
                    let mut batch = Vec::new();
                    loop {
                        if Instant::now() >= deadline {
                            break;
                        }
                        let i = cursor.fetch_add(1, Ordering::Relaxed);
                        let Some(&ch) = SPRING_PREFIX_CHARS.get(i) else {
                            break;
                        };
                        let prefix = format!("/{}", ch as char);
                        let rem = deadline
                            .saturating_duration_since(Instant::now())
                            .max(Duration::from_millis(500));
                        batch.extend(app.query_workspace_symbols(doc_id, rev, &prefix, rem));
                    }
                    batch
                }));
            }
            for h in handles {
                if let Ok(raw) = h.join() {
                    all_eps.extend(self.parse_spring_symbols(&raw, &roots));
                }
            }
        }

        // Deduplicate raw LSP entries by source line + method first
        let mut seen: HashSet<(String, String, usize, usize)> = HashSet::new();
        let mut deduped = Vec::new();
        for ep in all_eps {
            let key = (
                ep.http_method.clone(),
                norm_path_cmp(&ep.file_path),
                ep.line,
                ep.column,
            );
            if seen.insert(key) {
                deduped.push(ep);
            }
        }

        let details = self.enricher.enrich_endpoints(&mut deduped, &roots);

        deduped.sort_by(|a, b| {
            let ma = details
                .get(&detail_key(a))
                .map(|d| d.module_name.to_ascii_lowercase())
                .unwrap_or_default();
            let mb = details
                .get(&detail_key(b))
                .map(|d| d.module_name.to_ascii_lowercase())
                .unwrap_or_default();
            (
                usize::from(a.is_external),
                ma,
                a.path.to_ascii_lowercase(),
                a.http_method.clone(),
                a.class_name.to_ascii_lowercase(),
            )
                .cmp(&(
                    usize::from(b.is_external),
                    mb,
                    b.path.to_ascii_lowercase(),
                    b.http_method.clone(),
                    b.class_name.to_ascii_lowercase(),
                ))
        });
        (deduped, details)
    }

    fn schedule_retry(self: &Arc<Self>, epoch: u64) {
        let delay_ms = {
            let mut st = self.state.write().unwrap();
            if epoch != st.scan_epoch || st.retry_count >= RETRY_DELAYS_MS.len() {
                return;
            }
            let d = RETRY_DELAYS_MS[st.retry_count];
            st.retry_count += 1;
            d
        };
        let app = Arc::clone(self);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(delay_ms));
            if app.state.read().unwrap().scan_epoch == epoch {
                app.start_refresh(false);
            }
        });
    }

    fn start_refresh(self: &Arc<Self>, reset_retries: bool) {
        let (epoch, has_docs) = {
            let mut st = self.state.write().unwrap();
            st.scan_epoch += 1;
            let ep = st.scan_epoch;
            if reset_retries {
                st.retry_count = 0;
            }
            let has_docs = !st.docs.is_empty();
            if !has_docs {
                st.scanning = false;
                st.has_lsp_ready = false;
                (ep, false)
            } else {
                st.scanning = true;
                (ep, true)
            }
        };

        if !has_docs {
            self.set_scan_done(true);
            self.refresh_open_results(false);
            return;
        }
        self.set_scan_done(false);
        self.refresh_open_results(false);

        let app = Arc::clone(self);
        self.pool.spawn(move || {
            let (doc_opt, ready) = app.find_java_lsp_doc();
            {
                let mut st = app.state.write().unwrap();
                if epoch != st.scan_epoch {
                    return;
                }
                st.has_lsp_ready = ready;
            }
            let Some(doc) = doc_opt.filter(|_| ready) else {
                {
                    let mut st = app.state.write().unwrap();
                    if epoch == st.scan_epoch {
                        st.scanning = false;
                    }
                }
                app.set_scan_done(true);
                app.refresh_open_results(false);
                app.schedule_retry(epoch);
                return;
            };

            let (eps, details) = app.collect_spring_endpoints(&doc, Duration::from_secs(5));
            let empty = eps.is_empty();
            let modules_changed = {
                let mut st = app.state.write().unwrap();
                if epoch != st.scan_epoch {
                    return;
                }
                let old_mods = st.module_options.clone();
                if !eps.is_empty() || st.endpoints.is_empty() {
                    let mut mod_set: Vec<String> = eps
                        .iter()
                        .filter_map(|e| details.get(&detail_key(e)).map(|d| d.module_name.clone()))
                        .collect();
                    mod_set.sort_by_key(|a| a.to_ascii_lowercase());
                    mod_set.dedup();
                    let mut new_opts = vec!["ALL".to_owned()];
                    new_opts.extend(mod_set);
                    if st.module_idx >= new_opts.len() {
                        st.module_idx = 0;
                    }
                    st.module_options = new_opts;
                    st.endpoints = eps;
                    st.endpoint_details = details;
                }
                st.scanning = false;
                st.module_options != old_mods
            };
            app.set_scan_done(true);
            app.refresh_open_results(modules_changed);
            if empty {
                app.schedule_retry(epoch);
            }
        });
    }

    fn match_label_text(&self, label: &str, s: &Strings) -> &'static str {
        match label {
            "exact" => s.match_exact,
            "template" => s.match_template,
            "wildcard" => s.match_wildcard,
            "contains" => s.match_contains,
            "controller" => s.match_controller,
            _ => "",
        }
    }

    fn format_pick_item(&self, m: &MatchResult, s: &Strings, roots: &[String]) -> Value {
        let ep = &m.endpoint;
        let tag = self.match_label_text(m.match_label, s);
        let ctrl = if ep.class_name.is_empty() {
            String::new()
        } else {
            format!("  →  {}", ep.class_name)
        };
        let label = format!("[{}] {}{ctrl}", ep.http_method, ep.path);
        let rel = display_rel_path(&ep.file_path, roots);
        let mut prefixes = Vec::new();
        if !tag.is_empty() {
            prefixes.push(format!("[{tag}]"));
        }
        if ep.is_external {
            prefixes.push(format!("[{}]", s.external_tag));
        }
        let detail = if prefixes.is_empty() {
            format!("{rel}:{}", ep.line)
        } else {
            format!("{}  {rel}:{}", prefixes.join(" "), ep.line)
        };
        json!({
            "label": clip_text(&label, 195),
            "detail": clip_text(&detail, 195),
        })
    }

    fn handle_search_url_action(self: &Arc<Self>) {
        let (s, last_q, auto_jump, has_docs, has_eps) = {
            let st = self.state.read().unwrap();
            (
                loc_strings(&st.locale),
                st.last_popup_query.clone(),
                st.auto_jump_single,
                !st.docs.is_empty(),
                !st.endpoints.is_empty(),
            )
        };

        if !has_docs && !has_eps {
            self.rpc.notify(s.need_java, "info");
            return;
        }

        let resp = self.rpc.request(
            "winc/showInput",
            json!({
                "title": s.input_title,
                "value": last_q,
                "placeholder": s.input_placeholder,
                "password": false,
            }),
            Duration::from_secs(120),
        );
        let Some(raw_q) = resp
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(|v| v.as_str())
        else {
            return;
        };
        let query = raw_q.trim().to_owned();
        if query.is_empty() {
            return;
        }
        self.state.write().unwrap().last_popup_query = query.clone();

        self.wait_scan_done(Duration::from_millis(3500));

        let mut endpoints = self.state.read().unwrap().endpoints.clone();
        if endpoints.is_empty() {
            let (doc_opt, ready) = self.find_java_lsp_doc();
            if let Some(doc) = doc_opt.filter(|_| ready) {
                let (new_eps, new_details) =
                    self.collect_spring_endpoints(&doc, Duration::from_millis(3500));
                if !new_eps.is_empty() {
                    {
                        let mut st = self.state.write().unwrap();
                        st.endpoints = new_eps.clone();
                        st.endpoint_details = new_details;
                    }
                    self.refresh_open_results(true);
                    endpoints = new_eps;
                }
            }
        }

        if endpoints.is_empty() {
            self.rpc.notify(s.need_java, "info");
            return;
        }

        let ctx_paths = self.effective_context_paths();
        let matches = match_endpoints(&query, &endpoints, &ctx_paths, "ALL", MAX_PICK_ITEMS);
        if matches.is_empty() {
            let msg = s.no_match.replace("{query}", &clip_text(&query, 80));
            self.rpc.notify(&msg, "warning");
            return;
        }

        if auto_jump && matches.len() == 1 {
            self.open_endpoint(&matches[0].endpoint);
            return;
        }

        let roots = self.all_roots();
        let items: Vec<Value> = matches
            .iter()
            .map(|m| self.format_pick_item(m, &s, &roots))
            .collect();
        let pick_resp = self.rpc.request(
            "winc/showPick",
            json!({
                "title": s.pick_title.replace("{count}", &items.len().to_string()),
                "placeholder": s.pick_placeholder,
                "items": items,
                "selected": 0,
            }),
            Duration::from_secs(120),
        );
        if let Some(idx) = pick_resp
            .get("result")
            .and_then(|r| r.get("index"))
            .and_then(|v| v.as_u64())
            && let Some(chosen) = matches.get(idx as usize)
        {
            self.open_endpoint(&chosen.endpoint);
        }
    }

    fn build_results_children(&self) -> Vec<Value> {
        let roots = self.all_roots();
        let ctx_paths = self.effective_context_paths();
        let (
            s,
            eps,
            details,
            scanning,
            has_docs,
            has_lsp,
            query,
            method_filter,
            module_filter,
            collapsed_mods,
            mut selected,
        ) = {
            let st = self.state.read().unwrap();
            let mf = *METHODS.get(st.method_idx).unwrap_or(&"ALL");
            let modf = st
                .module_options
                .get(st.module_idx)
                .cloned()
                .unwrap_or_else(|| "ALL".to_owned());
            (
                loc_strings(&st.locale),
                st.endpoints.clone(),
                st.endpoint_details.clone(),
                st.scanning,
                !st.docs.is_empty(),
                st.has_lsp_ready,
                st.filter_text.clone(),
                mf.to_owned(),
                modf,
                st.collapsed_modules.clone(),
                st.selected_item_id.clone(),
            )
        };
        let has_ws = !roots.is_empty();

        if !has_ws && !has_docs {
            return vec![json!({"type": "text", "id": "status_msg", "muted": true, "text": s.no_workspace})];
        }
        if scanning && eps.is_empty() {
            return vec![json!({"type": "progress", "kind": "spinner", "id": "status_spin", "text": s.scanning})];
        }
        if eps.is_empty() && !has_lsp {
            return vec![json!({"type": "text", "id": "status_msg", "muted": true, "text": s.need_java})];
        }

        let module_filtered: Vec<EndpointRecord> = if module_filter == "ALL" {
            eps
        } else {
            eps.into_iter()
                .filter(|ep| {
                    details
                        .get(&detail_key(ep))
                        .is_some_and(|d| d.module_name == module_filter)
                })
                .collect()
        };

        let display_eps: Vec<EndpointRecord> =
            if !query.trim().is_empty() || method_filter != "ALL" {
                let matches =
                    match_endpoints(&query, &module_filtered, &ctx_paths, &method_filter, 500);
                matches.into_iter().map(|m| m.endpoint).collect()
            } else {
                module_filtered.into_iter().take(MAX_TREE_RENDER_ITEMS).collect()
            };

        let mut grouped: BTreeMap<String, Vec<EndpointRecord>> = BTreeMap::new();
        for ep in display_eps.iter().take(MAX_TREE_RENDER_ITEMS) {
            let mname = details
                .get(&detail_key(ep))
                .map(|d| d.module_name.clone())
                .unwrap_or_else(|| {
                    if ep.is_external {
                        "External".to_owned()
                    } else {
                        "workspace".to_owned()
                    }
                });
            grouped.entry(mname).or_default().push(ep.clone());
        }

        let ctx_str = ctx_paths.join(", ");
        let ctx_suffix = if ctx_str.is_empty() {
            String::new()
        } else {
            s.ctx_suffix.replace("{ctx}", &ctx_str)
        };
        let summary = s
            .summary
            .replace("{eps}", &display_eps.len().to_string())
            .replace("{mods}", &grouped.len().to_string())
            .replace("{ctx}", &ctx_suffix);
        let mut nodes = vec![json!({
            "type": "text",
            "id": "summary",
            "muted": true,
            "text": clip_text(&summary, 500),
        })];

        if grouped.is_empty() {
            let msg_text = if query.trim().is_empty() && method_filter == "ALL" {
                s.empty_results.to_owned()
            } else {
                let q_disp = if query.trim().is_empty() {
                    method_filter
                } else {
                    query.trim().to_owned()
                };
                s.no_match.replace("{query}", &clip_text(&q_disp, 60))
            };
            nodes.push(json!({
                "type": "text",
                "id": "empty_msg",
                "muted": true,
                "text": msg_text,
            }));
            self.state.write().unwrap().item_targets.clear();
            return nodes;
        }

        let mut new_targets = HashMap::new();
        let mut used_ids = HashSet::new();
        let mut mod_nodes = Vec::new();
        let mut first_leaf_id: Option<String> = None;

        for (mod_name, eps_in_mod) in grouped {
            let mod_id = format!("mod:{mod_name}");
            let mut leaf_nodes = Vec::with_capacity(eps_in_mod.len());
            let mod_count = eps_in_mod.len();

            for ep in eps_in_mod {
                let key = format!(
                    "{}:{}:{}:{}:{}",
                    ep.file_path, ep.line, ep.http_method, ep.path, ep.class_name
                );
                let base_id = short_id("ep", &key);
                let mut cand = base_id.clone();
                let mut seq = 1usize;
                while !used_ids.insert(cand.clone()) {
                    seq += 1;
                    cand = format!("{base_id}_{seq}");
                }
                if first_leaf_id.is_none() {
                    first_leaf_id = Some(cand.clone());
                }
                let ctrl = if ep.class_name.is_empty() {
                    String::new()
                } else {
                    format!("  {}", ep.class_name)
                };
                let detail_str = format!("[{}]{ctrl}", ep.http_method);
                let tip = format!("[{}] {}\n{}:{}", ep.http_method, ep.path, ep.file_path, ep.line);
                let icon = if ep.is_external {
                    "winc:cloud"
                } else {
                    "winc:link"
                };
                leaf_nodes.push(json!({
                    "id": cand,
                    "text": clip_text(&ep.path, 400),
                    "detail": clip_text(&detail_str, 180),
                    "tooltip": clip_text(&tip, 500),
                    "icon": icon,
                }));
                new_targets.insert(cand, ep);
            }

            let is_expanded = !query.trim().is_empty() || !collapsed_mods.contains(&mod_id);
            mod_nodes.push(json!({
                "id": mod_id,
                "text": mod_name,
                "icon": "folder",
                "count": mod_count,
                "expandable": true,
                "expanded": is_expanded,
                "items": leaf_nodes,
            }));
        }

        {
            let mut st = self.state.write().unwrap();
            if selected
                .as_ref()
                .is_none_or(|id| !new_targets.contains_key(id))
            {
                selected = first_leaf_id;
                st.selected_item_id = selected.clone();
            }
            st.item_targets = new_targets;
        }

        let mut tree = serde_json::Map::new();
        tree.insert("type".to_owned(), json!("tree"));
        tree.insert("id".to_owned(), json!(TREE_ID));
        tree.insert("scrollX".to_owned(), json!(true));
        if let Some(sel) = selected {
            tree.insert("selected".to_owned(), json!(sel));
        }
        tree.insert("items".to_owned(), Value::Array(mod_nodes));

        nodes.push(Value::Object(tree));
        nodes
    }

    fn build_detail_children(&self) -> Vec<Value> {
        let (s, ep_opt, detail_opt) = {
            let st = self.state.read().unwrap();
            let ep = st
                .selected_item_id
                .as_ref()
                .and_then(|id| st.item_targets.get(id))
                .cloned();
            let det = ep
                .as_ref()
                .and_then(|e| st.endpoint_details.get(&detail_key(e)))
                .cloned();
            (loc_strings(&st.locale), ep, det)
        };

        let Some(ep) = ep_opt else {
            return vec![json!({
                "type": "text",
                "id": "detail_empty",
                "muted": true,
                "text": s.no_selection,
            })];
        };
        let detail = detail_opt.unwrap_or_default();
        let req_line = format_request_line(&ep, &detail);

        vec![
            json!({
                "type": "text",
                "id": "selected_url",
                "muted": true,
                "text": clip_text(&req_line, 240),
            }),
            json!({
                "type": "box",
                "id": "detail_actions",
                "direction": "row",
                "gap": 6,
                "children": [
                    {
                        "type": "button",
                        "id": "open_http",
                        "text": s.open_http_btn,
                        "icon": "winc:send",
                        "primary": true,
                    },
                    {
                        "type": "button",
                        "id": "open_editor",
                        "text": s.open_btn,
                        "icon": "winc:file-code",
                    },
                ],
            }),
        ]
    }

    fn build_toolbar_row1(&self) -> Value {
        let (s, module_opts, module_idx, method_idx, auto_nav) = {
            let st = self.state.read().unwrap();
            (
                loc_strings(&st.locale),
                st.module_options.clone(),
                st.module_idx,
                st.method_idx,
                st.auto_navigate,
            )
        };
        let display_mods: Vec<String> = module_opts
            .iter()
            .enumerate()
            .map(|(idx, m)| {
                if idx == 0 && m == "ALL" {
                    s.all_modules.to_owned()
                } else {
                    m.clone()
                }
            })
            .collect();

        json!({
            "type": "box",
            "id": TOOLBAR_ROW1_ID,
            "direction": "row",
            "gap": 4,
            "children": [
                {
                    "type": "select",
                    "id": MODULE_ID,
                    "kind": "dropdown",
                    "compact": true,
                    "icon": "winc:folder",
                    "options": display_mods,
                    "value": module_idx,
                },
                {
                    "type": "select",
                    "id": METHOD_ID,
                    "kind": "dropdown",
                    "compact": true,
                    "icon": "winc:filter",
                    "options": METHODS,
                    "value": method_idx,
                },
                {
                    "type": "button",
                    "id": "expand_all",
                    "icon": "winc:open",
                    "compact": true,
                    "subtle": true,
                    "tooltip": s.expand_tip,
                },
                {
                    "type": "button",
                    "id": "collapse_all",
                    "icon": "winc:list",
                    "compact": true,
                    "subtle": true,
                    "tooltip": s.collapse_tip,
                },
                {
                    "type": "button",
                    "id": "toggle_nav",
                    "icon": "winc:preview",
                    "compact": true,
                    "primary": auto_nav,
                    "subtle": !auto_nav,
                    "tooltip": s.navigate_tip,
                },
                {
                    "type": "button",
                    "id": "popup_search",
                    "icon": "winc:search",
                    "compact": true,
                    "subtle": true,
                    "tooltip": s.popup_tip,
                },
                {
                    "type": "button",
                    "id": "refresh",
                    "icon": "winc:refresh",
                    "compact": true,
                    "subtle": true,
                    "tooltip": s.refresh_tip,
                },
            ],
        })
    }

    fn render_full_page(&self, tab: Option<u64>) {
        let (s, filter_val) = {
            let st = self.state.read().unwrap();
            (loc_strings(&st.locale), st.filter_text.clone())
        };
        let toolbar = json!({
            "type": "box",
            "id": "toolbar",
            "gap": 4,
            "children": [
                self.build_toolbar_row1(),
                {
                    "type": "input",
                    "id": FILTER_ID,
                    "placeholder": s.filter_placeholder,
                    "value": filter_val,
                    "keys": ["down", "enter", "escape"],
                },
            ],
        });
        let results_box = json!({
            "type": "box",
            "id": RESULTS_BOX_ID,
            "grow": true,
            "gap": 4,
            "children": self.build_results_children(),
        });
        let detail_box = json!({
            "type": "box",
            "id": DETAIL_BOX_ID,
            "gap": 4,
            "children": self.build_detail_children(),
        });
        let mut params = serde_json::Map::new();
        params.insert("page".to_owned(), json!(PAGE_ID));
        params.insert(
            "nodes".to_owned(),
            json!([toolbar, results_box, {"type": "separator"}, detail_box]),
        );
        if let Some(t) = tab {
            params.insert("tab".to_owned(), json!(t));
        }
        self.rpc
            .send_notification("winc/render", Value::Object(params));
    }

    fn refresh_open_results(&self, refresh_toolbar: bool) {
        let tabs: Vec<u64> = self.state.read().unwrap().open_tabs.iter().copied().collect();
        if tabs.is_empty() {
            return;
        }
        if refresh_toolbar {
            let row1 = self.build_toolbar_row1();
            for tab in &tabs {
                self.rpc.send_notification(
                    "winc/update",
                    json!({
                        "page": PAGE_ID,
                        "tab": tab,
                        "id": TOOLBAR_ROW1_ID,
                        "node": row1,
                    }),
                );
            }
        }
        let results_box = json!({
            "type": "box",
            "id": RESULTS_BOX_ID,
            "grow": true,
            "gap": 4,
            "children": self.build_results_children(),
        });
        let detail_box = json!({
            "type": "box",
            "id": DETAIL_BOX_ID,
            "gap": 4,
            "children": self.build_detail_children(),
        });
        for tab in tabs {
            self.rpc.send_notification(
                "winc/update",
                json!({
                    "page": PAGE_ID,
                    "tab": tab,
                    "id": RESULTS_BOX_ID,
                    "node": results_box,
                }),
            );
            self.rpc.send_notification(
                "winc/update",
                json!({
                    "page": PAGE_ID,
                    "tab": tab,
                    "id": DETAIL_BOX_ID,
                    "node": detail_box,
                }),
            );
        }
    }

    fn refresh_detail_panel(&self) {
        let tabs: Vec<u64> = self.state.read().unwrap().open_tabs.iter().copied().collect();
        if tabs.is_empty() {
            return;
        }
        let detail_box = json!({
            "type": "box",
            "id": DETAIL_BOX_ID,
            "gap": 4,
            "children": self.build_detail_children(),
        });
        for tab in tabs {
            self.rpc.send_notification(
                "winc/update",
                json!({
                    "page": PAGE_ID,
                    "tab": tab,
                    "id": DETAIL_BOX_ID,
                    "node": detail_box,
                }),
            );
        }
    }

    fn select_item(&self, item_id: &str, open_in_editor: bool) {
        let ep_opt = {
            let mut st = self.state.write().unwrap();
            let Some(ep) = st.item_targets.get(item_id).cloned() else {
                return;
            };
            st.selected_item_id = Some(item_id.to_owned());
            Some((ep, st.auto_navigate))
        };
        if let Some((ep, auto_nav)) = ep_opt {
            self.refresh_detail_panel();
            if open_in_editor || auto_nav {
                self.open_endpoint(&ep);
            }
        }
    }

    fn jump_to_selected_or_first(&self) {
        let ep = {
            let st = self.state.read().unwrap();
            st.selected_item_id
                .as_ref()
                .and_then(|id| st.item_targets.get(id))
                .cloned()
                .or_else(|| st.item_targets.values().next().cloned())
        };
        if let Some(ep) = ep {
            self.open_endpoint(&ep);
        }
    }

    fn open_selected_as_http(&self) {
        let (s, ep_opt, detail) = {
            let st = self.state.read().unwrap();
            let ep = st
                .selected_item_id
                .as_ref()
                .and_then(|id| st.item_targets.get(id))
                .cloned()
                .or_else(|| st.item_targets.values().next().cloned());
            let det = ep
                .as_ref()
                .and_then(|e| st.endpoint_details.get(&detail_key(e)))
                .cloned()
                .unwrap_or_default();
            (loc_strings(&st.locale), ep, det)
        };
        let Some(ep) = ep_opt else {
            return;
        };

        let dir = std::env::temp_dir().join("winc-spring-endpoints");
        if let Err(err) = fs::create_dir_all(&dir) {
            self.rpc
                .notify(&s.open_http_failed.replace("{err}", &err.to_string()), "error");
            return;
        }
        let slug = short_id("req", &detail_key(&ep));
        let mod_slug: String = detail
            .module_name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .take(32)
            .collect();
        let file_name = if mod_slug.is_empty() {
            format!("{slug}.http")
        } else {
            format!("{mod_slug}-{slug}.http")
        };
        let file_path = dir.join(file_name);
        let content = format_http_file_content(&ep, &detail);
        if let Err(err) = fs::write(&file_path, content) {
            self.rpc
                .notify(&s.open_http_failed.replace("{err}", &err.to_string()), "error");
            return;
        }

        self.rpc.send_notification(
            "winc/openFile",
            json!({
                "path": file_path.to_string_lossy(),
                "line": 2,
                "column": 1,
                "view": "text",
            }),
        );
    }

    fn apply_settings(&self, v: &Value) {
        let Some(obj) = v.as_object() else { return };
        let mut st = self.state.write().unwrap();
        if let Some(s) = obj.get("extraBasePaths").and_then(|x| x.as_str()) {
            st.extra_base_paths = s.to_owned();
        }
        if let Some(b) = obj.get("autoJumpSingle").and_then(|x| x.as_bool()) {
            st.auto_jump_single = b;
        }
    }

    fn handle_message(self: &Arc<Self>, msg: Value) -> bool {
        if msg.get("id").is_some() && msg.get("method").is_none() {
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
                {
                    let mut st = self.state.write().unwrap();
                    st.locale = params
                        .get("locale")
                        .and_then(|v| v.as_str())
                        .unwrap_or("en-US")
                        .to_owned();
                    if let Some(ws) = params.get("workspace") {
                        (st.workspace_root, st.workspace_remote) = apply_workspace_ref(ws);
                    }
                    if let Some(folders) = params.get("folders") {
                        st.extra_folders = apply_folders(folders);
                    }
                }
                if let Some(s) = params.get("settings") {
                    self.apply_settings(s);
                }
                true
            }
            "winc/settingsChanged" => {
                if let Some(s) = params.get("settings") {
                    self.apply_settings(s);
                }
                self.refresh_open_results(false);
                true
            }
            "winc/workspaceChanged" => {
                self.enricher.invalidate_all();
                {
                    let mut st = self.state.write().unwrap();
                    (st.workspace_root, st.workspace_remote) = apply_workspace_ref(&params);
                    st.endpoints.clear();
                    st.endpoint_details.clear();
                    st.module_options = vec!["ALL".to_owned()];
                    st.module_idx = 0;
                }
                self.start_refresh(true);
                true
            }
            "winc/foldersChanged" => {
                self.enricher.invalidate_all();
                {
                    let mut st = self.state.write().unwrap();
                    if let Some(folders) = params.get("folders") {
                        st.extra_folders = apply_folders(folders);
                    }
                }
                self.start_refresh(true);
                true
            }
            "winc/documentOpened" => {
                if let (Some(doc_id), Some(revision)) = (
                    params.get("document").and_then(|v| v.as_u64()),
                    params.get("revision").and_then(|v| v.as_u64()),
                ) {
                    let (_, remote) = apply_workspace_ref(&params);
                    let language = params
                        .get("language")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let should_refresh = {
                        let mut st = self.state.write().unwrap();
                        let empty = st.endpoints.is_empty();
                        st.docs.insert(
                            doc_id,
                            DocState {
                                doc_id,
                                revision,
                                remote,
                                language: language.clone(),
                            },
                        );
                        empty
                            && matches!(
                                language.as_str(),
                                "java" | "kotlin" | "scala" | "groovy"
                            )
                    };
                    if should_refresh {
                        self.start_refresh(true);
                    }
                }
                true
            }
            "winc/documentChanged" => {
                if let (Some(doc_id), Some(revision)) = (
                    params.get("document").and_then(|v| v.as_u64()),
                    params.get("revision").and_then(|v| v.as_u64()),
                ) {
                    let mut st = self.state.write().unwrap();
                    if let Some(doc) = st.docs.get_mut(&doc_id) {
                        doc.revision = revision;
                    }
                }
                true
            }
            "winc/documentClosed" => {
                if let Some(doc_id) = params.get("document").and_then(|v| v.as_u64()) {
                    let mut st = self.state.write().unwrap();
                    st.docs.remove(&doc_id);
                    if st.active_doc_id == Some(doc_id) {
                        st.active_doc_id = None;
                    }
                }
                true
            }
            "winc/activeEditorChanged" => {
                if let Some(doc_id) = params.get("document").and_then(|v| v.as_u64()) {
                    let should_refresh = {
                        let mut st = self.state.write().unwrap();
                        st.active_doc_id = Some(doc_id);
                        let empty = st.endpoints.is_empty();
                        let is_jvm = st.docs.get(&doc_id).is_some_and(|d| {
                            matches!(
                                d.language.as_str(),
                                "java" | "kotlin" | "scala" | "groovy"
                            )
                        });
                        empty && is_jvm
                    };
                    if should_refresh {
                        self.start_refresh(true);
                    }
                }
                true
            }
            "winc/documentSaved" => {
                if let Some(saved_path) = params.get("path").and_then(|v| v.as_str()) {
                    let low = saved_path.to_ascii_lowercase();
                    if low.ends_with(".java")
                        || low.ends_with(".kt")
                        || low.ends_with(".kts")
                        || low.ends_with(".yml")
                        || low.ends_with(".yaml")
                        || low.ends_with(".properties")
                    {
                        self.enricher.invalidate_all();
                        self.start_refresh(true);
                    }
                }
                true
            }
            "winc/pageOpened" => {
                if params.get("page").and_then(|v| v.as_str()) == Some(PAGE_ID)
                    && let Some(tab) = params.get("tab").and_then(|v| v.as_u64())
                {
                    let empty = {
                        let mut st = self.state.write().unwrap();
                        st.open_tabs.insert(tab);
                        st.endpoints.is_empty()
                    };
                    self.render_full_page(Some(tab));
                    if empty {
                        self.start_refresh(true);
                    }
                }
                true
            }
            "winc/pageClosed" => {
                if params.get("page").and_then(|v| v.as_str()) == Some(PAGE_ID)
                    && let Some(tab) = params.get("tab").and_then(|v| v.as_u64())
                {
                    self.state.write().unwrap().open_tabs.remove(&tab);
                }
                true
            }
            "winc/action" => {
                if params.get("action").and_then(|v| v.as_str()) == Some("search-url") {
                    let app = Arc::clone(self);
                    self.pool.spawn(move || app.handle_search_url_action());
                }
                true
            }
            "winc/input" if params.get("page").and_then(|v| v.as_str()) == Some(PAGE_ID) => {
                let nid = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let val = params
                    .get("value")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                if nid == FILTER_ID {
                    {
                        let mut st = self.state.write().unwrap();
                        st.filter_text = val;
                        st.selected_item_id = None;
                    }
                    self.refresh_open_results(false);
                }
                true
            }
            "winc/submit"
                if params.get("page").and_then(|v| v.as_str()) == Some(PAGE_ID)
                    && params.get("id").and_then(|v| v.as_str()) == Some(FILTER_ID) =>
            {
                self.jump_to_selected_or_first();
                true
            }
            "winc/key"
                if params.get("page").and_then(|v| v.as_str()) == Some(PAGE_ID)
                    && params.get("id").and_then(|v| v.as_str()) == Some(FILTER_ID) =>
            {
                let key = params.get("key").and_then(|v| v.as_str()).unwrap_or("");
                let tab = params.get("tab").and_then(|v| v.as_u64());
                match key {
                    "enter" => self.jump_to_selected_or_first(),
                    "down" => {
                        let rpc = self.rpc.clone();
                        let mut fp = serde_json::Map::new();
                        fp.insert("page".to_owned(), json!(PAGE_ID));
                        fp.insert("id".to_owned(), json!(TREE_ID));
                        if let Some(t) = tab {
                            fp.insert("tab".to_owned(), json!(t));
                        }
                        self.pool.spawn(move || {
                            let _ = rpc.request("winc/focus", Value::Object(fp), Duration::from_secs(5));
                        });
                    }
                    "escape" => {
                        {
                            let mut st = self.state.write().unwrap();
                            st.filter_text.clear();
                            st.selected_item_id = None;
                        }
                        let mut sp = serde_json::Map::new();
                        sp.insert("page".to_owned(), json!(PAGE_ID));
                        sp.insert("id".to_owned(), json!(FILTER_ID));
                        sp.insert("value".to_owned(), json!(""));
                        if let Some(t) = tab {
                            sp.insert("tab".to_owned(), json!(t));
                        }
                        self.rpc
                            .send_notification("winc/setInput", Value::Object(sp));
                        self.refresh_open_results(false);
                    }
                    _ => {}
                }
                true
            }
            "winc/change" if params.get("page").and_then(|v| v.as_str()) == Some(PAGE_ID) => {
                let nid = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let prop = params
                    .get("property")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if nid == MODULE_ID {
                    if let Some(idx) = params.get("value").and_then(|v| v.as_u64()) {
                        let mut st = self.state.write().unwrap();
                        if (idx as usize) < st.module_options.len() {
                            st.module_idx = idx as usize;
                            st.selected_item_id = None;
                            drop(st);
                            self.refresh_open_results(false);
                        }
                    }
                } else if nid == METHOD_ID {
                    if let Some(idx) = params.get("value").and_then(|v| v.as_u64())
                        && (idx as usize) < METHODS.len()
                    {
                        {
                            let mut st = self.state.write().unwrap();
                            st.method_idx = idx as usize;
                            st.selected_item_id = None;
                        }
                        self.refresh_open_results(false);
                    }
                } else if nid == TREE_ID && prop == "selected" {
                    if let Some(val) = params.get("value").and_then(|v| v.as_str()) {
                        self.select_item(val, false);
                    }
                }
                true
            }
            "winc/activate" if params.get("page").and_then(|v| v.as_str()) == Some(PAGE_ID) => {
                let nid = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if nid == TREE_ID
                    && let Some(item_id) = params.get("item").and_then(|v| v.as_str())
                {
                    self.select_item(item_id, true);
                }
                true
            }
            "winc/click" if params.get("page").and_then(|v| v.as_str()) == Some(PAGE_ID) => {
                let nid = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
                match nid {
                    "refresh" => {
                        self.enricher.invalidate_all();
                        self.start_refresh(true);
                    }
                    "popup_search" => {
                        let app = Arc::clone(self);
                        self.pool.spawn(move || app.handle_search_url_action());
                    }
                    "collapse_all" => {
                        {
                            let mut st = self.state.write().unwrap();
                            let mods: Vec<String> = st
                                .module_options
                                .iter()
                                .skip(1)
                                .map(|m| format!("mod:{m}"))
                                .collect();
                            st.collapsed_modules.extend(mods);
                        }
                        self.refresh_open_results(false);
                    }
                    "expand_all" => {
                        self.state.write().unwrap().collapsed_modules.clear();
                        self.refresh_open_results(false);
                    }
                    "toggle_nav" => {
                        {
                            let mut st = self.state.write().unwrap();
                            st.auto_navigate = !st.auto_navigate;
                        }
                        self.refresh_open_results(true);
                    }
                    "open_http" => self.open_selected_as_http(),
                    "open_editor" => self.jump_to_selected_or_first(),
                    TREE_ID => {
                        if let Some(item_id) = params.get("item").and_then(|v| v.as_str()) {
                            if let Some(mod_key) = item_id.strip_prefix("mod:") {
                                let full_key = format!("mod:{mod_key}");
                                let mut st = self.state.write().unwrap();
                                if !st.collapsed_modules.remove(&full_key) {
                                    st.collapsed_modules.insert(full_key);
                                }
                            } else {
                                self.select_item(item_id, false);
                            }
                        }
                    }
                    _ => {}
                }
                true
            }
            _ => true,
        }
    }
}

fn main() {
    let rpc = RpcTransport::new();
    let app = SpringApp::new(rpc);
    run_stdio_loop(|msg| app.handle_message(msg));
    app.pool.shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antpath_full_url_and_context_matching() {
        let eps = vec![
            EndpointRecord {
                http_method: "GET".into(),
                path: "/users/{id}".into(),
                file_path: "/ws/UserController.java".into(),
                line: 18,
                column: 5,
                class_name: "UserController".into(),
                is_external: false,
            },
            EndpointRecord {
                http_method: "POST".into(),
                path: "/contract/add".into(),
                file_path: "/ws/ContractController.java".into(),
                line: 25,
                column: 5,
                class_name: "ContractController".into(),
                is_external: false,
            },
            EndpointRecord {
                http_method: "GET".into(),
                path: "/users/**".into(),
                file_path: "/ws/FallbackController.java".into(),
                line: 40,
                column: 5,
                class_name: "FallbackController".into(),
                is_external: false,
            },
        ];
        let matches = match_endpoints(
            "https://api.example.com/gw/users/42?tab=info",
            &eps,
            &[normalize_url_path("/gw")],
            "ALL",
            200,
        );
        assert!(matches.len() >= 2);
        assert_eq!(matches[0].endpoint.path, "/users/{id}");
        assert_eq!(matches[0].match_label, "template");

        let exact = match_endpoints("POST /contract/add", &eps, &[], "ALL", 200);
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].endpoint.class_name, "ContractController");
        assert_eq!(exact[0].match_label, "exact");

        assert!(spring_url_re().is_match("GET /"));
        assert!(spring_url_re().is_match("DELETE /z-extra/{id}"));
        assert!(spring_url_re().is_match("/users/list"));
        assert!(!spring_url_re().is_match("/* comment */"));
    }
}

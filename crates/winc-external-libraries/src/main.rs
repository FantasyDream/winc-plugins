//! External Libraries code plugin for Winc.

mod discover;
mod model;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde_json::{Map, Value, json};
use winc_plugin_rpc::{
    RemoteRef, RpcTransport, ThreadPool, apply_folders, apply_workspace_ref, clip_text,
    run_stdio_loop, short_id,
};

use discover::discover_all;
use model::{ArchiveManager, LibrarySpec};

const PAGE_ID: &str = "libraries";
const TREE_ID: &str = "deps";
const FILTER_ID: &str = "filter";
const MAX_FOLDER_CHILDREN: usize = 500;
const MAX_RENDER_ITEMS: usize = 9000;
const MAX_COMPACT_DEPTH: usize = 16;

#[derive(Clone, Copy)]
struct Strings {
    filter_placeholder: &'static str,
    locate_label: &'static str,
    locate_tip: &'static str,
    collapse_label: &'static str,
    collapse_tip: &'static str,
    refresh_label: &'static str,
    refresh_tip: &'static str,
    loading: &'static str,
    empty: &'static str,
    no_match: &'static str,
    not_in_libs: &'static str,
    open_section: &'static str,
    open_failed: &'static str,
    truncated: &'static str,
}

fn loc_strings(locale: &str) -> Strings {
    if locale.to_ascii_lowercase().starts_with("zh") {
        Strings {
            filter_placeholder: "过滤外部依赖…",
            locate_label: "定位",
            locate_tip: "在外部依赖中定位当前文件",
            collapse_label: "折叠",
            collapse_tip: "全部折叠",
            refresh_label: "刷新",
            refresh_tip: "刷新外部依赖",
            loading: "正在发现外部依赖…",
            empty: "未检测到外部依赖",
            no_match: "没有匹配的外部依赖",
            not_in_libs: "当前文件不属于已检测到的外部依赖。",
            open_section: "请先在侧栏展开「外部依赖」栏以查看定位结果。",
            open_failed: "无法读取「{name}」的源码",
            truncated: "…（还有 {count} 项）",
        }
    } else {
        Strings {
            filter_placeholder: "Filter dependencies...",
            locate_label: "Locate",
            locate_tip: "Locate active file in External Libraries",
            collapse_label: "Collapse",
            collapse_tip: "Collapse all",
            refresh_label: "Refresh",
            refresh_tip: "Refresh external libraries",
            loading: "Discovering external libraries...",
            empty: "No external libraries detected",
            no_match: "No matching external libraries",
            not_in_libs: "Active file does not belong to any detected external library.",
            open_section: "Expand the External Libraries section in the sidebar to view it.",
            open_failed: "Unable to read source for {name}",
            truncated: "... ({count} more)",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NodeKind {
    Bundle,
    Group,
    Library,
    Dir,
    File,
    Notice,
}

#[derive(Debug, Clone)]
struct NodeMeta {
    kind: NodeKind,
    lib_idx: Option<usize>,
    rel_path: String,
    disk_path: Option<String>,
    raw_entry: Option<String>,
}

#[derive(Debug, Clone)]
struct TreeItemSpec {
    id: String,
    text: String,
    detail: String,
    tooltip: String,
    icon: Option<String>,
    file: Option<String>,
    expandable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Settings {
    auto_reveal: bool,
    compact_packages: bool,
    prefer_sources: bool,
    enable_java: bool,
    enable_rust: bool,
    enable_go: bool,
    enable_node: bool,
    enable_python: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auto_reveal: true,
            compact_packages: true,
            prefer_sources: true,
            enable_java: true,
            enable_rust: true,
            enable_go: true,
            enable_node: true,
            enable_python: true,
        }
    }
}

impl Settings {
    fn update_from(&mut self, v: &Value) {
        let Some(obj) = v.as_object() else { return };
        if let Some(b) = obj.get("autoReveal").and_then(|x| x.as_bool()) {
            self.auto_reveal = b;
        }
        if let Some(b) = obj.get("compactPackages").and_then(|x| x.as_bool()) {
            self.compact_packages = b;
        }
        if let Some(b) = obj.get("preferSources").and_then(|x| x.as_bool()) {
            self.prefer_sources = b;
        }
        if let Some(b) = obj.get("enableJava").and_then(|x| x.as_bool()) {
            self.enable_java = b;
        }
        if let Some(b) = obj.get("enableRust").and_then(|x| x.as_bool()) {
            self.enable_rust = b;
        }
        if let Some(b) = obj.get("enableGo").and_then(|x| x.as_bool()) {
            self.enable_go = b;
        }
        if let Some(b) = obj.get("enableNode").and_then(|x| x.as_bool()) {
            self.enable_node = b;
        }
        if let Some(b) = obj.get("enablePython").and_then(|x| x.as_bool()) {
            self.enable_python = b;
        }
    }

    fn ecosystems(&self) -> (bool, bool, bool, bool, bool) {
        (
            self.enable_java,
            self.enable_rust,
            self.enable_go,
            self.enable_node,
            self.enable_python,
        )
    }
}

type WsKey = (Option<String>, Vec<String>);

struct State {
    locale: String,
    settings: Settings,
    workspace_root: Option<String>,
    workspace_remote: Option<RemoteRef>,
    extra_folders: Vec<String>,
    open_pages: HashSet<String>,
    active_editor_path: Option<String>,
    libraries: Vec<LibrarySpec>,
    discovered_key: Option<WsKey>,
    discovery_epoch: u64,
    loading: bool,
    filter_text: String,
    expanded_ids: HashSet<String>,
    loaded_children: HashMap<String, Vec<TreeItemSpec>>,
    node_meta: HashMap<String, NodeMeta>,
    bundle_order: Vec<String>,
    bundles_map: HashMap<String, (String, String, Vec<usize>)>,
    flat_lib_indices: Vec<usize>,
    lib_bundle_ids: HashMap<usize, String>,
    group_order: Vec<String>,
    groups_map: HashMap<String, Vec<usize>>,
    lib_node_ids: HashMap<usize, String>,
    pending_locate_after_discover: bool,
    pending_locate_path: Option<String>,
    pending_locate_notify: bool,
    pending_locate_open: bool,
    last_selected_id: Option<String>,
    rendered_toolbar: bool,
}

impl State {
    fn all_roots(&self) -> Vec<String> {
        let mut roots = Vec::new();
        if let Some(r) = &self.workspace_root {
            roots.push(r.clone());
        }
        for f in &self.extra_folders {
            if !f.is_empty() && !roots.contains(f) {
                roots.push(f.clone());
            }
        }
        roots
    }

    fn workspace_key(&self) -> WsKey {
        let host = self.workspace_remote.as_ref().map(|r| r.host.clone());
        (host, self.all_roots())
    }

    fn clear_tree_state(&mut self) {
        self.libraries.clear();
        self.discovered_key = None;
        self.expanded_ids.clear();
        self.loaded_children.clear();
        self.node_meta.clear();
        self.bundle_order.clear();
        self.bundles_map.clear();
        self.flat_lib_indices.clear();
        self.lib_bundle_ids.clear();
        self.group_order.clear();
        self.groups_map.clear();
        self.lib_node_ids.clear();
    }

    fn rebuild_top_groups(&mut self) {
        self.bundle_order.clear();
        self.bundles_map.clear();
        self.flat_lib_indices.clear();
        self.lib_bundle_ids.clear();
        self.group_order.clear();
        self.groups_map.clear();
        self.lib_node_ids.clear();
        self.node_meta.clear();

        for (idx, lib) in self.libraries.iter().enumerate() {
            let lib_nid = short_id("l", &format!("{}|{}", lib.id, lib.root_path));
            self.lib_node_ids.insert(idx, lib_nid.clone());
            self.node_meta.insert(
                lib_nid,
                NodeMeta {
                    kind: NodeKind::Library,
                    lib_idx: Some(idx),
                    rel_path: String::new(),
                    disk_path: (!lib.is_archive).then(|| lib.root_path.clone()),
                    raw_entry: None,
                },
            );

            if !lib.bundle_id.is_empty() {
                if !self.bundles_map.contains_key(&lib.bundle_id) {
                    let btitle = if lib.bundle_title.is_empty() {
                        lib.bundle_id.clone()
                    } else {
                        lib.bundle_title.clone()
                    };
                    self.bundles_map.insert(
                        lib.bundle_id.clone(),
                        (btitle, lib.bundle_detail.clone(), Vec::new()),
                    );
                    self.bundle_order.push(lib.bundle_id.clone());
                }
                if let Some(entry) = self.bundles_map.get_mut(&lib.bundle_id) {
                    entry.2.push(idx);
                }
                let bundle_nid = short_id("b", &lib.bundle_id);
                self.lib_bundle_ids.insert(idx, bundle_nid.clone());
                self.node_meta.entry(bundle_nid).or_insert_with(|| NodeMeta {
                    kind: NodeKind::Bundle,
                    lib_idx: None,
                    rel_path: String::new(),
                    disk_path: None,
                    raw_entry: None,
                });
            } else if lib.group.is_empty() {
                self.flat_lib_indices.push(idx);
            } else {
                if !self.groups_map.contains_key(&lib.group) {
                    self.groups_map.insert(lib.group.clone(), Vec::new());
                    self.group_order.push(lib.group.clone());
                }
                if let Some(list) = self.groups_map.get_mut(&lib.group) {
                    list.push(idx);
                }
            }
        }

        for grp in &self.group_order {
            let grp_nid = short_id("g", grp);
            self.node_meta.insert(
                grp_nid,
                NodeMeta {
                    kind: NodeKind::Group,
                    lib_idx: None,
                    rel_path: String::new(),
                    disk_path: None,
                    raw_entry: None,
                },
            );
        }

        if self.bundle_order.is_empty()
            && self.flat_lib_indices.is_empty()
            && self.group_order.len() == 1
            && self.libraries.len() <= 40
        {
            self.expanded_ids.insert(short_id("g", &self.group_order[0]));
        } else {
            for grp in &self.group_order {
                if !grp.starts_with("JDK")
                    && !grp.starts_with("Python Stdlib")
                    && self.groups_map.get(grp).is_some_and(|v| v.len() <= 25)
                {
                    self.expanded_ids.insert(short_id("g", grp));
                }
            }
        }
    }
}

fn apply_ws_ref_preserving_remote_path(v: &Value) -> (Option<String>, Option<RemoteRef>) {
    let (p, r) = apply_workspace_ref(v);
    match (p, r) {
        (None, Some(rem)) => {
            let rp = rem.path.clone();
            (Some(rp), Some(rem))
        }
        other => other,
    }
}

pub struct ExtLibsApp {
    rpc: RpcTransport,
    pool: ThreadPool,
    archive_mgr: ArchiveManager,
    state: RwLock<State>,
}

impl ExtLibsApp {
    pub fn new(rpc: RpcTransport) -> Arc<Self> {
        Arc::new(Self {
            rpc,
            pool: ThreadPool::new(4),
            archive_mgr: ArchiveManager::new(),
            state: RwLock::new(State {
                locale: "en-US".to_owned(),
                settings: Settings::default(),
                workspace_root: None,
                workspace_remote: None,
                extra_folders: Vec::new(),
                open_pages: HashSet::new(),
                active_editor_path: None,
                libraries: Vec::new(),
                discovered_key: None,
                discovery_epoch: 0,
                loading: false,
                filter_text: String::new(),
                expanded_ids: HashSet::new(),
                loaded_children: HashMap::new(),
                node_meta: HashMap::new(),
                bundle_order: Vec::new(),
                bundles_map: HashMap::new(),
                flat_lib_indices: Vec::new(),
                lib_bundle_ids: HashMap::new(),
                group_order: Vec::new(),
                groups_map: HashMap::new(),
                lib_node_ids: HashMap::new(),
                pending_locate_after_discover: false,
                pending_locate_path: None,
                pending_locate_notify: true,
                pending_locate_open: false,
                last_selected_id: None,
                rendered_toolbar: false,
            }),
        })
    }

    fn run_remote(&self, argv: &[&str], cwd: Option<&str>, timeout_sec: f64) -> (i32, String, String) {
        let (remote, root) = {
            let st = self.state.read().unwrap();
            (st.workspace_remote.clone(), st.workspace_root.clone())
        };
        let Some(rem) = remote else {
            return (-1, String::new(), "not remote".to_owned());
        };
        let cwd_path = cwd.map(str::to_owned).or(root).unwrap_or(rem.path.clone());
        let resp = self.rpc.request(
            "winc/run",
            json!({
                "argv": argv,
                "cwd": {"path": Value::Null, "remote": {"host": rem.host, "path": cwd_path}},
                "timeout": timeout_sec.clamp(1.0, 60.0),
            }),
            Duration::from_secs_f64(timeout_sec + 5.0),
        );
        let Some(res) = resp.get("result").and_then(|r| r.as_object()) else {
            return (-1, String::new(), String::new());
        };
        let code = res.get("code").and_then(|v| v.as_i64()).unwrap_or(-1) as i32;
        let stdout = res
            .get("stdout")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let stderr = res
            .get("stderr")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        (code, stdout, stderr)
    }

    fn start_discovery(self: &Arc<Self>, force: bool) {
        let (epoch, ws_key, roots, settings, remote) = {
            let mut st = self.state.write().unwrap();
            let ws_key = st.workspace_key();
            if !force && st.discovered_key.as_ref() == Some(&ws_key) && !st.loading {
                return;
            }
            st.discovery_epoch += 1;
            let ep = st.discovery_epoch;
            let roots = st.all_roots();
            let settings = st.settings.clone();
            let remote = st.workspace_remote.clone();
            st.loading = true;
            if force {
                st.clear_tree_state();
            }
            (ep, ws_key, roots, settings, remote)
        };
        self.render_page(None, false);

        let app = Arc::clone(self);
        self.pool.spawn(move || {
            let run_cb = |argv: &[&str], cwd: Option<&str>, t: f64| app.run_remote(argv, cwd, t);
            let libs = if roots.is_empty() {
                Vec::new()
            } else {
                discover_all(
                    &roots,
                    settings.enable_java,
                    settings.enable_rust,
                    settings.enable_go,
                    settings.enable_node,
                    settings.enable_python,
                    remote.as_ref(),
                    &run_cb,
                )
            };

            let (locate_path, locate_notify, locate_open, auto_reveal_path) = {
                let mut st = app.state.write().unwrap();
                if epoch != st.discovery_epoch {
                    return;
                }
                st.clear_tree_state();
                st.libraries = libs;
                st.discovered_key = Some(ws_key);
                st.loading = false;
                st.rebuild_top_groups();
                if st.pending_locate_after_discover {
                    st.pending_locate_after_discover = false;
                    let lp = st
                        .pending_locate_path
                        .take()
                        .or_else(|| st.active_editor_path.clone());
                    let ln = st.pending_locate_notify;
                    let lo = st.pending_locate_open;
                    st.pending_locate_notify = true;
                    st.pending_locate_open = false;
                    (lp, ln, lo, None)
                } else {
                    let ar = if st.settings.auto_reveal && st.open_pages.contains(PAGE_ID) {
                        st.active_editor_path.clone()
                    } else {
                        None
                    };
                    (None, false, false, ar)
                }
            };

            if let Some(lp) = locate_path {
                app.locate_path_impl(&lp, locate_notify, locate_open);
            } else {
                app.render_page(None, false);
                if let Some(ar) = auto_reveal_path {
                    app.locate_path_impl(&ar, false, false);
                }
            }
        });
    }

    fn list_remote_disk_children(&self, lib: &LibrarySpec, lib_idx: usize, rel_dir: &str, dir_path: &str) -> (Vec<TreeItemSpec>, Vec<(String, NodeMeta)>) {
        let py_cmd = "import json, os, sys; p = sys.argv[1]; out = []; [out.append((e.name, e.is_dir())) for e in os.scandir(p) if e.name not in ('.DS_Store', '__pycache__', '.git')]; print(json.dumps(out))";
        let (rc, stdout, _) = self.run_remote(&["python3", "-c", py_cmd, dir_path], None, 8.0);
        if rc != 0 || stdout.trim().is_empty() {
            return (Vec::new(), Vec::new());
        }
        let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&stdout) else {
            return (Vec::new(), Vec::new());
        };
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for item in items {
            if let Some(arr) = item.as_array()
                && arr.len() >= 2
                && let (Some(name), Some(is_dir)) = (arr[0].as_str(), arr[1].as_bool())
            {
                if is_dir {
                    dirs.push(name.to_owned());
                } else {
                    files.push(name.to_owned());
                }
            }
        }
        dirs.sort_by_key(|s| s.to_ascii_lowercase());
        files.sort_by_key(|s| s.to_ascii_lowercase());

        let mut out = Vec::new();
        let mut metas = Vec::new();
        let base_dir = dir_path.trim_end_matches('/');
        for name in dirs.into_iter().take(MAX_FOLDER_CHILDREN) {
            let cur_rel = if rel_dir.is_empty() {
                name.clone()
            } else {
                format!("{rel_dir}/{name}")
            };
            let full = format!("{base_dir}/{name}");
            let nid = short_id("p", &format!("{}|{cur_rel}", lib.id));
            metas.push((
                nid.clone(),
                NodeMeta {
                    kind: NodeKind::Dir,
                    lib_idx: Some(lib_idx),
                    rel_path: cur_rel,
                    disk_path: Some(full.clone()),
                    raw_entry: None,
                },
            ));
            out.push(TreeItemSpec {
                id: nid,
                text: name,
                detail: String::new(),
                tooltip: full,
                icon: Some("winc:folder".to_owned()),
                file: None,
                expandable: true,
            });
        }
        let rem = MAX_FOLDER_CHILDREN.saturating_sub(out.len());
        for name in files.into_iter().take(rem) {
            let f_rel = if rel_dir.is_empty() {
                name.clone()
            } else {
                format!("{rel_dir}/{name}")
            };
            let full = format!("{base_dir}/{name}");
            let nid = short_id("p", &format!("{}|{f_rel}", lib.id));
            metas.push((
                nid.clone(),
                NodeMeta {
                    kind: NodeKind::File,
                    lib_idx: Some(lib_idx),
                    rel_path: f_rel,
                    disk_path: Some(full.clone()),
                    raw_entry: None,
                },
            ));
            out.push(TreeItemSpec {
                id: nid,
                text: name.clone(),
                detail: String::new(),
                tooltip: full,
                icon: None,
                file: Some(name),
                expandable: false,
            });
        }
        (out, metas)
    }

    fn list_disk_children(
        &self,
        lib: &LibrarySpec,
        lib_idx: usize,
        rel_dir: &str,
        dir_path: &Path,
        compact: bool,
        locale: &str,
    ) -> (Vec<TreeItemSpec>, Vec<(String, NodeMeta)>) {
        if lib.remote.is_some() {
            return self.list_remote_disk_children(lib, lib_idx, rel_dir, &dir_path.to_string_lossy());
        }
        let Ok(entries) = fs::read_dir(dir_path) else {
            return (Vec::new(), Vec::new());
        };
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().into_owned();
            if matches!(fname.as_str(), ".DS_Store" | "__pycache__" | ".git") {
                continue;
            }
            let p = entry.path();
            if p.is_dir() {
                dirs.push((fname, p));
            } else if p.is_file() {
                files.push((fname, p));
            }
        }
        dirs.sort_by_key(|d| d.0.to_ascii_lowercase());
        files.sort_by_key(|f| f.0.to_ascii_lowercase());

        let total = dirs.len() + files.len();
        let mut out = Vec::new();
        let mut metas = Vec::new();

        for (dname, dpath) in dirs.into_iter().take(MAX_FOLDER_CHILDREN) {
            let mut cur_path = dpath;
            let mut cur_rel = if rel_dir.is_empty() {
                dname.clone()
            } else {
                format!("{rel_dir}/{dname}")
            };
            let mut segments = vec![dname];
            if compact {
                for _ in 0..MAX_COMPACT_DEPTH {
                    let Ok(sub_rd) = fs::read_dir(&cur_path) else {
                        break;
                    };
                    let sub: Vec<_> = sub_rd
                        .flatten()
                        .filter(|e| {
                            !matches!(
                                e.file_name().to_string_lossy().as_ref(),
                                ".DS_Store" | "__pycache__" | ".git"
                            )
                        })
                        .collect();
                    if sub.len() == 1
                        && let Ok(ft) = sub[0].file_type()
                        && ft.is_dir()
                        && !ft.is_symlink()
                    {
                        let sname = sub[0].file_name().to_string_lossy().into_owned();
                        segments.push(sname.clone());
                        cur_path = sub[0].path();
                        cur_rel = format!("{cur_rel}/{sname}");
                        continue;
                    }
                    break;
                }
            }
            let nid = short_id("p", &format!("{}|{cur_rel}", lib.id));
            let label = if compact {
                segments.join("/")
            } else {
                segments[0].clone()
            };
            let tip = cur_path.to_string_lossy().into_owned();
            metas.push((
                nid.clone(),
                NodeMeta {
                    kind: NodeKind::Dir,
                    lib_idx: Some(lib_idx),
                    rel_path: cur_rel,
                    disk_path: Some(tip.clone()),
                    raw_entry: None,
                },
            ));
            out.push(TreeItemSpec {
                id: nid,
                text: label,
                detail: String::new(),
                tooltip: tip,
                icon: Some("winc:folder".to_owned()),
                file: None,
                expandable: true,
            });
        }

        let rem = MAX_FOLDER_CHILDREN.saturating_sub(out.len());
        for (fname, fpath) in files.into_iter().take(rem) {
            let f_rel = if rel_dir.is_empty() {
                fname.clone()
            } else {
                format!("{rel_dir}/{fname}")
            };
            let fstr = fpath.to_string_lossy().into_owned();
            let nid = short_id("p", &format!("{}|{f_rel}", lib.id));
            metas.push((
                nid.clone(),
                NodeMeta {
                    kind: NodeKind::File,
                    lib_idx: Some(lib_idx),
                    rel_path: f_rel,
                    disk_path: Some(fstr.clone()),
                    raw_entry: None,
                },
            ));
            out.push(TreeItemSpec {
                id: nid,
                text: fname.clone(),
                detail: String::new(),
                tooltip: fstr,
                icon: None,
                file: Some(fname),
                expandable: false,
            });
        }

        if total > MAX_FOLDER_CHILDREN {
            let nid = short_id("n", &format!("{}|{rel_dir}|trunc", lib.id));
            metas.push((
                nid.clone(),
                NodeMeta {
                    kind: NodeKind::Notice,
                    lib_idx: Some(lib_idx),
                    rel_path: String::new(),
                    disk_path: None,
                    raw_entry: None,
                },
            ));
            out.push(TreeItemSpec {
                id: nid,
                text: loc_strings(locale)
                    .truncated
                    .replace("{count}", &(total - MAX_FOLDER_CHILDREN).to_string()),
                detail: String::new(),
                tooltip: String::new(),
                icon: None,
                file: None,
                expandable: false,
            });
        }

        (out, metas)
    }

    fn list_archive_children(
        &self,
        lib: &LibrarySpec,
        lib_idx: usize,
        rel_dir: &str,
        compact: bool,
        locale: &str,
    ) -> (Vec<TreeItemSpec>, Vec<(String, NodeMeta)>) {
        let Some(idx) = self.archive_mgr.get_index(&lib.root_path) else {
            return (Vec::new(), Vec::new());
        };
        let sep = if lib.compact_sep.is_empty() {
            "."
        } else {
            &lib.compact_sep
        };
        let entries = idx.list_children(rel_dir, compact, sep);
        let mut out = Vec::new();
        let mut metas = Vec::new();
        for entry in entries.iter().take(MAX_FOLDER_CHILDREN) {
            let nid = short_id("p", &format!("{}|{}", lib.id, entry.rel_path));
            if entry.is_dir {
                metas.push((
                    nid.clone(),
                    NodeMeta {
                        kind: NodeKind::Dir,
                        lib_idx: Some(lib_idx),
                        rel_path: entry.rel_path.clone(),
                        disk_path: None,
                        raw_entry: None,
                    },
                ));
                out.push(TreeItemSpec {
                    id: nid,
                    text: entry.name.clone(),
                    detail: String::new(),
                    tooltip: entry.rel_path.clone(),
                    icon: Some("winc:folder".to_owned()),
                    file: None,
                    expandable: true,
                });
            } else {
                metas.push((
                    nid.clone(),
                    NodeMeta {
                        kind: NodeKind::File,
                        lib_idx: Some(lib_idx),
                        rel_path: entry.rel_path.clone(),
                        disk_path: None,
                        raw_entry: entry.raw_entry.clone(),
                    },
                ));
                out.push(TreeItemSpec {
                    id: nid,
                    text: entry.name.clone(),
                    detail: String::new(),
                    tooltip: entry.rel_path.clone(),
                    icon: None,
                    file: Some(entry.name.clone()),
                    expandable: false,
                });
            }
        }
        if entries.len() > MAX_FOLDER_CHILDREN {
            let nid = short_id("n", &format!("{}|{rel_dir}|trunc", lib.id));
            metas.push((
                nid.clone(),
                NodeMeta {
                    kind: NodeKind::Notice,
                    lib_idx: Some(lib_idx),
                    rel_path: String::new(),
                    disk_path: None,
                    raw_entry: None,
                },
            ));
            out.push(TreeItemSpec {
                id: nid,
                text: loc_strings(locale)
                    .truncated
                    .replace("{count}", &(entries.len() - MAX_FOLDER_CHILDREN).to_string()),
                detail: String::new(),
                tooltip: String::new(),
                icon: None,
                file: None,
                expandable: false,
            });
        }
        (out, metas)
    }

    fn ensure_children(&self, nid: &str) -> Vec<TreeItemSpec> {
        let (lib, lib_idx, meta, compact, locale) = {
            let st = self.state.read().unwrap();
            if let Some(cached) = st.loaded_children.get(nid) {
                return cached.clone();
            }
            let Some(meta) = st.node_meta.get(nid).cloned() else {
                return Vec::new();
            };
            let Some(lib_idx) = meta.lib_idx else {
                return Vec::new();
            };
            let lib = st.libraries[lib_idx].clone();
            (lib, lib_idx, meta, st.settings.compact_packages, st.locale.clone())
        };

        let (children, metas) = if lib.is_archive {
            self.list_archive_children(&lib, lib_idx, &meta.rel_path, compact, &locale)
        } else {
            let target = PathBuf::from(meta.disk_path.as_deref().unwrap_or(&lib.root_path));
            self.list_disk_children(&lib, lib_idx, &meta.rel_path, &target, compact, &locale)
        };

        let mut st = self.state.write().unwrap();
        for (mid, m) in metas {
            st.node_meta.insert(mid, m);
        }
        st.loaded_children.insert(nid.to_owned(), children.clone());
        children
    }

    fn build_tree_payload(st: &State, selected_id: Option<&str>) -> Value {
        let query = st.filter_text.trim().to_ascii_lowercase();
        let mut budget = MAX_RENDER_ITEMS;

        fn item_matches(query: &str, text: &str, detail: &str) -> bool {
            query.is_empty()
                || text.to_ascii_lowercase().contains(query)
                || (!detail.is_empty() && detail.to_ascii_lowercase().contains(query))
        }

        fn build_child_nodes(
            st: &State,
            parent_nid: &str,
            query: &str,
            budget: &mut usize,
        ) -> (Vec<Value>, bool) {
            let Some(children) = st.loaded_children.get(parent_nid) else {
                return (Vec::new(), false);
            };
            let mut nodes = Vec::new();
            let mut any_match = false;
            for child in children {
                if *budget == 0 {
                    break;
                }
                let (sub_nodes, sub_match) =
                    if child.expandable && st.loaded_children.contains_key(&child.id) {
                        build_child_nodes(st, &child.id, query, budget)
                    } else {
                        (Vec::new(), false)
                    };
                let self_match = item_matches(query, &child.text, &child.detail);
                if !query.is_empty() && !self_match && !sub_match {
                    continue;
                }
                any_match = true;
                *budget = budget.saturating_sub(1);
                let mut obj = Map::new();
                obj.insert("id".into(), json!(child.id));
                obj.insert("text".into(), json!(child.text));
                if !child.detail.is_empty() {
                    obj.insert("detail".into(), json!(child.detail));
                }
                if !child.tooltip.is_empty() {
                    obj.insert("tooltip".into(), json!(clip_text(&child.tooltip, 500)));
                }
                if let Some(icon) = &child.icon {
                    obj.insert("icon".into(), json!(icon));
                } else if let Some(file) = &child.file {
                    obj.insert("file".into(), json!(file));
                }
                if child.expandable {
                    obj.insert("expandable".into(), json!(true));
                    let expanded = if !query.is_empty() && sub_match {
                        true
                    } else {
                        st.expanded_ids.contains(&child.id)
                    };
                    obj.insert("expanded".into(), json!(expanded));
                }
                if !sub_nodes.is_empty() {
                    obj.insert("items".into(), json!(sub_nodes));
                }
                nodes.push(Value::Object(obj));
            }
            (nodes, any_match)
        }

        fn build_lib_node(
            st: &State,
            lib_idx: usize,
            parent_match: bool,
            query: &str,
            budget: &mut usize,
        ) -> Option<Value> {
            let lib = &st.libraries[lib_idx];
            let lib_nid = &st.lib_node_ids[&lib_idx];
            let (sub_nodes, sub_match) = build_child_nodes(st, lib_nid, query, budget);
            let self_match = item_matches(query, &lib.title, &lib.detail) || parent_match;
            if !query.is_empty() && !self_match && !sub_match {
                return None;
            }
            *budget = budget.saturating_sub(1);
            let mut obj = Map::new();
            obj.insert("id".into(), json!(lib_nid));
            obj.insert("text".into(), json!(lib.title));
            obj.insert("tooltip".into(), json!(clip_text(&lib.root_path, 500)));
            obj.insert(
                "icon".into(),
                json!(if lib.is_archive { "winc:archive" } else { "winc:folder" }),
            );
            obj.insert("expandable".into(), json!(true));
            let expanded = if !query.is_empty() && sub_match {
                true
            } else {
                st.expanded_ids.contains(lib_nid)
            };
            obj.insert("expanded".into(), json!(expanded));
            if !lib.detail.is_empty() {
                obj.insert("detail".into(), json!(lib.detail));
            }
            if !sub_nodes.is_empty() {
                obj.insert("items".into(), json!(sub_nodes));
            }
            Some(Value::Object(obj))
        }

        let mut top_items = Vec::new();
        for bundle_id in &st.bundle_order {
            if budget == 0 {
                break;
            }
            let (btitle, bdetail, lib_indices) = &st.bundles_map[bundle_id];
            let bundle_nid = short_id("b", bundle_id);
            let b_match = item_matches(&query, btitle, bdetail);
            let mut b_children = Vec::new();
            for &lib_idx in lib_indices {
                if budget == 0 {
                    break;
                }
                if let Some(lo) = build_lib_node(st, lib_idx, b_match, &query, &mut budget) {
                    b_children.push(lo);
                }
            }
            if !query.is_empty() && b_children.is_empty() && !b_match {
                continue;
            }
            budget = budget.saturating_sub(1);
            let tip = if bdetail.is_empty() { btitle } else { bdetail };
            let mut b_obj = Map::new();
            b_obj.insert("id".into(), json!(bundle_nid));
            b_obj.insert("text".into(), json!(btitle));
            b_obj.insert("tooltip".into(), json!(clip_text(tip, 500)));
            b_obj.insert("icon".into(), json!("winc:layers"));
            b_obj.insert("expandable".into(), json!(true));
            b_obj.insert(
                "expanded".into(),
                json!(!query.is_empty() || st.expanded_ids.contains(&bundle_nid)),
            );
            if !b_children.is_empty() {
                b_obj.insert("items".into(), json!(b_children));
            }
            top_items.push(Value::Object(b_obj));
        }

        for &lib_idx in &st.flat_lib_indices {
            if budget == 0 {
                break;
            }
            if let Some(lo) = build_lib_node(st, lib_idx, false, &query, &mut budget) {
                top_items.push(lo);
            }
        }

        for grp in &st.group_order {
            if budget == 0 {
                break;
            }
            let grp_nid = short_id("g", grp);
            let lib_indices = &st.groups_map[grp];
            let g_match = item_matches(&query, grp, "");
            let mut lib_nodes = Vec::new();
            for &lib_idx in lib_indices {
                if budget == 0 {
                    break;
                }
                if let Some(lo) = build_lib_node(st, lib_idx, g_match, &query, &mut budget) {
                    lib_nodes.push(lo);
                }
            }
            if !query.is_empty() && lib_nodes.is_empty() {
                continue;
            }
            budget = budget.saturating_sub(1);
            let cnt = if !query.is_empty() {
                lib_nodes.len()
            } else {
                lib_indices.len()
            };
            top_items.push(json!({
                "id": grp_nid,
                "text": grp,
                "icon": "winc:folder",
                "count": cnt,
                "expandable": true,
                "expanded": !query.is_empty() || st.expanded_ids.contains(&grp_nid),
                "items": lib_nodes,
            }));
        }

        let mut tree = Map::new();
        tree.insert("type".into(), json!("tree"));
        tree.insert("id".into(), json!(TREE_ID));
        tree.insert("scrollX".into(), json!(true));
        tree.insert("items".into(), Value::Array(top_items));
        if let Some(sel) = selected_id {
            tree.insert("selected".into(), json!(sel));
        }
        Value::Object(tree)
    }

    fn build_content_node(st: &State, selected_id: Option<&str>) -> Value {
        let loc = loc_strings(&st.locale);
        let tree_node = Self::build_tree_payload(st, selected_id);
        let has_items = tree_node
            .get("items")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty());
        let children = if st.loading && st.libraries.is_empty() {
            vec![json!({"type": "progress", "kind": "spinner", "text": loc.loading})]
        } else if st.libraries.is_empty() {
            vec![json!({"type": "text", "muted": true, "text": loc.empty})]
        } else if !has_items && !st.filter_text.trim().is_empty() {
            vec![json!({"type": "text", "muted": true, "text": loc.no_match})]
        } else {
            vec![tree_node]
        };
        json!({
            "type": "box",
            "id": "content",
            "gap": 4,
            "children": children,
        })
    }

    fn render_page(&self, selected_id: Option<&str>, full: bool) {
        let payload = {
            let mut st = self.state.write().unwrap();
            if !st.open_pages.contains(PAGE_ID) {
                return;
            }
            let content_node = Self::build_content_node(&st, selected_id);
            if !full && st.rendered_toolbar {
                Some((
                    "winc/update",
                    json!({"page": PAGE_ID, "id": "content", "node": content_node}),
                ))
            } else {
                let loc = loc_strings(&st.locale);
                let toolbar = json!({
                    "type": "box",
                    "id": "toolbar",
                    "gap": 4,
                    "children": [
                        {
                            "type": "box",
                            "id": "actions",
                            "direction": "row",
                            "gap": 4,
                            "children": [
                                {
                                    "type": "button",
                                    "id": "locate",
                                    "text": loc.locate_label,
                                    "tooltip": loc.locate_tip,
                                    "icon": "icons/locate.svg",
                                    "subtle": true,
                                },
                                {
                                    "type": "button",
                                    "id": "collapse",
                                    "text": loc.collapse_label,
                                    "tooltip": loc.collapse_tip,
                                    "icon": "winc:list",
                                    "subtle": true,
                                },
                                {
                                    "type": "button",
                                    "id": "refresh",
                                    "text": loc.refresh_label,
                                    "tooltip": loc.refresh_tip,
                                    "icon": "winc:refresh",
                                    "subtle": true,
                                },
                            ],
                        },
                        {
                            "type": "input",
                            "id": FILTER_ID,
                            "placeholder": loc.filter_placeholder,
                            "value": st.filter_text,
                            "keys": ["escape"],
                        },
                    ],
                });
                st.rendered_toolbar = true;
                Some((
                    "winc/render",
                    json!({"page": PAGE_ID, "nodes": [toolbar, content_node]}),
                ))
            }
        };
        if let Some((method, params)) = payload {
            self.rpc.send_notification(method, params);
        }
    }

    fn expand_node(&self, nid: &str) {
        let needs_load = {
            let mut st = self.state.write().unwrap();
            st.expanded_ids.insert(nid.to_owned());
            st.node_meta
                .get(nid)
                .is_some_and(|m| matches!(m.kind, NodeKind::Library | NodeKind::Dir))
                && !st.loaded_children.contains_key(nid)
        };
        if needs_load {
            self.ensure_children(nid);
        }
        self.render_page(None, false);
    }

    fn open_leaf(&self, nid: &str) {
        let (meta, mut lib, prefer_sources, locale) = {
            let st = self.state.read().unwrap();
            let Some(meta) = st.node_meta.get(nid).cloned() else {
                return;
            };
            if meta.kind != NodeKind::File {
                return;
            }
            let Some(lib_idx) = meta.lib_idx else { return };
            (
                meta,
                st.libraries[lib_idx].clone(),
                st.settings.prefer_sources,
                st.locale.clone(),
            )
        };

        if !lib.is_archive {
            let Some(disk_path) = meta.disk_path else {
                return;
            };
            if let Some(rem) = lib.remote {
                self.rpc.send_notification(
                    "winc/openFile",
                    json!({
                        "remote": {"host": rem.host, "path": disk_path},
                        "view": "text",
                        "origin": "workspace",
                        "readOnly": true,
                    }),
                );
            } else {
                self.rpc.send_notification(
                    "winc/openFile",
                    json!({
                        "path": disk_path,
                        "view": "text",
                        "origin": "workspace",
                        "readOnly": true,
                    }),
                );
            }
            return;
        }

        let Some(raw_entry) = meta.raw_entry else {
            return;
        };
        if let Some(opened_path) =
            self.archive_mgr
                .materialize_entry(&mut lib, &meta.rel_path, &raw_entry, prefer_sources)
        {
            if let Some(lib_idx) = meta.lib_idx
                && let Some(slot) = self.state.write().unwrap().libraries.get_mut(lib_idx)
            {
                slot.cache_roots = lib.cache_roots;
            }
            self.rpc.send_notification(
                "winc/openFile",
                json!({
                    "path": opened_path,
                    "view": "text",
                    "origin": "workspace",
                    "readOnly": true,
                }),
            );
        } else {
            let name = Path::new(&meta.rel_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&meta.rel_path);
            let msg = loc_strings(&locale).open_failed.replace("{name}", name);
            self.rpc.notify(&msg, "error");
        }
    }

    fn locate_path_impl(self: &Arc<Self>, target_path: &str, notify_miss: bool, open_section: bool) {
        let mut need_show_page = false;
        let mut start_discover = false;
        {
            let mut st = self.state.write().unwrap();
            if st.libraries.is_empty() && (notify_miss || st.workspace_root.is_some()) {
                st.pending_locate_after_discover = true;
                st.pending_locate_path = Some(target_path.to_owned());
                st.pending_locate_notify = notify_miss;
                st.pending_locate_open = false;
                if open_section && !st.open_pages.contains(PAGE_ID) {
                    need_show_page = true;
                } else {
                    start_discover = true;
                }
            }
        }
        if need_show_page {
            let resp = self.rpc.request(
                "winc/showPage",
                json!({"page": PAGE_ID, "focus": false}),
                Duration::from_secs(3),
            );
            if resp.get("error").is_some() {
                self.start_discovery(false);
            }
            return;
        }
        if start_discover {
            self.start_discovery(false);
            return;
        }

        let (libs_snapshot, remote, locale) = {
            let st = self.state.read().unwrap();
            if st.libraries.is_empty() {
                return;
            }
            (
                st.libraries.clone(),
                st.workspace_remote.clone(),
                st.locale.clone(),
            )
        };

        let matched = if remote.is_some() {
            libs_snapshot.iter().enumerate().find_map(|(idx, lib)| {
                let pref = format!("{}/", lib.root_path.trim_end_matches('/'));
                target_path
                    .strip_prefix(&pref)
                    .map(|rel| (idx, rel.to_owned()))
            })
        } else {
            self.archive_mgr
                .match_library_path(&libs_snapshot, target_path)
        };

        let Some((lib_idx, rel_path)) = matched else {
            if notify_miss {
                self.rpc.notify(loc_strings(&locale).not_in_libs, "info");
            }
            return;
        };

        let lib = &libs_snapshot[lib_idx];
        let lib_nid = {
            let mut st = self.state.write().unwrap();
            let Some(nid) = st.lib_node_ids.get(&lib_idx).cloned() else {
                return;
            };
            if let Some(bnid) = st.lib_bundle_ids.get(&lib_idx).cloned() {
                st.expanded_ids.insert(bnid);
            } else if !lib.group.is_empty() {
                st.expanded_ids.insert(short_id("g", &lib.group));
            }
            st.expanded_ids.insert(nid.clone());
            nid
        };

        let mut cur_nid = lib_nid.clone();
        let parts_len = rel_path.split('/').filter(|p| !p.is_empty()).count();
        let mut target_nid = lib_nid;
        let mut depth = 0usize;
        while depth < parts_len {
            let children = self.ensure_children(&cur_nid);
            let metas: HashMap<String, NodeMeta> = {
                let st = self.state.read().unwrap();
                children
                    .iter()
                    .filter_map(|c| st.node_meta.get(&c.id).map(|m| (c.id.clone(), m.clone())))
                    .collect()
            };
            let mut next_nid = None;
            let mut next_is_dir = false;
            let mut next_rel = String::new();
            for cand in &children {
                let Some(cm) = metas.get(&cand.id) else {
                    continue;
                };
                if cm.kind == NodeKind::File && cm.rel_path == rel_path {
                    next_nid = Some(cand.id.clone());
                    next_is_dir = false;
                    break;
                }
                if cm.kind == NodeKind::Dir
                    && (rel_path == cm.rel_path || rel_path.starts_with(&format!("{}/", cm.rel_path)))
                {
                    next_nid = Some(cand.id.clone());
                    next_is_dir = true;
                    next_rel = cm.rel_path.clone();
                    break;
                }
            }
            let Some(nid) = next_nid else { break };
            target_nid = nid.clone();
            if !next_is_dir {
                break;
            }
            self.state.write().unwrap().expanded_ids.insert(nid.clone());
            cur_nid = nid;
            depth = next_rel.split('/').filter(|p| !p.is_empty()).count();
        }

        let (clear_filter, need_reset_selected, is_open) = {
            let mut st = self.state.write().unwrap();
            let cf = if notify_miss && !st.filter_text.is_empty() {
                st.filter_text.clear();
                true
            } else {
                false
            };
            let is_open = st.open_pages.contains(PAGE_ID);
            let nrs = st.last_selected_id.as_deref() == Some(&target_nid) && is_open;
            st.last_selected_id = Some(target_nid.clone());
            (cf, nrs, is_open)
        };
        if clear_filter {
            self.rpc.send_notification(
                "winc/setInput",
                json!({"page": PAGE_ID, "id": FILTER_ID, "value": ""}),
            );
        }
        if need_reset_selected {
            self.render_page(None, false);
        }
        if is_open {
            self.render_page(Some(&target_nid), false);
            let _ = self.rpc.request(
                "winc/reveal",
                json!({"page": PAGE_ID, "id": TREE_ID}),
                Duration::from_secs(3),
            );
        } else if open_section {
            {
                let mut st = self.state.write().unwrap();
                st.pending_locate_after_discover = true;
                st.pending_locate_path = Some(target_path.to_owned());
                st.pending_locate_notify = false;
                st.pending_locate_open = false;
            }
            let resp = self.rpc.request(
                "winc/showPage",
                json!({"page": PAGE_ID, "focus": false}),
                Duration::from_secs(3),
            );
            if resp.get("error").is_some() && notify_miss {
                self.state.write().unwrap().pending_locate_open = false;
                self.rpc.notify(loc_strings(&locale).open_section, "info");
            }
        } else if notify_miss {
            let mut st = self.state.write().unwrap();
            st.pending_locate_after_discover = true;
            st.pending_locate_path = Some(target_path.to_owned());
            st.pending_locate_notify = false;
            st.pending_locate_open = false;
            drop(st);
            self.rpc.notify(loc_strings(&locale).open_section, "info");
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
                    (st.workspace_root, st.workspace_remote) = apply_ws_ref_preserving_remote_path(ws);
                }
                if let Some(folders) = params.get("folders") {
                    st.extra_folders = apply_folders(folders);
                }
                true
            }
            "winc/settingsChanged" => {
                let (eco_changed, compact_changed, is_open) = {
                    let mut st = self.state.write().unwrap();
                    let old_compact = st.settings.compact_packages;
                    let old_eco = st.settings.ecosystems();
                    if let Some(s) = params.get("settings") {
                        st.settings.update_from(s);
                    }
                    let cc = old_compact != st.settings.compact_packages;
                    if cc {
                        st.loaded_children.clear();
                    }
                    let ec = old_eco != st.settings.ecosystems();
                    let open = st.open_pages.contains(PAGE_ID);
                    if ec && !open {
                        st.clear_tree_state();
                    }
                    (ec, cc, open)
                };
                if eco_changed && is_open {
                    self.start_discovery(true);
                } else if is_open && (compact_changed || params.get("settings").is_some()) {
                    self.render_page(None, false);
                }
                true
            }
            "winc/workspaceChanged" => {
                let is_open = {
                    let mut st = self.state.write().unwrap();
                    (st.workspace_root, st.workspace_remote) =
                        apply_ws_ref_preserving_remote_path(&params);
                    st.clear_tree_state();
                    st.open_pages.contains(PAGE_ID)
                };
                if is_open {
                    self.start_discovery(true);
                }
                true
            }
            "winc/foldersChanged" => {
                let is_open = {
                    let mut st = self.state.write().unwrap();
                    if let Some(folders) = params.get("folders") {
                        st.extra_folders = apply_folders(folders);
                    }
                    st.clear_tree_state();
                    st.open_pages.contains(PAGE_ID)
                };
                if is_open {
                    self.start_discovery(true);
                }
                true
            }
            "winc/pageOpened" => {
                if params.get("page").and_then(|v| v.as_str()) == Some(PAGE_ID) {
                    let pending_path = {
                        let mut st = self.state.write().unwrap();
                        st.open_pages.insert(PAGE_ID.to_owned());
                        st.rendered_toolbar = false;
                        if st.pending_locate_after_discover && !st.libraries.is_empty() {
                            st.pending_locate_after_discover = false;
                            st.pending_locate_path.take()
                        } else {
                            None
                        }
                    };
                    self.render_page(None, true);
                    if let Some(pp) = pending_path {
                        let app = Arc::clone(self);
                        self.pool.spawn(move || app.locate_path_impl(&pp, false, false));
                    } else {
                        self.start_discovery(false);
                    }
                }
                true
            }
            "winc/pageClosed" => {
                if let Some(page) = params.get("page").and_then(|v| v.as_str()) {
                    let mut st = self.state.write().unwrap();
                    st.open_pages.remove(page);
                    if page == PAGE_ID {
                        st.rendered_toolbar = false;
                    }
                }
                true
            }
            "winc/activeEditorChanged" => {
                let (path_opt, _) = apply_ws_ref_preserving_remote_path(&params);
                let reveal_path = {
                    let mut st = self.state.write().unwrap();
                    st.active_editor_path = path_opt.clone();
                    if st.settings.auto_reveal
                        && st.open_pages.contains(PAGE_ID)
                        && !st.libraries.is_empty()
                    {
                        path_opt
                    } else {
                        None
                    }
                };
                if let Some(rp) = reveal_path {
                    let app = Arc::clone(self);
                    self.pool.spawn(move || app.locate_path_impl(&rp, false, false));
                }
                true
            }
            "winc/change" if params.get("page").and_then(|v| v.as_str()) == Some(PAGE_ID) => {
                if params.get("id").and_then(|v| v.as_str()) == Some(TREE_ID)
                    && params.get("property").and_then(|v| v.as_str()) == Some("expanded")
                    && let Some(item_id) = params.get("item").and_then(|v| v.as_str()).map(str::to_owned)
                {
                    if params.get("value").and_then(|v| v.as_bool()) == Some(true) {
                        let app = Arc::clone(self);
                        self.pool.spawn(move || app.expand_node(&item_id));
                    } else {
                        self.state.write().unwrap().expanded_ids.remove(&item_id);
                    }
                }
                true
            }
            "winc/click" if params.get("page").and_then(|v| v.as_str()) == Some(PAGE_ID) => {
                match params.get("id").and_then(|v| v.as_str()).unwrap_or("") {
                    TREE_ID => {
                        if let Some(item_id) =
                            params.get("item").and_then(|v| v.as_str()).map(str::to_owned)
                        {
                            let app = Arc::clone(self);
                            self.pool.spawn(move || app.open_leaf(&item_id));
                        }
                    }
                    "refresh" => self.start_discovery(true),
                    "collapse" => {
                        self.state.write().unwrap().expanded_ids.clear();
                        self.render_page(None, false);
                    }
                    "locate" => {
                        let (target, locale) = {
                            let st = self.state.read().unwrap();
                            (st.active_editor_path.clone(), st.locale.clone())
                        };
                        if let Some(t) = target {
                            let app = Arc::clone(self);
                            self.pool.spawn(move || app.locate_path_impl(&t, true, false));
                        } else {
                            self.rpc.notify(loc_strings(&locale).not_in_libs, "info");
                        }
                    }
                    _ => {}
                }
                true
            }
            "winc/input" | "winc/submit" => {
                if params.get("page").and_then(|v| v.as_str()) == Some(PAGE_ID)
                    && params.get("id").and_then(|v| v.as_str()) == Some(FILTER_ID)
                {
                    let val = params
                        .get("value")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    self.state.write().unwrap().filter_text = val;
                    self.render_page(None, false);
                }
                true
            }
            "winc/key" => {
                if params.get("page").and_then(|v| v.as_str()) == Some(PAGE_ID)
                    && params.get("id").and_then(|v| v.as_str()) == Some(FILTER_ID)
                    && params.get("key").and_then(|v| v.as_str()) == Some("escape")
                {
                    self.state.write().unwrap().filter_text.clear();
                    self.rpc.send_notification(
                        "winc/setInput",
                        json!({"page": PAGE_ID, "id": FILTER_ID, "value": ""}),
                    );
                    self.render_page(None, false);
                }
                true
            }
            "winc/action" if params.get("action").and_then(|v| v.as_str()) == Some("locate") => {
                let ctx = params.get("context").cloned().unwrap_or(Value::Null);
                let (ctx_path, _) = apply_ws_ref_preserving_remote_path(&ctx);
                let quiet = ctx.get("quiet").and_then(|v| v.as_bool()) == Some(true);
                let (target, locale) = {
                    let st = self.state.read().unwrap();
                    (
                        ctx_path.or_else(|| st.active_editor_path.clone()),
                        st.locale.clone(),
                    )
                };
                if let Some(t) = target {
                    let app = Arc::clone(self);
                    self.pool.spawn(move || app.locate_path_impl(&t, !quiet, !quiet));
                } else if !quiet {
                    self.rpc.notify(loc_strings(&locale).not_in_libs, "info");
                }
                true
            }
            _ => true,
        }
    }
}

fn main() {
    let rpc = RpcTransport::new();
    let app = ExtLibsApp::new(rpc);
    run_stdio_loop(|msg| app.handle_message(msg));
    app.pool.shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    fn temp_dir(tag: &str) -> PathBuf {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!("winc-ext-test-{tag}-{ts}"));
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn archive_compact_sources_and_reverse_locate() {
        let tmp = temp_dir("arch");
        let jar_path = tmp.join("demo-1.0.0.jar");
        let src_path = tmp.join("demo-1.0.0-sources.jar");

        {
            let f = fs::File::create(&jar_path).unwrap();
            let mut zw = ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.start_file("com/example/pkg/Foo.class", opts).unwrap();
            zw.write_all(b"\xca\xfe\xba\xbe").unwrap();
            zw.start_file("com/example/pkg/Foo$1.class", opts).unwrap();
            zw.write_all(b"\xca\xfe\xba\xbe").unwrap();
            zw.finish().unwrap();
        }
        {
            let f = fs::File::create(&src_path).unwrap();
            let mut zw = ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.start_file("com/example/pkg/Foo.java", opts).unwrap();
            zw.write_all(b"package com.example.pkg;\npublic class Foo {}\n")
                .unwrap();
            zw.finish().unwrap();
        }

        let mgr = ArchiveManager::new();
        let idx = mgr.get_index(&jar_path.to_string_lossy()).unwrap();
        let top = idx.list_children("", true, ".");
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].name, "com.example.pkg");
        assert!(top[0].is_dir);

        let files = idx.list_children(&top[0].rel_path, true, ".");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "Foo.class");

        let mut lib = LibrarySpec::new(
            "maven:com.example:demo:1.0.0",
            "com.example:demo",
            "1.0.0",
            "",
            jar_path.to_string_lossy().into_owned(),
        );
        lib.is_archive = true;
        lib.sources_path = Some(src_path.to_string_lossy().into_owned());
        lib.compact_sep = ".".to_owned();
        lib.source_ext_map.insert("class".into(), "java".into());

        let opened = mgr
            .materialize_entry(&mut lib, "com/example/pkg/Foo.class", "com/example/pkg/Foo.class", true)
            .unwrap();
        assert!(Path::new(&opened).is_file());
        assert!(fs::metadata(&opened).unwrap().permissions().readonly());
        assert!(fs::read_to_string(&opened).unwrap().contains("public class Foo"));

        let matched = mgr.match_library_path(&[lib], &opened);
        assert_eq!(matched, Some((0, "com/example/pkg/Foo.class".to_owned())));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn discover_ecosystems_and_bundle_layout() {
        let tmp = temp_dir("eco");
        let nm = tmp.join("node_modules/lodash");
        fs::create_dir_all(&nm).unwrap();
        fs::write(nm.join("package.json"), r#"{"name":"lodash","version":"4.17.21"}"#).unwrap();

        let scoped = tmp.join("node_modules/@types/node");
        fs::create_dir_all(&scoped).unwrap();
        fs::write(scoped.join("package.json"), r#"{"name":"@types/node","version":"22.0.0"}"#).unwrap();

        let node_libs = discover::discover_node(&tmp);
        assert_eq!(
            node_libs.iter().map(|l| l.title.as_str()).collect::<Vec<_>>(),
            vec!["@types/node", "lodash"]
        );

        let pom = tmp.join("pom.xml");
        fs::write(&pom, "<project><properties><maven.compiler.source>8</maven.compiler.source></properties></project>").unwrap();
        let (major, _, _) = discover::detect_project_jdk_target(&tmp);
        assert_eq!(major, Some(8));

        let app = ExtLibsApp::new(RpcTransport::new());
        {
            let mut st = app.state.write().unwrap();
            let mut rt = LibrarySpec::new("jdk:/jdk8:rt.jar", "rt.jar", "1.8.0", "", "/jdk8/jre/lib/rt.jar");
            rt.is_archive = true;
            rt.bundle_id = "jdk:/jdk8".into();
            rt.bundle_title = "JDK 1.8.0".into();
            let mut jar = LibrarySpec::new("maven:org.example:alpha:1.0", "org.example:alpha", "1.0", "", "/m2/alpha.jar");
            jar.is_archive = true;
            st.libraries = vec![rt, jar];
            st.rebuild_top_groups();
            let tree = ExtLibsApp::build_tree_payload(&st, None);
            let items = tree["items"].as_array().unwrap();
            assert_eq!(items.len(), 2);
            assert_eq!(items[0]["text"], "JDK 1.8.0");
            assert_eq!(items[1]["text"], "org.example:alpha");
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn discover_rust_and_go_mock_runners() {
        let tmp = temp_dir("rg");
        let go_libs = discover::discover_go(
            &tmp,
            &|_, _, _| {
                (
                    0,
                    r#"{"Path":"example.com/main","Main":true,"Dir":"/tmp"}
{"Path":"github.com/gin-gonic/gin","Version":"v1.10.0","Dir":"/tmp/gin"}"#
                        .to_owned(),
                    String::new(),
                )
            },
            Some(RemoteRef {
                host: "devbox".into(),
                path: "/work".into(),
            }),
        );
        assert_eq!(go_libs.len(), 1);
        assert_eq!(go_libs[0].title, "github.com/gin-gonic/gin");

        let rust_libs = discover::discover_rust(
            &tmp,
            &|_, _, _| {
                (
                    0,
                    r#"{"workspace_members":["m 0.1.0"],"packages":[{"id":"m 0.1.0","name":"m","version":"0.1.0","source":null,"manifest_path":"/w/Cargo.toml"},{"id":"s 1.0.0","name":"serde","version":"1.0.0","source":"registry+https://github.com/rust-lang/crates.io-index","manifest_path":"/c/serde/Cargo.toml"}]}"#
                        .to_owned(),
                    String::new(),
                )
            },
            Some(RemoteRef {
                host: "devbox".into(),
                path: "/work".into(),
            }),
        );
        assert_eq!(rust_libs.len(), 1);
        assert_eq!(rust_libs[0].title, "serde");
        let _ = fs::remove_dir_all(&tmp);
    }
}

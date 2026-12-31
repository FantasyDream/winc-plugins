//! Library specification, lazy archive (.jar/.zip/.jmod) index, decompilation, and reverse locate.

use std::collections::{BTreeSet, HashMap};
use std::env;
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use sha2::{Digest, Sha256};
use winc_plugin_rpc::RemoteRef;
use zip::ZipArchive;

fn anon_inner_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\$\d+(?:\$[^/]+)?\.class$").unwrap())
}

fn safe_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[^A-Za-z0-9._-]").unwrap())
}

#[derive(Debug, Clone)]
pub struct LibrarySpec {
    pub id: String,
    pub title: String,
    pub detail: String,
    pub group: String,
    pub root_path: String,
    pub is_archive: bool,
    pub sources_path: Option<String>,
    pub compact_sep: String,
    pub source_ext_map: HashMap<String, String>,
    pub cache_roots: Vec<String>,
    pub remote: Option<RemoteRef>,
    pub bundle_id: String,
    pub bundle_title: String,
    pub bundle_detail: String,
}

impl LibrarySpec {
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        detail: impl Into<String>,
        group: impl Into<String>,
        root_path: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            detail: detail.into(),
            group: group.into(),
            root_path: root_path.into(),
            is_archive: false,
            sources_path: None,
            compact_sep: "/".to_owned(),
            source_ext_map: HashMap::new(),
            cache_roots: Vec::new(),
            remote: None,
            bundle_id: String::new(),
            bundle_title: String::new(),
            bundle_detail: String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ArchiveEntryNode {
    pub name: String,
    pub rel_path: String,
    pub is_dir: bool,
    pub raw_entry: Option<String>,
}

pub fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir)
}

pub fn cache_base_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        home_dir().join("Library/Caches/winc/external-libraries")
    } else if cfg!(windows) {
        env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(home_dir)
            .join("winc/cache/external-libraries")
    } else {
        env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".cache"))
            .join("winc/external-libraries")
    }
}

pub fn lib_cache_dir(lib: &LibrarySpec) -> PathBuf {
    let mut h = Sha256::new();
    h.update(format!("{}|{}", lib.id, lib.root_path).as_bytes());
    let digest = h.finalize();
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        hex.push_str(&format!("{b:02x}"));
    }
    let cleaned = safe_name_re().replace_all(&lib.title, "_");
    let safe: String = cleaned.chars().take(48).collect();
    let prefix = if safe.is_empty() { "lib" } else { &safe };
    cache_base_dir().join(format!("{prefix}-{hex}"))
}

pub fn write_readonly(dest: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    if dest.exists()
        && let Ok(meta) = fs::metadata(dest)
    {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(dest, perms);
        }
    }
    fs::write(dest, data)?;
    if let Ok(meta) = fs::metadata(dest) {
        let mut perms = meta.permissions();
        perms.set_readonly(true);
        let _ = fs::set_permissions(dest, perms);
    }
    Ok(())
}

type FileStamp = (u128, u64);

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((mtime, meta.len()))
}

#[derive(Debug, Clone)]
pub struct ArchiveIndex {
    pub stamp: FileStamp,
    pub dirs: HashMap<String, BTreeSet<String>>,
    pub files: HashMap<String, Vec<(String, String)>>,
    pub raw_map: HashMap<String, String>,
}

impl ArchiveIndex {
    pub fn build(archive_path: &Path) -> Option<Self> {
        let stamp = file_stamp(archive_path)?;
        let is_jmod = archive_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("jmod"));
        let file = File::open(archive_path).ok()?;
        let mut zf = ZipArchive::new(BufReader::new(file)).ok()?;

        let mut dirs: HashMap<String, BTreeSet<String>> = HashMap::new();
        dirs.insert(String::new(), BTreeSet::new());
        let mut files: HashMap<String, Vec<(String, String)>> = HashMap::new();
        files.insert(String::new(), Vec::new());
        let mut raw_map = HashMap::new();

        for i in 0..zf.len() {
            let Ok(entry) = zf.by_index(i) else {
                continue;
            };
            let raw = entry.name().to_owned();
            if entry.is_dir() || raw.ends_with('/') {
                continue;
            }
            let mut rel = raw.as_str();
            if is_jmod {
                if let Some(after) = raw.strip_prefix("classes/") {
                    rel = after;
                } else if raw.contains('/') {
                    continue;
                }
            }
            let rel_owned = rel.trim_matches('/').to_owned();
            if rel_owned.is_empty() || anon_inner_re().is_match(&rel_owned) {
                continue;
            }
            raw_map.insert(rel_owned.clone(), raw);
            let parts: Vec<&str> = rel_owned.split('/').collect();
            let mut parent = String::new();
            for &part in &parts[..parts.len().saturating_sub(1)] {
                dirs.entry(parent.clone()).or_default().insert(part.to_owned());
                parent = if parent.is_empty() {
                    part.to_owned()
                } else {
                    format!("{parent}/{part}")
                };
                dirs.entry(parent.clone()).or_default();
            }
            if let Some(&fname) = parts.last() {
                files
                    .entry(parent)
                    .or_default()
                    .push((fname.to_owned(), rel_owned));
            }
        }

        Some(Self {
            stamp,
            dirs,
            files,
            raw_map,
        })
    }

    pub fn list_children(
        &self,
        rel_dir: &str,
        compact: bool,
        compact_sep: &str,
    ) -> Vec<ArchiveEntryNode> {
        let mut out = Vec::new();
        if let Some(sub_dirs) = self.dirs.get(rel_dir) {
            for dname in sub_dirs {
                let mut cur_rel = if rel_dir.is_empty() {
                    dname.clone()
                } else {
                    format!("{rel_dir}/{dname}")
                };
                let mut segments = vec![dname.clone()];
                if compact {
                    for _ in 0..16 {
                        let c_dirs = self.dirs.get(&cur_rel);
                        let c_files = self.files.get(&cur_rel);
                        let has_files = c_files.is_some_and(|v| !v.is_empty());
                        if !has_files
                            && let Some(ds) = c_dirs
                            && ds.len() == 1
                            && let Some(next_seg) = ds.iter().next()
                        {
                            segments.push(next_seg.clone());
                            cur_rel = format!("{cur_rel}/{next_seg}");
                            continue;
                        }
                        break;
                    }
                }
                let label = if compact {
                    segments.join(compact_sep)
                } else {
                    segments[0].clone()
                };
                out.push(ArchiveEntryNode {
                    name: label,
                    rel_path: cur_rel,
                    is_dir: true,
                    raw_entry: None,
                });
            }
        }

        if let Some(sub_files) = self.files.get(rel_dir) {
            let mut sorted = sub_files.clone();
            sorted.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
            for (fname, frel) in sorted {
                let raw_entry = self
                    .raw_map
                    .get(&frel)
                    .cloned()
                    .unwrap_or_else(|| frel.clone());
                out.push(ArchiveEntryNode {
                    name: fname,
                    rel_path: frel,
                    is_dir: false,
                    raw_entry: Some(raw_entry),
                });
            }
        }
        out
    }
}

pub fn find_executable(name: &str, extra_candidates: &[PathBuf]) -> Option<String> {
    if let Some(path_var) = env::var_os("PATH") {
        let exts: Vec<&str> = if cfg!(windows) {
            vec!["", ".exe", ".cmd", ".bat"]
        } else {
            vec![""]
        };
        for dir in env::split_paths(&path_var) {
            for ext in &exts {
                let cand = dir.join(format!("{name}{ext}"));
                if cand.is_file() {
                    return Some(cand.to_string_lossy().into_owned());
                }
            }
        }
    }
    for cand in extra_candidates {
        if cand.is_file() {
            return Some(cand.to_string_lossy().into_owned());
        }
    }
    None
}

pub struct ArchiveManager {
    indexes: RwLock<HashMap<String, ArchiveIndex>>,
    source_maps: RwLock<HashMap<String, (FileStamp, HashMap<String, String>, HashMap<String, String>)>>,
}

impl Default for ArchiveManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ArchiveManager {
    pub fn new() -> Self {
        Self {
            indexes: RwLock::new(HashMap::new()),
            source_maps: RwLock::new(HashMap::new()),
        }
    }

    pub fn get_index(&self, archive_path: &str) -> Option<ArchiveIndex> {
        let path = Path::new(archive_path);
        let stamp = file_stamp(path)?;
        if let Some(cached) = self.indexes.read().unwrap().get(archive_path)
            && cached.stamp == stamp
        {
            return Some(cached.clone());
        }
        let idx = ArchiveIndex::build(path)?;
        self.indexes
            .write()
            .unwrap()
            .insert(archive_path.to_owned(), idx.clone());
        Some(idx)
    }

    fn source_lookup_maps(&self, sources_path: &Path) -> Option<(HashMap<String, String>, HashMap<String, String>)> {
        let key = sources_path.to_string_lossy().into_owned();
        let stamp = file_stamp(sources_path)?;
        if let Some((st, exact, stripped)) = self.source_maps.read().unwrap().get(&key)
            && *st == stamp
        {
            return Some((exact.clone(), stripped.clone()));
        }

        let file = File::open(sources_path).ok()?;
        let mut zf = ZipArchive::new(BufReader::new(file)).ok()?;
        let mut exact = HashMap::new();
        let mut stripped_module = HashMap::new();
        for i in 0..zf.len() {
            let Ok(entry) = zf.by_index(i) else {
                continue;
            };
            let name = entry.name().to_owned();
            if entry.is_dir() || name.ends_with('/') {
                continue;
            }
            let norm = name.trim_matches('/').to_owned();
            exact.insert(norm.clone(), name.clone());
            if let Some((_, after_mod)) = norm.split_once('/') {
                stripped_module
                    .entry(after_mod.to_owned())
                    .or_insert(name);
            }
        }
        self.source_maps
            .write()
            .unwrap()
            .insert(key, (stamp, exact.clone(), stripped_module.clone()));
        Some((exact, stripped_module))
    }

    fn find_source_entry(&self, lib: &LibrarySpec, rel_path: &str) -> Option<(PathBuf, String, String)> {
        let src_raw = lib.sources_path.as_deref()?;
        let src_path = Path::new(src_raw);

        let mut candidates = Vec::new();
        if let Some(stem) = rel_path.strip_suffix(".class") {
            let outer = stem.split('$').next().unwrap_or(stem);
            let bases = if outer != stem {
                vec![stem, outer]
            } else {
                vec![stem]
            };
            for base in bases {
                for ext in ["java", "kt", "scala", "groovy"] {
                    let cand = format!("{base}.{ext}");
                    if !candidates.contains(&cand) {
                        candidates.push(cand);
                    }
                }
            }
        } else {
            candidates.push(rel_path.to_owned());
        }

        if src_path.is_dir() {
            for cand in candidates {
                let disk = src_path.join(&cand);
                if disk.is_file() {
                    return Some((disk, cand.clone(), cand));
                }
            }
            return None;
        }
        if !src_path.is_file() {
            return None;
        }

        let (exact, stripped_module) = self.source_lookup_maps(src_path)?;
        for cand in candidates {
            if let Some(member) = exact.get(&cand) {
                return Some((src_path.to_path_buf(), member.clone(), cand));
            }
            let mod_key = format!("{}/{cand}", lib.title);
            if lib.id.starts_with("jdk:")
                && let Some(member) = exact.get(&mod_key)
            {
                return Some((src_path.to_path_buf(), member.clone(), cand));
            }
            if let Some(member) = stripped_module.get(&cand) {
                return Some((src_path.to_path_buf(), member.clone(), cand));
            }
        }
        None
    }

    fn read_zip_member(archive_path: &Path, member: &str) -> Option<Vec<u8>> {
        let file = File::open(archive_path).ok()?;
        let mut zf = ZipArchive::new(BufReader::new(file)).ok()?;
        let mut entry = zf.by_name(member).ok()?;
        let mut buf = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut buf).ok()?;
        Some(buf)
    }

    fn decompile_class(&self, lib: &LibrarySpec, rel_path: &str, raw_entry: &str) -> Option<(String, Vec<u8>)> {
        let stem = rel_path.strip_suffix(".class")?;
        let dotname = stem.replace('/', ".");
        let home = home_dir();
        if let Some(analyzer) = find_executable(
            "java-analyzer",
            &[
                home.join(".local/bin/java-analyzer"),
                home.join(".cargo/bin/java-analyzer"),
                PathBuf::from("/opt/homebrew/bin/java-analyzer"),
                PathBuf::from("/usr/local/bin/java-analyzer"),
            ],
        ) && let Ok(out) = Command::new(analyzer)
            .args(["decompile", &lib.root_path, &dotname])
            .output()
            && out.status.success()
            && out.stdout.iter().any(|b| !b.is_ascii_whitespace())
        {
            return Some((format!("{stem}.java"), out.stdout));
        }

        let javap = find_executable("javap", &[])?;
        if lib.root_path.to_ascii_lowercase().ends_with(".jmod") {
            let class_bytes = Self::read_zip_member(Path::new(&lib.root_path), raw_entry)?;
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let tmpdir = env::temp_dir().join(format!("winc-javap-{ts}"));
            fs::create_dir_all(&tmpdir).ok()?;
            let fname = Path::new(rel_path)
                .file_name()
                .unwrap_or_else(|| std::ffi::OsStr::new("Temp.class"));
            let cls_file = tmpdir.join(fname);
            let write_ok = fs::write(&cls_file, &class_bytes).is_ok();
            let res = if write_ok {
                Command::new(&javap)
                    .arg("-p")
                    .arg("-c")
                    .arg(&cls_file)
                    .output()
                    .ok()
            } else {
                None
            };
            let _ = fs::remove_dir_all(&tmpdir);
            if let Some(out) = res
                && out.status.success()
                && out.stdout.iter().any(|b| !b.is_ascii_whitespace())
            {
                return Some((format!("{stem}.javap.txt"), out.stdout));
            }
        } else if let Ok(out) = Command::new(javap)
            .args(["-p", "-c", "-classpath", &lib.root_path, &dotname])
            .output()
            && out.status.success()
            && out.stdout.iter().any(|b| !b.is_ascii_whitespace())
        {
            return Some((format!("{stem}.javap.txt"), out.stdout));
        }
        None
    }

    pub fn materialize_entry(
        &self,
        lib: &mut LibrarySpec,
        rel_path: &str,
        raw_entry: &str,
        prefer_sources: bool,
    ) -> Option<String> {
        let cache_dir = lib_cache_dir(lib);
        let cache_dir_str = cache_dir.to_string_lossy().into_owned();
        if !lib.cache_roots.contains(&cache_dir_str) {
            lib.cache_roots.push(cache_dir_str);
        }

        if rel_path.ends_with(".class") {
            if prefer_sources
                && let Some((src_container, zip_member, out_rel)) =
                    self.find_source_entry(lib, rel_path)
            {
                if src_container.is_dir() {
                    return Some(src_container.to_string_lossy().into_owned());
                }
                let dest = cache_dir.join(&out_rel);
                if !dest.is_file() {
                    let data = Self::read_zip_member(&src_container, &zip_member)?;
                    write_readonly(&dest, &data).ok()?;
                }
                return Some(dest.to_string_lossy().into_owned());
            }

            let stem = rel_path.strip_suffix(".class").unwrap_or(rel_path);
            for ext in [".java", ".javap.txt"] {
                let existing = cache_dir.join(format!("{stem}{ext}"));
                if existing.is_file() {
                    return Some(existing.to_string_lossy().into_owned());
                }
            }

            if let Some((out_rel, data)) = self.decompile_class(lib, rel_path, raw_entry) {
                let dest = cache_dir.join(out_rel);
                write_readonly(&dest, &data).ok()?;
                return Some(dest.to_string_lossy().into_owned());
            }
            return None;
        }

        let dest = cache_dir.join(rel_path);
        if dest.is_file() {
            return Some(dest.to_string_lossy().into_owned());
        }
        let data = Self::read_zip_member(Path::new(&lib.root_path), raw_entry)?;
        write_readonly(&dest, &data).ok()?;
        Some(dest.to_string_lossy().into_owned())
    }

    pub fn match_library_path(
        &self,
        libraries: &[LibrarySpec],
        file_path: &str,
    ) -> Option<(usize, String)> {
        let target = PathBuf::from(file_path);
        let mut candidates = vec![target.clone()];
        if let Ok(resolved) = fs::canonicalize(&target)
            && resolved != target
        {
            candidates.push(resolved);
        }

        for (idx, lib) in libraries.iter().enumerate() {
            let mut roots_to_check = Vec::new();
            if !lib.is_archive {
                roots_to_check.push(PathBuf::from(&lib.root_path));
            }
            if let Some(sp) = &lib.sources_path
                && !sp.ends_with(".jar")
                && !sp.ends_with(".zip")
                && !sp.ends_with(".jmod")
            {
                roots_to_check.push(PathBuf::from(sp));
            }
            roots_to_check.push(lib_cache_dir(lib));
            for cr in &lib.cache_roots {
                roots_to_check.push(PathBuf::from(cr));
            }

            for cand in &candidates {
                for base in &roots_to_check {
                    let Ok(rel) = cand.strip_prefix(base) else {
                        continue;
                    };
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    if rel_str.is_empty() || rel_str == "." {
                        continue;
                    }
                    if !lib.is_archive {
                        return Some((idx, rel_str));
                    }
                    let Some(archive_idx) = self.get_index(&lib.root_path) else {
                        return Some((idx, rel_str));
                    };
                    return Some((
                        idx,
                        self.map_rel_in_archive(lib, &archive_idx, &rel_str)
                            .unwrap_or(rel_str),
                    ));
                }
            }
        }

        // Fallback: java-analyzer cache directory with `.origin.json`
        for cand in &candidates {
            let mut origin_dir = None;
            let mut cur = cand.parent();
            for _ in 0..12 {
                let Some(d) = cur else { break };
                if d.join(".origin.json").is_file() {
                    origin_dir = Some(d.to_path_buf());
                    break;
                }
                cur = d.parent();
            }
            let Some(origin_dir) = origin_dir else {
                continue;
            };
            let Ok(raw_json) = fs::read_to_string(origin_dir.join(".origin.json")) else {
                continue;
            };
            let Ok(origin_data) = serde_json::from_str::<serde_json::Value>(&raw_json) else {
                continue;
            };
            let Ok(rel) = cand.strip_prefix(&origin_dir) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if rel_str.is_empty() || rel_str == "." {
                continue;
            }
            let binary = origin_data
                .get("binary")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            for (idx, lib) in libraries.iter().enumerate() {
                let name_match = !binary.is_empty()
                    && (lib.root_path == binary
                        || (lib.is_archive
                            && Path::new(&lib.root_path).file_name()
                                == Path::new(binary).file_name()));
                if name_match {
                    let mapped = self
                        .get_index(&lib.root_path)
                        .and_then(|ai| self.map_rel_in_archive(lib, &ai, &rel_str))
                        .unwrap_or_else(|| rel_str.clone());
                    return Some((idx, mapped));
                }
            }

            let bin_name = Path::new(binary)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(
                bin_name.as_str(),
                "rt.jar" | "jce.jar" | "jsse.jar" | "charsets.jar"
            ) || bin_name.ends_with(".jmod")
            {
                for (idx, lib) in libraries.iter().enumerate() {
                    if !lib.is_archive
                        || (!lib.bundle_id.starts_with("jdk:") && !lib.group.starts_with("JDK"))
                    {
                        continue;
                    }
                    if let Some(ai) = self.get_index(&lib.root_path)
                        && let Some(mapped) = self.map_rel_in_archive(lib, &ai, &rel_str)
                    {
                        return Some((idx, mapped));
                    }
                }
            }
        }
        None
    }

    fn map_rel_in_archive(
        &self,
        lib: &LibrarySpec,
        archive_idx: &ArchiveIndex,
        rel_str: &str,
    ) -> Option<String> {
        if archive_idx.raw_map.contains_key(rel_str) {
            return Some(rel_str.to_owned());
        }
        if let Some(stem) = rel_str.strip_suffix(".javap.txt") {
            let class_rel = format!("{stem}.class");
            if archive_idx.raw_map.contains_key(&class_rel) {
                return Some(class_rel);
            }
        }
        for (bin_ext, src_ext) in &lib.source_ext_map {
            let suffix = format!(".{src_ext}");
            if let Some(stem) = rel_str.strip_suffix(&suffix) {
                let class_rel = format!("{stem}.{bin_ext}");
                if archive_idx.raw_map.contains_key(&class_rel) {
                    return Some(class_rel);
                }
            }
        }
        if let Some((_, tail)) = rel_str.split_once('/') {
            if archive_idx.raw_map.contains_key(tail) {
                return Some(tail.to_owned());
            }
            for (bin_ext, src_ext) in &lib.source_ext_map {
                let suffix = format!(".{src_ext}");
                if let Some(stem) = tail.strip_suffix(&suffix) {
                    let class_rel = format!("{stem}.{bin_ext}");
                    if archive_idx.raw_map.contains_key(&class_rel) {
                        return Some(class_rel);
                    }
                }
            }
        }
        None
    }
}

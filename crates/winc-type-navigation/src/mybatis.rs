//! Bidirectional MyBatis Mapper interface <-> XML navigation helpers.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{OnceLock, RwLock};

use regex::Regex;
use winc_plugin_rpc::norm_path_cmp;

pub const SKIP_DIRS: &[&str] = &[
    ".git",
    ".idea",
    ".gradle",
    ".mvn",
    ".vscode",
    "target",
    "build",
    "dist",
    "out",
    "node_modules",
    "__pycache__",
    ".venv",
    "venv",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementRef {
    pub tag: String,
    pub stmt_id: String,
    pub line_1: usize,
    pub col_1: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MyBatisMapperXml {
    pub path: String,
    pub namespace: String,
    pub line_1: usize,
    pub col_1: usize,
    pub statements: HashMap<String, Vec<StatementRef>>,
}

fn xml_comment_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<!--.*?-->").unwrap())
}

fn mapper_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<mapper\b([^>]*)>").unwrap())
}

fn namespace_attr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\bnamespace\s*=\s*["']([^"']+)["']"#).unwrap())
}

fn stmt_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<(select|insert|update|delete)\b([^>]*)>").unwrap())
}

fn id_attr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\bid\s*=\s*["']([^"']+)["']"#).unwrap())
}

fn block_comment_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)/\*.*?\*/").unwrap())
}

fn line_comment_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"//[^\n]*").unwrap())
}

fn string_literal_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'"#).unwrap())
}

fn package_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*package\s+([A-Za-z_][A-Za-z0-9_.]*)\s*;?").unwrap())
}

fn java_iface_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(?:interface|class)\s+([A-Za-z_][A-Za-z0-9_]*)\b").unwrap())
}

fn annotation_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"@([A-Za-z_][A-Za-z0-9_.]*)").unwrap())
}

fn method_decl_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]*)\s*\(").unwrap())
}

fn is_ignored_call(name: &str) -> bool {
    matches!(
        name,
        "if" | "for"
            | "while"
            | "switch"
            | "catch"
            | "try"
            | "synchronized"
            | "return"
            | "throw"
            | "new"
            | "super"
            | "this"
            | "class"
            | "interface"
            | "enum"
            | "record"
            | "fun"
            | "val"
            | "var"
    )
}

fn blank_preserving_newlines(re: &Regex, input: &str) -> String {
    re.replace_all(input, |caps: &regex::Captures<'_>| {
        caps[0]
            .chars()
            .map(|c| if c == '\n' { '\n' } else { ' ' })
            .collect::<String>()
    })
    .into_owned()
}

fn offset_to_line_col(text: &str, offset: usize) -> (usize, usize) {
    let mut end = offset.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let prefix = &text[..end];
    let line_1 = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let col_1 = match prefix.rfind('\n') {
        None => prefix.chars().count() + 1,
        Some(nl) => prefix[nl + 1..].chars().count() + 1,
    };
    (line_1, col_1)
}

pub fn parse_mybatis_xml(text: &str, xml_path: &str) -> Option<MyBatisMapperXml> {
    if !text.contains("<mapper") {
        return None;
    }
    let cleaned = blank_preserving_newlines(xml_comment_re(), text);
    let m_mapper = mapper_tag_re().captures(&cleaned)?;
    let attrs_match = m_mapper.get(1)?;
    let m_ns = namespace_attr_re().captures(attrs_match.as_str())?;
    let ns_match = m_ns.get(1)?;
    let namespace = ns_match.as_str().trim().to_owned();
    if namespace.is_empty() {
        return None;
    }
    let ns_offset = attrs_match.start() + ns_match.start();
    let (mapper_line, mapper_col) = offset_to_line_col(&cleaned, ns_offset);

    let mut statements: HashMap<String, Vec<StatementRef>> = HashMap::new();
    for cap in stmt_tag_re().captures_iter(&cleaned) {
        let Some(tag_m) = cap.get(1) else { continue };
        let Some(stmt_attrs_m) = cap.get(2) else {
            continue;
        };
        let Some(m_id) = id_attr_re().captures(stmt_attrs_m.as_str()) else {
            continue;
        };
        let Some(id_m) = m_id.get(1) else { continue };
        let stmt_id = id_m.as_str().trim().to_owned();
        if stmt_id.is_empty() {
            continue;
        }
        let id_offset = stmt_attrs_m.start() + id_m.start();
        let (line_1, col_1) = offset_to_line_col(&cleaned, id_offset);
        statements
            .entry(stmt_id.clone())
            .or_default()
            .push(StatementRef {
                tag: tag_m.as_str().to_ascii_lowercase(),
                stmt_id,
                line_1,
                col_1,
            });
    }

    Some(MyBatisMapperXml {
        path: xml_path.to_owned(),
        namespace,
        line_1: mapper_line,
        col_1: mapper_col,
        statements,
    })
}

pub fn strip_java_comments_and_strings(text: &str) -> String {
    let m1 = blank_preserving_newlines(block_comment_re(), text);
    let m2 = blank_preserving_newlines(line_comment_re(), &m1);
    blank_preserving_newlines(string_literal_re(), &m2)
}

pub fn read_package_name(text: &str) -> String {
    let end = text
        .char_indices()
        .nth(8192)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let masked = strip_java_comments_and_strings(&text[..end]);
    package_re()
        .captures(&masked)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_owned())
        .unwrap_or_default()
}

pub fn extract_mapper_locations(
    text: &str,
    simple_name: &str,
) -> (Option<(usize, usize)>, HashMap<String, (usize, usize)>) {
    let masked = strip_java_comments_and_strings(text);
    let mut type_loc: Option<(usize, usize)> = None;
    for cap in java_iface_re().captures_iter(&masked) {
        if let Some(m) = cap.get(1)
            && m.as_str() == simple_name
        {
            type_loc = Some(offset_to_line_col(&masked, m.start()));
            break;
        }
    }

    let mut methods: HashMap<String, (usize, usize)> = HashMap::new();
    let mut brace_depth: isize = 0;
    let mut in_target_type = false;
    let mut target_depth: isize = 1;

    for (idx, mline) in masked.lines().enumerate() {
        let stripped = mline.trim();
        if !in_target_type {
            if let Some(cap) = java_iface_re().captures(mline)
                && cap.get(1).is_some_and(|m| m.as_str() == simple_name)
            {
                in_target_type = true;
                target_depth = brace_depth + 1;
            }
            brace_depth += mline.matches('{').count() as isize - mline.matches('}').count() as isize;
            continue;
        }

        if brace_depth == target_depth && !stripped.is_empty() && !stripped.starts_with('@') {
            let no_ann = blank_preserving_newlines(annotation_name_re(), mline);
            for cap in method_decl_re().captures_iter(&no_ann) {
                let Some(m_name) = cap.get(1) else {
                    continue;
                };
                let name = m_name.as_str();
                if is_ignored_call(name) || name == simple_name {
                    continue;
                }
                let before = no_ann[..m_name.start()].trim();
                if before.ends_with('.')
                    || before.ends_with('=')
                    || before.ends_with("new")
                    || before.ends_with("->")
                {
                    continue;
                }
                let col_1 = no_ann[..m_name.start()].chars().count() + 1;
                methods.entry(name.to_owned()).or_insert((idx + 1, col_1));
            }
        }

        brace_depth += mline.matches('{').count() as isize - mline.matches('}').count() as isize;
        if brace_depth < target_depth {
            break;
        }
    }

    (type_loc, methods)
}

#[derive(Default)]
struct IndexInner {
    indexed_roots: Option<Vec<String>>,
    by_xml_path: HashMap<String, MyBatisMapperXml>,
    by_namespace: HashMap<String, Vec<MyBatisMapperXml>>,
    java_by_fqcn: HashMap<String, String>,
}

impl IndexInner {
    fn remove_xml(&mut self, norm_path: &str) {
        if let Some(old) = self.by_xml_path.remove(norm_path)
            && let Some(list) = self.by_namespace.get_mut(&old.namespace)
        {
            list.retain(|x| x.path != norm_path);
            if list.is_empty() {
                self.by_namespace.remove(&old.namespace);
            }
        }
    }

    fn insert_xml(&mut self, parsed: MyBatisMapperXml) {
        self.remove_xml(&parsed.path);
        let ns = parsed.namespace.clone();
        self.by_xml_path.insert(parsed.path.clone(), parsed.clone());
        self.by_namespace.entry(ns).or_default().push(parsed);
    }
}

pub struct MyBatisIndex {
    inner: RwLock<IndexInner>,
}

impl Default for MyBatisIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl MyBatisIndex {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(IndexInner::default()),
        }
    }

    pub fn invalidate_all(&self) {
        let mut inner = self.inner.write().unwrap();
        inner.indexed_roots = None;
        inner.by_xml_path.clear();
        inner.by_namespace.clear();
        inner.java_by_fqcn.clear();
    }

    pub fn update_xml_file(&self, xml_path: &str) -> Option<MyBatisMapperXml> {
        let norm = norm_path_cmp(xml_path);
        let Ok(text) = fs::read_to_string(&norm) else {
            self.inner.write().unwrap().remove_xml(&norm);
            return None;
        };
        let Some(parsed) = parse_mybatis_xml(&text, &norm) else {
            self.inner.write().unwrap().remove_xml(&norm);
            return None;
        };
        self.inner.write().unwrap().insert_xml(parsed.clone());
        Some(parsed)
    }

    pub fn ensure_indexed(&self, roots: &[String]) {
        let norm_roots: Vec<String> = roots
            .iter()
            .filter(|r| !r.is_empty())
            .map(|r| norm_path_cmp(r))
            .collect();
        {
            let inner = self.inner.read().unwrap();
            if inner.indexed_roots.as_ref() == Some(&norm_roots) {
                return;
            }
        }

        let mut scanned = Vec::new();
        for root in &norm_roots {
            walk_xml_mappers(Path::new(root), &mut scanned);
        }

        let mut inner = self.inner.write().unwrap();
        inner.by_xml_path.clear();
        inner.by_namespace.clear();
        for item in scanned {
            inner.insert_xml(item);
        }
        inner.indexed_roots = Some(norm_roots);
    }

    pub fn lookup_namespace(&self, namespace: &str, roots: &[String]) -> Vec<MyBatisMapperXml> {
        self.ensure_indexed(roots);
        let inner = self.inner.read().unwrap();
        inner.by_namespace.get(namespace).cloned().unwrap_or_default()
    }

    pub fn find_mapper_source(&self, fqcn: &str, roots: &[String]) -> Option<String> {
        if fqcn.is_empty() {
            return None;
        }
        {
            let inner = self.inner.read().unwrap();
            if let Some(cached) = inner.java_by_fqcn.get(fqcn)
                && Path::new(cached).is_file()
            {
                return Some(cached.clone());
            }
        }

        let parts: Vec<&str> = fqcn.split('.').collect();
        let simple_name = *parts.last()?;
        let pkg = if parts.len() > 1 {
            parts[..parts.len() - 1].join(".")
        } else {
            String::new()
        };
        let rel_base = parts.join("/");
        let rel_java = format!("{rel_base}.java");
        let rel_kt = format!("{rel_base}.kt");

        let prefixes = [
            "src/main/java",
            "src/main/kotlin",
            "src/test/java",
            "src/test/kotlin",
            "src",
        ];
        for root in roots {
            let root_path = Path::new(root);
            if !root_path.is_dir() {
                continue;
            }
            for pref in prefixes {
                for rel in [&rel_java, &rel_kt] {
                    let cand = root_path.join(pref).join(rel);
                    if cand.is_file() {
                        let s = norm_path_cmp(&cand.to_string_lossy());
                        self.inner
                            .write()
                            .unwrap()
                            .java_by_fqcn
                            .insert(fqcn.to_owned(), s.clone());
                        return Some(s);
                    }
                }
            }
        }

        let target_java = format!("{simple_name}.java");
        let target_kt = format!("{simple_name}.kt");
        for root in roots {
            let root_path = Path::new(root);
            if !root_path.is_dir() {
                continue;
            }
            if let Some(found) = walk_find_java(root_path, &target_java, &target_kt, &pkg) {
                let s = norm_path_cmp(&found.to_string_lossy());
                self.inner
                    .write()
                    .unwrap()
                    .java_by_fqcn
                    .insert(fqcn.to_owned(), s.clone());
                return Some(s);
            }
        }
        None
    }
}

fn should_skip_dir(name: &str) -> bool {
    name.starts_with('.') || SKIP_DIRS.contains(&name)
}

fn walk_xml_mappers(dir: &Path, out: &mut Vec<MyBatisMapperXml>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && !should_skip_dir(name)
            {
                walk_xml_mappers(&path, out);
            }
            continue;
        }
        if ft.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("xml"))
            && let Ok(text) = fs::read_to_string(&path)
            && text.contains("<mapper")
            && let Some(parsed) = parse_mybatis_xml(&text, &norm_path_cmp(&path.to_string_lossy()))
        {
            out.push(parsed);
        }
    }
}

fn walk_find_java(
    dir: &Path,
    target_java: &str,
    target_kt: &str,
    expected_pkg: &str,
) -> Option<std::path::PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return None;
    };
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && !should_skip_dir(name)
            {
                subdirs.push(path);
            }
            continue;
        }
        if ft.is_file()
            && let Some(fname) = path.file_name().and_then(|n| n.to_str())
            && (fname == target_java || fname == target_kt)
            && let Ok(text) = fs::read_to_string(&path)
            && read_package_name(&text) == expected_pkg
        {
            return Some(path);
        }
    }
    for sub in subdirs {
        if let Some(found) = walk_find_java(&sub, target_java, target_kt, expected_pkg) {
            return Some(found);
        }
    }
    None
}

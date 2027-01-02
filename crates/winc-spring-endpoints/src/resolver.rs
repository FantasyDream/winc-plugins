//! Lightweight module detector, on-demand Spring mapping constant resolver, and `.http` snippet builder.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::SystemTime;

use regex::Regex;

use crate::matcher::{EndpointRecord, normalize_url_path};

#[derive(Debug, Clone)]
pub struct EndpointDetail {
    pub module_name: String,
    pub server_port: u16,
}

impl Default for EndpointDetail {
    fn default() -> Self {
        Self {
            module_name: "workspace".to_owned(),
            server_port: 8080,
        }
    }
}

#[derive(Debug, Clone)]
struct ParsedSourceFile {
    mtime: Option<SystemTime>,
    text: String,
    has_const_mapping: bool,
    package: String,
    imports: HashMap<String, String>,
    wildcard_imports: Vec<String>,
    static_imports: HashMap<String, (String, String)>,
    static_wildcard_types: Vec<String>,
    constants: HashMap<String, String>,
}

#[derive(Debug, Clone)]
struct ModuleConfig {
    name: String,
    port: u16,
    context_path: String,
}

#[derive(Default)]
struct EnricherCache {
    files: HashMap<PathBuf, ParsedSourceFile>,
    module_configs: HashMap<PathBuf, ModuleConfig>,
    source_roots_key: Option<Vec<String>>,
    source_roots: Vec<PathBuf>,
}

pub struct SourceEnricher {
    cache: RwLock<EnricherCache>,
}

impl Default for SourceEnricher {
    fn default() -> Self {
        Self::new()
    }
}

fn package_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*package\s+([A-Za-z_][A-Za-z0-9_.]*)\s*;?").unwrap())
}

fn import_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?m)^\s*import\s+(static\s+)?([A-Za-z_][A-Za-z0-9_.*]*)\s*;?").unwrap()
    })
}

fn java_const_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?m)(?:^|[;{}])\s*(?:(?:public|protected|private|static|final)\s+)*(?:String|java\.lang\.String)\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*([^;]+);"#,
        )
        .unwrap()
    })
}

fn kt_const_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?m)\b(?:const\s+val|val)\s+([A-Za-z_][A-Za-z0-9_]*)(?:\s*:\s*String)?\s*=\s*([^\n;]+)"#,
        )
        .unwrap()
    })
}

fn mapping_ann_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"@((?:Request|Get|Post|Put|Delete|Patch)Mapping)\b").unwrap()
    })
}

fn class_decl_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b(?:class|interface|record)\s+([A-Za-z_][A-Za-z0-9_]*)\b").unwrap()
    })
}

fn prop_val_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?m)^\s*(server\.port|server\.servlet\.context-path|spring\.webflux\.base-path)\s*[:=]\s*["']?([^"'\s#]+)["']?"#,
        )
        .unwrap()
    })
}

impl SourceEnricher {
    pub fn new() -> Self {
        Self {
            cache: RwLock::new(EnricherCache::default()),
        }
    }

    pub fn invalidate_all(&self) {
        let mut c = self.cache.write().unwrap();
        c.files.clear();
        c.module_configs.clear();
        c.source_roots_key = None;
        c.source_roots.clear();
    }

    pub fn enrich_endpoints(
        &self,
        endpoints: &mut [EndpointRecord],
        roots: &[String],
    ) -> HashMap<String, EndpointDetail> {
        let mut details = HashMap::with_capacity(endpoints.len());
        for ep in endpoints.iter_mut() {
            let detail = self.enrich_one(ep, roots);
            details.insert(detail_key(ep), detail);
        }
        details
    }

    fn enrich_one(&self, ep: &mut EndpointRecord, roots: &[String]) -> EndpointDetail {
        let mod_cfg = self.module_config(&ep.file_path, roots, ep.is_external);
        let detail = EndpointDetail {
            module_name: mod_cfg.name,
            server_port: mod_cfg.port,
        };

        let path = Path::new(&ep.file_path);
        if !ep.is_external
            && let Some(parsed) = self.load_source(path)
            && parsed.has_const_mapping
        {
            let lines: Vec<&str> = parsed.text.lines().collect();
            let line_0 = ep.line.saturating_sub(1);
            if line_0 < lines.len() {
                let class_prefix =
                    self.extract_enclosing_class_prefix(&parsed, path, &lines, line_0, roots);
                let method_suffix =
                    self.extract_method_mapping_path(&parsed, path, &lines, line_0, roots);
                if let Some(resolved) =
                    merge_resolved_url(class_prefix.as_deref(), method_suffix.as_deref(), &ep.path)
                {
                    ep.path = resolved;
                }
            }
        }

        if !mod_cfg.context_path.is_empty()
            && mod_cfg.context_path != "/"
            && !ep.path.starts_with(&mod_cfg.context_path)
        {
            ep.path = join_url_paths(&mod_cfg.context_path, &ep.path);
        }

        detail
    }

    fn module_config(&self, file_path: &str, roots: &[String], is_external: bool) -> ModuleConfig {
        if is_external {
            return ModuleConfig {
                name: "External".to_owned(),
                port: 8080,
                context_path: String::new(),
            };
        }
        let p = Path::new(file_path);
        let mut cur = p.parent();
        let mut module_dir: Option<PathBuf> = None;
        for _ in 0..12 {
            let Some(dir) = cur else { break };
            if dir.join("pom.xml").is_file()
                || dir.join("build.gradle").is_file()
                || dir.join("build.gradle.kts").is_file()
            {
                module_dir = Some(dir.to_path_buf());
                break;
            }
            if roots.iter().any(|r| Path::new(r) == dir) {
                module_dir = Some(dir.to_path_buf());
                break;
            }
            cur = dir.parent();
        }
        let dir = module_dir.unwrap_or_else(|| {
            roots
                .first()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
        });

        if let Some(cfg) = self.cache.read().unwrap().module_configs.get(&dir) {
            return cfg.clone();
        }

        let name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("workspace")
            .to_owned();
        let (port, ctx) = read_spring_boot_config(&dir);
        let cfg = ModuleConfig {
            name,
            port,
            context_path: ctx,
        };
        self.cache
            .write()
            .unwrap()
            .module_configs
            .insert(dir, cfg.clone());
        cfg
    }

    fn load_source(&self, path: &Path) -> Option<ParsedSourceFile> {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !matches!(ext.to_ascii_lowercase().as_str(), "java" | "kt" | "kts") {
            return None;
        }
        let mtime = fs::metadata(path).and_then(|m| m.modified()).ok();
        if let Some(hit) = self.cache.read().unwrap().files.get(path)
            && hit.mtime == mtime
        {
            return Some(hit.clone());
        }
        let text = fs::read_to_string(path).ok()?;
        let parsed = parse_source_file(text, mtime);
        self.cache
            .write()
            .unwrap()
            .files
            .insert(path.to_path_buf(), parsed.clone());
        Some(parsed)
    }

    fn extract_enclosing_class_prefix(
        &self,
        parsed: &ParsedSourceFile,
        path: &Path,
        lines: &[&str],
        method_line_0: usize,
        roots: &[String],
    ) -> Option<String> {
        let mut idx = method_line_0;
        while idx > 0 {
            idx -= 1;
            let trimmed = lines[idx].trim();
            if class_decl_re().is_match(trimmed)
                && !trimmed.starts_with("//")
                && !trimmed.starts_with('*')
            {
                let ann_block = collect_annotations_above(lines, idx);
                return self.first_mapping_value(&ann_block, parsed, path, roots);
            }
        }
        None
    }

    fn extract_method_mapping_path(
        &self,
        parsed: &ParsedSourceFile,
        path: &Path,
        lines: &[&str],
        method_line_0: usize,
        roots: &[String],
    ) -> Option<String> {
        let mut ann_block = collect_annotations_above(lines, method_line_0);
        if let Some(l) = lines.get(method_line_0) {
            ann_block.push('\n');
            ann_block.push_str(l);
        }
        self.first_mapping_value(&ann_block, parsed, path, roots)
    }

    fn first_mapping_value(
        &self,
        ann_block: &str,
        parsed: &ParsedSourceFile,
        path: &Path,
        roots: &[String],
    ) -> Option<String> {
        for m in mapping_ann_re().find_iter(ann_block) {
            let trimmed = ann_block[m.end()..].trim_start();
            if !trimmed.starts_with('(') {
                return Some(String::new());
            }
            if let Some(args) = extract_balanced_parens(trimmed) {
                if args.trim().is_empty() {
                    return Some(String::new());
                }
                if let Some(expr) = extract_mapping_path_expr(&args) {
                    let mut visited = HashSet::new();
                    if let Some(val) = self.eval_expr(&expr, parsed, path, roots, 0, &mut visited) {
                        return Some(val);
                    }
                }
            }
        }
        None
    }

    fn eval_expr(
        &self,
        expr: &str,
        parsed: &ParsedSourceFile,
        path: &Path,
        roots: &[String],
        depth: usize,
        visited: &mut HashSet<(PathBuf, String)>,
    ) -> Option<String> {
        if depth > 8 {
            return None;
        }
        let terms = split_top_level_plus(expr.trim());
        if terms.is_empty() {
            return None;
        }
        let mut out = String::new();
        for term in terms {
            let t = unwrap_outer_parens(term.trim());
            if t.is_empty() {
                continue;
            }
            if let Some(lit) = parse_string_literal(t) {
                out.push_str(&lit);
                continue;
            }
            if let Some((owner_expr, const_name)) = t.rsplit_once('.') {
                let target_path =
                    self.resolve_type_file(owner_expr.trim(), parsed, path, roots)?;
                let target_parsed = self.load_source(&target_path)?;
                let val = self.resolve_constant_in_file(
                    const_name.trim(),
                    &target_parsed,
                    &target_path,
                    roots,
                    depth + 1,
                    visited,
                )?;
                out.push_str(&val);
                continue;
            }
            if is_ident(t) {
                if let Some(val) =
                    self.resolve_constant_in_file(t, parsed, path, roots, depth + 1, visited)
                {
                    out.push_str(&val);
                    continue;
                }
                if let Some((owner_fqcn, cname)) = parsed.static_imports.get(t)
                    && let Some(target_path) = self.resolve_fqcn_file(owner_fqcn, path, roots)
                    && let Some(target_parsed) = self.load_source(&target_path)
                    && let Some(val) = self.resolve_constant_in_file(
                        cname,
                        &target_parsed,
                        &target_path,
                        roots,
                        depth + 1,
                        visited,
                    )
                {
                    out.push_str(&val);
                    continue;
                }
                let mut found = false;
                for owner_fqcn in &parsed.static_wildcard_types {
                    if let Some(target_path) = self.resolve_fqcn_file(owner_fqcn, path, roots)
                        && let Some(target_parsed) = self.load_source(&target_path)
                        && let Some(val) = self.resolve_constant_in_file(
                            t,
                            &target_parsed,
                            &target_path,
                            roots,
                            depth + 1,
                            visited,
                        )
                    {
                        out.push_str(&val);
                        found = true;
                        break;
                    }
                }
                if found {
                    continue;
                }
            }
            return None;
        }
        Some(out)
    }

    fn resolve_constant_in_file(
        &self,
        name: &str,
        parsed: &ParsedSourceFile,
        path: &Path,
        roots: &[String],
        depth: usize,
        visited: &mut HashSet<(PathBuf, String)>,
    ) -> Option<String> {
        let raw_expr = parsed.constants.get(name)?;
        let key = (path.to_path_buf(), name.to_owned());
        if !visited.insert(key.clone()) {
            return None;
        }
        let res = self.eval_expr(raw_expr, parsed, path, roots, depth + 1, visited);
        visited.remove(&key);
        res
    }

    fn resolve_type_file(
        &self,
        type_name: &str,
        parsed: &ParsedSourceFile,
        cur_path: &Path,
        roots: &[String],
    ) -> Option<PathBuf> {
        if type_name.contains('.')
            && let Some(p) = self.resolve_fqcn_file(type_name, cur_path, roots)
        {
            return Some(p);
        }
        if let Some(fqcn) = parsed.imports.get(type_name)
            && let Some(p) = self.resolve_fqcn_file(fqcn, cur_path, roots)
        {
            return Some(p);
        }
        if !parsed.package.is_empty() {
            let same_pkg = format!("{}.{type_name}", parsed.package);
            if let Some(p) = self.resolve_fqcn_file(&same_pkg, cur_path, roots) {
                return Some(p);
            }
        }
        for pkg in &parsed.wildcard_imports {
            let cand = format!("{pkg}.{type_name}");
            if let Some(p) = self.resolve_fqcn_file(&cand, cur_path, roots) {
                return Some(p);
            }
        }
        if let Some(dir) = cur_path.parent() {
            for ext in ["java", "kt"] {
                let sibling = dir.join(format!("{type_name}.{ext}"));
                if sibling.is_file() {
                    return Some(sibling);
                }
            }
        }
        None
    }

    fn cached_source_roots(&self, roots: &[String]) -> Vec<PathBuf> {
        {
            let c = self.cache.read().unwrap();
            if c.source_roots_key.as_deref() == Some(roots) {
                return c.source_roots.clone();
            }
        }
        let mut found = Vec::new();
        for r in roots {
            let rp = Path::new(r);
            for pref in ["src/main/java", "src/main/kotlin", "src"] {
                let cand = rp.join(pref);
                if cand.is_dir() && !found.contains(&cand) {
                    found.push(cand);
                }
            }
            if let Ok(entries) = fs::read_dir(rp) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if !p.is_dir() {
                        continue;
                    }
                    for pref in ["src/main/java", "src/main/kotlin"] {
                        let cand = p.join(pref);
                        if cand.is_dir() && !found.contains(&cand) {
                            found.push(cand);
                        }
                    }
                }
            }
        }
        let mut c = self.cache.write().unwrap();
        c.source_roots_key = Some(roots.to_vec());
        c.source_roots = found.clone();
        found
    }

    fn resolve_fqcn_file(&self, fqcn: &str, cur_path: &Path, roots: &[String]) -> Option<PathBuf> {
        let rel_base = fqcn.replace('.', "/");
        let mut search_roots: Vec<PathBuf> = Vec::new();
        let mut cur = cur_path.parent();
        for _ in 0..14 {
            let Some(d) = cur else { break };
            if d.ends_with("src/main/java") || d.ends_with("src/main/kotlin") {
                search_roots.push(d.to_path_buf());
                break;
            }
            cur = d.parent();
        }
        for sr in self.cached_source_roots(roots) {
            if !search_roots.contains(&sr) {
                search_roots.push(sr);
            }
        }
        for sr in &search_roots {
            for ext in ["java", "kt"] {
                let p = sr.join(format!("{rel_base}.{ext}"));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        None
    }
}

pub fn detail_key(ep: &EndpointRecord) -> String {
    format!("{}:{}:{}:{}", ep.file_path, ep.line, ep.http_method, ep.path)
}

pub fn format_request_line(ep: &EndpointRecord, detail: &EndpointDetail) -> String {
    let method = match ep.http_method.as_str() {
        "REQUEST" | "ANY" => "GET",
        other => other,
    };
    format!("{method} http://localhost:{}{}", detail.server_port, ep.path)
}

pub fn format_http_file_content(ep: &EndpointRecord, detail: &EndpointDetail) -> String {
    let method = match ep.http_method.as_str() {
        "REQUEST" | "ANY" => "GET",
        other => other,
    };
    let req_line = format_request_line(ep, detail);
    let mut lines = vec![format!("### {method} {}", ep.path), req_line];
    if matches!(method, "POST" | "PUT" | "PATCH") {
        lines.push("Content-Type: application/json".to_owned());
        lines.push(String::new());
        lines.push("{\n}".to_owned());
    }
    lines.push(String::new());
    lines.join("\n")
}

fn file_has_non_literal_mapping(text: &str) -> bool {
    for m in mapping_ann_re().find_iter(text) {
        let trimmed = text[m.end()..].trim_start();
        if !trimmed.starts_with('(') {
            continue;
        }
        if let Some(args) = extract_balanced_parens(trimmed)
            && let Some(expr) = extract_mapping_path_expr(&args)
            && parse_string_literal(unwrap_outer_parens(expr.trim())).is_none()
        {
            return true;
        }
    }
    false
}

fn parse_source_file(text: String, mtime: Option<SystemTime>) -> ParsedSourceFile {
    let has_const_mapping = file_has_non_literal_mapping(&text);
    let package = package_re()
        .captures(&text)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_owned())
        .unwrap_or_default();

    let mut imports = HashMap::new();
    let mut wildcard_imports = Vec::new();
    let mut static_imports = HashMap::new();
    let mut static_wildcard_types = Vec::new();

    for cap in import_re().captures_iter(&text) {
        let is_static = cap.get(1).is_some();
        let target = cap.get(2).map(|m| m.as_str().trim()).unwrap_or("");
        if target.is_empty() {
            continue;
        }
        if is_static {
            if let Some(pkg) = target.strip_suffix(".*") {
                static_wildcard_types.push(pkg.to_owned());
            } else if let Some((owner, member)) = target.rsplit_once('.') {
                static_imports.insert(member.to_owned(), (owner.to_owned(), member.to_owned()));
            }
        } else if let Some(pkg) = target.strip_suffix(".*") {
            wildcard_imports.push(pkg.to_owned());
        } else if let Some((_, simple)) = target.rsplit_once('.') {
            imports.insert(simple.to_owned(), target.to_owned());
        }
    }

    let mut constants = HashMap::new();
    for cap in java_const_re().captures_iter(&text) {
        if let (Some(k), Some(v)) = (cap.get(1), cap.get(2)) {
            constants.insert(k.as_str().trim().to_owned(), v.as_str().trim().to_owned());
        }
    }
    for cap in kt_const_re().captures_iter(&text) {
        if let (Some(k), Some(v)) = (cap.get(1), cap.get(2)) {
            constants
                .entry(k.as_str().trim().to_owned())
                .or_insert_with(|| v.as_str().trim().to_owned());
        }
    }

    ParsedSourceFile {
        mtime,
        text,
        has_const_mapping,
        package,
        imports,
        wildcard_imports,
        static_imports,
        static_wildcard_types,
        constants,
    }
}

fn read_spring_boot_config(module_dir: &Path) -> (u16, String) {
    let mut port = 8080u16;
    let mut ctx = String::new();
    let res_dir = module_dir.join("src/main/resources");
    for fname in [
        "application.properties",
        "application.yml",
        "application.yaml",
        "bootstrap.yml",
        "bootstrap.properties",
    ] {
        let Ok(text) = fs::read_to_string(res_dir.join(fname)) else {
            continue;
        };
        for cap in prop_val_re().captures_iter(&text) {
            let key = cap.get(1).map(|m| m.as_str()).unwrap_or("");
            let val = cap.get(2).map(|m| m.as_str().trim()).unwrap_or("");
            if key == "server.port" {
                if let Ok(parsed) = val.parse::<u16>() {
                    port = parsed;
                }
            } else if matches!(
                key,
                "server.servlet.context-path" | "spring.webflux.base-path"
            ) && !val.is_empty()
                && !val.contains("${")
            {
                ctx = normalize_url_path(val);
            }
        }
        if fname.ends_with(".yml") || fname.ends_with(".yaml") {
            let mut in_server = false;
            let mut in_servlet = false;
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                let indent = line.len() - line.trim_start().len();
                if indent == 0 {
                    in_server = trimmed.starts_with("server:");
                    in_servlet = false;
                    continue;
                }
                if in_server && trimmed.starts_with("port:") {
                    let v = trimmed
                        .trim_start_matches("port:")
                        .trim()
                        .trim_matches(&['"', '\''][..]);
                    if let Ok(parsed) = v.parse::<u16>() {
                        port = parsed;
                    }
                } else if in_server && trimmed.starts_with("servlet:") {
                    in_servlet = true;
                } else if in_servlet && trimmed.starts_with("context-path:") {
                    let v = trimmed
                        .trim_start_matches("context-path:")
                        .trim()
                        .trim_matches(&['"', '\''][..]);
                    if !v.is_empty() && !v.contains("${") {
                        ctx = normalize_url_path(v);
                    }
                }
            }
        }
    }
    (port, ctx)
}

fn join_url_paths(prefix: &str, suffix: &str) -> String {
    let a = prefix.trim().trim_end_matches('/');
    let b = suffix.trim().trim_start_matches('/');
    if a.is_empty() {
        return normalize_url_path(suffix);
    }
    if b.is_empty() {
        return normalize_url_path(a);
    }
    normalize_url_path(&format!("{a}/{b}"))
}

fn merge_resolved_url(
    class_prefix: Option<&str>,
    method_suffix: Option<&str>,
    lsp_path: &str,
) -> Option<String> {
    match (class_prefix, method_suffix) {
        (Some(cp), Some(ms)) => Some(join_url_paths(cp, ms)),
        (Some(cp), None) => {
            if lsp_path.starts_with(cp) {
                Some(lsp_path.to_owned())
            } else {
                Some(join_url_paths(cp, lsp_path))
            }
        }
        (None, Some(ms)) => (!ms.is_empty()).then(|| normalize_url_path(ms)),
        (None, None) => None,
    }
}

fn collect_annotations_above(lines: &[&str], target_line_0: usize) -> String {
    let start = target_line_0.saturating_sub(25);
    let mut collected = Vec::new();
    let mut seen_code = false;
    let mut idx = target_line_0;
    while idx > start {
        idx -= 1;
        let t = lines[idx].trim();
        if t.is_empty() {
            if !collected.is_empty() {
                break;
            }
            continue;
        }
        if t.starts_with("/**") || t.starts_with("*/") || t.starts_with('*') || t.starts_with("//") {
            if !collected.is_empty() && !seen_code {
                break;
            }
            continue;
        }
        if t.ends_with(';') || t.ends_with('{') || t.ends_with('}') {
            break;
        }
        seen_code = true;
        collected.push(lines[idx]);
    }
    collected.reverse();
    collected.join("\n")
}

fn extract_balanced_parens(s: &str) -> Option<String> {
    let mut chars = s.char_indices();
    let (_, first) = chars.next()?;
    if first != '(' {
        return None;
    }
    let mut depth = 1usize;
    let mut in_str: Option<char> = None;
    let mut escape = false;
    for (idx, ch) in chars {
        if let Some(q) = in_str {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == q {
                in_str = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_str = Some(ch),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(s[1..idx].to_owned());
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_mapping_path_expr(args: &str) -> Option<String> {
    let parts = split_top_level(args, ',');
    let mut picked: Option<&str> = None;
    for part in &parts {
        let p = part.trim();
        if !p.contains('=') {
            picked = Some(p);
            break;
        }
        if let Some((k, v)) = p.split_once('=')
            && matches!(k.trim(), "value" | "path")
        {
            picked = Some(v.trim());
            break;
        }
    }
    let raw = picked?.trim();
    if raw.starts_with('{') && raw.ends_with('}') {
        return split_top_level(&raw[1..raw.len() - 1], ',')
            .into_iter()
            .next()
            .map(|s| s.trim().to_owned());
    }
    Some(raw.to_owned())
}

fn split_top_level(input: &str, delim: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let (mut paren, mut brace, mut angle) = (0usize, 0usize, 0usize);
    let mut in_str: Option<char> = None;
    let mut escape = false;
    for (idx, ch) in input.char_indices() {
        if let Some(q) = in_str {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == q {
                in_str = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_str = Some(ch),
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '{' => brace += 1,
            '}' => brace = brace.saturating_sub(1),
            '<' => angle += 1,
            '>' => angle = angle.saturating_sub(1),
            _ if ch == delim && paren == 0 && brace == 0 && angle == 0 => {
                out.push(&input[start..idx]);
                start = idx + ch.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&input[start..]);
    out
}

fn split_top_level_plus(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut paren = 0usize;
    let mut in_str: Option<char> = None;
    let mut escape = false;
    for (idx, ch) in input.char_indices() {
        if let Some(q) = in_str {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == q {
                in_str = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_str = Some(ch),
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '+' if paren == 0 => {
                out.push(&input[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    out.push(&input[start..]);
    out
}

fn unwrap_outer_parens(mut s: &str) -> &str {
    loop {
        if s.starts_with('(')
            && s.ends_with(')')
            && extract_balanced_parens(s).is_some_and(|inner| inner.len() + 2 == s.len())
        {
            s = s[1..s.len() - 1].trim();
        } else {
            return s;
        }
    }
}

fn parse_string_literal(s: &str) -> Option<String> {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        return Some(
            s[1..s.len() - 1]
                .replace("\\\"", "\"")
                .replace("\\\\", "\\")
                .replace("\\n", "\n")
                .replace("\\t", "\t"),
        );
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return Some(s[1..s.len() - 1].to_owned());
    }
    None
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let p = std::env::temp_dir().join(format!(
                "winc_spring_res_{}_{}",
                std::process::id(),
                nanos
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn resolves_cross_class_constants_module_and_http_file() {
        let tmp = TempDir::new();
        let mod_dir = tmp.path().join("order-service");
        let pkg_const = mod_dir.join("src/main/java/com/example/common/ApiUrlConstants.java");
        let pkg_ctrl = mod_dir.join("src/main/java/com/example/web/OrderController.java");
        let app_yml = mod_dir.join("src/main/resources/application.yml");

        fs::create_dir_all(pkg_const.parent().unwrap()).unwrap();
        fs::create_dir_all(pkg_ctrl.parent().unwrap()).unwrap();
        fs::create_dir_all(app_yml.parent().unwrap()).unwrap();

        fs::write(mod_dir.join("pom.xml"), "<project/>").unwrap();
        fs::write(&app_yml, "server:\n  port: 9091\n").unwrap();
        fs::write(
            &pkg_const,
            r#"package com.example.common;
public interface ApiUrlConstants {
    String BASE = "/resource/orders";
    String ADMIN = BASE + "/admin";
}
"#,
        )
        .unwrap();
        fs::write(
            &pkg_ctrl,
            r#"package com.example.web;
import com.example.common.ApiUrlConstants;
@RestController
@RequestMapping(ApiUrlConstants.ADMIN + "/settlement")
public class OrderController {
    @PostMapping("/list")
    public String list() {
        return "";
    }
}
"#,
        )
        .unwrap();

        let mut eps = vec![EndpointRecord {
            http_method: "POST".into(),
            path: "/settlement/list".into(),
            file_path: pkg_ctrl.to_string_lossy().into_owned(),
            line: 7,
            column: 19,
            class_name: "OrderController".into(),
            is_external: false,
        }];
        let enricher = SourceEnricher::new();
        let details =
            enricher.enrich_endpoints(&mut eps, &[tmp.path().to_string_lossy().into_owned()]);
        assert_eq!(eps[0].path, "/resource/orders/admin/settlement/list");

        let detail = details.get(&detail_key(&eps[0])).unwrap();
        assert_eq!(detail.module_name, "order-service");
        assert_eq!(detail.server_port, 9091);

        let http_txt = format_http_file_content(&eps[0], detail);
        assert!(http_txt.contains("POST http://localhost:9091/resource/orders/admin/settlement/list"));
        assert!(http_txt.contains("Content-Type: application/json"));
    }
}

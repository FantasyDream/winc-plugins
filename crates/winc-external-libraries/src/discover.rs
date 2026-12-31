//! Multi-ecosystem external dependency discovery for Winc External Libraries.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::Value;
use winc_plugin_rpc::RemoteRef;

use crate::model::{LibrarySpec, cache_base_dir, find_executable, home_dir};

pub type RunResult = (i32, String, String);
pub type RunFn<'a> = &'a dyn Fn(&[&str], Option<&str>, f64) -> RunResult;

pub fn default_local_run(argv: &[&str], cwd: Option<&str>, _timeout_sec: f64) -> RunResult {
    let Some((&cmd, args)) = argv.split_first() else {
        return (-1, String::new(), "empty argv".to_owned());
    };
    let mut command = Command::new(cmd);
    command.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    match command.output() {
        Ok(out) => (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        Err(err) => (-1, String::new(), err.to_string()),
    }
}

fn canonical_or_self(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn canonical_str(p: &Path) -> String {
    canonical_or_self(p).to_string_lossy().into_owned()
}

fn java_base_env() -> HashMap<String, String> {
    let mut env_map: HashMap<String, String> = env::vars().collect();
    if env_map.get("JAVA_HOME").is_none_or(|v| v.is_empty()) {
        let sdk_java = home_dir().join(".sdkman/candidates/java/current");
        if sdk_java.is_dir() {
            env_map.insert("JAVA_HOME".to_owned(), canonical_str(&sdk_java));
        }
    }
    env_map
}

fn java_analyzer_cache_dirs() -> Vec<PathBuf> {
    let home = home_dir();
    let mut cands = vec![
        home.join("Library/Caches/java-analyzer/sources"),
        home.join(".cache/java-analyzer/sources"),
    ];
    if let Some(xdg) = env::var_os("XDG_CACHE_HOME") {
        cands.push(PathBuf::from(xdg).join("java-analyzer/sources"));
    }
    let mut out = Vec::new();
    for p in cands {
        if p.is_dir() && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

pub fn load_java_analyzer_cache() -> (HashMap<String, Vec<String>>, HashMap<String, String>) {
    let mut cache_roots: HashMap<String, Vec<String>> = HashMap::new();
    let mut sources_fallback: HashMap<String, String> = HashMap::new();

    for base in java_analyzer_cache_dirs() {
        for sub in ["src", "stubs"] {
            let root = base.join(sub);
            let Ok(entries) = fs::read_dir(&root) else {
                continue;
            };
            for entry in entries.flatten() {
                let cache_dir = entry.path();
                if !cache_dir.is_dir() {
                    continue;
                }
                let origin_file = cache_dir.join(".origin.json");
                if !origin_file.is_file() {
                    continue;
                }
                let Ok(raw) = fs::read_to_string(&origin_file) else {
                    continue;
                };
                let Ok(data) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                let Some(binary) = data.get("binary").and_then(|v| v.as_str()) else {
                    continue;
                };
                if binary.is_empty() {
                    continue;
                }
                let mut keys = vec![binary.to_owned()];
                let resolved_bin = canonical_str(Path::new(binary));
                if !keys.contains(&resolved_bin) {
                    keys.push(resolved_bin);
                }
                let mut cache_paths = vec![cache_dir.to_string_lossy().into_owned()];
                let resolved_cache = canonical_str(&cache_dir);
                if !cache_paths.contains(&resolved_cache) {
                    cache_paths.push(resolved_cache);
                }
                let sources = data.get("sources").and_then(|v| v.as_str());
                for k in keys {
                    let list = cache_roots.entry(k.clone()).or_default();
                    for cp in &cache_paths {
                        if !list.contains(cp) {
                            list.push(cp.clone());
                        }
                    }
                    if let Some(sp) = sources
                        && !sp.is_empty()
                        && Path::new(sp).is_file()
                    {
                        sources_fallback.entry(k).or_insert_with(|| sp.to_owned());
                    }
                }
            }
        }
    }
    (cache_roots, sources_fallback)
}

fn attach_java_cache(
    jar: &Path,
    cache_roots_map: &HashMap<String, Vec<String>>,
    sources_fallback: &HashMap<String, String>,
    mut sources_path: Option<String>,
    extra_keys: &[PathBuf],
) -> (Option<String>, Vec<String>) {
    let mut keys = Vec::new();
    for cand in std::iter::once(jar).chain(extra_keys.iter().map(PathBuf::as_path)) {
        let s = cand.to_string_lossy().into_owned();
        if !keys.contains(&s) {
            keys.push(s);
        }
        let r = canonical_str(cand);
        if !keys.contains(&r) {
            keys.push(r);
        }
    }
    let mut caches = Vec::new();
    for k in keys {
        if let Some(list) = cache_roots_map.get(&k) {
            for cp in list {
                if !caches.contains(cp) {
                    caches.push(cp.clone());
                }
            }
        }
        if sources_path.is_none()
            && let Some(sp) = sources_fallback.get(&k)
        {
            sources_path = Some(sp.clone());
        }
    }
    (sources_path, caches)
}

fn maven_entry(
    jar: &Path,
    cache_roots_map: &HashMap<String, Vec<String>>,
    sources_fallback: &HashMap<String, String>,
    group_name: &str,
) -> LibrarySpec {
    let parts: Vec<String> = jar
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let mut repo_coord: Option<(String, String, String)> = None;
    if parts.len() >= 5 {
        for idx in 1..=(parts.len() - 4) {
            if parts[idx] == "repository" && parts[idx - 1] == ".m2" {
                let group = parts[idx + 1..parts.len() - 3].join(".");
                let artifact = parts[parts.len() - 3].clone();
                let version = parts[parts.len() - 2].clone();
                if !group.is_empty() && !artifact.is_empty() && !version.is_empty() {
                    repo_coord = Some((group, artifact, version));
                }
                break;
            }
        }
    }

    let jar_stem = jar
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_owned();
    let (lib_id, title, detail) = if let Some((group, artifact, version)) = repo_coord {
        let base_stem = format!("{artifact}-{version}");
        if jar_stem == base_stem {
            (
                format!("maven:{group}:{artifact}:{version}"),
                format!("{group}:{artifact}"),
                version,
            )
        } else {
            let classifier = jar_stem
                .strip_prefix(&format!("{base_stem}-"))
                .unwrap_or(&jar_stem);
            (
                format!("maven:{group}:{artifact}:{version}:{classifier}"),
                format!("{group}:{artifact}:{classifier}"),
                version,
            )
        }
    } else {
        (
            format!("jar:{}", jar.display()),
            jar_stem.clone(),
            String::new(),
        )
    };

    let sources = jar.with_file_name(format!("{jar_stem}-sources.jar"));
    let mut sources_path = sources.is_file().then(|| sources.to_string_lossy().into_owned());
    if sources_path.is_none()
        && let Some(ver_dir) = jar.parent().and_then(|p| p.parent())
        && let Ok(subdirs) = fs::read_dir(ver_dir)
    {
        for sub in subdirs.flatten() {
            let cand = sub.path().join(format!("{jar_stem}-sources.jar"));
            if cand.is_file() {
                sources_path = Some(cand.to_string_lossy().into_owned());
                break;
            }
        }
    }

    let (sources_path, caches) =
        attach_java_cache(jar, cache_roots_map, sources_fallback, sources_path, &[]);
    let mut spec = LibrarySpec::new(
        lib_id,
        title,
        detail,
        group_name,
        jar.to_string_lossy().into_owned(),
    );
    spec.is_archive = true;
    spec.sources_path = sources_path;
    spec.compact_sep = ".".to_owned();
    spec.source_ext_map.insert("class".into(), "java".into());
    spec.cache_roots = caches;
    spec
}

fn xml_comment_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<!--.*?-->").unwrap())
}

fn xml_block_re(tag: &str) -> Regex {
    Regex::new(&format!(r"(?s)<{tag}\b[^>]*>(.*?)</{tag}>")).unwrap()
}

fn extract_xml_tag_text(xml: &str, tag: &str) -> Option<String> {
    let re = xml_block_re(tag);
    re.captures(xml)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_owned())
}

fn extract_pom_properties(cleaned_xml: &str) -> HashMap<String, String> {
    let mut props = HashMap::new();
    let prop_tag_re = Regex::new(r"(?s)<([A-Za-z0-9_.-]+)>([^<]*)</([A-Za-z0-9_.-]+)>").unwrap();
    if let Some(cap) = xml_block_re("properties").captures(cleaned_xml)
        && let Some(body) = cap.get(1)
    {
        for pcap in prop_tag_re.captures_iter(body.as_str()) {
            if pcap.get(1).map(|m| m.as_str()) == pcap.get(3).map(|m| m.as_str())
                && let (Some(k), Some(v)) = (pcap.get(1), pcap.get(2))
            {
                let val = v.as_str().trim();
                if !val.is_empty() {
                    props.insert(k.as_str().to_owned(), val.to_owned());
                }
            }
        }
    }
    let top_ver = extract_xml_tag_text(cleaned_xml, "version");
    if let Some(v) = top_ver
        && !v.is_empty()
    {
        props.entry("project.version".to_owned()).or_insert(v);
    }
    props
}

fn resolve_maven_props(raw: &str, props: &HashMap<String, String>) -> String {
    let mut text = raw.trim().to_owned();
    for _ in 0..3 {
        let mut changed = false;
        for (k, v) in props {
            let token = format!("${{{k}}}");
            if text.contains(&token) {
                text = text.replace(&token, v);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    text
}

fn pom_fallback_jars(pom: &Path) -> Vec<PathBuf> {
    let m2_repo = home_dir().join(".m2/repository");
    if !m2_repo.is_dir() {
        return Vec::new();
    }
    let Ok(raw) = fs::read_to_string(pom) else {
        return Vec::new();
    };
    let cleaned = xml_comment_re().replace_all(&raw, " ");
    let props = extract_pom_properties(&cleaned);
    let dep_re = xml_block_re("dependency");

    let mut jars = Vec::new();
    let mut seen = HashSet::new();
    for cap in dep_re.captures_iter(&cleaned) {
        let Some(body) = cap.get(1).map(|m| m.as_str()) else {
            continue;
        };
        let g = resolve_maven_props(
            extract_xml_tag_text(body, "groupId").as_deref().unwrap_or(""),
            &props,
        );
        let a = resolve_maven_props(
            extract_xml_tag_text(body, "artifactId").as_deref().unwrap_or(""),
            &props,
        );
        let v = resolve_maven_props(
            extract_xml_tag_text(body, "version").as_deref().unwrap_or(""),
            &props,
        );
        if g.is_empty()
            || a.is_empty()
            || v.is_empty()
            || g.contains("${")
            || a.contains("${")
            || v.contains("${")
        {
            continue;
        }
        let mut jar = m2_repo.clone();
        for part in g.split('.') {
            jar.push(part);
        }
        jar.push(&a);
        jar.push(&v);
        jar.push(format!("{a}-{v}.jar"));
        if jar.is_file() {
            let resolved = canonical_or_self(&jar);
            if seen.insert(resolved.clone()) {
                jars.push(resolved);
            }
        }
    }
    jars
}

fn env_with_jdk(env: &HashMap<String, String>, jdk_root: Option<&Path>) -> HashMap<String, String> {
    let Some(root) = jdk_root.filter(|p| p.is_dir()) else {
        return env.clone();
    };
    let mut updated = env.clone();
    updated.insert(
        "JAVA_HOME".to_owned(),
        root.to_string_lossy().into_owned(),
    );
    let bin_dir = root.join("bin");
    if bin_dir.is_dir() {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let old_path = updated.get("PATH").cloned().unwrap_or_default();
        let new_path = if old_path.is_empty() {
            bin_dir.to_string_lossy().into_owned()
        } else {
            format!("{}{sep}{old_path}", bin_dir.display())
        };
        updated.insert("PATH".to_owned(), new_path);
    }
    updated
}

fn resolve_maven_jars(
    project_root: &Path,
    env_map: &HashMap<String, String>,
    fallback_env: Option<&HashMap<String, String>>,
) -> Vec<PathBuf> {
    let pom = project_root.join("pom.xml");
    if !pom.is_file() {
        return Vec::new();
    }
    let home = home_dir();
    let wrapper = if cfg!(windows) {
        project_root.join("mvnw.cmd")
    } else {
        project_root.join("mvnw")
    };
    let mvn = find_executable(
        "mvn",
        &[
            wrapper,
            home.join(".sdkman/candidates/maven/current/bin/mvn"),
            PathBuf::from("/opt/homebrew/bin/mvn"),
            PathBuf::from("/usr/local/bin/mvn"),
        ],
    );

    let mut jars = Vec::new();
    let mut seen = HashSet::new();

    if let Some(mvn_bin) = mvn {
        let run_cp = |run_env: &HashMap<String, String>,
                      jars: &mut Vec<PathBuf>,
                      seen: &mut HashSet<PathBuf>|
         -> i32 {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let cp_file = env::temp_dir().join(format!("winc-mvn-cp-{ts}.txt"));
            let mut cmd = Command::new(&mvn_bin);
            cmd.args([
                "-f",
                &pom.to_string_lossy(),
                "-B",
                "-o",
                "-q",
                "dependency:build-classpath",
                &format!("-Dmdep.outputFile={}", cp_file.display()),
                "-Dmdep.appendOutput=true",
            ])
            .current_dir(project_root)
            .env_clear()
            .envs(run_env)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
            let rc = cmd
                .status()
                .ok()
                .and_then(|s| s.code())
                .unwrap_or(-1);
            if let Ok(raw) = fs::read_to_string(&cp_file) {
                let sep_char = if cfg!(windows) { ';' } else { ':' };
                for token in raw.split(|c: char| c == '\r' || c == '\n' || c == sep_char) {
                    let t = token.trim();
                    if t.is_empty() {
                        continue;
                    }
                    let jar = PathBuf::from(t);
                    if jar
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("jar"))
                        && jar.is_file()
                    {
                        let resolved = canonical_or_self(&jar);
                        if seen.insert(resolved.clone()) {
                            jars.push(resolved);
                        }
                    }
                }
            }
            let _ = fs::remove_file(&cp_file);
            rc
        };

        let rc = run_cp(env_map, &mut jars, &mut seen);
        if rc != 0
            && let Some(fb) = fallback_env
            && fb.get("JAVA_HOME") != env_map.get("JAVA_HOME")
        {
            let _ = run_cp(fb, &mut jars, &mut seen);
        }
    }

    if jars.is_empty() {
        let mut pom_files = vec![pom];
        if let Ok(entries) = fs::read_dir(project_root) {
            let mut subs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir() && p.join("pom.xml").is_file())
                .collect();
            subs.sort();
            for sub in subs {
                pom_files.push(sub.join("pom.xml"));
            }
        }
        for pf in pom_files {
            for jar in pom_fallback_jars(&pf) {
                if seen.insert(jar.clone()) {
                    jars.push(jar);
                }
            }
        }
    }
    jars
}

fn resolve_gradle_jars(project_root: &Path) -> Vec<PathBuf> {
    let gradle_files: Vec<PathBuf> = [
        "build.gradle",
        "build.gradle.kts",
        "gradle/libs.versions.toml",
    ]
    .iter()
    .map(|n| project_root.join(n))
    .filter(|p| p.is_file())
    .collect();
    if gradle_files.is_empty() {
        return Vec::new();
    }
    let cache_base = home_dir().join(".gradle/caches/modules-2/files-2.1");
    if !cache_base.is_dir() {
        return Vec::new();
    }

    let triple_re =
        Regex::new(r#"['"]([A-Za-z0-9_.-]+):([A-Za-z0-9_.-]+):([A-Za-z0-9_.+-]+)['"]"#).unwrap();
    let mut coords: BTreeSet<(String, String, String)> = BTreeSet::new();
    for gf in gradle_files {
        let Ok(content) = fs::read_to_string(&gf) else {
            continue;
        };
        for cap in triple_re.captures_iter(&content) {
            coords.insert((
                cap[1].to_owned(),
                cap[2].to_owned(),
                cap[3].to_owned(),
            ));
        }
    }

    let mut jars = Vec::new();
    let mut seen = HashSet::new();
    for (group, artifact, version) in coords {
        let ver_dir = cache_base.join(&group).join(&artifact).join(&version);
        let Ok(hash_dirs) = fs::read_dir(&ver_dir) else {
            continue;
        };
        for hd in hash_dirs.flatten() {
            let jar = hd.path().join(format!("{artifact}-{version}.jar"));
            if jar.is_file() {
                let resolved = canonical_or_self(&jar);
                if seen.insert(resolved.clone()) {
                    jars.push(resolved);
                }
            }
        }
    }
    jars
}

fn parse_java_major(raw: &str) -> (Option<u32>, String) {
    let text = raw.trim();
    if text.is_empty() {
        return (None, String::new());
    }
    let re1 = Regex::new(r"(?:JDK_|VERSION_)?1\.(\d+)").unwrap();
    if let Some(cap) = re1.captures(text)
        && let Ok(v) = cap[1].parse::<u32>()
    {
        return (Some(v), text.to_owned());
    }
    let re2 = Regex::new(r"(?:JDK_|VERSION_)?(\d+)").unwrap();
    if let Some(cap) = re2.captures(text)
        && let Ok(v) = cap[1].parse::<u32>()
        && (5..=99).contains(&v)
    {
        return (Some(v), text.to_owned());
    }
    (None, text.to_owned())
}

fn read_jdk_release_info(jdk_home: &Path) -> (Option<u32>, String) {
    let mut rel_file = jdk_home.join("release");
    if !rel_file.is_file()
        && jdk_home.file_name().and_then(|n| n.to_str()) == Some("jre")
        && let Some(parent) = jdk_home.parent()
    {
        rel_file = parent.join("release");
    }
    if let Ok(text) = fs::read_to_string(&rel_file) {
        for line in text.lines() {
            if let Some(after) = line.strip_prefix("JAVA_VERSION=") {
                let ver = after.trim().trim_matches(&['"', '\''][..]).to_owned();
                let (major, _) = parse_java_major(&ver);
                return (major, ver);
            }
        }
    }
    let java_bin = jdk_home.join(if cfg!(windows) {
        "bin/java.exe"
    } else {
        "bin/java"
    });
    if java_bin.is_file()
        && let Ok(out) = Command::new(java_bin)
            .args(["-XshowSettings:properties", "-version"])
            .output()
    {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        for line in combined.lines() {
            let trimmed = line.trim();
            if let Some(ver) = trimmed.strip_prefix("java.version = ") {
                let v = ver.trim().to_owned();
                let (major, _) = parse_java_major(&v);
                return (major, v);
            }
        }
    }
    (None, String::new())
}

fn normalize_jdk_root(raw: &Path) -> Option<PathBuf> {
    if !raw.is_dir() {
        return None;
    }
    let mut path = raw.to_path_buf();
    if path.file_name().and_then(|n| n.to_str()) == Some("jre")
        && let Some(parent) = path.parent()
        && (parent.join("jmods").is_dir()
            || parent.join("src.zip").is_file()
            || parent.join("release").is_file())
    {
        path = parent.to_path_buf();
    }
    let has_contents = path.join("jre/lib/rt.jar").is_file()
        || path.join("lib/rt.jar").is_file()
        || path.join("jmods").is_dir();
    has_contents.then_some(path)
}

fn pom_java_version(pom: &Path) -> Option<String> {
    let raw = fs::read_to_string(pom).ok()?;
    let cleaned = xml_comment_re().replace_all(&raw, " ");
    let props = extract_pom_properties(&cleaned);

    for key in [
        "maven.compiler.release",
        "java.version",
        "jdk.version",
        "maven.compiler.source",
        "maven.compiler.target",
    ] {
        if let Some(raw_val) = props.get(key) {
            let val = resolve_maven_props(raw_val, &props);
            if !val.is_empty() && !val.contains("${") {
                let (major, _) = parse_java_major(&val);
                if major.is_some() {
                    return Some(val);
                }
            }
        }
    }

    for cap in xml_block_re("plugin").captures_iter(&cleaned) {
        let Some(pbody) = cap.get(1).map(|m| m.as_str()) else {
            continue;
        };
        if extract_xml_tag_text(pbody, "artifactId").as_deref() != Some("maven-compiler-plugin") {
            continue;
        }
        if let Some(cfg_cap) = xml_block_re("configuration").captures(pbody)
            && let Some(cfg) = cfg_cap.get(1).map(|m| m.as_str())
        {
            for tag in ["release", "source", "target"] {
                if let Some(raw_val) = extract_xml_tag_text(cfg, tag) {
                    let val = resolve_maven_props(&raw_val, &props);
                    if !val.is_empty() && !val.contains("${") {
                        let (major, _) = parse_java_major(&val);
                        if major.is_some() {
                            return Some(val);
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn detect_project_jdk_target(project_root: &Path) -> (Option<u32>, String, Option<String>) {
    // 1. .sdkmanrc
    let sdkmanrc = project_root.join(".sdkmanrc");
    if let Ok(text) = fs::read_to_string(&sdkmanrc) {
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=')
                && k.trim() == "java"
                && !v.trim().is_empty()
            {
                let cand = v.trim().to_owned();
                let (major, _) = parse_java_major(&cand);
                return (major, cand.clone(), Some(cand));
            }
        }
    }

    // 2. .java-version / .tool-versions
    if let Ok(text) = fs::read_to_string(project_root.join(".java-version"))
        && let Some(first) = text.lines().next().map(str::trim)
    {
        let (major, raw) = parse_java_major(first);
        if major.is_some() {
            return (major, raw, None);
        }
    }
    if let Ok(text) = fs::read_to_string(project_root.join(".tool-versions")) {
        for line in text.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 2 && parts[0] == "java" {
                let (major, raw) = parse_java_major(parts[1]);
                if major.is_some() {
                    return (major, raw, None);
                }
            }
        }
    }

    // 3. pom.xml
    let pom = project_root.join("pom.xml");
    if pom.is_file() {
        if let Some(val) = pom_java_version(&pom) {
            let (major, raw) = parse_java_major(&val);
            if major.is_some() {
                return (major, raw, None);
            }
        }
        if let Ok(entries) = fs::read_dir(project_root) {
            let mut subs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir() && p.join("pom.xml").is_file())
                .collect();
            subs.sort();
            for sub in subs {
                if let Some(val) = pom_java_version(&sub.join("pom.xml")) {
                    let (major, raw) = parse_java_major(&val);
                    if major.is_some() {
                        return (major, raw, None);
                    }
                }
            }
        }
    }

    // 4. Gradle scripts
    let gradle_pats = [
        r#"JavaLanguageVersion\.of\(\s*['"]?([0-9._]+)['"]?\s*\)"#,
        r#"jvmToolchain\(\s*['"]?([0-9._]+)['"]?\s*\)"#,
        r#"(?:sourceCompatibility|targetCompatibility)\s*=?\s*(?:JavaVersion\.)?['"]?(?:VERSION_)?([0-9._]+)['"]?"#,
        r#"\bjava\s*=\s*['"]([0-9._]+)['"]"#,
    ];
    for gf_name in ["build.gradle", "build.gradle.kts", "gradle/libs.versions.toml"] {
        if let Ok(text) = fs::read_to_string(project_root.join(gf_name)) {
            for pat in gradle_pats {
                let re = Regex::new(pat).unwrap();
                if let Some(cap) = re.captures(&text) {
                    let (major, raw) = parse_java_major(&cap[1]);
                    if major.is_some() {
                        return (major, raw, None);
                    }
                }
            }
        }
    }

    // 5. .idea/misc.xml
    if let Ok(text) = fs::read_to_string(project_root.join(".idea/misc.xml")) {
        let re = Regex::new(r#"(?:project-jdk-name|languageLevel)\s*=\s*["']([^"']+)["']"#).unwrap();
        for cap in re.captures_iter(&text) {
            let (major, raw) = parse_java_major(&cap[1]);
            if major.is_some() {
                return (major, raw, None);
            }
        }
    }

    (None, String::new(), None)
}

fn collect_installed_jdks(env_map: &HashMap<String, String>) -> Vec<(PathBuf, Option<u32>, String, bool)> {
    let home = home_dir();
    let mut candidates: Vec<(PathBuf, bool)> = Vec::new();
    if let Some(jh) = env_map.get("JAVA_HOME").filter(|s| !s.is_empty()) {
        candidates.push((PathBuf::from(jh), true));
    }

    if let Some(java_bin) = find_executable(
        "java",
        &[
            home.join(".sdkman/candidates/java/current/bin/java"),
            PathBuf::from("/usr/bin/java"),
        ],
    ) && let Ok(out) = Command::new(java_bin)
        .args(["-XshowSettings:properties", "-version"])
        .env_clear()
        .envs(env_map)
        .output()
    {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        for line in combined.lines() {
            let trimmed = line.trim();
            if let Some(jh) = trimmed.strip_prefix("java.home = ") {
                candidates.push((PathBuf::from(jh.trim()), true));
                break;
            }
        }
    }

    let mut scan_dirs = Vec::new();
    let sdkman_java = home.join(".sdkman/candidates/java");
    if let Ok(entries) = fs::read_dir(&sdkman_java) {
        for e in entries.flatten() {
            if e.file_name() != "current" && e.path().is_dir() {
                scan_dirs.push(e.path());
            }
        }
    }
    for jvm_base in [
        PathBuf::from("/Library/Java/JavaVirtualMachines"),
        home.join("Library/Java/JavaVirtualMachines"),
    ] {
        if let Ok(entries) = fs::read_dir(&jvm_base) {
            for e in entries.flatten() {
                scan_dirs.push(e.path().join("Contents/Home"));
            }
        }
    }
    for hb_base in [PathBuf::from("/opt/homebrew/opt"), PathBuf::from("/usr/local/opt")] {
        if let Ok(entries) = fs::read_dir(&hb_base) {
            for e in entries.flatten() {
                if e.file_name().to_string_lossy().starts_with("openjdk") {
                    scan_dirs.push(e.path().join("libexec/openjdk.jdk/Contents/Home"));
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir("/usr/lib/jvm") {
        for e in entries.flatten() {
            if e.path().is_dir() {
                scan_dirs.push(e.path());
            }
        }
    }
    if cfg!(windows) {
        for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(pf) = env_map.get(env_key) {
                for vendor in ["Java", "Eclipse Adoptium", "Zulu", "Microsoft", "Amazon Corretto"] {
                    if let Ok(entries) = fs::read_dir(Path::new(pf).join(vendor)) {
                        for e in entries.flatten() {
                            if e.path().is_dir() {
                                scan_dirs.push(e.path());
                            }
                        }
                    }
                }
            }
        }
    }
    for d in scan_dirs {
        candidates.push((d, false));
    }

    let mut by_root: HashMap<PathBuf, (Option<u32>, String, bool)> = HashMap::new();
    for (raw_dir, is_default) in candidates {
        let Some(norm) = normalize_jdk_root(&raw_dir) else {
            continue;
        };
        let resolved = canonical_or_self(&norm);
        if let Some(existing) = by_root.get_mut(&resolved) {
            existing.2 = existing.2 || is_default;
            continue;
        }
        let (major, ver) = read_jdk_release_info(&resolved);
        by_root.insert(resolved, (major, ver, is_default));
    }

    by_root
        .into_iter()
        .map(|(root, (major, ver, def))| (root, major, ver, def))
        .collect()
}

fn version_sort_key(ver: &str) -> Vec<u32> {
    let re = Regex::new(r"\d+").unwrap();
    re.find_iter(ver)
        .filter_map(|m| m.as_str().parse::<u32>().ok())
        .collect()
}

fn select_jdk_for_project(
    project_root: &Path,
    env_map: &HashMap<String, String>,
) -> (Option<PathBuf>, String) {
    let (target_major, target_raw, sdkman_cand) = detect_project_jdk_target(project_root);
    if let Some(cand) = sdkman_cand {
        let cand_dir = home_dir().join(".sdkman/candidates/java").join(cand);
        if let Some(norm) = normalize_jdk_root(&cand_dir) {
            let resolved = canonical_or_self(&norm);
            let (_, ver) = read_jdk_release_info(&resolved);
            return (Some(resolved), ver);
        }
    }

    let installed = collect_installed_jdks(env_map);
    if installed.is_empty() {
        return (None, String::new());
    }
    if let Some(tm) = target_major {
        let mut matched: Vec<_> = installed
            .iter()
            .filter(|item| item.1 == Some(tm))
            .cloned()
            .collect();
        if !matched.is_empty() {
            matched.sort_by(|a, b| {
                let ka = (
                    !target_raw.is_empty() && a.2.contains(&target_raw),
                    a.3,
                    version_sort_key(&a.2),
                );
                let kb = (
                    !target_raw.is_empty() && b.2.contains(&target_raw),
                    b.3,
                    version_sort_key(&b.2),
                );
                kb.cmp(&ka)
            });
            return (Some(matched[0].0.clone()), matched[0].2.clone());
        }
    }

    if let Some(def) = installed.iter().find(|i| i.3) {
        return (Some(def.0.clone()), def.2.clone());
    }
    (Some(installed[0].0.clone()), installed[0].2.clone())
}

fn detect_jdk_libraries(
    jdk_root: Option<&Path>,
    java_version: &str,
    cache_roots_map: &HashMap<String, Vec<String>>,
    sources_fallback: &HashMap<String, String>,
) -> Vec<LibrarySpec> {
    let Some(root) = jdk_root.filter(|p| p.is_dir()) else {
        return Vec::new();
    };
    let src_zip = [root.join("src.zip"), root.join("lib/src.zip")]
        .into_iter()
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned());

    let bundle_id = format!("jdk:{}", root.display());
    let bundle_title = if java_version.is_empty() {
        "JDK".to_owned()
    } else {
        format!("JDK {java_version}").trim().to_owned()
    };
    let bundle_detail = root.to_string_lossy().into_owned();
    let mut out = Vec::new();

    let jre_lib = if root.join("jre/lib/rt.jar").is_file() {
        root.join("jre/lib")
    } else {
        root.join("lib")
    };
    let rt_jar = jre_lib.join("rt.jar");
    if rt_jar.is_file() {
        let mut cands = vec![
            rt_jar,
            jre_lib.join("jce.jar"),
            jre_lib.join("jsse.jar"),
            jre_lib.join("charsets.jar"),
        ];
        if let Ok(entries) = fs::read_dir(jre_lib.join("ext")) {
            let mut ext_jars: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jar"))
                .collect();
            ext_jars.sort();
            cands.extend(ext_jars);
        }
        for jar in cands {
            if !jar.is_file() {
                continue;
            }
            let name = jar
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_owned();
            let (sp, caches) = attach_java_cache(
                &jar,
                cache_roots_map,
                sources_fallback,
                src_zip.clone(),
                &[],
            );
            let mut spec = LibrarySpec::new(
                format!("jdk:{}:{name}", root.display()),
                name,
                java_version,
                "",
                jar.to_string_lossy().into_owned(),
            );
            spec.is_archive = true;
            spec.sources_path = sp;
            spec.compact_sep = ".".to_owned();
            spec.source_ext_map.insert("class".into(), "java".into());
            spec.cache_roots = caches;
            spec.bundle_id = bundle_id.clone();
            spec.bundle_title = bundle_title.clone();
            spec.bundle_detail = bundle_detail.clone();
            out.push(spec);
        }
        return out;
    }

    let jmods_dir = root.join("jmods");
    if jmods_dir.is_dir() {
        let modules_image = root.join("lib/modules");
        let extra_keys: Vec<PathBuf> = if modules_image.is_file() {
            vec![modules_image]
        } else {
            Vec::new()
        };
        if let Ok(entries) = fs::read_dir(&jmods_dir) {
            let mut jmods: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jmod"))
                .collect();
            jmods.sort_by_key(|p| {
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                (stem != "java.base", stem.to_owned())
            });
            for jmod in jmods {
                let stem = jmod
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_owned();
                let (sp, caches) = attach_java_cache(
                    &jmod,
                    cache_roots_map,
                    sources_fallback,
                    src_zip.clone(),
                    &extra_keys,
                );
                let mut spec = LibrarySpec::new(
                    format!("jdk:{}:{stem}", root.display()),
                    stem,
                    java_version,
                    "",
                    jmod.to_string_lossy().into_owned(),
                );
                spec.is_archive = true;
                spec.sources_path = sp;
                spec.compact_sep = ".".to_owned();
                spec.source_ext_map.insert("class".into(), "java".into());
                spec.cache_roots = caches;
                spec.bundle_id = bundle_id.clone();
                spec.bundle_title = bundle_title.clone();
                spec.bundle_detail = bundle_detail.clone();
                out.push(spec);
            }
        }
    }
    out
}

fn has_java_project(root: &Path) -> bool {
    for marker in [
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "settings.gradle",
        "settings.gradle.kts",
    ] {
        if root.join(marker).is_file() {
            return true;
        }
    }
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "java" | "kt" | "kts"))
            {
                return true;
            }
            if entry.file_name() == "src"
                && p.is_dir()
                && (p.join("main").is_dir() || p.join("test").is_dir())
            {
                return true;
            }
        }
    }
    false
}

pub fn discover_java(root: &Path) -> Vec<LibrarySpec> {
    if !has_java_project(root) {
        return Vec::new();
    }
    let env_map = java_base_env();
    let (cache_roots_map, sources_fallback) = load_java_analyzer_cache();
    let (jdk_root, java_ver) = select_jdk_for_project(root, &env_map);
    let mvn_env = env_with_jdk(&env_map, jdk_root.as_deref());

    let mut out = Vec::new();
    let mut seen_roots = HashSet::new();

    for spec in detect_jdk_libraries(
        jdk_root.as_deref(),
        &java_ver,
        &cache_roots_map,
        &sources_fallback,
    ) {
        if seen_roots.insert(spec.root_path.clone()) {
            out.push(spec);
        }
    }

    let mut jars = Vec::new();
    for jar in resolve_maven_jars(root, &mvn_env, Some(&env_map)) {
        let spec = maven_entry(&jar, &cache_roots_map, &sources_fallback, "");
        if seen_roots.insert(spec.root_path.clone()) {
            jars.push(spec);
        }
    }
    for jar in resolve_gradle_jars(root) {
        let spec = maven_entry(&jar, &cache_roots_map, &sources_fallback, "");
        if seen_roots.insert(spec.root_path.clone()) {
            jars.push(spec);
        }
    }
    jars.sort_by(|a, b| {
        (a.title.to_ascii_lowercase(), &a.detail)
            .cmp(&(b.title.to_ascii_lowercase(), &b.detail))
    });
    out.extend(jars);
    out
}

pub fn discover_rust(
    root: &Path,
    run_fn: RunFn<'_>,
    remote: Option<RemoteRef>,
) -> Vec<LibrarySpec> {
    if remote.is_none() && !root.join("Cargo.toml").is_file() {
        return Vec::new();
    }
    let cargo = if remote.is_some() {
        Some("cargo".to_owned())
    } else {
        find_executable("cargo", &[home_dir().join(".cargo/bin/cargo")])
    };
    let Some(cargo_bin) = cargo else {
        return Vec::new();
    };
    let root_str = root.to_string_lossy().into_owned();
    let cwd = if remote.is_some() {
        None
    } else {
        Some(root_str.as_str())
    };
    let (mut rc, mut stdout, _) = run_fn(
        &[&cargo_bin, "metadata", "--format-version", "1", "--offline"],
        cwd,
        15.0,
    );
    if rc != 0 || stdout.trim().is_empty() {
        (rc, stdout, _) = run_fn(&[&cargo_bin, "metadata", "--format-version", "1"], cwd, 20.0);
    }
    if rc != 0 || stdout.trim().is_empty() {
        return Vec::new();
    }
    let Ok(data) = serde_json::from_str::<Value>(&stdout) else {
        return Vec::new();
    };
    let members: HashSet<&str> = data
        .get("workspace_members")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Some(pkgs) = data.get("packages").and_then(|v| v.as_array()) {
        for pkg in pkgs {
            let Some(pid) = pkg.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            if members.contains(pid) {
                continue;
            }
            if pkg.get("source").is_none_or(|s| s.is_null()) {
                continue;
            }
            let Some(manifest_path) = pkg.get("manifest_path").and_then(|v| v.as_str()) else {
                continue;
            };
            let pkg_root = Path::new(manifest_path)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            if pkg_root.is_empty() {
                continue;
            }
            let name = pkg
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            let version = pkg
                .get("version")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            let lib_id = format!("cargo:{name}:{version}");
            if seen.insert(lib_id.clone()) {
                let mut spec = LibrarySpec::new(lib_id, name, version, "Cargo", pkg_root);
                spec.remote = remote.clone();
                out.push(spec);
            }
        }
    }
    out.sort_by(|a, b| {
        (a.title.to_ascii_lowercase(), &a.detail)
            .cmp(&(b.title.to_ascii_lowercase(), &b.detail))
    });
    out
}

pub fn discover_go(
    root: &Path,
    run_fn: RunFn<'_>,
    remote: Option<RemoteRef>,
) -> Vec<LibrarySpec> {
    if remote.is_none() && !root.join("go.mod").is_file() {
        return Vec::new();
    }
    let go_bin = if remote.is_some() {
        Some("go".to_owned())
    } else {
        find_executable(
            "go",
            &[
                PathBuf::from("/usr/local/go/bin/go"),
                PathBuf::from("/opt/homebrew/bin/go"),
            ],
        )
    };
    let Some(go_bin) = go_bin else {
        return Vec::new();
    };
    let root_str = root.to_string_lossy().into_owned();
    let cwd = if remote.is_some() {
        None
    } else {
        Some(root_str.as_str())
    };
    let (rc, stdout, _) = run_fn(&[&go_bin, "list", "-m", "-json", "all"], cwd, 15.0);
    if rc != 0 || stdout.trim().is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let stream = serde_json::Deserializer::from_str(&stdout).into_iter::<Value>();
    for item in stream {
        let Ok(obj) = item else { break };
        if obj.get("Main").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        let Some(mod_dir) = obj.get("Dir").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(mod_path) = obj.get("Path").and_then(|v| v.as_str()) else {
            continue;
        };
        if mod_dir.is_empty() || mod_path.is_empty() {
            continue;
        }
        if remote.is_none() && !Path::new(mod_dir).is_dir() {
            continue;
        }
        let version = obj
            .get("Version")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let lib_id = if version.is_empty() {
            format!("go:{mod_path}")
        } else {
            format!("go:{mod_path}@{version}")
        };
        if seen.insert(lib_id.clone()) {
            let mut spec = LibrarySpec::new(lib_id, mod_path, version, "Go", mod_dir);
            spec.remote = remote.clone();
            out.push(spec);
        }
    }
    out.sort_by(|a, b| {
        (a.title.to_ascii_lowercase(), &a.detail)
            .cmp(&(b.title.to_ascii_lowercase(), &b.detail))
    });
    out
}

fn read_npm_pkg(pkg_dir: &Path, fallback_name: &str) -> LibrarySpec {
    let mut name = fallback_name.to_owned();
    let mut version = String::new();
    if let Ok(raw) = fs::read_to_string(pkg_dir.join("package.json"))
        && let Ok(data) = serde_json::from_str::<Value>(&raw)
    {
        if let Some(n) = data
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            name = n.to_owned();
        }
        if let Some(v) = data
            .get("version")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            version = v.to_owned();
        }
    }
    let lib_id = if version.is_empty() {
        format!("npm:{name}")
    } else {
        format!("npm:{name}@{version}")
    };
    let mut spec = LibrarySpec::new(
        lib_id,
        name,
        version,
        "npm",
        pkg_dir.to_string_lossy().into_owned(),
    );
    if let Ok(resolved) = fs::canonicalize(pkg_dir)
        && resolved != pkg_dir
    {
        spec.cache_roots.push(resolved.to_string_lossy().into_owned());
    }
    spec
}

pub fn discover_node(root: &Path) -> Vec<LibrarySpec> {
    let mut nm_dirs = Vec::new();
    let top_nm = root.join("node_modules");
    if top_nm.is_dir() {
        nm_dirs.push(top_nm);
    } else if let Ok(entries) = fs::read_dir(root) {
        let mut subs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        subs.sort();
        for sub in subs {
            if sub.is_dir()
                && sub
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| !n.starts_with('.'))
                && sub.join("node_modules").is_dir()
            {
                nm_dirs.push(sub.join("node_modules"));
            }
        }
    }
    if nm_dirs.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for nm in nm_dirs {
        let Ok(entries) = fs::read_dir(&nm) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        for entry in children {
            if !entry.is_dir() {
                continue;
            }
            let Some(ename) = entry.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if ename.starts_with('.') {
                continue;
            }
            if ename.starts_with('@') {
                if let Ok(sc_entries) = fs::read_dir(&entry) {
                    let mut sc_list: Vec<PathBuf> = sc_entries.flatten().map(|e| e.path()).collect();
                    sc_list.sort();
                    for sc in sc_list {
                        if sc.is_dir()
                            && let Some(sname) = sc.file_name().and_then(|n| n.to_str())
                            && !sname.starts_with('.')
                        {
                            let spec = read_npm_pkg(&sc, &format!("{ename}/{sname}"));
                            if seen.insert(spec.id.clone()) {
                                out.push(spec);
                            }
                        }
                    }
                }
            } else {
                let spec = read_npm_pkg(&entry, ename);
                if seen.insert(spec.id.clone()) {
                    out.push(spec);
                }
            }
        }
    }
    out.sort_by(|a, b| {
        (a.title.to_ascii_lowercase(), &a.detail)
            .cmp(&(b.title.to_ascii_lowercase(), &b.detail))
    });
    out
}

fn has_python_project(root: &Path) -> bool {
    for m in [
        "pyproject.toml",
        "requirements.txt",
        "setup.py",
        "setup.cfg",
        "Pipfile",
        ".venv",
        "venv",
    ] {
        if root.join(m).exists() {
            return true;
        }
    }
    if let Ok(entries) = fs::read_dir(root) {
        for e in entries.flatten() {
            if e.path().is_file() && e.path().extension().and_then(|x| x.to_str()) == Some("py") {
                return true;
            }
        }
    }
    false
}

fn detect_python_executable(root: &Path) -> Option<String> {
    for venv_name in [".venv", "venv", "env", ".env"] {
        for rel in ["bin/python3", "bin/python", "Scripts/python.exe"] {
            let cand = root.join(venv_name).join(rel);
            if cand.is_file() {
                return Some(cand.to_string_lossy().into_owned());
            }
        }
    }
    for env_var in ["VIRTUAL_ENV", "CONDA_PREFIX"] {
        if let Some(env_path) = env::var_os(env_var) {
            for rel in ["bin/python3", "bin/python", "Scripts/python.exe"] {
                let cand = Path::new(&env_path).join(rel);
                if cand.is_file() {
                    return Some(cand.to_string_lossy().into_owned());
                }
            }
        }
    }
    find_executable(
        "python3",
        &[
            PathBuf::from("/opt/homebrew/bin/python3"),
            PathBuf::from("/usr/local/bin/python3"),
        ],
    )
    .or_else(|| find_executable("python", &[]))
}

fn read_dist_metadata(dist_info: &Path) -> (String, String) {
    let fallback = dist_info
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .rsplit_once('-')
        .map(|(n, _)| n.to_owned())
        .unwrap_or_default();
    let mut name = fallback;
    let mut version = String::new();
    if let Ok(text) = fs::read_to_string(dist_info.join("METADATA")) {
        for line in text.lines() {
            if line.is_empty() {
                break;
            }
            if let Some(v) = line.strip_prefix("Name: ") {
                name = v.trim().to_owned();
            } else if let Some(v) = line.strip_prefix("Version: ") {
                version = v.trim().to_owned();
            }
        }
    }
    (name, version)
}

fn resolve_python_pkg_root(site_dir: &Path, dist_info: &Path, pkg_name: &str) -> Option<PathBuf> {
    let mut cands = Vec::new();
    if let Ok(text) = fs::read_to_string(dist_info.join("top_level.txt")) {
        for line in text.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('_') {
                cands.push(trimmed.to_owned());
            }
        }
    }
    cands.push(pkg_name.replace('-', "_"));
    cands.push(pkg_name.to_owned());
    for cand in cands {
        let dir = site_dir.join(cand);
        if dir.is_dir() {
            return Some(dir);
        }
    }
    None
}

pub fn discover_python(root: &Path) -> Vec<LibrarySpec> {
    if !has_python_project(root) {
        return Vec::new();
    }
    let Some(py_bin) = detect_python_executable(root) else {
        return Vec::new();
    };
    let probe = concat!(
        "import json, site, sys, sysconfig; ",
        "paths = []; ",
        "paths.extend(site.getsitepackages() if hasattr(site, 'getsitepackages') else []); ",
        "usp = site.getusersitepackages() if hasattr(site, 'getusersitepackages') else None; ",
        "paths.append(usp) if usp else None; ",
        "print(json.dumps({'site': paths, 'stdlib': sysconfig.get_path('stdlib'), 'ver': '.'.join(map(str, sys.version_info[:3]))}))"
    );
    let root_s = root.to_string_lossy().into_owned();
    let (rc, stdout, _) = default_local_run(&[&py_bin, "-c", probe], Some(&root_s), 5.0);
    if rc != 0 || stdout.trim().is_empty() {
        return Vec::new();
    }
    let Ok(info) = serde_json::from_str::<Value>(&stdout) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Some(sites) = info.get("site").and_then(|v| v.as_array()) {
        for sp_val in sites {
            let Some(sp) = sp_val.as_str() else { continue };
            let site_dir = Path::new(sp);
            let Ok(entries) = fs::read_dir(site_dir) else {
                continue;
            };
            let mut dists: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.ends_with(".dist-info"))
                })
                .collect();
            dists.sort();
            for dist in dists {
                let (pkg_name, version) = read_dist_metadata(&dist);
                let Some(pkg_root) = resolve_python_pkg_root(site_dir, &dist, &pkg_name) else {
                    continue;
                };
                let lib_id = format!("py:{pkg_name}:{version}");
                if seen.insert(lib_id.clone()) {
                    let mut spec = LibrarySpec::new(
                        lib_id,
                        pkg_name,
                        version,
                        "Python",
                        pkg_root.to_string_lossy().into_owned(),
                    );
                    if let Ok(res) = fs::canonicalize(&pkg_root)
                        && res != pkg_root
                    {
                        spec.cache_roots.push(res.to_string_lossy().into_owned());
                    }
                    out.push(spec);
                }
            }
        }
    }

    let py_ver = info
        .get("ver")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    if let Some(stdlib) = info.get("stdlib").and_then(|v| v.as_str())
        && !stdlib.is_empty()
        && Path::new(stdlib).is_dir()
    {
        let title = if py_ver.is_empty() {
            "Python Stdlib".to_owned()
        } else {
            format!("Python {py_ver} Stdlib")
        };
        let vid = if py_ver.is_empty() { "default" } else { &py_ver };
        out.push(LibrarySpec::new(
            format!("py-stdlib:{vid}"),
            title,
            "",
            "Python Stdlib",
            stdlib,
        ));
    }

    out.sort_by(|a, b| {
        (a.group != "Python", a.title.to_ascii_lowercase(), &a.detail).cmp(&(
            b.group != "Python",
            b.title.to_ascii_lowercase(),
            &b.detail,
        ))
    });
    let _ = cache_base_dir;
    out
}

pub fn discover_all(
    roots: &[String],
    enable_java: bool,
    enable_rust: bool,
    enable_go: bool,
    enable_node: bool,
    enable_python: bool,
    remote: Option<&RemoteRef>,
    run_fn: RunFn<'_>,
) -> Vec<LibrarySpec> {
    let mut combined = Vec::new();
    let mut seen_ids = HashSet::new();

    let mut add_items = |items: Vec<LibrarySpec>| {
        for item in items {
            if seen_ids.insert(item.id.clone()) {
                combined.push(item);
            }
        }
    };

    for raw_root in roots {
        if let Some(rem) = remote {
            let rp = Path::new(raw_root);
            if enable_rust {
                add_items(discover_rust(rp, run_fn, Some(rem.clone())));
            }
            if enable_go {
                add_items(discover_go(rp, run_fn, Some(rem.clone())));
            }
            continue;
        }
        let root = Path::new(raw_root);
        if !root.is_dir() {
            continue;
        }
        if enable_java {
            add_items(discover_java(root));
        }
        if enable_rust {
            add_items(discover_rust(root, run_fn, None));
        }
        if enable_go {
            add_items(discover_go(root, run_fn, None));
        }
        if enable_node {
            add_items(discover_node(root));
        }
        if enable_python {
            add_items(discover_python(root));
        }
    }
    combined
}

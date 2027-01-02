//! URL normalization and Spring AntPathMatcher / PathPattern matching engine.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;

const HTTP_METHODS: &[&str] = &["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "TRACE"];

fn multi_slash_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"/{2,}").unwrap())
}

fn scheme_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(?:https?://|//)").unwrap())
}

fn double_star_var_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\{\*[^}]+\}$").unwrap())
}

pub fn normalize_url_path(path: &str) -> String {
    let mut raw = path.trim().to_owned();
    if raw.is_empty() {
        return "/".to_owned();
    }
    if !raw.starts_with('/') {
        raw.insert(0, '/');
    }
    raw = multi_slash_re().replace_all(&raw, "/").into_owned();
    if raw.len() > 1 && raw.ends_with('/') {
        raw = raw.trim_end_matches('/').to_owned();
        if raw.is_empty() {
            return "/".to_owned();
        }
    }
    raw
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointRecord {
    pub http_method: String,
    pub path: String,
    pub file_path: String,
    pub line: usize,
    pub column: usize,
    pub class_name: String,
    pub is_external: bool,
}

#[derive(Debug, Clone)]
pub struct ParsedQuery {
    pub raw: String,
    pub http_method: Option<String>,
    pub path: Option<String>,
    pub keyword: String,
}

#[derive(Debug, Clone)]
pub struct MatchResult {
    pub score: (u8, usize, usize, usize, String),
    pub match_label: &'static str,
    pub endpoint: EndpointRecord,
}

pub fn parse_query(raw_query: &str) -> ParsedQuery {
    let text = raw_query.trim();
    if text.is_empty() {
        return ParsedQuery {
            raw: String::new(),
            http_method: None,
            path: None,
            keyword: String::new(),
        };
    }

    let mut http_method = None;
    let mut rest = text;
    if let Some((first, tail)) = split_first_ws(text) {
        let up = first.to_ascii_uppercase();
        if HTTP_METHODS.contains(&up.as_str()) {
            http_method = Some(up);
            rest = tail.trim();
        }
    }

    if let Some(m) = scheme_re().find(rest) {
        let after_scheme = &rest[m.end()..];
        let path_start = after_scheme.find('/').unwrap_or(after_scheme.len());
        let raw_path_and_query = &after_scheme[path_start..];
        let path_only = raw_path_and_query
            .split('#')
            .next()
            .unwrap_or("")
            .split('?')
            .next()
            .unwrap_or("");
        let norm = normalize_url_path(if path_only.is_empty() { "/" } else { path_only });
        return ParsedQuery {
            raw: text.to_owned(),
            http_method,
            path: Some(norm.clone()),
            keyword: norm.to_ascii_lowercase(),
        };
    }

    let stripped = rest
        .split('#')
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("")
        .trim();
    let has_path_hint = rest.contains('/') || rest.contains('?') || http_method.is_some();
    let norm = has_path_hint.then(|| normalize_url_path(stripped));
    ParsedQuery {
        raw: text.to_owned(),
        http_method,
        path: norm,
        keyword: stripped.to_ascii_lowercase(),
    }
}

fn split_first_ws(s: &str) -> Option<(&str, &str)> {
    let mut iter = s.splitn(2, char::is_whitespace);
    let a = iter.next()?;
    let b = iter.next()?.trim_start();
    if b.is_empty() {
        None
    } else {
        Some((a, b))
    }
}

fn split_segments_borrowed(norm_path: &str) -> Vec<&str> {
    if norm_path == "/" || norm_path.is_empty() {
        return Vec::new();
    }
    norm_path.split('/').filter(|s| !s.is_empty()).collect()
}

enum SegKind {
    Exact,
    DoubleStar,
    SimpleVar,
    Var(Regex),
    RegexVar(Regex),
    Wildcard(Regex),
    Invalid,
}

fn compile_segment(pattern_seg: &str) -> SegKind {
    if pattern_seg == "**" || double_star_var_re().is_match(pattern_seg) {
        return SegKind::DoubleStar;
    }
    if !pattern_seg.contains('*') && !pattern_seg.contains('?') && !pattern_seg.contains('{') {
        return SegKind::Exact;
    }
    // Fast path: plain path variable like `{id}` without custom regex or surrounding text.
    if let Some(inner) = pattern_seg
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        && !inner.is_empty()
        && !inner.contains(['{', '}', ':', '*', '?'])
    {
        return SegKind::SimpleVar;
    }

    let chars: Vec<char> = pattern_seg.chars().collect();
    let mut i = 0;
    let n = chars.len();
    let mut regex_str = String::from("^");
    let mut var_count = 0usize;
    let mut wildcard_count = 0usize;
    let mut has_custom_regex = false;

    while i < n {
        let ch = chars[i];
        if ch == '{' {
            let mut depth = 1usize;
            let mut j = i + 1;
            while j < n && depth > 0 {
                if chars[j] == '{' {
                    depth += 1;
                } else if chars[j] == '}' {
                    depth -= 1;
                }
                j += 1;
            }
            let inner: String = chars[i + 1..j.saturating_sub(1)].iter().collect();
            var_count += 1;
            if let Some((_, custom_re)) = inner.split_once(':') {
                has_custom_regex = true;
                regex_str.push_str(&format!("(?:{custom_re})"));
            } else {
                regex_str.push_str("[^/]+");
            }
            i = j;
            continue;
        }
        if ch == '*' {
            wildcard_count += 1;
            regex_str.push_str("[^/]*");
            i += 1;
            continue;
        }
        if ch == '?' {
            wildcard_count += 1;
            regex_str.push_str("[^/]");
            i += 1;
            continue;
        }
        let mut tmp = [0u8; 4];
        let s = ch.encode_utf8(&mut tmp);
        regex_str.push_str(&regex::escape(s));
        i += 1;
    }
    regex_str.push('$');

    let Ok(re) = Regex::new(&regex_str) else {
        return SegKind::Invalid;
    };
    if wildcard_count == 0 && var_count > 0 {
        if has_custom_regex {
            SegKind::RegexVar(re)
        } else {
            SegKind::Var(re)
        }
    } else {
        SegKind::Wildcard(re)
    }
}

fn match_segments(pattern_segs: &[&str], req_segs: &[&str]) -> Option<(u8, usize, usize)> {
    let m = pattern_segs.len();
    let n = req_segs.len();
    let has_double_star = pattern_segs
        .iter()
        .any(|s| *s == "**" || double_star_var_re().is_match(s));
    if !has_double_star && m != n {
        return None;
    }
    let compiled: Vec<SegKind> = pattern_segs.iter().map(|s| compile_segment(s)).collect();
    if !has_double_star {
        // Linear O(m) fast path when no `**` wildcard is present (no HashMap/DFS overhead).
        let (mut tier, mut var_pen, mut wild_pen) = (0u8, 0usize, 0usize);
        for i in 0..m {
            let r_seg = req_segs[i];
            match &compiled[i] {
                SegKind::Exact => {
                    if pattern_segs[i] != r_seg {
                        return None;
                    }
                }
                SegKind::SimpleVar => {
                    if r_seg.is_empty() {
                        return None;
                    }
                    tier = tier.max(1);
                    var_pen += 2;
                }
                SegKind::RegexVar(re) => {
                    if !re.is_match(r_seg) {
                        return None;
                    }
                    tier = tier.max(1);
                    var_pen += 1;
                }
                SegKind::Var(re) => {
                    if !re.is_match(r_seg) {
                        return None;
                    }
                    tier = tier.max(1);
                    var_pen += 2;
                }
                SegKind::Wildcard(re) => {
                    if !re.is_match(r_seg) {
                        return None;
                    }
                    tier = tier.max(2);
                    wild_pen += 2;
                }
                SegKind::Invalid | SegKind::DoubleStar => return None,
            }
        }
        return Some((tier, var_pen, wild_pen));
    }

    let mut memo: HashMap<(usize, usize), Option<(u8, usize, usize)>> = HashMap::new();

    fn dfs(
        pi: usize,
        ri: usize,
        m: usize,
        n: usize,
        pattern_segs: &[&str],
        req_segs: &[&str],
        compiled: &[SegKind],
        memo: &mut HashMap<(usize, usize), Option<(u8, usize, usize)>>,
    ) -> Option<(u8, usize, usize)> {
        if let Some(cached) = memo.get(&(pi, ri)) {
            return *cached;
        }
        if pi == m && ri == n {
            memo.insert((pi, ri), Some((0, 0, 0)));
            return Some((0, 0, 0));
        }
        if pi == m {
            memo.insert((pi, ri), None);
            return None;
        }

        let res = match &compiled[pi] {
            SegKind::DoubleStar => {
                let mut best: Option<(u8, usize, usize)> = None;
                for take in 0..=(n - ri) {
                    if let Some(sub) = dfs(pi + 1, ri + take, m, n, pattern_segs, req_segs, compiled, memo) {
                        let cand = (sub.0.max(2), sub.1, sub.2 + 10 + take);
                        if best.is_none_or(|b| cand < b) {
                            best = Some(cand);
                        }
                    }
                }
                best
            }
            kind => {
                if ri == n {
                    None
                } else {
                    let r_seg = req_segs[ri];
                    match kind {
                        SegKind::Exact => {
                            if pattern_segs[pi] != r_seg {
                                None
                            } else {
                                dfs(pi + 1, ri + 1, m, n, pattern_segs, req_segs, compiled, memo)
                            }
                        }
                        SegKind::SimpleVar => {
                            if r_seg.is_empty() {
                                None
                            } else {
                                dfs(pi + 1, ri + 1, m, n, pattern_segs, req_segs, compiled, memo)
                                    .map(|sub| (sub.0.max(1), sub.1 + 2, sub.2))
                            }
                        }
                        SegKind::Invalid => None,
                        SegKind::RegexVar(re) => {
                            if !re.is_match(r_seg) {
                                None
                            } else {
                                dfs(pi + 1, ri + 1, m, n, pattern_segs, req_segs, compiled, memo)
                                    .map(|sub| (sub.0.max(1), sub.1 + 1, sub.2))
                            }
                        }
                        SegKind::Var(re) => {
                            if !re.is_match(r_seg) {
                                None
                            } else {
                                dfs(pi + 1, ri + 1, m, n, pattern_segs, req_segs, compiled, memo)
                                    .map(|sub| (sub.0.max(1), sub.1 + 2, sub.2))
                            }
                        }
                        SegKind::Wildcard(re) => {
                            if !re.is_match(r_seg) {
                                None
                            } else {
                                dfs(pi + 1, ri + 1, m, n, pattern_segs, req_segs, compiled, memo)
                                    .map(|sub| (sub.0.max(2), sub.1, sub.2 + 2))
                            }
                        }
                        SegKind::DoubleStar => unreachable!(),
                    }
                }
            }
        };

        memo.insert((pi, ri), res);
        res
    }

    dfs(0, 0, m, n, pattern_segs, req_segs, &compiled, &mut memo)
}

fn candidate_request_paths(req_path: &str, context_paths: &[String]) -> Vec<String> {
    let mut cands = vec![req_path.to_owned()];
    let mut seen = HashSet::new();
    seen.insert(req_path.to_owned());
    for ctx in context_paths {
        if ctx.is_empty() || ctx == "/" {
            continue;
        }
        let stripped = if req_path == ctx {
            "/".to_owned()
        } else if req_path.starts_with(&format!("{ctx}/")) {
            req_path[ctx.len()..].to_owned()
        } else {
            continue;
        };
        if seen.insert(stripped.clone()) {
            cands.push(stripped);
        }
    }
    cands
}

pub fn match_endpoints(
    raw_query: &str,
    endpoints: &[EndpointRecord],
    context_paths: &[String],
    method_filter: &str,
    limit: usize,
) -> Vec<MatchResult> {
    let parsed = parse_query(raw_query);
    let mf_upper = method_filter.trim().to_ascii_uppercase();
    let effective_method = parsed.http_method.clone().or_else(|| {
        if mf_upper.is_empty() || mf_upper == "ALL" {
            None
        } else {
            Some(mf_upper)
        }
    });

    if parsed.raw.is_empty() {
        let mut results = Vec::new();
        for ep in endpoints {
            if let Some(ref em) = effective_method
                && &ep.http_method != em
                && !matches!(ep.http_method.as_str(), "REQUEST" | "ANY")
            {
                continue;
            }
            results.push(MatchResult {
                score: (0, 0, 0, 0, ep.path.clone()),
                match_label: "",
                endpoint: ep.clone(),
            });
            if results.len() >= limit {
                break;
            }
        }
        return results;
    }

    let req_paths = parsed
        .path
        .as_deref()
        .map(|p| candidate_request_paths(p, context_paths))
        .unwrap_or_default();
    let req_cand_segs: Vec<(&str, Vec<&str>)> = req_paths
        .iter()
        .map(|p| (p.as_str(), split_segments_borrowed(p)))
        .collect();
    let ppath_lower = parsed.path.as_deref().map(|p| p.to_ascii_lowercase());

    let mut results = Vec::new();
    let mut seen_keys: HashSet<(String, usize, String, String)> = HashSet::new();

    for ep in endpoints {
        let method_penalty = if let Some(ref em) = effective_method {
            if &ep.http_method != em && !matches!(ep.http_method.as_str(), "REQUEST" | "ANY") {
                continue;
            }
            usize::from(&ep.http_method != em)
        } else {
            0
        };

        let mut best_match: Option<((u8, usize, usize, usize, String), &'static str)> = None;
        if !req_cand_segs.is_empty() {
            let ep_segs = split_segments_borrowed(&ep.path);
            for (cand_path, cand_segs) in &req_cand_segs {
                if ep.path == *cand_path {
                    best_match = Some(((0, method_penalty, 0, 0, ep.path.clone()), "exact"));
                    break;
                }
                if let Some((tier, var_pen, wild_pen)) = match_segments(&ep_segs, cand_segs) {
                    let label = match tier {
                        0 => "exact",
                        1 => "template",
                        _ => "wildcard",
                    };
                    let score = (tier, method_penalty, var_pen, wild_pen, ep.path.clone());
                    if best_match.as_ref().is_none_or(|b| score < b.0) {
                        best_match = Some((score, label));
                    }
                }
            }
        }

        if best_match.is_none() {
            let kw = &parsed.keyword;
            let path_l = ep.path.to_ascii_lowercase();
            let cls_l = ep.class_name.to_ascii_lowercase();
            if let Some(ref pp_l) = ppath_lower
                && let Some(idx) = path_l.find(pp_l)
            {
                let score = (3, method_penalty, idx, path_l.len(), ep.path.clone());
                best_match = Some((score, "contains"));
            }
            if best_match.is_none() && !kw.is_empty() {
                if let Some(idx) = path_l.find(kw) {
                    let score = (4, method_penalty, idx, path_l.len(), ep.path.clone());
                    best_match = Some((score, "contains"));
                } else if cls_l.contains(kw) {
                    let rank = usize::from(cls_l != *kw);
                    let score = (5, method_penalty, rank, ep.class_name.len(), ep.path.clone());
                    best_match = Some((score, "controller"));
                }
            }
        }

        if let Some((score, label)) = best_match {
            let key = (
                ep.file_path.clone(),
                ep.line,
                ep.http_method.clone(),
                ep.path.clone(),
            );
            if seen_keys.insert(key) {
                results.push(MatchResult {
                    score,
                    match_label: label,
                    endpoint: ep.clone(),
                });
            }
        }
    }

    results.sort_by(|a, b| a.score.cmp(&b.score));
    results.truncate(limit);
    results
}

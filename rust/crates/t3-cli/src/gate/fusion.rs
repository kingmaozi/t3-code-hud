//! Fusion Dots policy validation and strict GitHub origin repo detection.

use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

pub const DOTS_ASTRA_REVIEWER: &str =
    r#"dots/gpt-6.2-astra-max {"via":"t3-dots-relay.mjs","sentinel":"muse/muse-ember-1.1 max"}"#;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FusionContext {
    pub active: bool,
    pub repo: Option<String>,
    pub repo_class: Option<String>,
    pub can_dots_review: bool,
    pub can_dots_advisor: bool,
    pub can_dots_coding: bool,
}

#[derive(Debug, Clone)]
pub struct ValidatedPolicyRepo {
    pub canonical_repo: String,
    pub repo_class: String,
    pub allowed_lanes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ValidatedFusionPolicy {
    pub repos: HashMap<String, ValidatedPolicyRepo>,
}

fn fusion_repo_key_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$").ok())
        .as_ref()
}

fn scp_github_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^git@github\.com:([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?$").ok()
    })
    .as_ref()
}

fn seg_valid_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_.-]+$").ok())
        .as_ref()
}

fn is_valid_lane(lane: &str) -> bool {
    matches!(lane, "advisor" | "review" | "coding" | "pure-test")
}

fn is_write_lane(lane: &str) -> bool {
    matches!(lane, "coding" | "pure-test")
}

fn is_forbidden_segment(owner: &str, repo: &str) -> bool {
    owner == "."
        || owner == ".."
        || repo == "."
        || repo == ".."
        || repo.to_ascii_lowercase().ends_with(".git")
}

/// Strictly parses a GitHub remote URL into `"owner/repo"`, matching
/// `parseStrictGithubRepoUrl` in `t3-gate.mjs`.
pub fn parse_strict_github_repo_url(raw_url: &str) -> Option<String> {
    let raw = raw_url.trim();
    if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || c == '\0') {
        return None;
    }

    // SCP syntax: strictly git@github.com:owner/repo(.git)
    if let Some(caps) = scp_github_re().and_then(|re| re.captures(raw)) {
        let owner = caps.get(1)?.as_str();
        let repo = caps.get(2)?.as_str();
        if is_forbidden_segment(owner, repo) {
            return None;
        }
        return Some(format!("{owner}/{repo}"));
    }

    // Standard URL syntax: http://, https://, ssh://
    let scheme_idx = raw.find("://")?;
    let proto = raw[..scheme_idx].to_ascii_lowercase();
    if !matches!(proto.as_str(), "http" | "https" | "ssh") {
        return None;
    }
    if raw.contains('?') || raw.contains('#') {
        return None;
    }

    let after_scheme = &raw[scheme_idx + 3..];
    // Backslashes in http(s) URLs are treated as path separators by WHATWG URL;
    // reject any backslash in authority to match strict parsing.
    let slash_idx = after_scheme.find('/')?;
    let raw_auth = &after_scheme[..slash_idx];
    if raw_auth.contains('\\') {
        return None;
    }

    let at_count = raw_auth.bytes().filter(|&b| b == b'@').count();
    if at_count > 1 {
        return None;
    }
    if matches!(proto.as_str(), "http" | "https") && at_count > 0 {
        return None;
    }

    let host_port = if proto == "ssh" {
        if let Some((userinfo, rest)) = raw_auth.split_once('@') {
            let (username, password) = match userinfo.split_once(':') {
                Some((u, p)) => (u, p),
                None => (userinfo, ""),
            };
            if (!username.is_empty() && username != "git") || !password.is_empty() {
                return None;
            }
            rest
        } else {
            raw_auth
        }
    } else {
        raw_auth
    };

    let (host, port) = match host_port.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };
    if !host.eq_ignore_ascii_case("github.com") {
        return None;
    }
    if let Some(p) = port {
        // WHATWG URL strips default port for http/https (80/443) and empty port;
        // ssh is non-special so any non-empty port is preserved and rejected.
        let is_default_empty = match proto.as_str() {
            "http" => p.is_empty() || p == "80",
            "https" => p.is_empty() || p == "443",
            "ssh" => p.is_empty(),
            _ => false,
        };
        if !is_default_empty {
            return None;
        }
    }

    let pathname = &after_scheme[slash_idx..];
    if pathname.contains('\\') {
        return None;
    }
    let clean_pathname = pathname.strip_suffix('/').unwrap_or(pathname);
    let trimmed_path = clean_pathname.strip_prefix('/')?;
    let mut segs = trimmed_path.split('/');
    let owner = segs.next()?;
    let raw_repo = segs.next()?;
    if segs.next().is_some() {
        return None;
    }

    let seg_re = seg_valid_re()?;
    if !seg_re.is_match(owner) || !raw_repo.is_ascii() {
        return None;
    }
    let repo = raw_repo
        .strip_suffix(".git")
        .or_else(|| {
            raw_repo
                .len()
                .checked_sub(4)
                .filter(|&idx| raw_repo.as_bytes()[idx..].eq_ignore_ascii_case(b".git"))
                .and_then(|idx| raw_repo.get(..idx))
        })
        .unwrap_or(raw_repo);
    if !seg_re.is_match(repo) || is_forbidden_segment(owner, repo) {
        return None;
    }

    Some(format!("{owner}/{repo}"))
}

/// Resolves the strict GitHub `owner/repo` from raw `git config --get-all remote.origin.url` output.
pub fn resolve_strict_origin_from_raw(raw_out: &str) -> Option<String> {
    let mut normalized = HashSet::new();
    let mut first_parsed: Option<String> = None;

    for line in raw_out.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed = parse_strict_github_repo_url(trimmed)?;
        normalized.insert(parsed.to_lowercase());
        if first_parsed.is_none() {
            first_parsed = Some(parsed);
        }
    }

    if normalized.len() != 1 {
        return None;
    }
    first_parsed
}

fn default_policy_path() -> Option<PathBuf> {
    if let Ok(raw) = env::var("T3_DOTS_POLICY_PATH")
        && !raw.is_empty()
    {
        return Some(PathBuf::from(raw));
    }
    let home = env::var("HOME").ok()?;
    if home.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(home)
            .join(".t3")
            .join("hub")
            .join("dots-policy.json"),
    )
}

/// Loads and strictly validates `dots-policy.json` (fail-closed on any schema violation).
pub fn load_validated_fusion_policy(disable_fusion: bool) -> Option<ValidatedFusionPolicy> {
    if disable_fusion {
        return None;
    }
    let path = default_policy_path()?;
    let raw = fs::read_to_string(path).ok()?;
    parse_validated_fusion_policy(&raw)
}

pub fn parse_validated_fusion_policy(raw_json: &str) -> Option<ValidatedFusionPolicy> {
    let policy: Value = serde_json::from_str(raw_json).ok()?;
    let obj = policy.as_object()?;

    if obj.get("schema").and_then(Value::as_str) != Some("t3-dots-policy/1") {
        return None;
    }
    if obj.get("emergencyStop").and_then(Value::as_bool) != Some(false) {
        return None;
    }
    if obj.get("mode").and_then(Value::as_str) != Some("fusion") {
        return None;
    }
    if obj.get("quotaMode").and_then(Value::as_str) != Some("independent") {
        return None;
    }
    if obj.get("defaultRepoClass").and_then(Value::as_str) != Some("C") {
        return None;
    }
    let repos_obj = obj.get("repos").and_then(Value::as_object)?;
    let key_re = fusion_repo_key_re()?;

    let mut repo_map = HashMap::with_capacity(repos_obj.len());
    for (k, v) in repos_obj {
        if !key_re.is_match(k) {
            return None;
        }
        let norm_key = k.to_lowercase();
        if repo_map.contains_key(&norm_key) {
            return None;
        }
        let entry_obj = v.as_object()?;
        let class_str = entry_obj.get("class").and_then(Value::as_str)?;
        if !matches!(class_str, "A" | "B" | "C") {
            return None;
        }
        let lanes_arr = entry_obj.get("allowedLanes").and_then(Value::as_array)?;
        let mut allowed_lanes = Vec::with_capacity(lanes_arr.len());
        for lane_val in lanes_arr {
            let lane_str = lane_val.as_str()?;
            if !is_valid_lane(lane_str) {
                return None;
            }
            allowed_lanes.push(lane_str.to_owned());
        }
        if class_str == "A" && allowed_lanes.iter().any(|l| is_write_lane(l)) {
            return None;
        }
        if class_str == "C" && !allowed_lanes.is_empty() {
            return None;
        }
        repo_map.insert(
            norm_key,
            ValidatedPolicyRepo {
                canonical_repo: k.clone(),
                repo_class: class_str.to_owned(),
                allowed_lanes,
            },
        );
    }

    Some(ValidatedFusionPolicy { repos: repo_map })
}

pub fn build_fusion_context(
    policy: Option<&ValidatedFusionPolicy>,
    origin_urls_raw: &str,
) -> FusionContext {
    let Some(policy) = policy else {
        return FusionContext::default();
    };
    let Some(parsed_repo) = resolve_strict_origin_from_raw(origin_urls_raw) else {
        return FusionContext::default();
    };
    let Some(matched) = policy.repos.get(&parsed_repo.to_lowercase()) else {
        return FusionContext::default();
    };
    if !matches!(matched.repo_class.as_str(), "A" | "B") {
        return FusionContext::default();
    }

    FusionContext {
        active: true,
        repo: Some(matched.canonical_repo.clone()),
        repo_class: Some(matched.repo_class.clone()),
        can_dots_review: matched.allowed_lanes.iter().any(|l| l == "review"),
        can_dots_advisor: matched.allowed_lanes.iter().any(|l| l == "advisor"),
        can_dots_coding: matched.allowed_lanes.iter().any(|l| l == "coding"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_malformed_github_urls() {
        assert_eq!(
            parse_strict_github_repo_url("git@github.com:KingMaoZi/t3-code-hud.git"),
            Some("KingMaoZi/t3-code-hud".to_owned())
        );
        assert_eq!(
            parse_strict_github_repo_url("https://github.com/org/repo/"),
            Some("org/repo".to_owned())
        );
        assert_eq!(
            parse_strict_github_repo_url("ssh://git@github.com/org/repo.git"),
            Some("org/repo".to_owned())
        );
        assert_eq!(
            parse_strict_github_repo_url("https://user@github.com/org/repo.git"),
            None
        );
        assert_eq!(
            parse_strict_github_repo_url("ssh://evil@github.com/org/repo.git"),
            None
        );
        assert_eq!(
            parse_strict_github_repo_url("https://github.com:8443/org/repo"),
            None
        );
        assert_eq!(
            parse_strict_github_repo_url("git@github.com:org/repo.git.git"),
            None
        );
        assert_eq!(
            parse_strict_github_repo_url("https://gitlab.com/org/repo.git"),
            None
        );
        // Multi-byte UTF-8 repo names must never panic on `.git` suffix check
        assert_eq!(
            parse_strict_github_repo_url("https://github.com/org/中文仓库"),
            None
        );
        assert_eq!(
            parse_strict_github_repo_url("https://github.com/org/中文"),
            None
        );
        assert_eq!(
            parse_strict_github_repo_url("https://github.com/org/🚀repo.git"),
            None
        );
        assert_eq!(
            parse_strict_github_repo_url("https://github.com/org/repo.GIT"),
            Some("org/repo".to_owned())
        );
    }

    #[test]
    fn validates_fusion_policy_fail_closed() {
        let valid = r#"{
            "schema": "t3-dots-policy/1",
            "emergencyStop": false,
            "mode": "fusion",
            "quotaMode": "independent",
            "defaultRepoClass": "C",
            "repos": {
                "Org/RepoA": { "class": "A", "allowedLanes": ["advisor", "review"] },
                "Org/RepoB": { "class": "B", "allowedLanes": ["advisor", "review", "coding"] },
                "Org/RepoC": { "class": "C", "allowedLanes": [] }
            }
        }"#;
        let policy = parse_validated_fusion_policy(valid);
        assert!(policy.is_some());
        let ctx_a = build_fusion_context(policy.as_ref(), "https://github.com/org/repoa.git\n");
        assert!(ctx_a.active);
        assert_eq!(ctx_a.repo.as_deref(), Some("Org/RepoA"));
        assert_eq!(ctx_a.repo_class.as_deref(), Some("A"));
        assert!(ctx_a.can_dots_review);
        assert!(!ctx_a.can_dots_coding);

        let ctx_c = build_fusion_context(policy.as_ref(), "git@github.com:Org/RepoC.git\n");
        assert!(!ctx_c.active);

        // Class A with coding lane must fail closed
        let bad_a = valid.replace(
            r#""allowedLanes": ["advisor", "review"]"#,
            r#""allowedLanes": ["advisor", "coding"]"#,
        );
        assert!(parse_validated_fusion_policy(&bad_a).is_none());

        // Case-insensitive duplicate repo keys must fail closed
        let dup = r#"{
            "schema": "t3-dots-policy/1",
            "emergencyStop": false,
            "mode": "fusion",
            "quotaMode": "independent",
            "defaultRepoClass": "C",
            "repos": {
                "Org/RepoA": { "class": "A", "allowedLanes": ["review"] },
                "org/repoa": { "class": "A", "allowedLanes": ["review"] }
            }
        }"#;
        assert!(parse_validated_fusion_policy(dup).is_none());
    }
}

//! Session-local masking. Collect ranges against the original string so a
//! lower-priority replacement cannot fragment a secret before it is detected.
mod patterns;
use crate::{Error, Result};
use patterns::{luhn, patterns, regex};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io::Read,
    ops::Range,
};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Action {
    Mask,
    Block,
    Allow,
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Rule {
    Prefix { prefix: String, action: Action },
    Regex { pattern: String, action: Action },
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Word {
    pub text: String,
    pub any_case: bool,
    pub whole_word: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub block_kinds: HashSet<String>,
    pub allow_words: Vec<String>,
    pub disabled_l2: HashSet<String>,
    pub restore_l2: HashSet<String>,
    pub words: Vec<Word>,
    pub rules: Vec<Rule>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            block_kinds: HashSet::new(),
            allow_words: vec![],
            disabled_l2: HashSet::new(),
            restore_l2: HashSet::from(["BIZ_TERM".into()]),
            words: vec![],
            rules: vec![],
        }
    }
}
#[derive(Debug, PartialEq, Eq, Serialize)]
pub enum RedactionOutcome {
    Masked { text: String, kinds: Vec<String> },
    Blocked { kinds: Vec<String> },
}
struct Secret {
    token: String,
    kind: &'static str,
    hard: bool,
}
struct Hit {
    range: Range<usize>,
    kind: &'static str,
    hard: bool,
}
pub struct SessionVault {
    key: [u8; 32],
    known: HashMap<String, Secret>,
    rules: Vec<(Regex, Action, bool, &'static str)>,
    config: Config,
    builtins: &'static patterns::Patterns,
}
fn hmac(key: &[u8], value: &[u8]) -> [u8; 32] {
    let mut pad = [0u8; 64];
    if key.len() > 64 {
        pad[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        pad[..key.len()].copy_from_slice(key);
    }
    let inner = Sha256::new()
        .chain_update(pad.map(|b| b ^ 0x36))
        .chain_update(value)
        .finalize();
    Sha256::new()
        .chain_update(pad.map(|b| b ^ 0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}
pub fn strip_media_payloads(text: &str) -> String {
    let Ok(p) = patterns() else {
        return String::new();
    };
    let clean = p.media.replace_all(text, |c: &regex::Captures<'_>| {
        let head = c[0].get(..12).unwrap_or(&c[0]);
        if head.to_ascii_lowercase().starts_with("data:app") || head.starts_with("JVBER") {
            "[PDF]"
        } else {
            "[image]"
        }
    });
    p.file.replace_all(&clean, "[file:$1]").into_owned()
}
fn private(kind: &str) -> bool {
    matches!(
        kind,
        "EMAIL"
            | "PHONE"
            | "ID_CARD"
            | "BANK_CARD"
            | "PERSON_NAME"
            | "PRIVATE_IP"
            | "BIZ_TERM"
            | "CUSTOM"
    )
}
fn boundary(text: &str, r: &Range<usize>, check: fn(char) -> bool) -> bool {
    !text[..r.start].chars().next_back().is_some_and(check)
        && !text[r.end..].chars().next().is_some_and(check)
}
pub fn placeholder_kind(token: &str) -> Option<&str> {
    let inner = token.strip_prefix("{{")?.strip_suffix("}}")?;
    let (kind, hex) = inner.rsplit_once('_')?;
    if !kind.is_empty()
        && kind
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && hex.len() == 16
        && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        Some(kind)
    } else {
        None
    }
}

pub fn find_placeholders(text: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut offset = 0;
    while let Some(rel_start) = text[offset..].find("{{") {
        let start = offset + rel_start;
        let search_from = start + 2;
        if let Some(rel_end) = text[search_from..].find("}}") {
            let end = search_from + rel_end + 2;
            let candidate = &text[start..end];
            if let Some(kind) = placeholder_kind(candidate) {
                out.push((candidate, kind));
                offset = end;
                continue;
            }
        }
        offset = search_from;
    }
    out
}

impl SessionVault {
    pub fn known_token_plaintext(&self, token: &str) -> Option<&str> {
        self.known
            .iter()
            .find(|(_, s)| s.token == token)
            .map(|(raw, _)| raw.as_str())
    }
    pub fn new(config: Config) -> Result<Self> {
        let mut key = [0; 32];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut key)?;
        Self::with_key(config, key)
    }
    pub fn with_key(config: Config, key: [u8; 32]) -> Result<Self> {
        if config.rules.len() > 32 {
            return Err(Error::Rule);
        }
        let mut rules = Vec::new();
        for rule in &config.rules {
            let (re, action) = match rule {
                Rule::Prefix { prefix, action } if !prefix.is_empty() => (
                    regex(&format!(r"{}[^\s,;]*", regex::escape(prefix)))?,
                    *action,
                ),
                Rule::Regex { pattern, action } => (regex(pattern)?, *action),
                _ => return Err(Error::Rule),
            };
            if re.is_match("") {
                return Err(Error::Rule);
            }
            rules.push((re, action, false, "CUSTOM"));
        }
        for word in &config.words {
            if word.text.trim().is_empty() {
                return Err(Error::Rule);
            }
            let re = RegexBuilder::new(&regex::escape(&word.text))
                .case_insensitive(word.any_case)
                .build()
                .map_err(|_| Error::Rule)?;
            rules.push((re, Action::Mask, word.whole_word, "BIZ_TERM"));
        }
        Ok(Self {
            key,
            known: HashMap::new(),
            rules,
            config,
            builtins: patterns()?,
        })
    }
    fn remember(&mut self, raw: &str, kind: &'static str, hard: bool) {
        if self.known.get(raw).is_some_and(|s| s.hard || !hard) {
            return;
        }
        let digest = hmac(&self.key, raw.as_bytes());
        let id = u64::from_be_bytes(std::array::from_fn(|i| digest[i]));
        self.known.insert(
            raw.into(),
            Secret {
                kind,
                hard,
                token: format!("{{{{{kind}_{id:016x}}}}}"),
            },
        );
    }
    pub fn restore_for_ui(&self, text: &str) -> String {
        self.builtins
            .placeholder
            .replace_all(text, |c: &regex::Captures<'_>| {
                self.known
                    .iter()
                    .find(|(raw, s)| {
                        !s.hard
                            && s.token == c[0]
                            && self.config.restore_l2.contains(s.kind)
                            && !self
                                .known
                                .iter()
                                .any(|(k, v)| v.hard && raw.contains(k.as_str()))
                    })
                    .map_or_else(|| c[0].to_owned(), |(raw, _)| raw.to_owned())
            })
            .into_owned()
    }
    fn builtin_hits(&self, text: &str, blocked: &mut BTreeSet<String>) -> Vec<Hit> {
        let mut hits = Vec::new();
        for &(detector, ref re) in &self.builtins.detectors {
            if private(detector)
                && self.config.disabled_l2.contains(detector)
                && !self.config.block_kinds.contains(detector)
            {
                continue;
            }
            for c in re.captures_iter(text) {
                let mut kind = detector;
                let Some(m) = c.iter().skip(1).flatten().next().or_else(|| c.get(0)) else {
                    continue;
                };
                let r = m.range();
                let raw = m.as_str();
                if matches!(kind, "PRIVATE_KEY" | "ROOT_PASSWORD") {
                    blocked.insert(kind.into());
                    continue;
                }
                if matches!(kind, "PHONE" | "ID_CARD" | "BANK_CARD" | "PRIVATE_IP")
                    && !boundary(text, &r, |c| c.is_ascii_digit())
                {
                    continue;
                }
                if kind == "PHONE" && self.builtins.order.is_match(&text[..r.start]) {
                    continue;
                }
                if kind == "BANK_CARD" && !luhn(raw) {
                    continue;
                }
                if kind == "PRIVATE_IP" && raw.parse::<std::net::Ipv4Addr>().is_err() {
                    continue;
                }
                if let Some(full) = c.get(0).filter(|_| detector == "ASSIGN") {
                    let key = text[full.start()..r.start].to_ascii_lowercase();
                    if key.starts_with("password_length") || key.starts_with("password_hash") {
                        continue;
                    }
                    kind = if key.contains("pass") {
                        "PASSWORD"
                    } else if key.contains("token") {
                        "TOKEN"
                    } else if key.contains("secret") {
                        "SECRET"
                    } else {
                        "API_KEY"
                    };
                }
                hits.push(Hit {
                    range: r,
                    kind,
                    hard: !private(kind),
                });
            }
        }
        hits
    }
    pub fn redact(&mut self, input: &str) -> RedactionOutcome {
        let text = strip_media_payloads(input);
        let mut blocked = BTreeSet::new();
        let mut hits = self.builtin_hits(&text, &mut blocked);
        let mut allowed = Vec::new();
        for word in &self.config.allow_words {
            allowed.extend(text.match_indices(word).map(|(i, _)| i..i + word.len()));
        }
        for (re, action, whole, kind) in &self.rules {
            for m in re.find_iter(&text) {
                let range = m.range();
                if m.is_empty()
                    || (*whole && !boundary(&text, &range, |c| c.is_alphanumeric() || c == '_'))
                {
                    continue;
                }
                match action {
                    Action::Block => {
                        blocked.insert((*kind).into());
                    }
                    Action::Allow => allowed.push(range),
                    Action::Mask => hits.push(Hit {
                        range,
                        kind,
                        hard: false,
                    }),
                }
            }
        }
        // Register before scanning for bare repeats, even on a blocked turn.
        for hit in hits.iter().filter(|h| h.hard) {
            let raw = &text[hit.range.clone()];
            self.remember(raw, hit.kind, true);
            if hit.kind == "COOKIE" {
                for part in raw.split(';') {
                    if let Some((_, v)) = part.split_once('=') {
                        let value = v.trim().trim_matches('"');
                        if !value.is_empty() {
                            self.remember(value, "COOKIE", true);
                        }
                    }
                }
            }
        }
        for hit in &hits {
            if self.config.block_kinds.contains(hit.kind) {
                blocked.insert(hit.kind.into());
            }
        }
        if !blocked.is_empty() {
            return RedactionOutcome::Blocked {
                kinds: blocked.into_iter().collect(),
            };
        }
        for (raw, secret) in &self.known {
            for (start, _) in text.match_indices(raw) {
                let range = start..start + raw.len();
                if secret.kind == "BIZ_TERM"
                    && self
                        .config
                        .words
                        .iter()
                        .any(|w| w.whole_word && w.text.eq_ignore_ascii_case(raw))
                    && !boundary(&text, &range, |c| c.is_alphanumeric() || c == '_')
                {
                    continue;
                }
                hits.push(Hit {
                    range,
                    kind: secret.kind,
                    hard: secret.hard,
                });
            }
        }
        hits.retain(|h| {
            h.hard
                || !allowed
                    .iter()
                    .any(|a| a.start <= h.range.start && h.range.end <= a.end)
        });
        hits.sort_by_key(|h| (h.range.start, std::cmp::Reverse(h.range.end), !h.hard));
        let mut merged: Vec<Hit> = vec![];
        for h in hits {
            if let Some(prev) = merged.last_mut().filter(|p| p.range.end > h.range.start) {
                prev.range.end = prev.range.end.max(h.range.end);
                if h.hard && !prev.hard {
                    prev.kind = h.kind;
                    prev.hard = true
                }
            } else {
                merged.push(h)
            }
        }
        let mut out = String::new();
        let mut kinds = BTreeSet::new();
        let mut pos = 0;
        for hit in merged {
            out.push_str(&text[pos..hit.range.start]);
            pos = hit.range.end;
            let raw = &text[hit.range];
            self.remember(raw, hit.kind, hit.hard);
            if let Some(s) = self.known.get(raw) {
                out.push_str(&s.token);
                kinds.insert(s.kind.to_owned());
            }
        }
        out.push_str(&text[pos..]);
        RedactionOutcome::Masked {
            text: out,
            kinds: kinds.into_iter().collect(),
        }
    }
    pub(crate) fn sensitive_id(&self, id: &str) -> bool {
        let mut blocked = BTreeSet::new();
        self.builtin_hits(id, &mut blocked).iter().any(|h| h.hard)
            || !blocked.is_empty()
            || self.known.get(id).is_some_and(|v| v.hard)
    }
    pub(crate) fn clean(&mut self, text: &str) -> Result<String> {
        match self.redact(text) {
            RedactionOutcome::Masked { text, .. } => Ok(text),
            _ => Err(Error::Blocked),
        }
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn rfc4231() {
        let hex: String = super::hmac(&[0x0b; 20], b"Hi There")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            hex,
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }
}

use crate::{Config, Error, Result, Rule, SessionVault, Word};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};
use t3_core::SafePathGuard;

const MAX_SUPERVISION_ROUNDS: u8 = 20;

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Backend {
    MuseCode,
    ClaudeCode,
    Codex,
}

impl Backend {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MuseCode => "muse-code",
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }

    #[must_use]
    pub const fn cli_binary_name(self) -> &'static str {
        match self {
            Self::MuseCode => "muse",
            Self::ClaudeCode => "claude",
            Self::Codex => "codex",
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Supervision {
    pub l2_auto_send_experimental: bool,
    pub max_rounds: u8,
    pub auto_popup_on_ask: bool,
}
impl Default for Supervision {
    fn default() -> Self {
        Self {
            l2_auto_send_experimental: false,
            max_rounds: 5,
            auto_popup_on_ask: true,
        }
    }
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Redaction {
    pub secrets: bool,
    pub personal: bool,
    pub kinds: BTreeMap<String, bool>,
    pub custom_words: Vec<String>,
    pub custom_rules: Vec<Rule>,
    pub allow_words: Vec<String>,
    pub block_kinds: HashSet<String>,
}
impl Default for Redaction {
    fn default() -> Self {
        Self {
            secrets: true,
            personal: true,
            kinds: BTreeMap::new(),
            custom_words: vec![],
            custom_rules: vec![],
            allow_words: vec![],
            block_kinds: HashSet::new(),
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct AdvisorConfig {
    pub enabled: bool,
    pub auto_escalate: bool,
    pub cooldown_mins: u16,
    pub max_auto_per_thread: u8,
    pub dirty_files_threshold: u16,
    pub turns_hygiene_threshold: u16,
    pub stalled_turns_threshold: u16,
    pub project_turns_threshold: u16,
    pub project_sessions_threshold: u16,
}
impl Default for AdvisorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_escalate: true,
            cooldown_mins: 15,
            max_auto_per_thread: 20,
            dirty_files_threshold: 8,
            turns_hygiene_threshold: 10,
            stalled_turns_threshold: 6,
            project_turns_threshold: 20,
            project_sessions_threshold: 4,
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct BotSkillsSettings {
    pub enabled: bool,
    pub disabled: Vec<String>,
}
impl Default for BotSkillsSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            disabled: Vec::new(),
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub bot_skills: BotSkillsSettings,
    #[serde(default)]
    pub advisor: AdvisorConfig,
    pub backend: Backend,
    pub model_id: String,
    pub effort: String,
    pub block_api_key_fallback: bool,
    pub enforce_contributor_off: bool,
    pub timeout_secs: u64,
    pub skin: String,
    pub lively_motion: bool,
    pub muted_threads: Vec<String>,
    pub redaction: Redaction,
    pub supervision: Supervision,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            bot_skills: Default::default(),
            advisor: AdvisorConfig::default(),
            backend: Backend::MuseCode,
            model_id: "muse-ember-1.1".into(),
            effort: "max".into(),
            block_api_key_fallback: true,
            enforce_contributor_off: true,
            timeout_secs: 60,
            skin: "muse-3d".into(),
            lively_motion: true,
            muted_threads: vec![],
            redaction: Redaction::default(),
            supervision: Supervision::default(),
        }
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    pub backend: Backend,
    pub model_id: &'static str,
    pub effort: &'static str,
    pub default: bool,
}
pub fn builtin_model_presets() -> [Preset; 11] {
    use Backend::*;
    [
        (MuseCode, "muse-ember-1.1", "max"),
        (MuseCode, "muse-ember-1.0", "max"),
        (MuseCode, "muse-wonder-1.0", "max"),
        (MuseCode, "muse-spark-1.3", "max"),
        (ClaudeCode, "muse/muse-ember-1.1[1m]", "max"),
        (ClaudeCode, "claude-sonnet-5-5", "max"),
        (ClaudeCode, "claude-opus-5-5", "max"),
        (ClaudeCode, "claude-haiku-5-5", "high"),
        (Codex, "gpt-6.3-astra", "max"),
        (Codex, "gpt-6.2-astra", "max"),
        (Codex, "gpt-6.2-sol", "high"),
    ]
    .map(|(backend, model_id, effort)| Preset {
        backend,
        model_id,
        effort,
        default: model_id == "muse-ember-1.1",
    })
}
impl Settings {
    pub fn policy(&self) -> Result<Config> {
        let r = &self.redaction;
        if !r.secrets
            || r.custom_rules.len() > 32
            || r.custom_words.len() + r.allow_words.len() > 512
            || r.allow_words.iter().any(|s| s.trim().is_empty())
        {
            return Err(Error::Rule);
        }
        let disabled_l2 = [
            "EMAIL",
            "PHONE",
            "ID_CARD",
            "BANK_CARD",
            "PERSON_NAME",
            "PRIVATE_IP",
        ]
        .into_iter()
        .filter(|k| !r.personal || r.kinds.get(*k) == Some(&false))
        .map(str::to_owned)
        .collect();
        Ok(Config {
            disabled_l2,
            block_kinds: r.block_kinds.clone(),
            allow_words: r.allow_words.clone(),
            words: r
                .custom_words
                .iter()
                .map(|text| Word {
                    text: text.clone(),
                    any_case: false,
                    whole_word: false,
                })
                .collect(),
            rules: r.custom_rules.clone(),
            ..Config::default()
        })
    }
    pub fn validate(&self) -> Result<()> {
        if self
            .bot_skills
            .disabled
            .iter()
            .any(|id| !crate::prompts_v3::BOT_SKILLS.iter().any(|s| s.id == id))
        {
            return Err(Error::Invalid);
        }
        if !matches!(
            self.effort.as_str(),
            "low" | "medium" | "high" | "xhigh" | "max"
        ) || !matches!(self.skin.as_str(), "muse-3d" | "claude-pixel")
            || !(1..=90).contains(&self.timeout_secs)
            || !(1..=240).contains(&self.advisor.cooldown_mins)
            || !(1..=50).contains(&self.advisor.max_auto_per_thread)
            || !(1..=200).contains(&self.advisor.dirty_files_threshold)
            || !(4..=200).contains(&self.advisor.turns_hygiene_threshold)
            || !(3..=50).contains(&self.advisor.stalled_turns_threshold)
            || !(6..=500).contains(&self.advisor.project_turns_threshold)
            || !(2..=50).contains(&self.advisor.project_sessions_threshold)
            || !(1..=MAX_SUPERVISION_ROUNDS).contains(&self.supervision.max_rounds)
            || !builtin_model_presets()
                .iter()
                .any(|p| p.backend == self.backend && p.model_id == self.model_id)
        {
            return Err(Error::Invalid);
        }
        SessionVault::new(self.policy()?)?;
        let vault = SessionVault::new(Config::default())?;
        fn check(v: &serde_json::Value, vault: &SessionVault) -> bool {
            match v {
                serde_json::Value::String(s) => s.len() <= 4096 && !vault.sensitive_id(s),
                serde_json::Value::Array(a) => a.iter().all(|v| check(v, vault)),
                serde_json::Value::Object(o) => o
                    .iter()
                    .all(|(k, v)| !vault.sensitive_id(k) && check(v, vault)),
                _ => true,
            }
        }
        if !check(&serde_json::to_value(self)?, &vault) {
            return Err(Error::Blocked);
        }
        Ok(())
    }
    #[must_use]
    pub fn smart_default(available: &[Backend]) -> Self {
        let mut cfg = Self::default();
        if available.contains(&Backend::MuseCode) {
            return cfg;
        }
        if available.contains(&Backend::ClaudeCode) {
            cfg.backend = Backend::ClaudeCode;
            cfg.model_id = "claude-sonnet-5-5".into();
            cfg.effort = "max".into();
        } else if available.contains(&Backend::Codex) {
            cfg.backend = Backend::Codex;
            cfg.model_id = "gpt-6.3-astra".into();
            cfg.effort = "max".into();
        }
        cfg
    }

    #[must_use]
    pub fn auto_detect_backend_enabled_for(raw: Option<&str>) -> bool {
        !raw.map(str::trim).is_some_and(|v| {
            v.eq_ignore_ascii_case("0")
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("no")
        })
    }

    pub fn save(&self, hub: &Path) -> Result<()> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self)?;
        if bytes.len() > 262144 {
            return Err(Error::Invalid);
        }
        SafePathGuard::open_or_create_dir_no_follow(&hub.join("companion"))?
            .atomic_write_0600("config.json", &bytes)?;
        Ok(())
    }
    pub fn load(hub: &Path) -> Result<Self> {
        let dir = SafePathGuard::open_or_create_dir_no_follow(&hub.join("companion"))?;
        if !dir.anchor().join("config.json").try_exists()? {
            let env_raw = std::env::var("T3_COMPANION_AUTO_DETECT_BACKEND").ok();
            if !Self::auto_detect_backend_enabled_for(env_raw.as_deref()) {
                return Ok(Self::default());
            }
            let available = crate::runner::detect_available_backends();
            return Ok(Self::smart_default(&available));
        }
        let mut config: Self =
            serde_json::from_slice(&dir.read_regular_limited("config.json", 262144)?)?;
        // Older configs allowed any nonzero u8. Keep zero invalid.
        config.supervision.max_rounds = config.supervision.max_rounds.min(MAX_SUPERVISION_ROUNDS);
        config.validate()?;
        Ok(config)
    }
}

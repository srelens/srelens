use serde::{Deserialize, Serialize};
use srelens_agent::adapter::{valid_model_id, AgentKind};
use srelens_kube::toolbox::SearchPaths;
use srelens_llm::types::ProviderKind;
use srelens_llm::ProviderConfig;
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AiProvider {
    Anthropic,
    OpenAi,
    Gemini,
    OpenAiCompatible,
}

impl AiProvider {
    pub fn to_llm_kind(self) -> Option<ProviderKind> {
        match self {
            AiProvider::Anthropic => Some(ProviderKind::Anthropic),
            AiProvider::OpenAi => Some(ProviderKind::OpenAi),
            AiProvider::Gemini => Some(ProviderKind::Gemini),
            AiProvider::OpenAiCompatible => Some(ProviderKind::OpenAiCompatible),
        }
    }
}

/// All supported AI providers in order of display.
pub const ALL_PROVIDERS: [AiProvider; 4] = [
    AiProvider::Anthropic,
    AiProvider::OpenAi,
    AiProvider::Gemini,
    AiProvider::OpenAiCompatible,
];

pub fn provider_slug(kind: AiProvider) -> &'static str {
    match kind {
        AiProvider::Anthropic => "anthropic",
        AiProvider::OpenAi => "openai",
        AiProvider::Gemini => "gemini",
        AiProvider::OpenAiCompatible => "openai-compatible",
    }
}

pub fn provider_display_name(kind: AiProvider) -> &'static str {
    match kind {
        AiProvider::Anthropic => "Anthropic (Claude)",
        AiProvider::OpenAi => "OpenAI",
        AiProvider::Gemini => "Google Gemini",
        AiProvider::OpenAiCompatible => "OpenAI-Compatible / Ollama (Local)",
    }
}

pub fn default_model_for_provider(kind: AiProvider) -> &'static str {
    match kind {
        AiProvider::Anthropic => "claude-3-7-sonnet-20250219",
        AiProvider::OpenAi => "gpt-6-luna",
        AiProvider::Gemini => "gemini-2.5-flash",
        AiProvider::OpenAiCompatible => "llama3.2",
    }
}

pub fn default_base_url_for_provider(kind: AiProvider) -> &'static str {
    match kind {
        AiProvider::Anthropic => "https://api.anthropic.com",
        AiProvider::OpenAi => "https://api.openai.com/v1",
        AiProvider::Gemini => "https://generativelanguage.googleapis.com",
        AiProvider::OpenAiCompatible => "http://localhost:11434/v1",
    }
}

pub fn env_var_for_provider(kind: AiProvider) -> &'static str {
    match kind {
        AiProvider::Anthropic => "ANTHROPIC_API_KEY",
        AiProvider::OpenAi => "OPENAI_API_KEY",
        AiProvider::Gemini => "GEMINI_API_KEY",
        AiProvider::OpenAiCompatible => "OPENAI_COMPATIBLE_API_KEY",
    }
}

/// The key an agent's settings are stored under (`agentModels`).
pub fn agent_slug(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => "claude",
        AgentKind::Codex => "codex",
        AgentKind::Cursor => "cursor",
        AgentKind::Copilot => "copilot",
        AgentKind::Srelens => "srelens",
    }
}

/// Where to install a local agent from; srelens's own agent needs no install.
pub fn agent_install_url(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => "https://docs.anthropic.com/en/docs/claude-code/setup",
        AgentKind::Codex => "https://developers.openai.com/codex/cli/",
        AgentKind::Cursor => "https://docs.cursor.com/en/cli/overview",
        AgentKind::Copilot => "https://docs.github.com/copilot/how-tos/copilot-cli",
        AgentKind::Srelens => "",
    }
}

/// The installed program for a local agent, under the name this platform
/// runs (`cursor-agent.cmd` on Windows): the app's PATH first, then the usual
/// install dirs. `None` for srelens's own agent, which has no binary.
pub fn find_agent(kind: AgentKind) -> Option<PathBuf> {
    find_agent_in(kind, &SearchPaths::from_env())
}

/// [`find_agent`] in `paths`' directories only: `app_path`, then
/// `system_path`. A directory that is not absolute is skipped: it is what
/// `HOME/.srelens/bin` becomes when `HOME` is unset (usual on Windows), or an
/// empty `PATH` entry, and either would be searched in the working
/// directory, where a cloned repository could have put a `claude.cmd`.
pub fn find_agent_in(kind: AgentKind, paths: &SearchPaths) -> Option<PathBuf> {
    let program = kind.binary()?;
    let dirs: Vec<PathBuf> = [&paths.app_path, &paths.system_path]
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| dir.is_absolute())
        .collect();
    if dirs.is_empty() {
        // An empty PATH-style string is one empty, relative, entry.
        return None;
    }
    let path = std::env::join_paths(dirs).ok()?;
    srelens_kube::path_lookup::find_executable(program, path)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiSettings {
    /// Which agent the Assistant talks through; srelens's own by default.
    #[serde(default)]
    pub agent: AgentKind,
    /// One model per local agent, keyed by [`agent_slug`]; absent = Default.
    #[serde(default)]
    pub agent_models: HashMap<String, String>,
    pub default_provider: AiProvider,
    #[serde(default)]
    pub api_keys: HashMap<String, String>,
    #[serde(default)]
    pub models: HashMap<String, String>,
    #[serde(default)]
    pub base_urls: HashMap<String, String>,
    #[serde(default)]
    pub timeouts: HashMap<String, u32>,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default = "default_timeout_seconds")]
    pub timeout_seconds: u32,
    #[serde(default)]
    pub caveman_level: Option<String>,
    #[serde(default)]
    pub theme: Option<String>,
    /// The Assistant's persona (see `ai_personas`); `None` is the plain assistant.
    #[serde(default)]
    pub persona: Option<String>,
}

fn default_max_tokens() -> u32 {
    8192
}

fn default_timeout_seconds() -> u32 {
    120
}

impl Default for AiSettings {
    fn default() -> Self {
        let mut models = HashMap::new();
        let mut base_urls = HashMap::new();
        let mut timeouts = HashMap::new();
        for provider in ALL_PROVIDERS {
            let slug = provider_slug(provider).to_string();
            models.insert(
                slug.clone(),
                default_model_for_provider(provider).to_string(),
            );
            base_urls.insert(
                slug.clone(),
                default_base_url_for_provider(provider).to_string(),
            );
            timeouts.insert(slug, 120);
        }

        Self {
            agent: AgentKind::default(),
            agent_models: HashMap::new(),
            default_provider: AiProvider::Anthropic,
            api_keys: HashMap::new(),
            models,
            base_urls,
            timeouts,
            max_tokens: 8192,
            timeout_seconds: 120,
            caveman_level: None,
            theme: None,
            persona: None,
        }
    }
}

impl AiSettings {
    pub fn config_path() -> PathBuf {
        if let Ok(custom) = std::env::var("SRELENS_AI_SETTINGS_PATH") {
            if !custom.trim().is_empty() {
                return PathBuf::from(custom);
            }
        }
        if let Ok(custom_dir) = std::env::var("SRELENS_CONFIG_DIR") {
            if !custom_dir.trim().is_empty() {
                return PathBuf::from(custom_dir).join("ai_settings.json");
            }
        }
        dirs::config_dir()
            .map(|p| p.join("srelens").join("ai_settings.json"))
            .unwrap_or_else(|| PathBuf::from(".srelens-ai.json"))
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(content) = std::fs::read_to_string(&path) {
            if let Ok(settings) = Self::from_json(&content) {
                return settings;
            }
        }

        // Fallback: check desktop app's settings if present
        if let Some(data_dir) = dirs::data_dir() {
            let desktop_settings_path = data_dir
                .join("app.srelens.desktop")
                .join("llm")
                .join("settings.json");
            if let Ok(content) = std::fs::read_to_string(&desktop_settings_path) {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&content) {
                    let mut settings = Self::default();
                    if let Some(models) = val.get("models").and_then(|v| v.as_object()) {
                        for (k, v) in models {
                            if let Some(s) = v.as_str() {
                                settings.models.insert(k.clone(), s.to_string());
                            }
                        }
                    }
                    if let Some(base_urls) = val.get("baseUrls").and_then(|v| v.as_object()) {
                        for (k, v) in base_urls {
                            if let Some(s) = v.as_str() {
                                settings.base_urls.insert(k.clone(), s.to_string());
                            }
                        }
                    }
                    return settings;
                }
            }
        }

        Self::default()
    }

    /// Parse a settings file. A file from when Cursor was a provider
    /// (`"defaultProvider":"cursor"`) opens as the Cursor agent over the
    /// Anthropic provider, keeping its Cursor model and every other field. An
    /// agent this build does not know reads as the default agent. Either one
    /// would otherwise fail the parse, `load` would fall back to defaults, and
    /// the next save would drop the user's keys.
    pub fn from_json(text: &str) -> Result<AiSettings, serde_json::Error> {
        let mut value: serde_json::Value = serde_json::from_str(text)?;
        if let Some(obj) = value.as_object_mut() {
            if obj
                .get("agent")
                .is_some_and(|a| AgentKind::deserialize(a).is_err())
            {
                obj.remove("agent");
            }
            if obj.get("defaultProvider").and_then(|v| v.as_str()) == Some("cursor") {
                obj.insert("defaultProvider".into(), "anthropic".into());
                obj.entry("agent").or_insert_with(|| "cursor".into());
                // Only here, once: after the first save the file no longer says
                // "cursor", so choosing Default later is not undone.
                let legacy_model = obj
                    .get("models")
                    .and_then(|m| m.get("cursor"))
                    .and_then(|m| m.as_str())
                    .filter(|m| valid_model_id(m) && *m != "default")
                    .map(str::to_string);
                if let Some(model) = legacy_model {
                    if let Some(agent_models) = obj
                        .entry("agentModels")
                        .or_insert_with(|| serde_json::json!({}))
                        .as_object_mut()
                    {
                        agent_models.entry("cursor").or_insert(model.into());
                    }
                }
            }
        }
        serde_json::from_value(value)
    }

    /// This copy's agent, provider and model choices over the rest of
    /// `shared`: keys, endpoints, limits, theme and anything added later.
    /// Each `:mux` pane keeps its own choices but saves its whole copy.
    pub fn with_shared_from(&self, shared: &AiSettings) -> AiSettings {
        AiSettings {
            agent: self.agent,
            agent_models: self.agent_models.clone(),
            default_provider: self.default_provider,
            models: self.models.clone(),
            ..shared.clone()
        }
    }

    pub fn save(&self) -> Result<PathBuf, String> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&path, json).map_err(|e| e.to_string())?;
        Ok(path)
    }

    /// Resolve API key: explicitly stored in settings or from environment variable.
    pub fn get_api_key(&self, kind: AiProvider) -> Option<String> {
        let slug = provider_slug(kind);
        if let Some(key) = self.api_keys.get(slug).filter(|k| !k.trim().is_empty()) {
            return Some(key.clone());
        }
        // Fallback to environment variable
        let env_var = env_var_for_provider(kind);
        if let Ok(val) = std::env::var(env_var) {
            if !val.trim().is_empty() {
                return Some(val);
            }
        }
        None
    }

    /// Cursor's own key, optional (cursor-agent's login works without one):
    /// the stored `apiKeys.cursor`, else `CURSOR_API_KEY`. Blank is no key.
    pub fn get_cursor_key(&self) -> Option<String> {
        self.api_keys
            .get(agent_slug(AgentKind::Cursor))
            .filter(|k| !k.trim().is_empty())
            .cloned()
            .or_else(|| {
                std::env::var("CURSOR_API_KEY")
                    .ok()
                    .filter(|k| !k.trim().is_empty())
            })
    }

    /// The model chosen for a local agent; `None` is Default (no model flag),
    /// and so is a stored id that is not a valid model id, so a tampered file
    /// cannot put a flag on the agent's command line.
    pub fn get_agent_model(&self, kind: AgentKind) -> Option<String> {
        self.agent_models
            .get(agent_slug(kind))
            .filter(|m| valid_model_id(m))
            .cloned()
    }

    /// Store an agent's model; `None` goes back to Default.
    pub fn set_agent_model(&mut self, kind: AgentKind, model: Option<String>) {
        let slug = agent_slug(kind).to_string();
        match model {
            Some(m) => self.agent_models.insert(slug, m),
            None => self.agent_models.remove(&slug),
        };
    }

    pub fn get_model(&self, kind: AiProvider) -> String {
        let slug = provider_slug(kind);
        self.models
            .get(slug)
            .filter(|m| !m.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| default_model_for_provider(kind).to_string())
    }

    pub fn get_base_url(&self, kind: AiProvider) -> String {
        let slug = provider_slug(kind);
        self.base_urls
            .get(slug)
            .filter(|u| !u.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| default_base_url_for_provider(kind).to_string())
    }

    pub fn get_timeout_seconds(&self, kind: AiProvider) -> u32 {
        self.timeout_for(provider_slug(kind))
    }

    /// A local agent's turn timeout: its own, else the one a provider without
    /// its own gets. srelens's own agent runs under its provider's instead.
    pub fn get_agent_timeout_seconds(&self, kind: AgentKind) -> u32 {
        self.timeout_for(agent_slug(kind))
    }

    pub fn set_agent_timeout_seconds(&mut self, kind: AgentKind, seconds: u32) {
        self.timeouts.insert(agent_slug(kind).into(), seconds);
    }

    fn timeout_for(&self, slug: &str) -> u32 {
        self.timeouts
            .get(slug)
            .copied()
            .unwrap_or(if self.timeout_seconds == 0 {
                120
            } else {
                self.timeout_seconds
            })
    }

    pub fn set_timeout_seconds(&mut self, kind: AiProvider, seconds: u32) {
        let slug = provider_slug(kind).to_string();
        self.timeouts.insert(slug, seconds);
        self.timeout_seconds = seconds;
    }

    /// The Assistant's caveman level. Never set means ultra, the default;
    /// `"off"` (what turning it off stores) means off.
    pub fn get_caveman_level(&self) -> Option<crate::ai_skills::CavemanLevel> {
        match self.caveman_level.as_deref() {
            None => Some(crate::ai_skills::CavemanLevel::Ultra),
            Some(stored) => crate::ai_skills::CavemanLevel::parse(stored),
        }
    }

    /// Store the level. Off is stored as `"off"`, not left unset, so a user
    /// who turned it off is never mistaken for one who never chose and put
    /// back on the ultra default.
    pub fn set_caveman_level(&mut self, level: Option<crate::ai_skills::CavemanLevel>) {
        self.caveman_level = Some(
            level
                .map(|l| l.display_name().to_string())
                .unwrap_or_else(|| "off".to_string()),
        );
    }

    pub fn resolve_provider_config(&self, kind: AiProvider) -> Option<ProviderConfig> {
        let llm_kind = kind.to_llm_kind()?;
        let api_key = self.get_api_key(kind).unwrap_or_else(|| {
            if kind == AiProvider::OpenAiCompatible {
                "ollama".to_string()
            } else {
                String::new()
            }
        });

        if api_key.is_empty() && kind != AiProvider::OpenAiCompatible {
            return None;
        }

        Some(ProviderConfig {
            kind: llm_kind,
            api_key,
            base_url: self.get_base_url(kind),
            model: self.get_model(kind),
            max_tokens: self.max_tokens,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_settings_file_with_cursor_as_provider_opens_as_the_cursor_agent_with_nothing_lost() {
        let s = AiSettings::from_json(
            r#"{"defaultProvider":"cursor","apiKeys":{"anthropic":"sk-a","cursor":"cur-1"},
          "models":{"anthropic":"m1"},"timeouts":{"anthropic":60},"theme":"dracula","cavemanLevel":"lite"}"#,
        )
        .unwrap();
        assert_eq!(s.agent, AgentKind::Cursor);
        assert_eq!(s.default_provider, AiProvider::Anthropic);
        assert_eq!(
            s.get_api_key(AiProvider::Anthropic).as_deref(),
            Some("sk-a")
        );
        assert_eq!(s.get_cursor_key().as_deref(), Some("cur-1"));
        assert_eq!(s.get_model(AiProvider::Anthropic), "m1");
        assert_eq!(s.theme.as_deref(), Some("dracula"));
        assert_eq!(s.caveman_level.as_deref(), Some("lite"));
    }

    /// A migrated user's Cursor turns keep the timeout they ran under, and
    /// Anthropic keeps its own.
    #[test]
    fn a_migrated_cursor_user_keeps_both_timeouts() {
        let s = AiSettings::from_json(
            r#"{"defaultProvider":"cursor","timeouts":{"cursor":300,"anthropic":30}}"#,
        )
        .unwrap();
        assert_eq!(s.get_agent_timeout_seconds(AgentKind::Cursor), 300);
        assert_eq!(s.get_timeout_seconds(AiProvider::Anthropic), 30);

        let s = AiSettings::from_json(
            r#"{"defaultProvider":"cursor","timeoutSeconds":200,"timeouts":{"anthropic":30}}"#,
        )
        .unwrap();
        assert_eq!(
            s.get_agent_timeout_seconds(AgentKind::Cursor),
            200,
            "Cursor ran under the fallback"
        );
        assert_eq!(s.get_timeout_seconds(AiProvider::Anthropic), 30);
    }

    #[test]
    fn a_stored_agent_model_that_could_be_a_flag_is_treated_as_default() {
        let s = AiSettings::from_json(
            r#"{"defaultProvider":"anthropic","agentModels":{"claude":"--dangerously-skip-permissions"}}"#,
        )
        .unwrap();
        assert_eq!(s.get_agent_model(AgentKind::Claude), None);
    }

    #[test]
    fn agent_and_agent_models_survive_a_save() {
        let mut s = AiSettings::default();
        s.agent = AgentKind::Codex;
        s.set_agent_model(AgentKind::Codex, Some("gpt-5.6-sol".to_string()));
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""agent":"codex""#), "{json}");
        assert!(
            json.contains(r#""agentModels":{"codex":"gpt-5.6-sol"}"#),
            "{json}"
        );

        let back = AiSettings::from_json(&json).unwrap();
        assert_eq!(back, s);
        assert_eq!(
            back.get_agent_model(AgentKind::Codex).as_deref(),
            Some("gpt-5.6-sol")
        );

        s.set_agent_model(AgentKind::Codex, None);
        assert_eq!(s.get_agent_model(AgentKind::Codex), None, "None is Default");
        assert!(s.agent_models.is_empty());
    }

    #[test]
    fn settings_from_before_agents_default_to_srelens() {
        let s = AiSettings::from_json(r#"{"defaultProvider":"gemini"}"#).unwrap();
        assert_eq!(s.agent, AgentKind::Srelens);
        assert_eq!(s.default_provider, AiProvider::Gemini);
        assert!(s.agent_models.is_empty());
        assert_eq!(AiSettings::default().agent, AgentKind::Srelens);
    }

    #[test]
    fn a_migrated_user_keeps_their_cursor_model() {
        let s = AiSettings::from_json(
            r#"{"defaultProvider":"cursor","models":{"cursor":"claude-3.5-sonnet"}}"#,
        )
        .unwrap();
        assert_eq!(
            s.get_agent_model(AgentKind::Cursor).as_deref(),
            Some("claude-3.5-sonnet")
        );
        assert_eq!(
            s.models.get("cursor").map(String::as_str),
            Some("claude-3.5-sonnet"),
            "the legacy entry stays"
        );

        let s =
            AiSettings::from_json(r#"{"defaultProvider":"cursor","models":{"cursor":"default"}}"#)
                .unwrap();
        assert_eq!(
            s.get_agent_model(AgentKind::Cursor),
            None,
            "default is Default"
        );

        let s = AiSettings::from_json(
            r#"{"defaultProvider":"cursor","models":{"cursor":"m-legacy"},"agentModels":{"cursor":"m-chosen"}}"#,
        )
        .unwrap();
        assert_eq!(
            s.get_agent_model(AgentKind::Cursor).as_deref(),
            Some("m-chosen"),
            "an agent model already chosen wins"
        );
    }

    #[test]
    fn an_unknown_agent_reads_as_srelens_with_the_keys_kept() {
        for agent in [r#""gemini-cli""#, r#""Cursor""#, "7"] {
            let s = AiSettings::from_json(&format!(
                r#"{{"defaultProvider":"anthropic","apiKeys":{{"anthropic":"sk-a"}},"agent":{agent}}}"#
            ))
            .unwrap();
            assert_eq!(s.agent, AgentKind::Srelens, "{agent}");
            assert_eq!(
                s.api_keys.get("anthropic").map(String::as_str),
                Some("sk-a")
            );
        }
    }

    #[test]
    fn an_explicit_agent_wins_over_the_legacy_cursor_provider() {
        let s = AiSettings::from_json(r#"{"defaultProvider":"cursor","agent":"codex"}"#).unwrap();
        assert_eq!(s.agent, AgentKind::Codex);
        assert_eq!(s.default_provider, AiProvider::Anthropic);
    }

    #[test]
    fn test_default_ai_settings() {
        let s = AiSettings::default();
        assert_eq!(s.default_provider, AiProvider::Anthropic);
        assert_eq!(
            s.get_model(AiProvider::Anthropic),
            "claude-3-7-sonnet-20250219"
        );
        assert_eq!(s.get_model(AiProvider::OpenAi), "gpt-6-luna");
        assert_eq!(
            s.get_base_url(AiProvider::OpenAiCompatible),
            "http://localhost:11434/v1"
        );
        assert_eq!(s.get_timeout_seconds(AiProvider::Anthropic), 120);
        assert_eq!(
            s.get_caveman_level(),
            Some(crate::ai_skills::CavemanLevel::Ultra),
            "ultra until the user chooses"
        );
    }

    #[test]
    fn caveman_choices_survive_a_save_including_off() {
        let mut s = AiSettings::default();
        s.set_caveman_level(None);
        let back: AiSettings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.caveman_level.as_deref(), Some("off"));
        assert_eq!(back.get_caveman_level(), None, "off stays off");

        s.set_caveman_level(Some(crate::ai_skills::CavemanLevel::Lite));
        let back: AiSettings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(
            back.get_caveman_level(),
            Some(crate::ai_skills::CavemanLevel::Lite)
        );

        // A settings file from before the level existed: ultra.
        let mut raw = serde_json::to_value(AiSettings::default()).unwrap();
        raw.as_object_mut()
            .unwrap()
            .retain(|k, _| !k.to_lowercase().contains("caveman"));
        let old: AiSettings = serde_json::from_value(raw).unwrap();
        assert_eq!(
            old.get_caveman_level(),
            Some(crate::ai_skills::CavemanLevel::Ultra)
        );
    }

    #[test]
    fn test_serialization_round_trip() {
        let mut s = AiSettings::default();
        s.default_provider = AiProvider::Gemini;
        s.api_keys
            .insert("gemini".to_string(), "g-test-12345".to_string());
        s.models
            .insert("gemini".to_string(), "gemini-2.5-pro".to_string());
        s.set_timeout_seconds(AiProvider::Gemini, 180);
        s.set_timeout_seconds(AiProvider::Anthropic, 60);
        s.set_caveman_level(Some(crate::ai_skills::CavemanLevel::Ultra));

        let json = serde_json::to_string(&s).unwrap();
        let deserialized: AiSettings = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.default_provider, AiProvider::Gemini);
        assert_eq!(
            deserialized.get_api_key(AiProvider::Gemini).as_deref(),
            Some("g-test-12345")
        );
        assert_eq!(deserialized.get_model(AiProvider::Gemini), "gemini-2.5-pro");
        assert_eq!(deserialized.get_timeout_seconds(AiProvider::Gemini), 180);
        assert_eq!(deserialized.get_timeout_seconds(AiProvider::Anthropic), 60);
        assert_eq!(deserialized.get_timeout_seconds(AiProvider::OpenAi), 120);
        assert_eq!(
            deserialized.get_caveman_level(),
            Some(crate::ai_skills::CavemanLevel::Ultra)
        );
    }
}

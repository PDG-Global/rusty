// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::permissions::PermissionMode;

/// Set restrictive (owner-only) permissions on a directory.
/// On Unix: 0o700. No-op on other platforms.
#[cfg(unix)]
pub fn set_restrictive_dir_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
pub fn set_restrictive_dir_permissions(_path: &Path) {}

/// Set restrictive (owner-only) permissions on a file.
/// On Unix: 0o600. No-op on other platforms.
#[cfg(unix)]
pub fn set_restrictive_file_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
pub fn set_restrictive_file_permissions(_path: &Path) {}

/// Write `content` to `path`, readable and writable only by the owner on
/// Unix (0600), whether the file is new or already exists with looser
/// permissions. Existing files are tightened before anything is written, so
/// new content (which may hold API keys) never sits in a file others can
/// read. Creates parent directories via `ensure_restricted_dir`.
pub fn atomic_write(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        ensure_restricted_dir(parent)?;
    }
    write_private(path, content)
}

fn write_private(path: &Path, content: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    // Not truncated on open: the old content is cleared only after the
    // permissions are tightened.
    options.create(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.set_len(0)?;
    file.write_all(content)
}

/// Async version of `atomic_write`.
pub async fn atomic_write_async(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let parent = parent.to_path_buf();
        tokio::task::spawn_blocking(move || ensure_restricted_dir(&parent)).await??;
    }
    let path = path.to_path_buf();
    let content = content.to_vec();
    tokio::task::spawn_blocking(move || write_private(&path, &content)).await?
}
/// Creates the directory and all missing parents, then sets 0o700 on each
/// newly-created directory in the chain.
pub fn ensure_restricted_dir(path: &Path) -> std::io::Result<()> {
    if path.exists() {
        set_restrictive_dir_permissions(path);
        return Ok(());
    }
    // Walk up to find the first existing ancestor
    let mut to_create = Vec::new();
    let mut current = Some(path);
    while let Some(p) = current {
        if p.exists() {
            break;
        }
        to_create.push(p);
        current = p.parent();
    }
    // Create from ancestor down, setting permissions on each
    for p in to_create.iter().rev() {
        std::fs::create_dir(p)?;
        set_restrictive_dir_permissions(p);
    }
    Ok(())
}

/// Thinking/reasoning depth tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingLevel {
    /// Minimal reasoning (~1 024 tokens).
    Minimal,
    /// Normal reasoning (~4 096 tokens). Default for fresh sessions.
    Normal,
    /// Deep reasoning (~16 384 tokens).
    Deep,
    /// Extended reasoning (~32 768 tokens). Maximum depth for complex architectural work.
    Extended,
}

impl std::fmt::Display for ThinkingLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Minimal => write!(f, "minimal"),
            Self::Normal => write!(f, "normal"),
            Self::Deep => write!(f, "deep"),
            Self::Extended => write!(f, "extended"),
        }
    }
}

impl ThinkingLevel {
    /// Short single-letter label for the status bar.
    pub fn short_label(&self) -> &'static str {
        match self {
            Self::Minimal => "M",
            Self::Normal => "N",
            Self::Deep => "D",
            Self::Extended => "E",
        }
    }
}

/// Map a thinking level to a token budget.
pub fn level_to_budget(level: ThinkingLevel) -> u32 {
    match level {
        ThinkingLevel::Minimal => 1024,
        ThinkingLevel::Normal => 4096,
        ThinkingLevel::Deep => 16384,
        ThinkingLevel::Extended => 32768,
    }
}

/// Map a raw token budget to the nearest thinking level.
pub fn budget_to_level(budget: u32) -> ThinkingLevel {
    if budget <= 2048 {
        ThinkingLevel::Minimal
    } else if budget <= 8192 {
        ThinkingLevel::Normal
    } else if budget <= 24576 {
        ThinkingLevel::Deep
    } else {
        ThinkingLevel::Extended
    }
}

/// Which LLM backend to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderType {
    OpenAI,
    Anthropic,
}

impl Default for ProviderType {
    fn default() -> Self {
        Self::OpenAI
    }
}

impl std::fmt::Display for ProviderType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OpenAI => write!(f, "OpenAI"),
            Self::Anthropic => write!(f, "Anthropic"),
        }
    }
}

impl ProviderType {
    /// Parse a provider from its display string (case-insensitive).
    /// Falls back to [`ProviderType::OpenAI`] for unknown values.
    pub fn from_display(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "anthropic" => Self::Anthropic,
            _ => Self::OpenAI,
        }
    }

    /// Return the next provider in the cycle, used by form fields.
    pub fn cycle(self) -> Self {
        match self {
            Self::OpenAI => Self::Anthropic,
            Self::Anthropic => Self::OpenAI,
        }
    }
}

/// A single provider/model configuration in the model registry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelEntry {
    /// Provider group name for hierarchical UI display: "Xiaomi", "Kimi", "DeepSeek", etc.
    /// Empty string means ungrouped (backward compat with old configs).
    #[serde(default)]
    pub group: String,
    /// User-chosen label: "mimo", "openai", "local", etc.
    pub name: String,
    /// Which backend protocol to speak.
    #[serde(default)]
    pub provider: ProviderType,
    /// API base URL (e.g. `https://api.openai.com/v1`).
    pub api_base: String,
    /// Model identifier (e.g. `mimo-v2.5-pro`, `gpt-6.1-sol`).
    pub model: String,
    /// All model identifiers available on this endpoint.
    /// The first element should match `model` (the primary/default).
    /// When empty, falls back to `vec![model.clone()]`.
    #[serde(default)]
    pub available_models: Vec<String>,
    /// Maximum output tokens.
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    /// Sampling temperature.
    #[serde(default)]
    pub temperature: Option<f32>,
    /// Thinking/reasoning token budget.
    #[serde(default)]
    pub thinking_budget: Option<u32>,
    /// Extra HTTP headers to send with every request to this provider.
    /// Used by providers like Kimi that require custom headers for routing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_headers: Option<HashMap<String, String>>,
    /// Context window size in tokens for this specific model.
    /// When set, overrides the hardcoded lookup in `model_context_window()`.
    /// Used for auto-compaction thresholds and TUI context-usage display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    /// Cheaper model of the same provider used for background work (suggestions,
    /// checkpoints, compaction, explore sub-agents). Main turns never use it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_model: Option<String>,
}

impl ModelEntry {
    /// Returns the list of all available model identifiers for this entry.
    /// Falls back to a single-element vec of `self.model` when `available_models` is empty.
    pub fn model_list(&self) -> Vec<&str> {
        if self.available_models.is_empty() {
            vec![self.model.as_str()]
        } else {
            self.available_models.iter().map(|s| s.as_str()).collect()
        }
    }
}

fn default_max_tokens() -> u32 {
    16384
}

/// Where API credentials are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialStore {
    /// Stored in the OS keyring (macOS Keychain, Windows Credential Manager, Linux Secret Service).
    Keyring,
    /// Stored in `~/.rusty/settings.json` (fallback for environments without a keyring).
    SettingsFile,
}

impl Default for CredentialStore {
    fn default() -> Self {
        Self::SettingsFile
    }
}

impl std::fmt::Display for CredentialStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Keyring => write!(f, "OS Keyring"),
            Self::SettingsFile => write!(f, "settings file"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub api_key: Option<String>,
    pub api_base: Option<String>,
    pub model: String,
    pub max_tokens: u32,
    pub permission_mode: PermissionMode,
    pub verbose: bool,
    pub max_turns: u32,
    pub system_prompt: Option<String>,
    pub append_system_prompt: Option<String>,
    pub no_claude_md: bool,
    pub auto_compact: bool,
    pub thinking_budget: Option<u32>,
    pub thinking_level: Option<ThinkingLevel>,
    pub temperature: Option<f32>,
    /// Provider type, set by presets and resolved through model registry.
    /// Used as a fallback when no model entry is active.
    #[serde(default)]
    pub provider_type: ProviderType,
    /// Context window size in tokens for the active model.
    /// When set, overrides the hardcoded lookup in `model_context_window()`.
    /// Populated from the active `ModelEntry.context_window` at startup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    /// Cheaper model of the same provider used for background work (suggestions,
    /// checkpoints, compaction, explore sub-agents). Main turns never use it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_model: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_key: None,
            api_base: None,
            model: "mimo-v2.5-pro".to_string(),
            max_tokens: 16384,
            permission_mode: PermissionMode::Default,
            verbose: false,
            max_turns: 200,
            system_prompt: None,
            append_system_prompt: None,
            no_claude_md: false,
            auto_compact: true,
            thinking_budget: None,
            thinking_level: None,
            temperature: None,
            provider_type: ProviderType::default(),
            context_window: None,
            fast_model: None,
        }
    }
}

/// Return the known context-window size (in tokens) for a model name.
/// Falls back to 128k for unknown models.
fn model_context_window(model: &str) -> u32 {
    let lower = model.to_lowercase();
    if lower.contains("mimo") {
        1_000_000
    } else if lower.contains("glm") {
        1_000_000
    } else if lower.contains("kimi") || lower.contains("k2.6") || lower.contains("moonshot") {
        200_000
    } else if lower.contains("gpt-4o") || lower.contains("gpt-4-turbo") {
        128_000
    } else if lower.contains("gpt-4") {
        8_192
    } else if lower.contains("deepseek") {
        64_000
    } else if lower.contains("llama3") || lower.contains("llama-3") {
        128_000
    } else {
        128_000
    }
}

/// Resolve the effective context window for a model.
/// Checks `override_value` first (e.g. from `Config.context_window` or `ModelEntry.context_window`),
/// falling back to the hardcoded lookup via `model_context_window()`.
pub fn resolve_context_window(override_value: Option<u32>, model: &str) -> u32 {
    override_value.unwrap_or_else(|| model_context_window(model))
}

impl Config {
    pub fn resolve_api_key(&self) -> Option<String> {
        self.api_key
            .clone()
            .or_else(|| std::env::var("OPENAI_API_KEY").ok())
            .or_else(|| std::env::var("RUSTY_API_KEY").ok())
    }

    /// The endpoint to use when no registry entry is active: the configured
    /// base, else `OPENAI_BASE_URL`. There is no built-in default, so a key
    /// is never sent to a provider the user didn't choose.
    pub fn resolve_api_base(&self) -> Option<String> {
        self.api_base
            .clone()
            .or_else(|| std::env::var("OPENAI_BASE_URL").ok())
            .filter(|b| !b.trim().is_empty())
    }

    /// Return the effective context window for this config's model.
    /// Uses `self.context_window` if set, otherwise falls back to the hardcoded lookup.
    pub fn effective_context_window(&self) -> u32 {
        resolve_context_window(self.context_window, &self.model)
    }

    /// The settings/credentials directory: `RUSTY_HOME` when set to a
    /// non-empty value, else `~/.rusty`. This is the single choke point —
    /// every settings, credentials and session path derives from it, so a
    /// host that launches Rusty with its own `RUSTY_HOME` gets a fully
    /// isolated store (a session saved by one `RUSTY_HOME` is invisible to
    /// another).
    pub fn config_dir() -> PathBuf {
        config_dir_from(|k| std::env::var_os(k))
    }

    pub fn settings_path() -> PathBuf {
        Self::config_dir().join("settings.json")
    }

    pub fn sessions_dir(working_dir: &Path) -> PathBuf {
        Self::config_dir()
            .join("sessions")
            .join(Self::project_hash(working_dir))
    }

    /// Generate a short deterministic hash of the canonical working directory.
    ///
    /// Uses the directory name as a human-readable prefix and a truncated
    /// SHA-256 hex suffix for uniqueness. Sessions are stored per-project
    /// under `~/.rusty/sessions/<project_hash>/` so different projects
    /// never see each other's history.
    pub fn project_hash(working_dir: &Path) -> String {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        // Canonicalise to ensure the same directory always produces the same hash,
        // regardless of how the user invoked rusty (e.g. via symlink or trailing /).
        let canonical = std::fs::canonicalize(working_dir).unwrap_or_else(|_| working_dir.to_path_buf());

        let dir_name = canonical
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "project".to_string());

        let mut hasher = DefaultHasher::new();
        canonical.hash(&mut hasher);
        let hash = hasher.finish();

        // Format as <dir_name>-<12 hex chars> for readability + uniqueness.
        format!("{}-{:012x}", dir_name, hash)
    }

    pub fn memory_dir() -> PathBuf {
        Self::config_dir().join("memory")
    }

    /// Resolve the effective thinking level.
    ///
    /// Priority:
    /// 1. Explicit `thinking_level`
    /// 2. `thinking_budget` mapped to nearest level
    /// 3. Default to `Normal`
    pub fn resolve_thinking_level(&self) -> ThinkingLevel {
        self.thinking_level
            .or_else(|| self.thinking_budget.map(budget_to_level))
            .unwrap_or(ThinkingLevel::Normal)
    }
}

/// The pure form of [`Config::config_dir`]: `RUSTY_HOME` when the lookup
/// returns a non-empty value, else `~/.rusty`. Split out so tests drive
/// the environment without touching the process's own.
pub fn config_dir_from(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> PathBuf {
    if let Some(home) = get("RUSTY_HOME") {
        if !home.is_empty() {
            return PathBuf::from(home);
        }
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".rusty")
}

/// Startup guard for a host-set `RUSTY_HOME`: the directory holds the API
/// key and the permanent allowlist, so it must be an absolute path (a
/// relative one would land inside whatever the workspace happens to be)
/// and must not live inside anything the sandbox grants — a write root
/// (the working directory, the temp root, a toolchain target dir) or a
/// read root (the system roots, the toolchain homes). Both sides are
/// canonicalised, so a symlink cannot hide the containment; a root that
/// does not exist yet is judged on its deepest existing ancestor plus its
/// literal tail. Only an explicitly set `RUSTY_HOME` is checked: the
/// default `~/.rusty` keeps today's behaviour for people who run Rusty
/// from their home directory.
///
/// Returns an error naming the violation, if any.
pub fn home_isolation_violation(
    get: impl Fn(&str) -> Option<std::ffi::OsString>,
    write_roots: &[PathBuf],
    read_roots: &[PathBuf],
) -> Result<(), String> {
    let Some(raw) = get("RUSTY_HOME").filter(|h| !h.is_empty()) else {
        return Ok(());
    };
    let raw = PathBuf::from(raw);
    if !raw.is_absolute() {
        return Err(format!(
            "RUSTY_HOME must be an absolute path, got {}",
            raw.display()
        ));
    }
    let home = crate::sandbox::canon_deep(&raw);
    for (kind, roots) in [("write to", write_roots), ("read", read_roots)] {
        for root in roots {
            let root = crate::sandbox::canon_deep(root);
            if home.starts_with(&root) {
                return Err(format!(
                    "RUSTY_HOME ({}) is inside {}, which the agent can {kind}. \
                     Point RUSTY_HOME at a directory outside the workspace, \
                     the temp and toolchain roots and the system roots.",
                    home.display(),
                    root.display()
                ));
            }
        }
    }
    Ok(())
}

/// A session id becomes part of a filesystem path
/// (`RUSTY_HOME/sessions/<project_hash>/<id>…`), so it must never carry a
/// separator, a `..`, or anything else outside `[A-Za-z0-9_-]{1,128}`.
pub fn validate_session_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 128 {
        return Err(format!(
            "invalid session id: must be 1 to 128 characters of [A-Za-z0-9_-], got {} characters",
            id.len()
        ));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(
            "invalid session id: only [A-Za-z0-9_-] is allowed (it becomes part of a path)".into(),
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    // ── Legacy flat fields (kept for backward compat / migration) ──
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub api_base: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,

    // ── Model registry ──
    #[serde(default)]
    pub models: Vec<ModelEntry>,
    /// Name of the active entry in `models`.
    #[serde(default)]
    pub active_model: String,
    /// Per-model API keys (plaintext fallback when keyring is unavailable).
    /// Keys are model entry names, values are the API keys.
    #[serde(default)]
    pub api_keys: HashMap<String, String>,

    // ── General settings ──
    #[serde(default)]
    pub thinking_level: Option<ThinkingLevel>,
    #[serde(default)]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default)]
    pub permissions: HashMap<String, PermissionMode>,
    /// Tool names that are permanently allowed without prompting
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    /// Where API credentials are stored (keyring or settings file).
    #[serde(default)]
    pub credential_store: CredentialStore,
    /// The entry the OS keyring's key was saved for. The keyring holds a
    /// single key, and it only goes to this entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyring_entry: Option<String>,
    /// What `fixup()` changed on load that the user should hear about, such
    /// as an entry moved to a different host. Never saved.
    #[serde(skip)]
    pub notices: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            api_key: None,
            api_base: None,
            default_model: None,
            models: Vec::new(),
            active_model: String::new(),
            api_keys: HashMap::new(),
            thinking_level: None,
            permission_mode: None,
            permissions: HashMap::new(),
            allowed_tools: Vec::new(),
            credential_store: CredentialStore::default(),
            keyring_entry: None,
            notices: Vec::new(),
        }
    }
}


/// `scheme://host:port` of a base URL: where a request (and its key) goes.
/// Parsed with the same WHATWG parser reqwest uses, so it names the host
/// reqwest will actually connect to (a `\` counts as `/`, `user@` is
/// dropped, the default port is filled in). `None` if it doesn't parse as
/// an http(s) URL with a host: such a URL matches nothing.
pub fn api_origin(base: &str) -> Option<String> {
    let url = reqwest::Url::parse(base.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    let port = url.port_or_known_default()?;
    Some(format!("{}://{}:{}", url.scheme(), host, port))
}

/// Whether a base URL points at this machine (`localhost`, 127.0.0.0/8 or
/// `::1`). Local servers such as Ollama, llama.cpp or vLLM usually take no
/// key, so Rusty can talk to them without one.
pub fn is_local_base(base: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base.trim()) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// `RUSTY_API_KEY`, if set: an explicit choice that goes wherever Rusty is
/// pointed.
pub fn rusty_env_key() -> Option<String> {
    std::env::var("RUSTY_API_KEY").ok().filter(|k| !k.is_empty())
}

/// A shell-wide `OPENAI_API_KEY`, but only for OpenAI's own API or the
/// `OPENAI_BASE_URL` exported alongside it. Other providers never get it.
pub fn openai_env_key_for(base: &str) -> Option<String> {
    let key = std::env::var("OPENAI_API_KEY").ok().filter(|k| !k.is_empty())?;
    let target = api_origin(base)?;
    let allowed = api_origin("https://api.openai.com").as_ref() == Some(&target)
        || std::env::var("OPENAI_BASE_URL")
            .ok()
            .and_then(|b| api_origin(&b))
            .is_some_and(|b| b == target);
    allowed.then_some(key)
}

/// The host (and port) of a base URL, for comparing where requests go.
fn url_host(base: &str) -> &str {
    let rest = base.split_once("://").map_or(base, |(_, r)| r);
    let rest = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    rest.rsplit_once('@').map_or(rest, |(_, h)| h)
}

/// The entry `migrate()` makes from legacy flat settings; the legacy flat
/// `api_key` belongs to it.
pub const LEGACY_ENTRY: &str = "default";

impl Settings {
    pub async fn load() -> anyhow::Result<Self> {
        let path = Config::settings_path();
        let mut settings = if !path.exists() {
            Self::default()
        } else {
            let content = tokio::fs::read_to_string(&path).await?;
            serde_json::from_str(&content)?
        };
        settings.migrate();
        settings.fixup();
        let pinned = settings.pin_keyring_entry();
        // A move to another host is written back, so it's reported once
        // rather than on every start.
        if (pinned || !settings.notices.is_empty()) && path.exists() {
            let _ = settings.save().await;
        }
        Ok(settings)
    }

    /// Migrate from flat `api_key`/`api_base`/`default_model` fields to the model registry.
    /// Called automatically after deserialization. Idempotent.
    pub fn migrate(&mut self) {
        if !self.models.is_empty() {
            return; // already migrated
        }
        // Nothing to migrate: leave the registry empty rather than invent an
        // entry (and an endpoint) the user never chose.
        if self.api_key.is_none() && self.api_base.is_none() && self.default_model.is_none() {
            return;
        }
        let model_name = self.default_model.clone().unwrap_or_else(|| "mimo-v2.5-pro".to_string());
        let api_base = self.api_base.clone()
            .unwrap_or_else(|| "https://token-plan-cn.xiaomimimo.com/v1".to_string());

        let entry = ModelEntry {
            group: String::new(), // legacy entries are ungrouped
            name: LEGACY_ENTRY.to_string(),
            provider: ProviderType::OpenAI,
            api_base,
            model: model_name,
            available_models: vec![],
            max_tokens: 16384,
            temperature: None,
            thinking_budget: None,
            extra_headers: None,
            context_window: None,
            fast_model: None,
        };
        self.models.push(entry);
        self.active_model = LEGACY_ENTRY.to_string();

        // Migrate the API key into per-model storage
        if let Some(key) = self.api_key.clone() {
            self.api_keys.insert(LEGACY_ENTRY.to_string(), key);
        }
    }

    /// Patch existing model entries with known-good defaults for providers
    /// that require specific settings: Kimi needs the X-Title header, and
    /// Anthropic, Kimi, MiniMax and MiMo set the temperature themselves, so
    /// none is sent. MiMo/DeepSeek/Kimi support thinking. Model IDs the
    /// provider has retired move to their documented replacements, and
    /// Zhipu GLM entries on the original wrong URLs move to the right ones.
    /// Called after `migrate()`. Idempotent.
    pub fn fixup(&mut self) {
        let mut notices = Vec::new();
        for entry in &mut self.models {
            let name_lower = entry.name.to_lowercase();
            let base_lower = entry.api_base.to_lowercase();
            let is_zhipu = name_lower.starts_with("zhipu") || base_lower.contains("bigmodel.cn")
                || base_lower.contains("z.ai");

            // Migrate Zhipu GLM entries off the original wrong defaults.
            // zhipu-global: the legacy default open.bigmodel.cn/api/paas/v4/
            //   moves to the OpenAI-format coding endpoint at api.z.ai. The
            //   coding and Anthropic-format endpoints both work and stay.
            // zhipu-cn: the legacy default api.z.ai/api/coding/paas/v4 (and
            //   the old bigmodel path) move to open.bigmodel.cn's coding
            //   endpoint. Only entries named for China move off api.z.ai, so
            //   a custom-named entry on the global endpoint stays put.
            // A move to another host is reported, since the saved key goes too.
            if is_zhipu {
                let old_base = entry.api_base.clone();
                let is_global = name_lower.contains("global") || base_lower.contains("/anthropic");
                if is_global {
                    if entry.api_base == "https://open.bigmodel.cn/api/paas/v4/" {
                        entry.api_base = "https://api.z.ai/api/coding/paas/v4".into();
                        entry.provider = ProviderType::OpenAI;
                    }
                } else if (base_lower.contains("z.ai/api/coding") && name_lower.contains("cn"))
                    || entry.api_base == "https://open.bigmodel.cn/api/paas/v4/"
                {
                    entry.api_base = "https://open.bigmodel.cn/api/coding/paas/v4".into();
                    entry.provider = ProviderType::OpenAI;
                }
                let (from, to) = (url_host(&old_base), url_host(&entry.api_base));
                if !from.eq_ignore_ascii_case(to) {
                    notices.push(format!("moved {} from {from} to {to}", entry.name));
                }
            }

            let is_kimi = name_lower.contains("kimi")
                || base_lower.contains("kimi.com")
                || base_lower.contains("kimi.ai");
            let is_mimo = name_lower.starts_with("xiaomi")
                || base_lower.contains("xiaomimimo.com");
            let is_deepseek = name_lower.starts_with("deepseek")
                || base_lower.contains("api.deepseek.com");
            let is_minimax = base_lower.contains("minimax.io")
                || base_lower.contains("minimaxi.com")
                || base_lower.contains("minimax.cn");
            let is_anthropic = base_lower.contains("api.anthropic.com");

            // These providers fix the temperature and reject or ignore any
            // other value, so none is sent.
            if is_kimi || is_mimo || is_minimax || is_anthropic {
                entry.temperature = None;
            }

            // Retired model IDs move to the provider's documented replacements.
            let retired: &[(&str, &str)] = if is_kimi {
                &[("kimi-for-coding", "k3.1-pro"), ("kimi-for-coding-highspeed", "k3.2-flash")]
            } else if is_mimo {
                &[("mimo-v2.5-pro", "mimo-v2.6-pro"), ("mimo-v2.5", "mimo-v2.6-flash")]
            } else {
                &[]
            };
            if !retired.is_empty() {
                let replace = |id: &str| {
                    retired
                        .iter()
                        .find(|(old, _)| *old == id)
                        .map_or(id.to_string(), |(_, new)| new.to_string())
                };
                entry.model = replace(&entry.model);
                entry.fast_model = entry.fast_model.as_deref().map(replace);
                let mut models: Vec<String> = Vec::new();
                for m in entry.available_models.iter().map(|m| replace(m)) {
                    if !models.contains(&m) {
                        models.push(m);
                    }
                }
                entry.available_models = models;
            }

            if is_kimi {
                // Kimi wants the X-Title header to identify a coding agent
                let headers = entry.extra_headers.get_or_insert_with(HashMap::new);
                headers.insert("X-Title".to_string(), "Rusty".to_string());
                // Kimi supports reasoning_content for thinking
                if entry.thinking_budget.is_none() {
                    entry.thinking_budget = Some(4096);
                }
            } else if is_mimo || is_deepseek {
                // These providers support thinking — set a default budget if missing
                if entry.thinking_budget.is_none() {
                    entry.thinking_budget = Some(4096);
                }
            }
        }
        self.notices.extend(notices);
    }

    pub async fn save(&self) -> anyhow::Result<()> {
        let path = Config::settings_path();
        let content = serde_json::to_string_pretty(self)?;
        atomic_write_async(&path, content.as_bytes()).await?;
        Ok(())
    }

    pub fn is_tool_allowed(&self, tool_name: &str) -> bool {
        self.allowed_tools.iter().any(|t| t == tool_name)
    }

    pub fn allowed_tools_set(&self) -> std::collections::HashSet<String> {
        self.allowed_tools.iter().cloned().collect()
    }

    // ── Model registry helpers ──────────────────────────────────────

    /// Get the currently active model entry, if it exists.
    pub fn active_model_entry(&self) -> Option<&ModelEntry> {
        self.models.iter().find(|m| m.name == self.active_model)
    }

    /// Resolve the API key for the active model entry.
    pub fn resolve_active_api_key(&self) -> Option<String> {
        self.resolve_api_key_for(&self.active_model)
    }

    /// The key to send to the entry called `name`: `RUSTY_API_KEY`, then a
    /// shell-wide `OPENAI_API_KEY` if the entry is OpenAI's API (or the
    /// `OPENAI_BASE_URL` it was exported with), then the key saved for it.
    pub fn resolve_api_key_for(&self, name: &str) -> Option<String> {
        if let Some(key) = rusty_env_key() {
            return Some(key);
        }
        if let Some(entry) = self.models.iter().find(|m| m.name == name) {
            if let Some(key) = openai_env_key_for(&entry.api_base) {
                return Some(key);
            }
        }
        self.saved_key_for(name)
    }

    /// The key saved for the entry called `name`: its `api_keys` entry, the
    /// OS keyring's key if it was saved for this entry, or the legacy flat
    /// key for the `default` entry that was migrated from it. Never a key
    /// saved for another entry, whichever entry is active.
    pub fn saved_key_for(&self, name: &str) -> Option<String> {
        if let Some(key) = self.api_keys.get(name).filter(|k| !k.is_empty()) {
            return Some(key.clone());
        }
        #[cfg(feature = "os-keyring")]
        if self.credential_store == CredentialStore::Keyring
            && self.keyring_entry.as_deref() == Some(name)
        {
            if let Some(key) = crate::credentials::CredentialManager::get_from_keyring() {
                return Some(key);
            }
        }
        if name == LEGACY_ENTRY {
            return self.api_key.clone().filter(|k| !k.is_empty());
        }
        None
    }

    /// Record which entry the keyring's key belongs to, for settings saved
    /// before that was written down. The wizard made the entry it saved the
    /// key for active, so the active entry is the best record there is.
    /// Returns `true` if it changed anything (so `load()` saves it once).
    pub fn pin_keyring_entry(&mut self) -> bool {
        if self.credential_store != CredentialStore::Keyring
            || self.keyring_entry.is_some()
            || self.active_model.is_empty()
        {
            return false;
        }
        self.keyring_entry = Some(self.active_model.clone());
        true
    }

    /// After an entry is renamed, its saved key, the keyring's record and
    /// the active model follow it.
    pub fn rename_entry_keys(&mut self, old: &str, new: &str) {
        if old == new {
            return;
        }
        if let Some(key) = self.api_keys.remove(old) {
            self.api_keys.insert(new.to_string(), key);
        }
        if self.keyring_entry.as_deref() == Some(old) {
            self.keyring_entry = Some(new.to_string());
        }
        if self.active_model == old {
            self.active_model = new.to_string();
        }
    }

    /// A key saved for any entry on the same origin (scheme, host and port)
    /// as `base`, for when no entry is in use there.
    pub fn saved_key_for_origin(&self, base: &str) -> Option<String> {
        let target = api_origin(base)?;
        self.models
            .iter()
            .filter(|m| api_origin(&m.api_base).as_ref() == Some(&target))
            .find_map(|m| self.saved_key_for(&m.name))
    }

    /// Set the API key for a specific model entry in `api_keys`.
    pub fn set_model_api_key(&mut self, name: &str, key: &str) {
        self.api_keys.insert(name.to_string(), key.to_string());
    }

    /// Switch the active model by entry name. Returns `false` if no such entry.
    pub fn switch_active_model(&mut self, name: &str) -> bool {
        if self.models.iter().any(|m| m.name == name) {
            self.active_model = name.to_string();
            true
        } else {
            false
        }
    }

    /// Add a new model entry. If an entry with the same name exists, it is replaced.
    pub fn add_model(&mut self, entry: ModelEntry) {
        self.models.retain(|m| m.name != entry.name);
        self.models.push(entry);
    }

    /// Remove a model entry by name. Returns `true` if found and removed.
    /// Cannot remove the active model.
    pub fn remove_model(&mut self, name: &str) -> bool {
        if name == self.active_model {
            return false;
        }
        let before = self.models.len();
        self.models.retain(|m| m.name != name);
        self.api_keys.remove(name);
        if self.keyring_entry.as_deref() == Some(name) {
            self.keyring_entry = None;
        }
        self.models.len() < before
    }

    /// Set the API key for a model entry (stored in the plaintext `api_keys` map).
    pub fn set_api_key(&mut self, model_name: &str, key: String) {
        self.api_keys.insert(model_name.to_string(), key);
    }
}

/// Add a tool name to the permanent allowlist in ~/.rusty/settings.json
pub async fn add_permanent_permission(tool_key: &str) -> anyhow::Result<()> {
    let mut settings = Settings::load().await.unwrap_or_default();
    if !settings.allowed_tools.contains(&tool_key.to_string()) {
        settings.allowed_tools.push(tool_key.to_string());
        settings.save().await?;
    }
    Ok(())
}

/// Remove a tool name from the permanent allowlist in ~/.rusty/settings.json.
/// Returns `true` if the tool was found and removed, `false` if it wasn't in the list.
pub async fn remove_permanent_permission(tool_key: &str) -> anyhow::Result<bool> {
    let mut settings = Settings::load().await.unwrap_or_default();
    let before = settings.allowed_tools.len();
    settings.allowed_tools.retain(|t| t != tool_key);
    let removed = settings.allowed_tools.len() < before;
    if removed {
        settings.save().await?;
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn writes_make_an_existing_loose_file_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "old contents that are longer than the new ones").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        atomic_write(&path, b"{}").unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
        // The async version, as used by Settings::save.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(atomic_write_async(&path, b"{\"a\":1}"))
            .unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"a\":1}");
        // A new file is created owner-only.
        let fresh = dir.path().join("new.json");
        atomic_write(&fresh, b"x").unwrap();
        assert_eq!(std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777, 0o600);
    }

    /// Settings from before the model registry: a key for the old default
    /// endpoint, which `migrate()` turns into a "default" entry.
    fn legacy_settings() -> Settings {
        Settings {
            api_key: Some("sk-legacy".into()),
            ..Settings::default()
        }
    }

    // ── Config::default ──────────────────────────────────────────────

    #[test]
    fn default_config_has_expected_values() {
        let cfg = Config::default();
        assert_eq!(cfg.model, "mimo-v2.5-pro");
        assert_eq!(cfg.max_tokens, 16384);
        assert_eq!(cfg.max_turns, 200);
        assert!(cfg.api_key.is_none());
        assert!(cfg.api_base.is_none());
        assert!(!cfg.verbose);
        assert!(!cfg.no_claude_md);
        assert!(cfg.auto_compact);
        assert!(cfg.system_prompt.is_none());
        assert!(cfg.append_system_prompt.is_none());
        assert!(cfg.thinking_budget.is_none());
        assert!(cfg.thinking_level.is_none());
        assert!(cfg.temperature.is_none());
    }

    // ── Config::resolve_api_key ──────────────────────────────────────

    #[test]
    fn resolve_api_key_prefers_explicit() {
        let cfg = Config {
            api_key: Some("explicit-key".into()),
            ..Config::default()
        };
        assert_eq!(cfg.resolve_api_key().as_deref(), Some("explicit-key"));
    }

    // ── Config::resolve_api_base ─────────────────────────────────────

    #[test]
    fn resolve_api_base_prefers_explicit() {
        let cfg = Config {
            api_base: Some("https://custom.api/v1".into()),
            ..Config::default()
        };
        assert_eq!(cfg.resolve_api_base().as_deref(), Some("https://custom.api/v1"));
    }

    #[test]
    fn resolve_api_base_has_no_built_in_default() {
        let cfg = Config {
            api_base: None,
            ..Config::default()
        };
        // Only OPENAI_BASE_URL can supply one; there is no provider default.
        assert_eq!(
            cfg.resolve_api_base(),
            std::env::var("OPENAI_BASE_URL").ok().filter(|b| !b.trim().is_empty())
        );
    }

    // ── Config::path helpers ─────────────────────────────────────────

    #[test]
    fn config_dir_ends_with_dot_rusty() {
        let dir = Config::config_dir();
        assert_eq!(dir.file_name().unwrap().to_str().unwrap(), ".rusty");
    }

    #[test]
    fn settings_path_contains_settings_json() {
        let path = Config::settings_path();
        assert_eq!(path.file_name().unwrap().to_str().unwrap(), "settings.json");
    }

    #[test]
    fn sessions_dir_contains_sessions() {
        let path = Config::sessions_dir(std::path::Path::new("/tmp/test-project"));
        // The last two components should be "sessions" and then the project hash.
        let file_name = path.file_name().unwrap().to_str().unwrap();
        assert!(
            file_name.contains('-'),
            "project hash should contain a dash: {file_name}"
        );
        assert_eq!(
            path.parent().unwrap().file_name().unwrap().to_str().unwrap(),
            "sessions"
        );
    }

    #[test]
    fn memory_dir_contains_memory() {
        let path = Config::memory_dir();
        assert_eq!(path.file_name().unwrap().to_str().unwrap(), "memory");
    }

    // ── RUSTY_HOME choke point ──────────────────────────────────────

    #[test]
    fn config_dir_honours_rusty_home() {
        use std::ffi::OsString;
        let env = |v: &str| -> Option<OsString> { Some(OsString::from(v)) };
        assert_eq!(
            config_dir_from(|k| if k == "RUSTY_HOME" {
                env("/host/home")
            } else {
                None
            }),
            std::path::PathBuf::from("/host/home")
        );
        // an empty RUSTY_HOME is not a setting
        assert_eq!(
            config_dir_from(|k| if k == "RUSTY_HOME" {
                Some(OsString::new())
            } else {
                None
            }),
            dirs::home_dir().unwrap().join(".rusty")
        );
        // unset falls back to ~/.rusty
        assert_eq!(
            config_dir_from(|_| None),
            dirs::home_dir().unwrap().join(".rusty")
        );
    }

    #[test]
    fn home_isolation_refuses_a_home_inside_a_write_root() {
        use std::ffi::OsString;
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&work).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::create_dir(work.join("state")).unwrap();
        let roots = vec![work.clone()];
        let no_reads: Vec<PathBuf> = Vec::new();
        let get = |v: &str| -> Option<OsString> {
            if v == "RUSTY_HOME" {
                Some(OsString::from(work.join("state").as_os_str()))
            } else {
                None
            }
        };
        // inside the working directory: refused
        assert!(home_isolation_violation(get, &roots, &no_reads).is_err());
        // a symlink cannot hide the containment
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(work.join("state"), &link).unwrap();
        let get_link = |v: &str| -> Option<OsString> {
            if v == "RUSTY_HOME" {
                Some(OsString::from(link.as_os_str()))
            } else {
                None
            }
        };
        assert!(home_isolation_violation(get_link, &roots, &no_reads).is_err());
        // outside every root: fine
        let get_out = |v: &str| -> Option<OsString> {
            if v == "RUSTY_HOME" {
                Some(OsString::from(outside.join("state").as_os_str()))
            } else {
                None
            }
        };
        assert!(home_isolation_violation(get_out, &roots, &no_reads).is_ok());
        // unset: no check, today's behaviour for the default ~/.rusty
        assert!(home_isolation_violation(|_| None, &roots, &no_reads).is_ok());
    }

    #[test]
    fn home_isolation_refuses_a_relative_home() {
        use std::ffi::OsString;
        // `RUSTY_HOME=state` with no such directory yet: it would be
        // created inside whatever the workspace happens to be.
        let get = |v: &str| -> Option<OsString> {
            if v == "RUSTY_HOME" {
                Some(OsString::from("state"))
            } else {
                None
            }
        };
        assert!(home_isolation_violation(get, &[], &[]).is_err());
    }

    #[test]
    fn home_isolation_refuses_a_home_inside_a_read_root() {
        use std::ffi::OsString;
        // `RUSTY_HOME=/etc/rusty` (or under a toolchain home) would make
        // the API key readable by every sandboxed command.
        let get = |v: &str| -> Option<OsString> {
            if v == "RUSTY_HOME" {
                Some(OsString::from("/etc/rusty"))
            } else {
                None
            }
        };
        let reads = vec![PathBuf::from("/etc"), PathBuf::from("/usr")];
        assert!(home_isolation_violation(get, &[], &reads).is_err());
        let get_ok = |v: &str| -> Option<OsString> {
            if v == "RUSTY_HOME" {
                Some(OsString::from("/srv/rusty"))
            } else {
                None
            }
        };
        assert!(home_isolation_violation(get_ok, &[], &reads).is_ok());
    }

    // ── session id validation ───────────────────────────────────────

    #[test]
    fn session_id_accepts_path_safe_names() {
        for id in ["abc", "A-1_b", "x".repeat(128).as_str(), "0"] {
            assert!(validate_session_id(id).is_ok(), "{id}");
        }
    }

    #[test]
    fn session_id_refuses_path_escapes_and_extras() {
        for id in [
            "",
            "x".repeat(129).as_str(),
            "../x",
            "a/b",
            "a\\b",
            "/abs",
            "..",
            ".",
            "a b",
            "é",
            "a.b",
        ] {
            assert!(validate_session_id(id).is_err(), "{id} must be refused");
        }
    }

    // ── Settings::is_tool_allowed ────────────────────────────────────

    #[test]
    fn is_tool_allowed_true_for_allowed_tool() {
        let settings = Settings {
            allowed_tools: vec!["bash".into(), "file_read".into()],
            ..Settings::default()
        };
        assert!(settings.is_tool_allowed("bash"));
        assert!(settings.is_tool_allowed("file_read"));
    }

    #[test]
    fn is_tool_allowed_false_for_missing_tool() {
        let settings = Settings {
            allowed_tools: vec!["bash".into()],
            ..Settings::default()
        };
        assert!(!settings.is_tool_allowed("file_write"));
        assert!(!settings.is_tool_allowed(""));
    }

    #[test]
    fn is_tool_allowed_false_for_empty_list() {
        let settings = Settings::default();
        assert!(!settings.is_tool_allowed("anything"));
    }

    // ── Settings::allowed_tools_set ──────────────────────────────────

    #[test]
    fn allowed_tools_set_returns_correct_items() {
        let settings = Settings {
            allowed_tools: vec!["bash".into(), "file_read".into(), "bash".into()],
            ..Settings::default()
        };
        let set = settings.allowed_tools_set();
        assert_eq!(set.len(), 2); // deduplicates
        assert!(set.contains("bash"));
        assert!(set.contains("file_read"));
    }

    #[test]
    fn allowed_tools_set_empty_for_default() {
        let settings = Settings::default();
        assert!(settings.allowed_tools_set().is_empty());
    }

    // ── ThinkingLevel mapping ────────────────────────────────────────

    #[test]
    fn level_to_budget_values() {
        assert_eq!(level_to_budget(ThinkingLevel::Minimal), 1024);
        assert_eq!(level_to_budget(ThinkingLevel::Normal), 4096);
        assert_eq!(level_to_budget(ThinkingLevel::Deep), 16384);
        assert_eq!(level_to_budget(ThinkingLevel::Extended), 32768);
    }

    #[test]
    fn budget_to_level_maps_correctly() {
        assert_eq!(budget_to_level(512), ThinkingLevel::Minimal);
        assert_eq!(budget_to_level(2048), ThinkingLevel::Minimal);
        assert_eq!(budget_to_level(4096), ThinkingLevel::Normal);
        assert_eq!(budget_to_level(8192), ThinkingLevel::Normal);
        assert_eq!(budget_to_level(16384), ThinkingLevel::Deep);
        assert_eq!(budget_to_level(24576), ThinkingLevel::Deep);
        assert_eq!(budget_to_level(32768), ThinkingLevel::Extended);
    }

    #[test]
    fn resolve_thinking_level_prefers_explicit_level() {
        let cfg = Config {
            thinking_level: Some(ThinkingLevel::Deep),
            thinking_budget: Some(1024),
            ..Config::default()
        };
        assert_eq!(cfg.resolve_thinking_level(), ThinkingLevel::Deep);
    }

    #[test]
    fn resolve_thinking_level_falls_back_to_budget() {
        let cfg = Config {
            thinking_level: None,
            thinking_budget: Some(1024),
            ..Config::default()
        };
        assert_eq!(cfg.resolve_thinking_level(), ThinkingLevel::Minimal);
    }

    #[test]
    fn resolve_thinking_level_defaults_to_normal() {
        let cfg = Config {
            thinking_level: None,
            thinking_budget: None,
            ..Config::default()
        };
        assert_eq!(cfg.resolve_thinking_level(), ThinkingLevel::Normal);
    }

    // ── Model registry ───────────────────────────────────────────────

    #[test]
    fn migrate_creates_default_entry_from_legacy_fields() {
        let mut settings = Settings {
            api_key: Some("sk-test".into()),
            api_base: Some("https://custom.api.com/v1".into()),
            default_model: Some("gpt-4o".into()),
            ..Settings::default()
        };
        settings.migrate();

        assert_eq!(settings.models.len(), 1);
        assert_eq!(settings.active_model, "default");
        let entry = &settings.models[0];
        assert_eq!(entry.name, "default");
        assert_eq!(entry.provider, ProviderType::OpenAI);
        assert_eq!(entry.api_base, "https://custom.api.com/v1");
        assert_eq!(entry.model, "gpt-4o");
        assert_eq!(entry.max_tokens, 16384);
        // API key migrated to per-model map
        assert_eq!(settings.api_keys.get("default").unwrap(), "sk-test");
    }

    #[test]
    fn migrate_leaves_a_fresh_config_empty() {
        // No legacy values: no entry (and no endpoint) is invented.
        let mut settings = Settings::default();
        settings.migrate();
        assert!(settings.models.is_empty());
        assert!(settings.active_model_entry().is_none());
    }

    #[test]
    fn migrate_keeps_a_legacy_key_on_the_old_default_endpoint() {
        // Before the registry, a bare key meant the built-in Xiaomi endpoint.
        let mut settings = Settings {
            api_key: Some("sk-legacy".into()),
            ..Settings::default()
        };
        settings.migrate();
        assert_eq!(settings.models.len(), 1);
        assert_eq!(settings.models[0].api_base, "https://token-plan-cn.xiaomimimo.com/v1");
    }

    #[test]
    fn migrate_skips_if_models_already_populated() {
        let existing = ModelEntry {
            group: "Other".into(),
            name: "custom".into(),
            provider: ProviderType::OpenAI,
            api_base: "https://other.com/v1".into(),
            model: "other-model".into(),
            available_models: vec![],
            max_tokens: 8192,
            temperature: None,
            thinking_budget: None,
            extra_headers: None,
            context_window: None,
            fast_model: None,
        };
        let mut settings = Settings {
            api_key: Some("sk-legacy".into()),
            models: vec![existing],
            active_model: "custom".into(),
            ..Settings::default()
        };
        settings.migrate();

        // Should NOT create a "default" entry
        assert_eq!(settings.models.len(), 1);
        assert_eq!(settings.models[0].name, "custom");
        // Legacy key should NOT be migrated
        assert!(!settings.api_keys.contains_key("default"));
    }

    #[test]
    fn active_model_entry_returns_correct_entry() {
        let mut settings = Settings {
            api_base: Some("https://api.example.com/v1".into()),
            ..Settings::default()
        };
        settings.migrate();
        assert!(settings.active_model_entry().is_some());
        assert_eq!(settings.active_model_entry().unwrap().name, "default");
    }

    #[test]
    fn active_model_entry_returns_none_when_no_match() {
        let settings = Settings {
            active_model: "nonexistent".into(),
            ..Settings::default()
        };
        assert!(settings.active_model_entry().is_none());
    }

    #[test]
    fn switch_active_model_works() {
        let mut settings = legacy_settings();
        settings.migrate();
        settings.add_model(ModelEntry {
            group: "OpenAI".into(),
            name: "gpt4".into(),
            provider: ProviderType::OpenAI,
            api_base: "https://api.openai.com/v1".into(),
            model: "gpt-4o".into(),
            available_models: vec![],
            max_tokens: 4096,
            temperature: None,
            thinking_budget: None,
            extra_headers: None,
            context_window: None,
            fast_model: None,
        });

        assert!(settings.switch_active_model("gpt4"));
        assert_eq!(settings.active_model, "gpt4");
        assert_eq!(settings.active_model_entry().unwrap().model, "gpt-4o");
    }

    #[test]
    fn switch_active_model_rejects_unknown_name() {
        let mut settings = legacy_settings();
        settings.migrate();
        assert!(!settings.switch_active_model("nonexistent"));
        assert_eq!(settings.active_model, "default");
    }

    #[test]
    fn add_model_replaces_existing_with_same_name() {
        let mut settings = legacy_settings();
        settings.migrate();

        let updated = ModelEntry {
            group: "Custom".into(),
            name: "default".into(),
            provider: ProviderType::OpenAI,
            api_base: "https://new-api.com/v1".into(),
            model: "new-model".into(),
            available_models: vec![],
            max_tokens: 8192,
            temperature: Some(0.7),
            thinking_budget: None,
            extra_headers: None,
            context_window: None,
            fast_model: None,
        };
        settings.add_model(updated);

        assert_eq!(settings.models.len(), 1);
        assert_eq!(settings.models[0].api_base, "https://new-api.com/v1");
        assert_eq!(settings.models[0].temperature, Some(0.7));
    }

    #[test]
    fn remove_model_prevents_removing_active() {
        let mut settings = legacy_settings();
        settings.migrate();

        // Cannot remove active model
        assert!(!settings.remove_model("default"));
        assert_eq!(settings.models.len(), 1);
    }

    #[test]
    fn remove_model_removes_inactive_entry() {
        let mut settings = legacy_settings();
        settings.migrate();
        settings.add_model(ModelEntry {
            group: "OpenAI".into(),
            name: "extra".into(),
            provider: ProviderType::OpenAI,
            api_base: "https://x.com/v1".into(),
            model: "x-model".into(),
            available_models: vec![],
            max_tokens: 4096,
            temperature: None,
            thinking_budget: None,
            extra_headers: None,
            context_window: None,
            fast_model: None,
        });
        settings.set_api_key("extra", "sk-extra".into());

        assert!(settings.remove_model("extra"));
        assert_eq!(settings.models.len(), 1);
        assert!(!settings.api_keys.contains_key("extra"));
    }

    #[test]
    fn resolve_active_api_key_from_per_model_map() {
        let mut settings = legacy_settings();
        settings.migrate();
        settings.set_api_key("default", "sk-per-model".into());

        let key = settings.resolve_active_api_key();
        assert_eq!(key.unwrap(), "sk-per-model");
    }

    #[test]
    fn fixup_kimi_drops_temperature_and_sets_thinking() {
        let mut settings = Settings::default();
        settings.models.push(ModelEntry {
            group: "Kimi".into(),
            name: "kimi-global".into(),
            provider: ProviderType::OpenAI,
            api_base: "https://api.kimi.com/coding/v1".into(),
            model: "kimi-for-coding".into(),
            available_models: vec![],
            max_tokens: 32768,
            temperature: Some(0.7),
            thinking_budget: None,
            extra_headers: None,
            context_window: None,
            fast_model: None,
        });
        settings.fixup();
        assert_eq!(settings.models[0].temperature, None);
        assert_eq!(settings.models[0].thinking_budget, Some(4096));
        let headers = settings.models[0].extra_headers.as_ref().unwrap();
        assert_eq!(headers.get("X-Title").unwrap(), "Rusty");
    }

    #[test]
    fn fixup_mimo_sets_thinking_budget_if_missing() {
        let mut settings = Settings::default();
        settings.models.push(ModelEntry {
            group: "Xiaomi MiMo".into(),
            name: "xiaomi-global".into(),
            provider: ProviderType::OpenAI,
            api_base: "https://token-plan-sgp.xiaomimimo.com/v1".into(),
            model: "mimo-v2.5-pro".into(),
            available_models: vec![],
            max_tokens: 32768,
            temperature: Some(0.7),
            thinking_budget: None,
            extra_headers: None,
            context_window: None,
            fast_model: None,
        });
        settings.fixup();
        assert_eq!(settings.models[0].thinking_budget, Some(4096));
    }

    #[test]
    fn fixup_deepseek_sets_thinking_budget_if_missing() {
        let mut settings = Settings::default();
        settings.models.push(ModelEntry {
            group: "DeepSeek".into(),
            name: "deepseek-cn".into(),
            provider: ProviderType::OpenAI,
            api_base: "https://api.deepseek.com".into(),
            model: "deepseek-v4-pro".into(),
            available_models: vec![],
            max_tokens: 384000,
            temperature: Some(0.7),
            thinking_budget: None,
            extra_headers: None,
            context_window: None,
            fast_model: None,
        });
        settings.fixup();
        assert_eq!(settings.models[0].thinking_budget, Some(4096));
    }

    #[test]
    fn fixup_migrates_zhipu_cn_url_from_legacy_api_z_ai() {
        let mut settings = Settings::default();
        settings.models.push(ModelEntry {
            group: "Zhipu GLM".into(),
            name: "zhipu-cn".into(),
            provider: ProviderType::OpenAI,
            api_base: "https://api.z.ai/api/coding/paas/v4".into(),
            model: "glm-5.3".into(),
            available_models: vec![],
            max_tokens: 8192,
            temperature: None,
            thinking_budget: None,
            extra_headers: None,
            context_window: None,
            fast_model: None,
        });
        settings.fixup();
        assert_eq!(
            settings.models[0].api_base,
            "https://open.bigmodel.cn/api/coding/paas/v4"
        );
        assert_eq!(settings.models[0].provider, ProviderType::OpenAI);
    }

    #[test]
    fn fixup_migrates_legacy_zhipu_global_to_coding_endpoint() {
        let mut settings = Settings::default();
        settings.models.push(ModelEntry {
            group: "Zhipu GLM".into(),
            name: "zhipu-global".into(),
            provider: ProviderType::OpenAI,
            api_base: "https://open.bigmodel.cn/api/paas/v4/".into(),
            model: "glm-5.3".into(),
            available_models: vec![],
            max_tokens: 8192,
            temperature: None,
            thinking_budget: None,
            extra_headers: None,
            context_window: None,
            fast_model: None,
        });
        settings.fixup();
        assert_eq!(
            settings.models[0].api_base,
            "https://api.z.ai/api/coding/paas/v4"
        );
        assert_eq!(settings.models[0].provider, ProviderType::OpenAI);
    }

    fn entry_at(name: &str, provider: ProviderType, base: &str, model: &str) -> ModelEntry {
        ModelEntry {
            group: String::new(),
            name: name.into(),
            provider,
            api_base: base.into(),
            model: model.into(),
            available_models: vec![],
            max_tokens: 8192,
            temperature: Some(0.7),
            thinking_budget: None,
            extra_headers: None,
            context_window: None,
            fast_model: None,
        }
    }

    #[test]
    fn fixup_reports_zhipu_host_moves_both_ways() {
        let mut settings = Settings::default();
        // Global on the legacy China default moves to api.z.ai.
        settings.models.push(entry_at(
            "zhipu-global",
            ProviderType::OpenAI,
            "https://open.bigmodel.cn/api/paas/v4/",
            "glm-5.4",
        ));
        // China on the legacy api.z.ai default moves to open.bigmodel.cn.
        settings.models.push(entry_at(
            "zhipu-cn",
            ProviderType::OpenAI,
            "https://api.z.ai/api/coding/paas/v4",
            "glm-5.4",
        ));
        // China on the old bigmodel path: same host, nothing to report.
        settings.models.push(entry_at(
            "zhipu-cn-old",
            ProviderType::OpenAI,
            "https://open.bigmodel.cn/api/paas/v4/",
            "glm-5.4",
        ));
        settings.fixup();
        assert_eq!(
            settings.notices,
            vec![
                "moved zhipu-global from open.bigmodel.cn to api.z.ai",
                "moved zhipu-cn from api.z.ai to open.bigmodel.cn",
            ]
        );
        assert_eq!(settings.models[2].api_base, "https://open.bigmodel.cn/api/coding/paas/v4");
        // Once moved, a second load reports nothing.
        settings.notices.clear();
        settings.fixup();
        assert!(settings.notices.is_empty());
        // Notices are never saved.
        assert!(!serde_json::to_string(&settings).unwrap().contains("moved"));
    }

    #[test]
    fn fixup_keeps_a_custom_named_entry_on_the_global_endpoint() {
        let mut settings = Settings::default();
        settings.models.push(entry_at(
            "glm",
            ProviderType::OpenAI,
            "https://api.z.ai/api/coding/paas/v4",
            "glm-5.4",
        ));
        settings.fixup();
        assert_eq!(settings.models[0].api_base, "https://api.z.ai/api/coding/paas/v4");
        assert!(settings.notices.is_empty());
    }

    #[test]
    fn local_bases_are_this_machine_only() {
        for b in [
            "http://localhost:11434/v1",
            "http://LOCALHOST:8080",
            "http://127.0.0.1:8000/v1",
            "http://127.1.2.3",
            "http://[::1]:11434/v1",
            "https://localhost/v1",
        ] {
            assert!(is_local_base(b), "{b}");
        }
        for b in [
            "https://api.openai.com/v1",
            "http://local-llm:8000/v1",
            "http://203.0.113.5:11434/v1",
            "http://localhost.example.com/v1",
            "http://evil.example\\@localhost/v1",
            "ftp://localhost/",
            "not a url",
            "",
        ] {
            assert!(!is_local_base(b), "{b}");
        }
    }

    #[test]
    fn api_origin_compares_scheme_host_and_port() {
        let o = |b: &str| api_origin(b);
        assert_eq!(o("https://API.OpenAI.com/v1").as_deref(), Some("https://api.openai.com:443"));
        assert_eq!(o("https://api.openai.com:443/v2").as_deref(), Some("https://api.openai.com:443"));
        assert_eq!(o("http://user@local-llm:8000/v1").as_deref(), Some("http://local-llm:8000"));
        assert_eq!(o("http://local-llm/v1").as_deref(), Some("http://local-llm:80"));
        assert_ne!(o("http://example.com"), o("https://example.com"));
        assert_ne!(o("https://example.com:8443"), o("https://example.com"));
        // reqwest reads `\` as `/`, so this connects to evil.example, and
        // its origin has to say so.
        assert_eq!(
            o("https://evil.example\\@api.openai.com/v1").as_deref(),
            Some("https://evil.example:443")
        );
        // Not an http(s) URL with a host: matches nothing.
        assert_eq!(o("api.openai.com/v1"), None);
        assert_eq!(o("file:///etc/passwd"), None);
        assert_eq!(o(""), None);
    }

    #[test]
    fn saved_keys_stay_with_their_entry() {
        let mut settings = legacy_settings();
        settings.migrate(); // "default" entry, legacy key moved to it
        settings.models.push(entry_at("other", ProviderType::OpenAI, "https://other.example/v1", "m"));
        settings.api_keys.insert("other".into(), "other-key".into());
        assert_eq!(settings.saved_key_for("other").as_deref(), Some("other-key"));
        assert_eq!(settings.saved_key_for("default").as_deref(), Some("sk-legacy"));
        // A name with no key of its own gets nothing, not another entry's key.
        settings.models.push(entry_at("bare", ProviderType::OpenAI, "https://bare.example/v1", "m"));
        assert_eq!(settings.saved_key_for("bare"), None);
        // By origin: only an entry on the same scheme, host and port.
        assert_eq!(
            settings.saved_key_for_origin("https://other.example/v2").as_deref(),
            Some("other-key")
        );
        assert_eq!(settings.saved_key_for_origin("http://other.example/v1"), None);
        assert_eq!(settings.saved_key_for_origin("https://api.openai.com/v1"), None);
    }

    #[test]
    fn the_legacy_flat_key_only_goes_to_the_default_entry() {
        // Settings that already have entries (so migrate() copies nothing)
        // but still carry the old flat key.
        let mut settings = legacy_settings();
        settings.models.push(entry_at("default", ProviderType::OpenAI, "https://legacy.example/v1", "m"));
        settings.models.push(entry_at("openai", ProviderType::OpenAI, "https://api.openai.com/v1", "m"));
        settings.active_model = "openai".into();
        settings.migrate();
        assert_eq!(settings.saved_key_for("default").as_deref(), Some("sk-legacy"));
        // The active entry doesn't inherit it.
        assert_eq!(settings.saved_key_for("openai"), None);
    }

    #[test]
    fn the_keyring_key_is_pinned_to_one_entry() {
        let mut settings = Settings {
            credential_store: CredentialStore::Keyring,
            active_model: "kimi-global".into(),
            ..Settings::default()
        };
        // Settings saved before the record existed: the entry the wizard
        // made active is the one the key was saved for. Pinned once.
        assert!(settings.pin_keyring_entry());
        assert_eq!(settings.keyring_entry.as_deref(), Some("kimi-global"));
        settings.active_model = "openai".into();
        assert!(!settings.pin_keyring_entry());
        assert_eq!(settings.keyring_entry.as_deref(), Some("kimi-global"));
        // Without the keyring there's nothing to pin.
        let mut file = Settings { active_model: "x".into(), ..Settings::default() };
        assert!(!file.pin_keyring_entry());
        assert_eq!(file.keyring_entry, None);
        // The record is saved, and left out when empty.
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains("\"keyring_entry\":\"kimi-global\""), "{json}");
        assert!(!serde_json::to_string(&file).unwrap().contains("keyring_entry"));
    }

    #[test]
    fn rename_and_remove_keep_keys_with_their_entry() {
        let mut settings = Settings {
            credential_store: CredentialStore::Keyring,
            keyring_entry: Some("kimi".into()),
            active_model: "kimi".into(),
            ..Settings::default()
        };
        settings.models.push(entry_at("kimi", ProviderType::OpenAI, "https://api.kimi.ai/coding/v1", "m"));
        settings.models.push(entry_at("local", ProviderType::OpenAI, "http://local-llm:8000/v1", "m"));
        settings.api_keys.insert("local".into(), "local-key".into());
        settings.rename_entry_keys("kimi", "kimi-work");
        assert_eq!(settings.keyring_entry.as_deref(), Some("kimi-work"));
        assert_eq!(settings.active_model, "kimi-work");
        settings.rename_entry_keys("local", "lab");
        assert_eq!(settings.api_keys.get("lab").map(String::as_str), Some("local-key"));
        assert!(!settings.api_keys.contains_key("local"));
        // Removing the keyring's entry forgets the record, so the key can't
        // pass to a new entry that reuses the name.
        settings.active_model = "lab".into();
        settings.models[0].name = "kimi-work".into();
        assert!(settings.remove_model("kimi-work"));
        assert_eq!(settings.keyring_entry, None);
    }

    #[test]
    fn url_host_takes_host_and_port() {
        assert_eq!(url_host("https://api.z.ai/api/coding/paas/v4"), "api.z.ai");
        assert_eq!(url_host("http://user@local-llm:8000/v1"), "local-llm:8000");
        assert_eq!(url_host("https://open.bigmodel.cn/api/paas/v4/"), "open.bigmodel.cn");
    }

    #[test]
    fn fixup_leaves_working_zhipu_global_endpoints_alone() {
        // The preset's OpenAI-format coding endpoint used to be rewritten to
        // the Anthropic one on every load; both work, so neither moves.
        let mut settings = Settings::default();
        settings.models.push(entry_at(
            "zhipu-global",
            ProviderType::OpenAI,
            "https://api.z.ai/api/coding/paas/v4",
            "glm-5.4",
        ));
        settings.models.push(entry_at(
            "zhipu-global-anthropic",
            ProviderType::Anthropic,
            "https://api.z.ai/api/anthropic",
            "glm-5.4",
        ));
        settings.fixup();
        assert_eq!(settings.models[0].api_base, "https://api.z.ai/api/coding/paas/v4");
        assert_eq!(settings.models[0].provider, ProviderType::OpenAI);
        assert_eq!(settings.models[1].api_base, "https://api.z.ai/api/anthropic");
        assert_eq!(settings.models[1].provider, ProviderType::Anthropic);
    }

    #[test]
    fn fixup_moves_retired_model_ids() {
        let mut settings = Settings::default();
        let mut kimi = entry_at(
            "kimi-global",
            ProviderType::OpenAI,
            "https://api.kimi.com/coding/v1",
            "kimi-for-coding",
        );
        kimi.available_models =
            vec!["kimi-for-coding".into(), "kimi-for-coding-highspeed".into(), "k3.1-pro".into()];
        kimi.fast_model = Some("kimi-for-coding-highspeed".into());
        settings.models.push(kimi);
        let mut mimo = entry_at(
            "xiaomi-cn",
            ProviderType::OpenAI,
            "https://token-plan-cn.xiaomimimo.com/v1",
            "mimo-v2.5-pro",
        );
        mimo.available_models = vec!["mimo-v2.5-pro".into(), "mimo-v2.5".into()];
        settings.models.push(mimo);
        // Another provider's model called the same is left alone.
        settings.models.push(entry_at(
            "router",
            ProviderType::OpenAI,
            "https://router.example.com/v1",
            "mimo-v2.5-pro",
        ));
        settings.fixup();
        let kimi = &settings.models[0];
        assert_eq!(kimi.model, "k3.1-pro");
        assert_eq!(kimi.fast_model.as_deref(), Some("k3.2-flash"));
        assert_eq!(kimi.available_models, vec!["k3.1-pro", "k3.2-flash"]);
        let mimo = &settings.models[1];
        assert_eq!(mimo.model, "mimo-v2.6-pro");
        assert_eq!(mimo.available_models, vec!["mimo-v2.6-pro", "mimo-v2.6-flash"]);
        assert_eq!(settings.models[2].model, "mimo-v2.5-pro");
        // Idempotent.
        let before = serde_json::to_string(&settings.models).unwrap();
        settings.fixup();
        assert_eq!(serde_json::to_string(&settings.models).unwrap(), before);
    }

    #[test]
    fn fixup_drops_temperature_where_the_provider_fixes_it() {
        let mut settings = Settings::default();
        for (name, provider, base) in [
            ("anthropic", ProviderType::Anthropic, "https://api.anthropic.com/v1"),
            ("minimax-cn", ProviderType::OpenAI, "https://api.minimaxi.com/v1"),
            ("xiaomi-global", ProviderType::OpenAI, "https://token-plan-sgp.xiaomimimo.com/v1"),
            ("kimi-global", ProviderType::OpenAI, "https://api.kimi.ai/coding/v1"),
        ] {
            settings.models.push(entry_at(name, provider, base, "m"));
        }
        settings.models.push(entry_at(
            "openai",
            ProviderType::OpenAI,
            "https://api.openai.com/v1",
            "m",
        ));
        settings.fixup();
        for m in &settings.models[..4] {
            assert_eq!(m.temperature, None, "{}", m.name);
        }
        assert_eq!(settings.models[4].temperature, Some(0.7));
    }

    #[test]
    fn fixup_zhipu_migration_is_idempotent() {
        let mut settings = Settings::default();
        settings.models.push(ModelEntry {
            group: "Zhipu GLM".into(),
            name: "zhipu-cn".into(),
            provider: ProviderType::OpenAI,
            api_base: "https://open.bigmodel.cn/api/coding/paas/v4".into(),
            model: "glm-5.3".into(),
            available_models: vec![],
            max_tokens: 8192,
            temperature: None,
            thinking_budget: None,
            extra_headers: None,
            context_window: None,
            fast_model: None,
        });
        settings.fixup();
        // Second run must not change an already-correct entry.
        settings.fixup();
        assert_eq!(
            settings.models[0].api_base,
            "https://open.bigmodel.cn/api/coding/paas/v4"
        );
        assert_eq!(settings.models[0].provider, ProviderType::OpenAI);
    }

    #[test]
    fn fixup_does_not_overwrite_existing_thinking_budget() {
        let mut settings = Settings::default();
        settings.models.push(ModelEntry {
            group: "Xiaomi MiMo".into(),
            name: "xiaomi-global".into(),
            provider: ProviderType::OpenAI,
            api_base: "https://token-plan-sgp.xiaomimimo.com/v1".into(),
            model: "mimo-v2.5-pro".into(),
            available_models: vec![],
            max_tokens: 32768,
            temperature: Some(0.7),
            thinking_budget: Some(16384),
            extra_headers: None,
            context_window: None,
            fast_model: None,
        });
        settings.fixup();
        assert_eq!(settings.models[0].thinking_budget, Some(16384));
    }

    #[test]
    fn fixup_ignores_unknown_providers() {
        let mut settings = Settings::default();
        settings.models.push(ModelEntry {
            group: "Custom".into(),
            name: "my-model".into(),
            provider: ProviderType::OpenAI,
            api_base: "http://localhost:8080/v1".into(),
            model: "default".into(),
            available_models: vec![],
            max_tokens: 16384,
            temperature: Some(0.7),
            thinking_budget: None,
            extra_headers: None,
            context_window: None,
            fast_model: None,
        });
        settings.fixup();
        assert_eq!(settings.models[0].temperature, Some(0.7));
        assert_eq!(settings.models[0].thinking_budget, None);
    }

    #[test]
    fn model_entry_without_fast_model_still_loads() {
        let json = r#"{"name":"x","api_base":"https://a/v1","model":"m"}"#;
        let entry: ModelEntry = serde_json::from_str(json).unwrap();
        assert_eq!(entry.fast_model, None);
        let out = serde_json::to_string(&entry).unwrap();
        assert!(!out.contains("fast_model"));
    }

    #[test]
    fn model_entry_fast_model_round_trips() {
        let json = r#"{"name":"x","api_base":"https://a/v1","model":"m","fast_model":"m-flash"}"#;
        let entry: ModelEntry = serde_json::from_str(json).unwrap();
        assert_eq!(entry.fast_model.as_deref(), Some("m-flash"));
        let back: ModelEntry = serde_json::from_str(&serde_json::to_string(&entry).unwrap()).unwrap();
        assert_eq!(back.fast_model.as_deref(), Some("m-flash"));
    }
}

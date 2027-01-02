// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Interactive first-run setup wizard.
//!
//! Guides users through provider selection, API key entry, and model configuration.
//! Works in plain terminal mode — no TUI dependency — so it operates over SSH,
//! in containers, and in CI environments.

use crate::credentials::CredentialManager;
use crate::{Config, CredentialStore, ModelEntry, ProviderType, RustyError, Settings};
use crossterm::style::Stylize;
use std::io::{self, BufRead, Write};

/// A preconfigured API provider.
#[derive(Debug, Clone)]
pub struct ProviderPreset {
    pub name: &'static str,
    /// Registry identifier used for `active_model` and per-model API keys.
    pub entry_name: &'static str,
    /// Short names `--preset` also accepts for this entry (besides `entry_name`).
    pub cli_names: &'static [&'static str],
    /// Provider group for hierarchical display: "Xiaomi", "Kimi", etc.
    pub group: &'static str,
    pub api_base: &'static str,
    pub default_model: &'static str,
    /// All model identifiers available on this endpoint.
    pub available_models: &'static [&'static str],
    pub needs_key: bool,
    /// Which backend protocol to use for this provider.
    pub provider: ProviderType,
    /// Optional extra HTTP headers to send with every request.
    pub extra_headers: Option<Vec<(&'static str, &'static str)>>,
    /// Sampling temperature. `None` leaves it to the provider: several
    /// (Anthropic, Kimi, MiniMax, MiMo) fix it and reject or ignore others.
    pub temperature: Option<f32>,
    /// Longest reply in tokens.
    pub max_tokens: u32,
    /// Context window in tokens, if documented for the default model.
    pub context_window: Option<u32>,
    /// Thinking/reasoning token budget. None means thinking is not supported.
    pub thinking_budget: Option<u32>,
    /// Cheaper model of the same provider for background work (None disables routing).
    pub fast_model: Option<&'static str>,
}

impl ProviderPreset {
    /// All available provider presets.
    pub fn all() -> Vec<Self> {
        vec![
            Self {
                name: "Xiaomi MiMo (Global)",
                entry_name: "xiaomi-global",
                cli_names: &[],
                group: "Xiaomi MiMo",
                api_base: "https://token-plan-sgp.xiaomimimo.com/v1",
                default_model: "mimo-v2.6-pro",
                available_models: &["mimo-v2.6-pro", "mimo-v2.6-flash"],
                needs_key: true,
                provider: ProviderType::OpenAI,
                extra_headers: None,
                temperature: None,
                max_tokens: 32_768,
                context_window: Some(1_048_576),
                thinking_budget: Some(4096),
                fast_model: Some("mimo-v2.6-flash"),
            },
            Self {
                name: "Xiaomi MiMo (China)",
                entry_name: "xiaomi-cn",
                cli_names: &["xiaomi", "mimo"],
                group: "Xiaomi MiMo",
                api_base: "https://token-plan-cn.xiaomimimo.com/v1",
                default_model: "mimo-v2.6-pro",
                available_models: &["mimo-v2.6-pro", "mimo-v2.6-flash"],
                needs_key: true,
                provider: ProviderType::OpenAI,
                extra_headers: None,
                temperature: None,
                max_tokens: 32_768,
                context_window: Some(1_048_576),
                thinking_budget: Some(4096),
                fast_model: Some("mimo-v2.6-flash"),
            },
            Self {
                name: "Kimi (Global)",
                entry_name: "kimi-global",
                cli_names: &[],
                group: "Kimi",
                api_base: "https://api.kimi.ai/coding/v1",
                default_model: "k3.1-pro",
                available_models: &["k3.1-pro", "k3.2-flash", "k3.1-pro-highspeed"],
                needs_key: true,
                provider: ProviderType::OpenAI,
                extra_headers: Some(vec![("X-Title", "Rusty")]),
                temperature: None,
                max_tokens: 32_768,
                context_window: Some(1_048_576),
                thinking_budget: Some(4096),
                fast_model: Some("k3.2-flash"),
            },
            Self {
                name: "Kimi (China)",
                entry_name: "kimi-cn",
                cli_names: &["kimi", "moonshot"],
                group: "Kimi",
                api_base: "https://api.kimi.com/coding/v1",
                default_model: "k3.1-pro",
                available_models: &["k3.1-pro", "k3.2-flash", "k3.1-pro-highspeed"],
                needs_key: true,
                provider: ProviderType::OpenAI,
                extra_headers: Some(vec![("X-Title", "Rusty")]),
                temperature: None,
                max_tokens: 32_768,
                context_window: Some(1_048_576),
                thinking_budget: Some(4096),
                fast_model: Some("k3.2-flash"),
            },
            Self {
                name: "DeepSeek (Global)",
                entry_name: "deepseek-global",
                cli_names: &["deepseek"],
                group: "DeepSeek",
                api_base: "https://api.deepseek.com",
                default_model: "deepseek-v4-pro",
                available_models: &["deepseek-v4-pro", "deepseek-flash"],
                needs_key: true,
                provider: ProviderType::OpenAI,
                extra_headers: None,
                temperature: None,
                max_tokens: 384_000,
                context_window: Some(1_048_576),
                thinking_budget: Some(4096),
                fast_model: Some("deepseek-flash"),
            },
            Self {
                name: "DeepSeek (China)",
                entry_name: "deepseek-cn",
                cli_names: &[],
                group: "DeepSeek",
                api_base: "https://api.deepseek.com",
                default_model: "deepseek-v4-pro",
                available_models: &["deepseek-v4-pro", "deepseek-flash"],
                needs_key: true,
                provider: ProviderType::OpenAI,
                extra_headers: None,
                temperature: None,
                max_tokens: 384_000,
                context_window: Some(1_048_576),
                thinking_budget: Some(4096),
                fast_model: Some("deepseek-flash"),
            },
            Self {
                name: "Zhipu GLM (Global)",
                entry_name: "zhipu-global",
                cli_names: &["zhipu", "glm"],
                group: "Zhipu GLM",
                api_base: "https://api.z.ai/api/coding/paas/v4",
                default_model: "glm-5.4",
                available_models: &["glm-5.4", "glm-5.3-flash", "glm-5.3"],
                needs_key: true,
                provider: ProviderType::OpenAI,
                extra_headers: None,
                temperature: None,
                max_tokens: 32_768,
                context_window: Some(512_000),
                thinking_budget: None,
                fast_model: Some("glm-5.3-flash"),
            },
            Self {
                name: "Zhipu GLM (China)",
                entry_name: "zhipu-cn",
                cli_names: &[],
                group: "Zhipu GLM",
                api_base: "https://open.bigmodel.cn/api/coding/paas/v4",
                default_model: "glm-5.4",
                available_models: &["glm-5.4", "glm-5.3-flash", "glm-5.3"],
                needs_key: true,
                provider: ProviderType::OpenAI,
                extra_headers: None,
                temperature: None,
                max_tokens: 32_768,
                context_window: Some(512_000),
                thinking_budget: None,
                fast_model: Some("glm-5.3-flash"),
            },
            Self {
                name: "MiniMax (Global)",
                entry_name: "minimax-global",
                cli_names: &["minimax"],
                group: "MiniMax",
                api_base: "https://api.minimax.io/v1",
                default_model: "MiniMax-M4",
                available_models: &["MiniMax-M4", "MiniMax-M3.1-Flash", "MiniMax-M3"],
                needs_key: true,
                provider: ProviderType::OpenAI,
                extra_headers: None,
                temperature: None,
                max_tokens: 32_768,
                context_window: Some(1_000_000),
                thinking_budget: None,
                fast_model: Some("MiniMax-M3.1-Flash"),
            },
            Self {
                name: "MiniMax (China)",
                entry_name: "minimax-cn",
                cli_names: &[],
                group: "MiniMax",
                api_base: "https://api.minimax.cn/v1",
                default_model: "MiniMax-M4",
                available_models: &["MiniMax-M4", "MiniMax-M3.1-Flash", "MiniMax-M3"],
                needs_key: true,
                provider: ProviderType::OpenAI,
                extra_headers: None,
                temperature: None,
                max_tokens: 32_768,
                context_window: Some(1_000_000),
                thinking_budget: None,
                fast_model: Some("MiniMax-M3.1-Flash"),
            },
            Self {
                name: "OpenAI",
                entry_name: "openai",
                cli_names: &[],
                group: "OpenAI",
                api_base: "https://api.openai.com/v1",
                default_model: "gpt-6.2-sol",
                available_models: &["gpt-6.2-sol", "gpt-6.3-astra", "gpt-6.1-sol", "gpt-6-luna"],
                needs_key: true,
                provider: ProviderType::OpenAI,
                extra_headers: None,
                temperature: None,
                max_tokens: 32_768,
                context_window: Some(1_050_000),
                thinking_budget: None,
                fast_model: Some("gpt-6-luna"),
            },
            Self {
                name: "Anthropic",
                entry_name: "anthropic",
                cli_names: &["claude"],
                group: "Anthropic",
                api_base: "https://api.anthropic.com/v1",
                default_model: "claude-sonnet-5-6",
                available_models: &["claude-sonnet-5-6", "claude-opus-5-6", "claude-haiku-5-5", "claude-fable-5-2"],
                needs_key: true,
                provider: ProviderType::Anthropic,
                extra_headers: None,
                temperature: None,
                max_tokens: 32_768,
                context_window: Some(1_000_000),
                thinking_budget: None,
                fast_model: Some("claude-haiku-5-5"),
            },
            Self {
                name: "Ollama (local)",
                entry_name: "ollama",
                cli_names: &[],
                group: "Ollama",
                api_base: "http://localhost:11434/v1",
                default_model: "qwen3-coder:30b",
                available_models: &["qwen3-coder:30b", "gpt-oss:20b", "gpt-oss:120b"],
                needs_key: false,
                provider: ProviderType::OpenAI,
                extra_headers: None,
                temperature: None,
                max_tokens: 16_384,
                context_window: Some(262_144),
                thinking_budget: None,
                fast_model: None,
            },
            Self {
                name: "Custom (OpenAI-compatible)",
                entry_name: "custom",
                cli_names: &[],
                group: "Custom",
                api_base: "http://localhost:8080/v1",
                default_model: "default",
                available_models: &[],
                needs_key: true,
                provider: ProviderType::OpenAI,
                extra_headers: None,
                temperature: None,
                max_tokens: 16_384,
                context_window: None,
                thinking_budget: None,
                fast_model: None,
            },
        ]
    }

    /// The registry entry this preset describes.
    pub fn to_entry(&self) -> ModelEntry {
        ModelEntry {
            group: self.group.to_string(),
            name: self.entry_name.to_string(),
            provider: self.provider,
            api_base: self.api_base.to_string(),
            model: self.default_model.to_string(),
            available_models: self.available_models.iter().map(|m| m.to_string()).collect(),
            max_tokens: self.max_tokens,
            temperature: self.temperature,
            thinking_budget: self.thinking_budget,
            extra_headers: self
                .extra_headers
                .as_ref()
                .map(|h| h.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()),
            context_window: self.context_window,
            fast_model: self.fast_model.map(str::to_string),
        }
    }

    /// The entries shown in /settings before anything is saved: every preset
    /// except the blank custom one.
    pub fn default_entries() -> Vec<ModelEntry> {
        Self::all()
            .iter()
            .filter(|p| p.entry_name != "custom")
            .map(Self::to_entry)
            .collect()
    }

    /// The preset `--preset <name>` picks: an entry name (`kimi-global`) or a
    /// short name (`kimi`).
    pub fn find(name: &str) -> Option<Self> {
        let name = name.trim().to_ascii_lowercase();
        Self::all()
            .into_iter()
            .filter(|p| p.entry_name != "custom")
            .find(|p| p.entry_name == name || p.cli_names.contains(&name.as_str()))
    }

    /// Every name `--preset` accepts, for its error message.
    pub fn cli_choices() -> Vec<&'static str> {
        Self::all()
            .iter()
            .filter(|p| p.entry_name != "custom")
            .flat_map(|p| p.cli_names.iter().copied().chain(std::iter::once(p.entry_name)))
            .collect()
    }

}

/// Check if this is the first run (no settings file exists yet).
pub fn is_first_run() -> bool {
    !Config::settings_path().exists()
}

/// Run the interactive setup wizard.
///
/// Returns `Ok(true)` if configuration was saved, `Ok(false)` if the user cancelled.
pub async fn run_setup_wizard() -> Result<bool, RustyError> {
    println!();
    println!(
        "  {}",
        "╔══════════════════════════════════════╗"
            .dark_grey()
    );
    println!(
        "  {}",
        "║                                      ║"
            .dark_grey()
    );
    println!(
        "  {}{}{}",
        "║  ".dark_grey(),
        "⚙  Rusty Setup Wizard".bold().cyan(),
        "              ║".dark_grey()
    );
    println!(
        "  {}",
        "║                                      ║"
            .dark_grey()
    );
    println!(
        "  {}",
        "╚══════════════════════════════════════╝"
            .dark_grey()
    );
    println!();
    println!(
        "  {}",
        "Configure your LLM provider to get started.".dark_grey()
    );
    println!();

    // --- Provider selection ---
    let providers = ProviderPreset::all();
    println!("  {}", "Select a provider:".bold().white());
    println!();
    for (i, p) in providers.iter().enumerate() {
        let key_hint = if p.needs_key {
            ""
        } else {
            " (no API key needed)"
        };
        println!(
            "    {} {}{}",
            format!("[{}]", i + 1).cyan(),
            p.name,
            key_hint.dark_grey()
        );
    }
    println!();

    let choice = loop {
        print!("  {} ", "▶".cyan());
        io::stdout().flush().ok();
        let input = read_line_default("1")?;
        match input.trim().parse::<usize>() {
            Ok(n) if n >= 1 && n <= providers.len() => break n - 1,
            _ => {
                println!(
                    "  {}",
                    format!("Please enter a number between 1 and {}", providers.len()).red()
                );
            }
        }
    };

    let preset = &providers[choice];
    let mut api_base = preset.api_base.to_string();
    let mut api_key_value: Option<String> = None;
    let mut credential_store = CredentialStore::SettingsFile;

    // --- Custom provider: ask for API base ---
    if preset.name.starts_with("Custom") {
        println!();
        print!("  {} API base URL [{}]: ", "▶".cyan(), preset.api_base);
        io::stdout().flush().ok();
        let base = read_line_default(preset.api_base)?;
        api_base = base.trim().to_string();
    }

    // --- API key (skip for local providers) ---
    if preset.needs_key {
        // Check if env var is already set
        let env_key = std::env::var("RUSTY_API_KEY")
            .or_else(|_| std::env::var("OPENAI_API_KEY"))
            .ok()
            .filter(|k| !k.is_empty());

        if let Some(ref key) = env_key {
            println!();
            let masked = if key.len() > 8 {
                format!("{}...{}", &key[..4], &key[key.len() - 4..])
            } else {
                "****".to_string()
            };
            println!(
                "  {} {} {}",
                "✓".green(),
                "API key detected from environment variable:".dark_grey(),
                masked.dark_grey()
            );
            api_key_value = Some(key.clone());
        } else {
            let keyring_available = CredentialManager::is_keyring_available();

            println!();
            if keyring_available {
                println!(
                    "  {}",
                    "Where would you like to store your API key?"
                        .bold()
                        .white()
                );
                println!(
                    "    {} OS Keychain / Credential Manager {}",
                    "[1]".cyan(),
                    "(recommended)".dark_grey()
                );
                println!(
                    "    {} Settings file (~/.rusty/settings.json)",
                    "[2]".cyan()
                );
                println!();
                let store_choice = loop {
                    print!("  {} ", "▶".cyan());
                    io::stdout().flush().ok();
                    let input = read_line_default("1")?;
                    match input.trim() {
                        "1" => break CredentialStore::Keyring,
                        "2" => break CredentialStore::SettingsFile,
                        _ => println!("  {}", "Please enter 1 or 2".red()),
                    }
                };
                credential_store = store_choice;
            } else {
                println!(
                    "  {}",
                    "No OS keyring detected. API key will be stored in settings file."
                        .dark_grey()
                );
                credential_store = CredentialStore::SettingsFile;
            }

            println!();
            println!(
                "  {}",
                "Enter your API key (input is hidden):".bold().white()
            );
            print!("  {} ", "▶".cyan());
            io::stdout().flush().ok();

            let key = mask_input()?;

            if key.is_empty() {
                return Err(RustyError::Config("API key is required.".to_string()));
            }

            api_key_value = Some(key);
        }
    }

    // --- Model selection ---
    println!();
    println!(
        "  {}",
        format!("Default model: {}", preset.default_model).dark_grey()
    );
    print!("  {} Model [{}]: ", "▶".cyan(), preset.default_model);
    io::stdout().flush().ok();
    let model = read_line_default(preset.default_model)?;

    // --- Connectivity test ---
    if preset.needs_key {
        if let Some(ref key) = api_key_value {
            println!();
            print!("  {} Testing connection... ", "⏳".to_string());
            io::stdout().flush().ok();

            match test_connectivity(&api_base, key, &model, preset.provider).await {
                Ok(duration) => {
                    println!(
                        "{}",
                        format!("OK ({:.1}s)", duration.as_secs_f64()).green()
                    );
                }
                Err(e) => {
                    println!("{}", format!("Failed: {e}").red());
                    println!(
                        "  {}",
                        "You can still save the config and try again later.".dark_grey()
                    );
                    print!("  {} Continue anyway? [Y/n]: ", "▶".cyan());
                    io::stdout().flush().ok();
                    let answer = read_line_default("y")?;
                    if !answer.trim().eq_ignore_ascii_case("y") {
                        println!("  {}", "Setup cancelled.".yellow());
                        return Ok(false);
                    }
                }
            }
        }
    }

    // --- Store API key ---
    // Only reassigned by the keyring read-back fallback.
    #[cfg_attr(not(feature = "os-keyring"), allow(unused_mut))]
    let mut actual_store = credential_store;
    if let Some(ref key) = api_key_value {
        match credential_store {
            CredentialStore::Keyring => {
                #[cfg(feature = "os-keyring")]
                {
                    CredentialManager::store_in_keyring(key)?;
                    // Validate read-back to catch keyring environments that
                    // silently fail (sandboxed terminals, permission issues).
                    match CredentialManager::get_from_keyring() {
                        Some(read_back) if read_back == *key => {
                            println!(
                                "  {} API key stored in OS Keychain / Credential Manager.",
                                "✓".green()
                            );
                        }
                        _ => {
                            println!(
                                "  {} Keyring write appeared to succeed but read-back failed.",
                                "⚠".yellow()
                            );
                            println!(
                                "  {}",
                                "   Falling back to settings file storage."
                                    .dark_grey()
                            );
                            actual_store = CredentialStore::SettingsFile;
                        }
                    }
                }
                #[cfg(not(feature = "os-keyring"))]
                {
                    // Unreachable: without the os-keyring feature, is_keyring_available()
                    // always returns false, so the wizard never offers Keyring as a choice.
                    let _ = key;
                    unreachable!("Keyring credential store selected without os-keyring feature");
                }
            }
            CredentialStore::SettingsFile => {
                println!("  {} API key will be saved in settings file.", "✓".green());
            }
        }
    }

    // --- Save configuration ---
    let path = Config::settings_path();
    let mut settings = if path.exists() {
        let content = std::fs::read_to_string(&path)
            .map_err(|e| RustyError::Config(format!("Failed to read settings: {e}")))?;
        // Don't silently replace an unreadable file: that would drop other model
        // entries and keys when the settings are written back.
        serde_json::from_str::<Settings>(&content).map_err(|e| {
            RustyError::Config(format!(
                "Existing settings at {} could not be parsed ({e}). Fix or move the file, then run setup again.",
                path.display()
            ))
        })?
    } else {
        Settings::default()
    };

    // Build model registry entry from the preset and user input.
    // The temperature stays the preset's: no default is added, since several
    // providers reject any value they don't set themselves.
    let entry = ModelEntry {
        api_base: api_base.trim_end_matches('/').to_string(),
        model: model.trim().to_string(),
        ..preset.to_entry()
    };
    settings.add_model(entry);
    settings.active_model = preset.entry_name.to_string();

    // Store API key in per-model settings when using settings file (or keyring fallback).
    if actual_store == CredentialStore::SettingsFile {
        if let Some(ref key) = api_key_value {
            settings.api_keys.insert(preset.entry_name.to_string(), key.clone());
        }
    }

    settings.credential_store = actual_store;
    // The keyring holds one key: record which entry it's for, so it never
    // goes to another provider's entry.
    if actual_store == CredentialStore::Keyring && api_key_value.is_some() {
        settings.keyring_entry = Some(preset.entry_name.to_string());
    }

    if let Some(parent) = path.parent() {
        crate::config::ensure_restricted_dir(parent)
            .map_err(|e| RustyError::Config(format!("Failed to create config dir: {e}")))?;
    }
    let json = serde_json::to_string_pretty(&settings)
        .map_err(|e| RustyError::Config(format!("Failed to serialize settings: {e}")))?;
    std::fs::write(&path, json)
        .map_err(|e| RustyError::Config(format!("Failed to write settings: {e}")))?;
    // The file may hold API keys in plain text.
    crate::config::set_restrictive_file_permissions(&path);

    println!();
    println!("  {} {}", "✓".green(), "Configuration saved!".bold().green());
    println!();
    Ok(true)
}

/// Lightweight connectivity test.
///
/// Makes a minimal request to verify the API key is valid and the endpoint
/// is reachable.  Adapts the endpoint path and auth header based on the
/// provider type (OpenAI vs Anthropic).
async fn test_connectivity(
    api_base: &str,
    api_key: &str,
    model: &str,
    provider: ProviderType,
) -> Result<std::time::Duration, RustyError> {
    let base = api_base.trim_end_matches('/');

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent(crate::rusty_user_agent())
        .build()
        .map_err(|e| RustyError::Http(format!("Failed to create HTTP client: {e}")))?;

    let start = std::time::Instant::now();

    let resp = match provider {
        ProviderType::Anthropic => {
            // Anthropic Messages API: POST {base}/messages
            let url = format!("{base}/messages");
            let body = serde_json::json!({
                "model": model,
                "messages": [{"role": "user", "content": "Hi"}],
                "max_tokens": 1,
            });
            client
                .post(&url)
                .header("x-api-key", api_key)
                .header("anthropic-version", "2023-06-01")
                .header("Content-Type", "application/json")
                .body(body.to_string())
                .send()
                .await
                .map_err(|e| RustyError::Http(format!("Connection failed: {e}")))?
        }
        ProviderType::OpenAI => {
            // OpenAI Chat Completions: POST {base}/chat/completions
            let url = format!("{base}/chat/completions");
            let body = serde_json::json!({
                "model": model,
                "messages": [{"role": "user", "content": "Hi"}],
                "max_tokens": 1,
            });
            client
                .post(&url)
                .header("Authorization", format!("Bearer {api_key}"))
                .header("Content-Type", "application/json")
                .body(body.to_string())
                .send()
                .await
                .map_err(|e| RustyError::Http(format!("Connection failed: {e}")))?
        }
    };

    let status = resp.status();
    let elapsed = start.elapsed();

    if status.is_success() {
        Ok(elapsed)
    } else {
        let text = resp.text().await.unwrap_or_default();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            Err(RustyError::Auth(format!(
                "Authentication failed ({}): check your API key",
                status.as_u16()
            )))
        } else {
            Err(RustyError::Http(format!(
                "HTTP {} — {}",
                status.as_u16(),
                truncate(&text, 200)
            )))
        }
    }
}

/// Read a line from stdin, using `default` if the user just presses Enter.
fn read_line_default(default: &str) -> Result<String, RustyError> {
    let stdin = io::stdin();
    let mut line = String::new();
    stdin
        .lock()
        .read_line(&mut line)
        .map_err(|e| RustyError::Config(format!("Input error: {e}")))?;
    let trimmed = line.trim();
    if trimmed.is_empty() {
        Ok(default.to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

/// Read input with password masking (characters displayed as `*`).
fn mask_input() -> Result<String, RustyError> {
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

    enable_raw_mode().map_err(|e| RustyError::Config(format!("Failed to enable raw mode: {e}")))?;

    let result = (|| -> io::Result<String> {
        let mut input = String::new();
        let stdout = io::stdout();
        let mut stdout = stdout.lock();

        loop {
            if crossterm::event::poll(std::time::Duration::from_secs(300))? {
                if let crossterm::event::Event::Key(key_event) = crossterm::event::read()? {
                    match key_event.code {
                        crossterm::event::KeyCode::Enter => {
                            write!(stdout, "\r\n")?;
                            stdout.flush()?;
                            break;
                        }
                        crossterm::event::KeyCode::Char(c) => {
                            input.push(c);
                            write!(stdout, "*")?;
                            stdout.flush()?;
                        }
                        crossterm::event::KeyCode::Backspace => {
                            if input.pop().is_some() {
                                // Clear the line and reprint masked input
                                write!(stdout, "\r")?;
                                for _ in 0..100 {
                                    write!(stdout, " ")?;
                                }
                                write!(stdout, "\r  ▶ ")?;
                                for _ in 0..input.len() {
                                    write!(stdout, "*")?;
                                }
                                stdout.flush()?;
                            }
                        }
                        crossterm::event::KeyCode::Esc => {
                            input.clear();
                            write!(stdout, "\r\n")?;
                            stdout.flush()?;
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }

        Ok(input)
    })();

    disable_raw_mode().map_err(|e| RustyError::Config(format!("Failed to disable raw mode: {e}")))?;

    result.map_err(|e| RustyError::Config(format!("Input error: {e}")))
}

/// Truncate a string to `max_len` characters, appending "..." if truncated.
fn truncate(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        s.to_string()
    } else {
        format!("{}...", &s[..max_len])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_presets_count() {
        assert_eq!(ProviderPreset::all().len(), 14);
    }

    #[test]
    fn provider_presets_have_names() {
        let presets = ProviderPreset::all();
        assert_eq!(presets[0].name, "Xiaomi MiMo (Global)");
        assert_eq!(presets[1].name, "Xiaomi MiMo (China)");
        assert_eq!(presets[2].name, "Kimi (Global)");
        assert_eq!(presets[3].name, "Kimi (China)");
        assert_eq!(presets[4].name, "DeepSeek (Global)");
        assert_eq!(presets[5].name, "DeepSeek (China)");
        assert_eq!(presets[6].name, "Zhipu GLM (Global)");
        assert_eq!(presets[7].name, "Zhipu GLM (China)");
        assert_eq!(presets[8].name, "MiniMax (Global)");
        assert_eq!(presets[9].name, "MiniMax (China)");
        assert_eq!(presets[10].name, "OpenAI");
        assert_eq!(presets[11].name, "Anthropic");
        assert_eq!(presets[12].name, "Ollama (local)");
        assert!(presets[13].name.starts_with("Custom"));
    }

    #[test]
    fn provider_presets_have_entry_names() {
        let presets = ProviderPreset::all();
        assert_eq!(presets[0].entry_name, "xiaomi-global");
        assert_eq!(presets[1].entry_name, "xiaomi-cn");
        assert_eq!(presets[2].entry_name, "kimi-global");
        assert_eq!(presets[3].entry_name, "kimi-cn");
        assert_eq!(presets[4].entry_name, "deepseek-global");
        assert_eq!(presets[5].entry_name, "deepseek-cn");
        assert_eq!(presets[6].entry_name, "zhipu-global");
        assert_eq!(presets[7].entry_name, "zhipu-cn");
        assert_eq!(presets[8].entry_name, "minimax-global");
        assert_eq!(presets[9].entry_name, "minimax-cn");
        assert_eq!(presets[10].entry_name, "openai");
        assert_eq!(presets[11].entry_name, "anthropic");
        assert_eq!(presets[12].entry_name, "ollama");
        assert_eq!(presets[13].entry_name, "custom");
    }

    #[test]
    fn provider_presets_have_groups() {
        let presets = ProviderPreset::all();
        assert_eq!(presets[0].group, "Xiaomi MiMo");
        assert_eq!(presets[2].group, "Kimi");
        assert_eq!(presets[4].group, "DeepSeek");
        assert_eq!(presets[10].group, "OpenAI");
    }

    #[test]
    fn provider_presets_have_available_models() {
        let presets = ProviderPreset::all();
        // OpenAI should have multiple models
        let openai = &presets[10];
        assert!(!openai.available_models.is_empty());
        assert!(openai.available_models.contains(&"gpt-6.1-sol"));

        let ollama = &presets[12];
        assert_eq!(ollama.default_model, "qwen3-coder:30b");
        assert_eq!(ollama.available_models.len(), 3);
    }

    #[test]
    fn preset_names_resolve() {
        assert_eq!(ProviderPreset::find("kimi").unwrap().entry_name, "kimi-cn");
        assert_eq!(ProviderPreset::find("Kimi-Global").unwrap().entry_name, "kimi-global");
        assert_eq!(ProviderPreset::find("claude").unwrap().entry_name, "anthropic");
        assert_eq!(ProviderPreset::find("xiaomi").unwrap().entry_name, "xiaomi-cn");
        assert!(ProviderPreset::find("custom").is_none());
        assert!(ProviderPreset::find("nope").is_none());
        let choices = ProviderPreset::cli_choices();
        assert!(choices.contains(&"minimax") && choices.contains(&"zhipu-cn"));
        // Every name points at exactly one preset.
        let mut seen = std::collections::HashSet::new();
        for c in &choices {
            assert!(seen.insert(*c), "{c} is listed twice");
        }
    }

    #[test]
    fn presets_are_consistent() {
        for p in ProviderPreset::all() {
            if p.entry_name == "custom" {
                continue;
            }
            assert_eq!(p.available_models.first(), Some(&p.default_model), "{}", p.name);
            if let Some(fast) = p.fast_model {
                assert!(p.available_models.contains(&fast), "{}", p.name);
            }
            assert!(p.max_tokens > 0, "{}", p.name);
            // No preset sends a temperature: the providers' defaults apply.
            assert_eq!(p.temperature, None, "{}", p.name);
        }
        let entries = ProviderPreset::default_entries();
        assert_eq!(entries.len(), ProviderPreset::all().len() - 1);
        let kimi = entries.iter().find(|e| e.name == "kimi-global").unwrap();
        assert_eq!(kimi.api_base, "https://api.kimi.ai/coding/v1");
        assert_eq!(kimi.extra_headers.as_ref().unwrap()["X-Title"], "Rusty");
    }

    #[test]
    fn ollama_does_not_need_key() {
        let presets = ProviderPreset::all();
        let ollama = presets.iter().find(|p| p.name.contains("Ollama")).unwrap();
        assert!(!ollama.needs_key);
    }

    #[test]
    fn all_cloud_providers_need_key() {
        let presets = ProviderPreset::all();
        for p in &presets {
            if p.name.contains("Ollama") {
                continue;
            }
            assert!(p.needs_key, "{} should need an API key", p.name);
        }
    }

    #[test]
    fn provider_api_bases_are_well_formed() {
        let presets = ProviderPreset::all();
        for p in &presets {
            assert!(
                p.api_base.starts_with("http://") || p.api_base.starts_with("https://"),
                "{} api_base should start with http(s)://: {}",
                p.name,
                p.api_base
            );
        }
    }

    #[test]
    fn truncate_short_string() {
        assert_eq!(truncate("hello", 10), "hello");
    }

    #[test]
    fn truncate_long_string() {
        let result = truncate("hello world this is a long string", 10);
        assert_eq!(result, "hello worl...");
    }

    #[test]
    fn truncate_exact_length() {
        assert_eq!(truncate("hello", 5), "hello");
    }
}
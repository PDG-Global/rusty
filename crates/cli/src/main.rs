// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

use anyhow::Result;
use clap::Parser;
use crossterm::{
    event::{self, Event, KeyCode},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use crossterm::event::{EnableBracketedPaste, DisableBracketedPaste};
use ratatui::{backend::CrosstermBackend, Terminal};
use rusty_agent::{Agent, AgentCallbacks};
use rusty_core::CancelToken;
use rusty_core::permissions::{PermissionDecision, PermissionRequest};
use rusty_core::ContentBlock;
use rusty_core::{Config, ConversationSession, PermissionMode, Settings};
use rusty_core::setup_wizard::{run_setup_wizard, is_first_run};
use rusty_core::config::ensure_restricted_dir;
use rusty_provider::ProviderConfig;
use rusty_tools::{all_tools, Tool};
use rusty_keymap as keymap_lib;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tracing::info;

mod stream_json;

#[derive(Parser, Debug)]
#[command(name = "rusty", version, about = "Lightweight AI coding agent")]
struct Args {
    /// Initial prompt (non-interactive mode)
    #[arg(short = 'p', long)]
    prompt: Option<String>,

    /// Model to use
    #[arg(short, long)]
    model: Option<String>,

    /// API base URL
    #[arg(long)]
    api_base: Option<String>,

    /// API provider preset: xiaomi, kimi, deepseek, zhipu, minimax, openai, anthropic,
    /// ollama, or an entry name such as kimi-global
    #[arg(long)]
    preset: Option<String>,

    /// Fast model ID for background work (suggestions, checkpoints, compaction, explore sub-agents)
    #[arg(long, conflicts_with = "no_fast_model")]
    fast_model: Option<String>,

    /// Disable fast-model routing; all background work uses the main model
    #[arg(long)]
    no_fast_model: bool,

    /// API key. Goes wherever Rusty is pointed, like RUSTY_API_KEY.
    /// (A shell-wide OPENAI_API_KEY is only sent to OpenAI's API.)
    #[arg(long)]
    api_key: Option<String>,

    /// Working directory
    #[arg(long)]
    cwd: Option<PathBuf>,

    /// Permission mode
    #[arg(long, value_enum, default_value = "default")]
    permissions: PermissionModeArg,

    /// Resume session by ID
    #[arg(long)]
    resume: Option<String>,

    /// Start a new session under a host-chosen ID (1-128 chars of
    /// [A-Za-z0-9_-]); loads it for this project if it already exists,
    /// otherwise starts fresh. Mutually exclusive with --resume.
    #[arg(long, conflicts_with = "resume")]
    session_id: Option<String>,

    /// How the approval prompts answer: `default` asks (a host, in
    /// stream-json mode), `yolo` skips the prompt tier — plan mode,
    /// protected-path refusals, rule denies and the OS sandbox still
    /// apply. Yolo requires OS sandbox enforcement.
    #[arg(long, value_enum, default_value = "default")]
    approval_mode: ApprovalModeArg,

    /// List saved sessions
    #[arg(long)]
    list_sessions: bool,

    /// Verbose output
    #[arg(short, long)]
    verbose: bool,

    /// Max turns before stopping
    #[arg(long)]
    max_turns: Option<u32>,

    /// Max tokens per response
    #[arg(long)]
    max_tokens: Option<u32>,

    /// Temperature
    #[arg(long)]
    temperature: Option<f32>,

    /// Thinking/reasoning token budget
    #[arg(long)]
    thinking_budget: Option<u32>,

    /// Thinking level (minimal, normal, deep)
    #[arg(long, value_enum)]
    thinking_level: Option<ThinkingLevelArg>,

    /// No TUI, just print responses
    #[arg(long)]
    headless: bool,

    /// Input format: `stream-json` speaks the host-driven protocol
    /// (docs/design/oar-stream-json.md). Must be paired with
    /// `--output-format stream-json`.
    #[arg(long, value_enum, conflicts_with_all = ["prompt", "headless", "setup", "list_sessions"])]
    input_format: Option<StreamJsonFormatArg>,

    /// Output format: `stream-json` speaks the host-driven protocol.
    /// Must be paired with `--input-format stream-json`.
    #[arg(long, value_enum, conflicts_with_all = ["prompt", "headless", "setup", "list_sessions"])]
    output_format: Option<StreamJsonFormatArg>,

    /// Seconds to wait for a host approval answer in stream-json mode
    /// before denying (fail-closed).
    #[arg(long, default_value_t = 120)]
    approval_timeout: u64,

    /// Run the interactive first-run setup wizard
    #[arg(long)]
    setup: bool,

    /// Path to a JSON keymap file for custom key bindings
    #[arg(long)]
    keymap: Option<PathBuf>,
}

/// Maximum output tokens for background (fast model) requests.
const FAST_MODEL_MAX_TOKENS: u32 = 4096;

/// The directories a sandboxed command can write: the working directory
/// (the workspace root), the host temp directory and a host-set
/// `CARGO_TARGET_DIR`. `RUSTY_HOME` must not live inside any of them.
fn sandbox_write_roots(working_dir: &Path) -> Vec<PathBuf> {
    let mut roots = vec![working_dir.to_path_buf()];
    roots.push(
        std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir),
    );
    if let Some(target) = std::env::var_os("CARGO_TARGET_DIR") {
        roots.push(PathBuf::from(target));
    }
    roots
}

/// The directories a sandboxed command can read that a store must not
/// live inside: the system roots and the toolchain homes (whose credential
/// files hold the same tokens the environment filter strips).
fn sandbox_read_roots() -> Vec<PathBuf> {
    let get = |k: &str| {
        std::env::var_os(k)
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
    };
    let mut roots = rusty_core::sandbox::system_roots();
    let (cargo, rustup) = rusty_core::sandbox::toolchain_homes(get, dirs::home_dir().as_deref());
    roots.extend(cargo);
    roots.extend(rustup);
    roots
}

/// Build the fast provider used for background work. Returns `None` when no fast
/// model is set, it matches the main model, or the provider cannot be created.
/// The fast model for a registry entry. Entries saved before `fast_model`
/// existed fall back to the matching built-in preset (same name and endpoint).
fn entry_fast_model(entry: &rusty_core::ModelEntry) -> Option<String> {
    entry.fast_model.clone().or_else(|| {
        rusty_tui::model_registry::default_model_list()
            .into_iter()
            .find(|d| d.name == entry.name && d.api_base == entry.api_base)
            .and_then(|d| d.fast_model)
    })
}

/// Wrap a fast provider so a failing fast model falls back to the main one.
fn with_fallback(
    fast: Option<Arc<dyn rusty_provider::LlmProvider>>,
    main: &Arc<dyn rusty_provider::LlmProvider>,
) -> Option<Arc<dyn rusty_provider::LlmProvider>> {
    fast.map(|f| {
        Arc::new(rusty_provider::FallbackProvider::new(f, main.clone()))
            as Arc<dyn rusty_provider::LlmProvider>
    })
}

fn build_fast_provider(
    provider_type: rusty_core::ProviderType,
    api_key: String,
    api_base: String,
    extra_headers: Option<std::collections::HashMap<String, String>>,
    main_model: &str,
    fast_model: Option<&str>,
    temperature: Option<f32>,
) -> Option<Arc<dyn rusty_provider::LlmProvider>> {
    let fast = fast_model.filter(|m| !m.is_empty() && *m != main_model)?;
    match rusty_provider::create_provider(
        provider_type,
        ProviderConfig {
            api_key,
            api_base,
            model: fast.to_string(),
            max_tokens: FAST_MODEL_MAX_TOKENS,
            temperature,
            thinking_budget: None,
            extra_headers,
        },
    ) {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::warn!("Could not create fast-model provider, using main model: {e}");
            None
        }
    }
}

#[derive(clap::ValueEnum, Clone, Debug)]
enum PermissionModeArg {
    Default,
    AcceptEdits,
    Bypass,
    Plan,
}

#[derive(clap::ValueEnum, Clone, Debug)]
enum ApprovalModeArg {
    Default,
    Yolo,
}

/// The only wire format stream-json mode speaks. Any other value is
/// rejected by clap.
#[derive(clap::ValueEnum, Clone, Debug)]
enum StreamJsonFormatArg {
    #[value(name = "stream-json")]
    StreamJson,
}

impl From<ApprovalModeArg> for rusty_core::permissions::ApprovalMode {
    fn from(arg: ApprovalModeArg) -> Self {
        match arg {
            ApprovalModeArg::Default => rusty_core::permissions::ApprovalMode::Default,
            ApprovalModeArg::Yolo => rusty_core::permissions::ApprovalMode::Yolo,
        }
    }
}

#[derive(clap::ValueEnum, Clone, Debug)]
enum ThinkingLevelArg {
    Minimal,
    Normal,
    Deep,
    Extended,
}

impl From<ThinkingLevelArg> for rusty_core::ThinkingLevel {
    fn from(arg: ThinkingLevelArg) -> Self {
        match arg {
            ThinkingLevelArg::Minimal => rusty_core::ThinkingLevel::Minimal,
            ThinkingLevelArg::Normal => rusty_core::ThinkingLevel::Normal,
            ThinkingLevelArg::Deep => rusty_core::ThinkingLevel::Deep,
            ThinkingLevelArg::Extended => rusty_core::ThinkingLevel::Extended,
        }
    }
}

impl From<PermissionModeArg> for PermissionMode {
    fn from(arg: PermissionModeArg) -> Self {
        match arg {
            PermissionModeArg::Default => PermissionMode::Default,
            PermissionModeArg::AcceptEdits => PermissionMode::AcceptEdits,
            PermissionModeArg::Bypass => PermissionMode::BypassPermissions,
            PermissionModeArg::Plan => PermissionMode::Plan,
        }
    }
}

/// Extract key memories from a completed session and save them to the project memory store.
/// This runs heuristically (no LLM call) to avoid adding latency at session end.
async fn extract_and_save_session_memories(
    session: &rusty_core::ConversationSession,
    working_dir: &std::path::Path,
) -> anyhow::Result<()> {
    // Build a simple transcript from the conversation
    let mut transcript = String::new();
    for msg in &session.messages {
        let text = msg.get_all_text();
        if !text.is_empty() {
            transcript.push_str(&text);
            transcript.push('\n');
        }
    }

    if transcript.len() < 200 {
        return Ok(());
    }

    let memories =
        rusty_core::session_memory::extract_memories_from_transcript(&transcript, &session.id).await;

    if memories.is_empty() {
        return Ok(());
    }

    let mut store =
        rusty_core::session_memory::SessionMemoryStore::for_working_dir(working_dir).await;
    store.add_memories(memories);
    store.save().await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    // Determine log directory (RUSTY_LOG_DIR env, or platform-appropriate cache dir)
    let log_dir = std::env::var("RUSTY_LOG_DIR").unwrap_or_else(|_| {
        dirs::cache_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
            .join("rusty")
            .to_string_lossy()
            .into_owned()
    });
    // Best-effort directory creation — fall back to /tmp if it fails
    let _ = ensure_restricted_dir(std::path::Path::new(&log_dir));
    let log_path = std::path::Path::new(&log_dir).join("debug.log");

    // Open log file — create atomically with restrictive permissions if new,
    // or open in append mode if it already exists.
    let log_file = {
        use std::os::unix::fs::OpenOptionsExt;
        // Try atomic creation with restricted permissions
        match std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&log_path)
        {
            Ok(f) => Some(f),
            Err(_) if log_path.exists() => {
                // File already exists, open in append mode
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&log_path)
                    .ok()
            }
            Err(_) => None,
        }
    };

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));

    match log_file {
        Some(_file) => {
            let log_path_clone = log_path.clone();
            tracing_subscriber::fmt()
                .with_writer(move || {
                    std::fs::OpenOptions::new()
                        .append(true)
                        .open(&log_path_clone)
                        .unwrap()
                })
                .with_env_filter(filter)
                .init();
        }
        None => {
            // Last resort: stderr (headless mode may tolerate this)
            tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .with_env_filter(filter)
                .init();
        }
    }

    let args = Args::parse();

    // Stream-json mode needs both format flags together.
    if args.input_format.is_some() != args.output_format.is_some() {
        return Err(anyhow::anyhow!(
            "--input-format and --output-format must be used together"
        ));
    }

    // Add a startup log line so we know where logs are written
    info!("Log file: {}", log_path.display());

    // Handle --setup or auto-detect first run.
    // Skip auto-setup in headless/prompt mode — it blocks automated callers.
    // Explicit --setup still works in any mode.
    let is_headless = args.prompt.is_some() || args.headless || args.input_format.is_some();
    let needs_setup = args.setup || (!is_headless && is_first_run());
    if needs_setup {
        if !args.setup {
            eprintln!("No configuration found. Starting setup wizard...");
            eprintln!();
        }
        let completed = run_setup_wizard().await?;
        if !completed {
            // User cancelled the wizard
            eprintln!("Setup cancelled.");
            std::process::exit(1);
        }
        // Re-load settings after wizard saved them
        // If wizard completed successfully, we have credentials; continue to normal flow
        // unless --setup was explicit (then exit after wizard)
        if args.setup {
            // Also auto-detect first run: if no settings file existed, the wizard
            // already created it. If it was explicitly --setup, just exit.
            eprintln!("Setup complete! Run `rusty` to start using the agent.");
            return Ok(());
        }
    }

    let working_dir = args
        .cwd
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let sessions_dir = rusty_core::Config::sessions_dir(&working_dir);

    // Handle --list-sessions early exit
    if args.list_sessions {
        // Run session cleanup in background before listing
        let _ = rusty_core::ConversationSession::cleanup(&sessions_dir).await;
        let sessions = rusty_core::ConversationSession::list(&sessions_dir).await?;
        if sessions.is_empty() {
            println!("No saved sessions.");
        } else {
            println!("Saved sessions:");
            for s in &sessions {
                let msg_count = s.messages.len();
                let preview = s.title(60);
                println!(
                    "  {} | {} msgs | {} | {}",
                    &s.id[..8],
                    msg_count,
                    s.model,
                    s.updated_at.format("%Y-%m-%d %H:%M")
                );
                if !preview.is_empty() {
                    println!("    {preview}");
                }
            }
        }
        return Ok(());
    }

    // Load config
    let settings = Settings::load().await.unwrap_or_default();
    // Say what loading changed about where requests go (before the TUI starts).
    for notice in &settings.notices {
        eprintln!("rusty: {notice}");
    }
    let mut config = Config::default();

    // Fire-and-forget session cleanup: remove sessions older than 30 days
    let cleanup_dir = sessions_dir.clone();
    tokio::spawn(async move {
        let _ = rusty_core::ConversationSession::cleanup(&cleanup_dir).await;
    });

    // Apply preset first (can be overridden by explicit flags). Presets come
    // from the same table as the setup wizard and /settings.
    if let Some(preset) = &args.preset {
        match rusty_core::setup_wizard::ProviderPreset::find(preset) {
            Some(p) => {
                config.api_base = Some(p.api_base.to_string());
                config.provider_type = p.provider;
                config.fast_model = p.fast_model.map(str::to_string);
                config.temperature = p.temperature;
                if config.context_window.is_none() {
                    config.context_window = p.context_window;
                }
                if args.model.is_none() {
                    config.model = p.default_model.to_string();
                }
            }
            None => {
                eprintln!("Unknown preset: {preset}");
                eprintln!(
                    "Available presets: {}",
                    rusty_core::setup_wizard::ProviderPreset::cli_choices().join(", ")
                );
                std::process::exit(1);
            }
        }
    }

    // Apply settings/registry defaults (model registry takes priority over legacy fields)
    // An explicit --preset selects the provider, so it bypasses the active registry
    // entry (whose model, provider type and headers belong to another provider).
    let active_entry = if args.preset.is_some() {
        None
    } else {
        settings.active_model_entry().cloned()
    };
    let permanent_allowlist = settings.allowed_tools_set();

    if let Some(ref entry) = active_entry {
        // Use model registry as the primary source of defaults
        if config.api_base.is_none() {
            config.api_base = Some(entry.api_base.clone());
        }
        config.model = entry.model.clone();
        if args.max_tokens.is_none() {
            config.max_tokens = entry.max_tokens;
        }
        if args.temperature.is_none() {
            config.temperature = config.temperature.or(entry.temperature);
        }
        if args.thinking_budget.is_none() {
            config.thinking_budget = entry.thinking_budget;
        }
        if config.context_window.is_none() {
            config.context_window = entry.context_window;
        }
        config.fast_model = entry_fast_model(entry);
    } else {
        // Legacy flat settings — only fill gaps not set by preset/CLI
        if config.api_base.is_none() {
            if let Some(base) = args.api_base.clone().or(settings.api_base.clone()) {
                config.api_base = Some(base);
            }
        }
        if args.preset.is_none() {
            if let Some(model) = settings.default_model.clone() {
                config.model = model;
            }
        }
    }

    // CLI overrides (always win over presets, registry, and legacy settings)
    if let Some(base) = args.api_base.clone() {
        config.api_base = Some(base);
    }
    if let Some(model) = args.model {
        config.model = model;
    }
    if args.no_fast_model {
        config.fast_model = None;
    } else if let Some(fast) = args.fast_model.clone() {
        config.fast_model = Some(fast);
    }
    if let Some(max_tokens) = args.max_tokens {
        config.max_tokens = max_tokens;
    }
    if let Some(max_turns) = args.max_turns {
        config.max_turns = max_turns;
    }
    if let Some(temp) = args.temperature {
        config.temperature = Some(temp);
    }
    if let Some(budget) = args.thinking_budget {
        config.thinking_budget = Some(budget);
    }
    if let Some(level) = args.thinking_level {
        config.thinking_level = Some(level.into());
    } else if config.thinking_level.is_none() {
        config.thinking_level = settings.thinking_level;
    }
    config.verbose = args.verbose;
    config.permission_mode = args.permissions.into();
    // The OS sandbox enforces only where a platform mechanism exists; say so
    // on the user's screen (not just in tool results) while one is pending.
    if config.permission_mode != PermissionMode::BypassPermissions
        && !rusty_core::sandbox::enforcement_available()
    {
        eprintln!(
            "warning: OS-level sandboxing is not active on this platform yet; \
             commands run with the environment allowlist and static checks only."
        );
    }
    // Approval mode: yolo replaces the approval prompts. It removes the
    // human from the prompt tier, so it runs only where the kernel can be
    // relied on: never alongside --permissions bypass (between them the
    // two flags would leave nothing at all), and only where the OS sandbox
    // is enforced. With those in place the protected-set guard around
    // every bash command covers what the prompts used to catch.
    let approval_mode: rusty_core::permissions::ApprovalMode = args.approval_mode.into();
    if approval_mode == rusty_core::permissions::ApprovalMode::Yolo {
        if config.permission_mode == PermissionMode::BypassPermissions {
            return Err(anyhow::anyhow!(
                "--approval-mode yolo cannot be combined with --permissions bypass: \
                 yolo removes the approval prompts and bypass removes the permission \
                 checks, leaving nothing to guard the paths that get code execution later"
            ));
        }
        if !rusty_core::sandbox::enforcement_available() {
            return Err(anyhow::anyhow!(
                "--approval-mode yolo needs OS-level sandbox enforcement, which is \
                 not available on this platform yet"
            ));
        }
    }
    // Host-chosen session ids become path segments; refuse anything else
    // before it can reach the filesystem.
    for (flag, id) in [
        ("--resume", args.resume.as_deref()),
        ("--session-id", args.session_id.as_deref()),
    ] {
        if let Some(id) = id {
            rusty_core::validate_session_id(id).map_err(|e| anyhow::anyhow!("{flag}: {e}"))?;
        }
    }
    // A host-set RUSTY_HOME holds the API key and the permanent allowlist;
    // it must be absolute and must not sit inside anything the sandbox can
    // write or read. Checked against the canonicalised paths, so a symlink
    // cannot hide the containment.
    if let Err(e) = rusty_core::home_isolation_violation(
        |k| std::env::var_os(k),
        &sandbox_write_roots(&working_dir),
        &sandbox_read_roots(),
    ) {
        return Err(anyhow::anyhow!("refusing to start: {e}"));
    }
    // Where requests go: --api-base, else the active entry, else (with no
    // entry) --preset, the legacy base or OPENAI_BASE_URL. There is no
    // built-in default, so a key never goes to a provider nobody chose.
    let target_base = match &active_entry {
        Some(entry) => Some(config.api_base.clone().unwrap_or_else(|| entry.api_base.clone())),
        None => config.resolve_api_base(),
    };
    let Some(target_base) = target_base else {
        eprintln!("No API endpoint configured.");
        eprintln!("Run `rusty --setup`, or pass --preset or --api-base.");
        std::process::exit(1);
    };
    let Some(target_origin) = rusty_core::api_origin(&target_base) else {
        eprintln!("Not a usable API base URL: {target_base}");
        eprintln!("It needs to start with http:// or https:// and name a host.");
        std::process::exit(1);
    };
    // The active entry only counts while requests still go to its server:
    // its saved key and its headers (which can carry auth) stay with it.
    let entry_at_target = active_entry
        .as_ref()
        .filter(|e| rusty_core::api_origin(&e.api_base).as_ref() == Some(&target_origin));
    let entry_headers = entry_at_target.and_then(|e| e.extra_headers.clone());

    // The key, in order: --api-key or RUSTY_API_KEY (explicit, they go to the
    // target); OPENAI_API_KEY only if the target is OpenAI's API or its
    // OPENAI_BASE_URL; then a key saved for the target's origin.
    let api_key = args
        .api_key
        .clone()
        .filter(|k| !k.is_empty())
        .or_else(rusty_core::rusty_env_key)
        .or_else(|| rusty_core::openai_env_key_for(&target_base))
        .or_else(|| match entry_at_target {
            Some(entry) => settings.saved_key_for(&entry.name),
            None => settings.saved_key_for_origin(&target_base),
        })
        // A server on this machine (Ollama, llama.cpp, vLLM) usually takes no
        // key: go without one rather than stop or rerun setup.
        .or_else(|| rusty_core::is_local_base(&target_base).then(String::new));
    if api_key.is_none() && (args.api_base.is_some() || args.preset.is_some()) {
        eprintln!("No key for {target_origin}: none is saved for it.");
        eprintln!("Pass --api-key or set RUSTY_API_KEY.");
        std::process::exit(1);
    }
    let api_key = match api_key {
        Some(key) => key,
        None if is_headless => {
            eprintln!("No API key configured.");
            eprintln!("Run `rusty --setup`, or pass --api-key or set RUSTY_API_KEY.");
            std::process::exit(1);
        }
        None => {
            eprintln!("No API key configured.");
            eprintln!();
            eprintln!("Let's run the setup wizard to configure your provider.");
            eprintln!();

            // Auto-launch setup wizard when no key is found
            let completed = run_setup_wizard().await?;
            if !completed {
                std::process::exit(1);
            }
            // Everything above was read before setup. Start again rather than
            // pair the new key with the old endpoint.
            eprintln!("Setup complete! Run `rusty` again to start.");
            return Ok(());
        }
    };

    // Create provider via factory — routes to the right implementation
    // based on the model entry's ProviderType.
    // We use `config` (not the raw entry) so that CLI overrides (--model, --api-base)
    // are respected even when a registry entry is active.
    let fast_api_key = api_key.clone();
    let provider: Arc<dyn rusty_provider::LlmProvider> = if let Some(ref entry) = active_entry {
        rusty_provider::create_provider(
            entry.provider,
            ProviderConfig {
                api_key,
                api_base: target_base.clone(),
                model: config.model.clone(),
                max_tokens: config.max_tokens,
                temperature: config.temperature,
                thinking_budget: config.thinking_budget,
                extra_headers: entry_headers.clone(),
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?
    } else {
        // Legacy path: no registry entry, build config from flat fields
        rusty_provider::create_provider(
            config.provider_type,
            ProviderConfig {
                api_key,
                api_base: target_base.clone(),
                model: config.model.clone(),
                max_tokens: config.max_tokens,
                temperature: config.temperature,
                thinking_budget: config.thinking_budget,
                extra_headers: None,
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?
    };

    // Second provider for background work: same type, base URL, key and headers,
    // but the fast model, no thinking budget and a small output cap.
    let fast_provider = build_fast_provider(
        active_entry.as_ref().map(|e| e.provider).unwrap_or(config.provider_type),
        fast_api_key,
        target_base.clone(),
        entry_headers.clone(),
        &config.model,
        config.fast_model.as_deref(),
        config.temperature,
    );
    let fast_provider = with_fallback(fast_provider, &provider);

    // Build system prompt (must happen before make_agent_tool so sub-agents
    // receive the full context including AGENTS.md/CLAUDE.md, platform info, etc.)
    // Load stored memories for injection into system prompt
    let project_memory = rusty_core::memory::ProjectMemory::load_for_project(&working_dir)
        .await
        .unwrap_or_else(|_| rusty_core::memory::ProjectMemory::new(working_dir.to_string_lossy().to_string()));
    let memory_context = project_memory.format_for_context();

    // Load session memories (auto-extracted from previous sessions)
    let session_memory_store = rusty_core::session_memory::SessionMemoryStore::for_working_dir(&working_dir).await;
    let session_memory_context = session_memory_store.format_for_prompt(5).unwrap_or_default();

    // Combine project memory and session memory contexts
    let combined_memory_context = if memory_context.is_empty() && session_memory_context.is_empty() {
        String::new()
    } else if memory_context.is_empty() {
        session_memory_context
    } else if session_memory_context.is_empty() {
        memory_context
    } else {
        format!("{}\n\n{}", memory_context, session_memory_context)
    };
    let memory_context_opt = if combined_memory_context.is_empty() {
        None
    } else {
        Some(combined_memory_context)
    };

    // Generate session ID early so NoteTool and TaskRegistry can use it.
    // --resume or --session-id supplies the id (validated at startup, and
    // loaded below if it already exists); otherwise we pre-generate one.
    let session_id = args
        .resume
        .clone()
        .or_else(|| args.session_id.clone())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    // Create task registry (SQLite-backed, shared between TodoWriteTool and Agent)
    let task_registry = Arc::new(
        rusty_core::task::TaskRegistry::for_project(&working_dir)
            .map_err(|e| anyhow::anyhow!("Failed to open task registry: {e}"))?,
    );

    let system_prompt = rusty_agent::build_system_prompt(
        &config,
        &working_dir,
        memory_context_opt.as_deref(),
        None, // task list is injected dynamically by refresh_system_prompt before each LLM call
    )
    .await;

    // Build tools (including agent tool, memory tool, task tool, and background task tools)
    let mut tools: Vec<Box<dyn Tool>> = all_tools();
    let memory_tool = rusty_tools::memory::MemoryTool::new(project_memory);
    tools.push(Box::new(memory_tool));

    let task_tool = rusty_tools::todowrite::TodoWriteTool::new(task_registry.clone(), session_id.clone());
    let session_handle = task_tool.session_handle();
    tools.push(Box::new(task_tool));

    // Note scratchpad tool — session-scoped file for recording observations
    let notes_path = rusty_core::ConversationSession::notes_path(&sessions_dir, &session_id);
    let note_tool = rusty_tools::note::NoteTool::new(notes_path.clone());
    tools.push(Box::new(note_tool));

    // Background manager for tracking fire-and-forget subagents
    let background_manager = Arc::new(rusty_tools::background::BackgroundManager::new());

    // Add agent tool with spawn function — uses the full system prompt so
    // sub-agents inherit the same context (AGENTS.md, CLAUDE.md, git info, etc.)
    let agent_tool = rusty_agent::make_agent_tool(
        provider.clone(),
        system_prompt.clone(),
        config.clone(),
        Some(background_manager.clone()),
        fast_provider.clone(),
        approval_mode,
    );
    tools.push(Box::new(agent_tool));

    // Add background task query and control tools
    tools.push(Box::new(rusty_tools::task_output::TaskOutputTool {
        manager: background_manager.clone(),
    }));
    tools.push(Box::new(rusty_tools::task_stop::TaskStopTool {
        manager: background_manager.clone(),
    }));

    info!("Model: {}", config.model);
    info!("Working directory: {}", working_dir.display());

    let tool_names: Vec<String> = tools.iter().map(|t| t.name().to_string()).collect();

    // Load or create session
    let checkpoint_path = rusty_core::ConversationSession::checkpoint_path(&sessions_dir, &session_id);
    // --resume must load an existing session; --session-id is idempotent —
    // load it if it exists for this project, start fresh otherwise.
    let mut agent = if args.resume.is_some() || args.session_id.is_some() {
        if let Some(session) = rusty_core::ConversationSession::load(&sessions_dir, &session_id).await? {
            info!("Resumed session: {}", session.id);
            let mut a = Agent::new(
                provider.clone(),
                tools,
                config.clone(),
                working_dir.clone(),
                system_prompt.clone(),
            );
            // Restore messages
            for msg in session.messages {
                a.messages_mut().push(msg);
            }
            a
        } else {
            info!("Session not found, starting new");
            Agent::new(
                provider.clone(),
                tools,
                config.clone(),
                working_dir.clone(),
                system_prompt,
            )
        }
    } else {
        Agent::new(
            provider.clone(),
            tools,
            config.clone(),
            working_dir.clone(),
            system_prompt,
        )
    };
    agent.set_fast_provider(fast_provider);
    agent.set_permission_mode(config.permission_mode);
    agent.set_approval_mode(approval_mode);
    agent.set_task_registry(task_registry.clone(), session_id.clone());
    agent.set_notes_path(notes_path);
    agent.set_checkpoint_path(checkpoint_path);

    // Run mode
    if args.input_format.is_some() {
        // Host-driven stream-json mode (docs/design/oar-stream-json.md).
        stream_json::run_stream_json(
            &mut agent,
            stream_json::StreamJsonRun {
                session_id: &session_id,
                model: &config.model,
                working_dir: &working_dir,
                tool_names: &tool_names,
                sessions_dir: &sessions_dir,
                approval_timeout: Duration::from_secs(args.approval_timeout),
            },
        )
        .await?;
    } else if let Some(prompt) = args.prompt {
        // Non-interactive mode
        run_headless(&mut agent, &prompt).await?;
    } else if args.headless {
        // Headless mode with stdin
        run_headless_stdin(&mut agent, &config.model, &sessions_dir, &session_handle).await?;
    } else {
        // Interactive TUI mode — moves agent into spawned task, handles session save internally
        // Load keymap if --keymap was specified
        let keymap = if let Some(ref keymap_path) = args.keymap {
            load_keymap(keymap_path)
        } else {
            None
        };
        run_tui(agent, &config.model, permanent_allowlist, &config, &working_dir, &log_path, settings, &sessions_dir, keymap, session_handle).await?;
        return Ok(());
    }

    // Save session (headless modes only — TUI saves internally).
    // /resume in stdin mode may have switched the session.
    let session = rusty_core::ConversationSession {
        id: session_handle.read().map(|s| s.clone()).unwrap_or(session_id),
        name: None,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        messages: agent.messages().to_vec(),
        model: config.model,
        working_dir: working_dir.display().to_string(),
    };
    session.save(&sessions_dir).await?;
    info!("Session saved: {}", session.id);

    // Extract and persist session memories in the background
    let _ = extract_and_save_session_memories(&session, &working_dir).await;

    Ok(())
}

async fn run_headless(agent: &mut Agent, prompt: &str) -> Result<()> {
    let text_cb: rusty_agent::r#loop::TextCallback = Box::new(|text| {
        print!("{text}");
        use std::io::Write;
        let _ = std::io::stdout().flush();
    });

    let result = agent
        .run(
            vec![ContentBlock::Text { text: prompt.to_string() }],
            AgentCallbacks {
                on_text: Some(&text_cb),
                ..Default::default()
            },
        )
        .await?;
    if !result.ends_with('\n') {
        println!();
    }
    Ok(())
}

async fn run_headless_stdin(
    agent: &mut Agent,
    model: &str,
    sessions_dir: &Path,
    session_handle: &std::sync::RwLock<String>,
) -> Result<()> {
    use std::io::{self, BufRead};
    let stdin = io::stdin();
    let mut _session_name: Option<String> = None;

    // Plan approval (and the question tool) read the answer from stdin, but only on
    // an interactive terminal: with piped input a scripted line could approve a plan.
    // Without it, plan mode stops and prints the plan instead.
    let ask_cb: rusty_agent::QuestionCallback = Arc::new(|header, prompt| {
        let text = format!("\n[{header}]\n{prompt}\n> ");
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                use std::io::Write;
                print!("{text}");
                let _ = io::stdout().flush();
                let mut answer = String::new();
                let _ = io::stdin().lock().read_line(&mut answer);
                answer.trim().to_string()
            })
            .await
            .unwrap_or_default()
        })
    });

    // Tool permission prompts, only on an interactive terminal: piped input is
    // scripted, and reading answers from it would consume the script's next lines.
    {
        use std::io::IsTerminal;
        if io::stdin().is_terminal() {
            let perm_cb: rusty_agent::r#loop::PermissionCallback = Arc::new(|req| {
                let text = format!(
                    "\n[Permission] {}: {}\nAllow? [y]es / [a]lways this session / [n]o > ",
                    req.tool_name, req.description
                );
                Box::pin(async move {
                    tokio::task::spawn_blocking(move || {
                        use std::io::Write;
                        print!("{text}");
                        let _ = io::stdout().flush();
                        let mut answer = String::new();
                        let _ = io::stdin().lock().read_line(&mut answer);
                        match answer.trim().to_lowercase().as_str() {
                            "y" | "yes" => PermissionDecision::AllowOnce,
                            "a" | "always" => PermissionDecision::AllowSession,
                            _ => PermissionDecision::Deny("Denied by the user.".to_string()),
                        }
                    })
                    .await
                    .unwrap_or_else(|_| PermissionDecision::Deny("Permission prompt failed.".to_string()))
                })
            });
            agent.set_permission_callback(perm_cb);
        }
    }

    let ask_cb_if_tty = {
        use std::io::IsTerminal;
        io::stdin().is_terminal().then_some(ask_cb)
    };

    println!("rusty (headless mode). Type 'exit' or Ctrl-D to quit.");
    println!("Slash commands: /help, /init, /plan, /resume, /sessions, /compact, /clear, /copy, /model, /rename, /quit");

    loop {
        print!("> ");
        use std::io::Write;
        io::stdout().flush()?;

        let mut line = String::new();
        if stdin.lock().read_line(&mut line)? == 0 {
            break; // EOF
        }
        let line = line.trim();
        if line == "exit" || line == "quit" {
            break;
        }
        if line.is_empty() {
            continue;
        }

        // Handle slash commands in headless mode
        if line.starts_with('/') {
            match rusty_tui::app::SlashCommand::parse(line) {
                Some(rusty_tui::app::SlashCommand::Help) => {
                    println!(
                        "{}",
                        rusty_tui::app::SlashCommand::help_text(false).replace("**", "")
                    );
                    continue;
                }
                Some(rusty_tui::app::SlashCommand::Quit) => break,
                Some(rusty_tui::app::SlashCommand::Sessions) => {
                    let sessions = ConversationSession::list(sessions_dir).await?;
                    if sessions.is_empty() {
                        println!("No saved sessions.");
                    } else {
                        for s in &sessions {
                            println!(
                                "  {} | {} msgs | {} | {} | {}",
                                &s.id[..8],
                                s.messages.len(),
                                s.model,
                                s.updated_at.format("%Y-%m-%d %H:%M"),
                                s.title(60)
                            );
                        }
                    }
                    continue;
                }
                Some(rusty_tui::app::SlashCommand::Init) => {
                    let init_prompt = build_init_prompt();
                    // Fall through to send as regular prompt
                    let text_cb: rusty_agent::r#loop::TextCallback = Box::new(|text| {
                        print!("{text}");
                        let _ = io::stdout().flush();
                    });
                    let result = agent
                        .run(
                            vec![ContentBlock::Text { text: init_prompt }],
                            AgentCallbacks {
                                on_text: Some(&text_cb),
                                on_question: ask_cb_if_tty.as_ref(),
                                ..Default::default()
                            },
                        )
                        .await?;
                    if !result.ends_with('\n') {
                        println!();
                    }
                    continue;
                }
                Some(rusty_tui::app::SlashCommand::Compact) => {
                    match agent.compact().await {
                        Ok(true) => println!("Conversation compacted."),
                        Ok(false) => println!("Not enough messages to compact (need at least 4)."),
                        Err(e) => println!("Compaction failed: {e}"),
                    }
                    continue;
                }
                Some(rusty_tui::app::SlashCommand::Clear) => {
                    agent.messages_mut().clear();
                    println!("Conversation cleared.");
                    continue;
                }
                Some(rusty_tui::app::SlashCommand::Copy) => {
                    // Find last assistant message
                    let last = agent.messages().iter().rev().find(|m| m.role == rusty_core::Role::Assistant);
                    match last {
                        Some(msg) => {
                            let text = msg.get_all_text();
                            match arboard::Clipboard::new() {
                                Ok(mut clipboard) => {
                                    match clipboard.set_text(&text) {
                                        Ok(_) => println!("Copied last response to clipboard."),
                                        Err(e) => println!("Failed to copy: {e}"),
                                    }
                                }
                                Err(e) => println!("Clipboard unavailable: {e}"),
                            }
                        }
                        None => println!("No assistant response to copy."),
                    }
                    continue;
                }
                Some(rusty_tui::app::SlashCommand::Model) => {
                    println!("Current model: {model}");
                    continue;
                }
                Some(rusty_tui::app::SlashCommand::Rename) => {
                    let new_name = line.strip_prefix("/rename").unwrap_or("").trim();
                    if new_name.is_empty() {
                        println!("Usage: /rename <new session name>");
                    } else {
                        _session_name = Some(new_name.to_string());
                        println!("Session renamed to: {new_name}");
                    }
                    continue;
                }
                Some(rusty_tui::app::SlashCommand::Permissions) => {
                    let settings = rusty_core::Settings::load().await.unwrap_or_default();
                    let args = line.strip_prefix("/permissions").or_else(|| line.strip_prefix("/perms")).unwrap_or("").trim();
                    if args.starts_with("remove ") {
                        let tool_key = args.strip_prefix("remove ").unwrap().trim();
                        if tool_key.is_empty() {
                            println!("Usage: /permissions remove <tool_key>");
                        } else {
                            match rusty_core::remove_permanent_permission(tool_key).await {
                                Ok(true) => println!("Removed '{tool_key}' from always-approve list."),
                                Ok(false) => println!("'{tool_key}' was not in the always-approve list."),
                                Err(e) => println!("Error: {e}"),
                            }
                        }
                    } else if settings.allowed_tools.is_empty() {
                        println!("No tools in always-approve list.");
                    } else {
                        println!("Always-approved tools:");
                        for tool in &settings.allowed_tools {
                            println!("  • {tool}");
                        }
                        println!("\nUse /permissions remove <tool_key> to revoke.");
                    }
                    continue;
                }
                Some(rusty_tui::app::SlashCommand::Resume) => {
                    let sessions = ConversationSession::list(sessions_dir).await?;
                    if sessions.is_empty() {
                        println!("No saved sessions to resume.");
                    } else {
                        println!("Available sessions:");
                        for (i, s) in sessions.iter().enumerate() {
                            println!(
                                "  [{}] {} | {} msgs | {}",
                                i,
                                &s.id[..8],
                                s.messages.len(),
                                s.updated_at.format("%Y-%m-%d %H:%M")
                            );
                        }
                        print!("Enter session number (or empty to cancel): ");
                        use std::io::Write;
                        io::stdout().flush()?;
                        let mut choice = String::new();
                        stdin.lock().read_line(&mut choice)?;
                        if let Ok(idx) = choice.trim().parse::<usize>() {
                            if idx < sessions.len() {
                                agent.messages_mut().clear();
                                for msg in &sessions[idx].messages {
                                    agent.messages_mut().push(msg.clone());
                                }
                                // Switch tasks, notes, checkpoint and the save target.
                                let id = sessions[idx].id.clone();
                                if let Ok(mut sid) = session_handle.write() {
                                    *sid = id.clone();
                                }
                                agent.set_session_id(id.clone());
                                agent.set_notes_path(ConversationSession::notes_path(sessions_dir, &id));
                                agent.set_checkpoint_path(ConversationSession::checkpoint_path(sessions_dir, &id));
                                println!("Resumed session {}.", &id[..8]);
                            }
                        }
                    }
                    continue;
                }
                Some(rusty_tui::app::SlashCommand::Settings) => {
                    println!("Settings panel is not available in headless mode. Edit ~/.rusty/settings.json directly.");
                    continue;
                }
                Some(rusty_tui::app::SlashCommand::Version) => {
                    let current = rusty_core::update::current_version();
                    println!("rusty v{current}");
                    match rusty_core::update::check_for_update().await {
                        Ok(Some(update)) => {
                            println!("Update available: v{}", update.latest_version);
                            println!("https://github.com/PDG-Global/rusty/releases");
                        }
                        Ok(None) => {
                            println!("You are running the latest version.");
                        }
                        Err(e) => {
                            println!("Could not check for updates: {e}");
                        }
                    }
                    continue;
                }
                Some(rusty_tui::app::SlashCommand::Plan) => {
                    agent.set_permission_mode(PermissionMode::Plan);
                    let task = line.strip_prefix("/plan").unwrap_or("").trim().to_string();
                    if task.is_empty() {
                        println!("{PLAN_MODE_HELP}");
                        continue;
                    }
                    println!("Mode: plan");
                    let text_cb: rusty_agent::r#loop::TextCallback = Box::new(|text| {
                        print!("{text}");
                        let _ = io::stdout().flush();
                    });
                    let result = agent
                        .run(
                            vec![ContentBlock::Text { text: task }],
                            AgentCallbacks {
                                on_text: Some(&text_cb),
                                on_question: ask_cb_if_tty.as_ref(),
                                ..Default::default()
                            },
                        )
                        .await?;
                    if !result.ends_with('\n') {
                        println!();
                    }
                    continue;
                }
                Some(rusty_tui::app::SlashCommand::Test) => {
                    match agent.test_connection().await {
                        Ok(text) => println!("Connection OK. Model responded with: {}", text.trim()),
                        Err(e) => println!("Connection test failed: {e}"),
                    }
                    continue;
                }
                None => {
                    println!("Unknown command: {line}. Type /help for available commands.");
                    continue;
                }
            }
        }

        let text_cb: rusty_agent::r#loop::TextCallback = Box::new(|text| {
            print!("{text}");
            let _ = io::stdout().flush();
        });

        let result = agent
            .run(
                vec![ContentBlock::Text { text: line.to_string() }],
                AgentCallbacks {
                    on_text: Some(&text_cb),
                    on_question: ask_cb_if_tty.as_ref(),
                    ..Default::default()
                },
            )
            .await?;
        if !result.ends_with('\n') {
            println!();
        }
    }
    Ok(())
}

/// Explanation printed by `/plan` when no task follows it.
const PLAN_MODE_HELP: &str = "Plan mode is on. I will investigate read-only, then propose a plan \
for your approval before changing anything. Describe what you want planned. \
Shift+Tab or /plan cycles modes.";

/// Tell the TUI which permission mode the agent is in (drives the status badge).
fn send_mode_events(tx: &mpsc::UnboundedSender<AgentTaskEvent>, agent: &Agent) {
    let _ = tx.send(AgentTaskEvent::Event(
        rusty_tui::app::AgentEvent::PermissionMode(agent.permission_mode()),
    ));
    let _ = tx.send(AgentTaskEvent::Event(
        rusty_tui::app::AgentEvent::PlanMode(agent.is_planning()),
    ));
}

/// Build the prompt for /init — instructs the agent to analyze the codebase and write AGENTS.md
fn build_init_prompt() -> String {
    r#"Write an AGENTS.md file at the project root that describes this repository.

CRITICAL RULES:
- First, explore the repository. Use glob, file_read, grep, and bash to discover every file and understand what they contain.
- Describe ONLY what actually exists. Do not invent, assume, or hallucinate features, modules, architectures, or tools that are not present in the files.
- If the repository contains a single SQLite database and nothing else, say exactly that. Do not describe an application that doesn't exist.
- If there is no build system, no tests, no modules, no dependencies file — do not create sections for them.
- Every claim in AGENTS.md must be traceable to an actual file or directory you inspected.

APPROACH:
1. List all files in the repository (glob **/* and check hidden files).
2. Read each file to understand its purpose and contents.
3. Write AGENTS.md based strictly on what you found.

The file should help any AI agent or developer understand this repository. Use whatever sections are appropriate for what's actually here — do not force a template. Write in plain, direct language. No emojis. No filler. Factual and concise."#.to_string()
}

/// A permission request bundled with a oneshot sender for the response.
struct PermissionPromptMsg {
    request: PermissionRequest,
    respond: oneshot::Sender<PermissionDecision>,
}

/// A question from the question tool, bundled with a oneshot sender for the answer.
struct QuestionPromptMsg {
    header: String,
    prompt: String,
    respond: oneshot::Sender<String>,
}

/// Events from the agent task to the TUI.
enum AgentTaskEvent {
    /// Regular agent event (text, tool, etc.)
    Event(rusty_tui::app::AgentEvent),
    /// Permission request — TUI should show prompt and send response on the oneshot.
    PermissionRequest(PermissionPromptMsg),
    /// Question request — TUI should show question and send answer on the oneshot.
    QuestionRequest(QuestionPromptMsg),
    /// Agent has finished processing a message and is ready for more input
    ReadyForInput,
    /// The conversation after a turn, saved straight away so closing the
    /// terminal or a crash doesn't lose it.
    Snapshot(Vec<rusty_core::Message>),
}

/// What's needed to save the TUI session, after each turn and on exit.
struct SessionSaver {
    dir: PathBuf,
    id: Arc<std::sync::RwLock<String>>,
    model: String,
    working_dir: String,
    created_at: chrono::DateTime<chrono::Utc>,
}

impl SessionSaver {
    /// Save the conversation under the current session id (which changes
    /// when a session is resumed). It holds messages only: no keys, headers
    /// or approvals, so a resumed session asks again. `cleanup` also evicts
    /// old sessions, which reads every session file: done on exit, not after
    /// every turn.
    async fn save(
        &self,
        name: Option<String>,
        messages: Vec<rusty_core::Message>,
        cleanup: bool,
    ) -> anyhow::Result<rusty_core::ConversationSession> {
        let session = rusty_core::ConversationSession {
            id: self.id.read().map(|s| s.clone()).unwrap_or_default(),
            name,
            created_at: self.created_at,
            updated_at: chrono::Utc::now(),
            messages,
            model: self.model.clone(),
            working_dir: self.working_dir.clone(),
        };
        if cleanup {
            session.save(&self.dir).await?;
        } else {
            session.write(&self.dir).await?;
        }
        Ok(session)
    }
}

/// Load a keymap from a JSON file path. Returns None on failure with a warning to stderr.
fn load_keymap(path: &std::path::Path) -> Option<keymap_lib::KeyMap> {
    match std::fs::read_to_string(path) {
        Ok(json) => match serde_json::from_str::<keymap_lib::BindingConfig>(&json) {
            Ok(config) => Some(keymap_lib::KeyMap::from_config(&config)),
            Err(e) => {
                eprintln!("Warning: failed to parse keymap {}: {e}", path.display());
                None
            }
        },
        Err(e) => {
            eprintln!("Warning: failed to read keymap {}: {e}", path.display());
            None
        }
    }
}

#[allow(unused_variables)]
async fn run_tui(
    agent: Agent,
    model: &str,
    permanent_allowlist: HashSet<String>,
    config: &Config,
    working_dir: &PathBuf,
    log_path: &std::path::Path,
    mut settings: Settings,
    sessions_dir: &Path,
    keymap: Option<keymap_lib::KeyMap>,
    session_handle: Arc<std::sync::RwLock<String>>,
) -> Result<()> {
    use rusty_core::Message;

    // ── OS-level stderr redirect (Unix only) ──────────────────────────────
    // Save the real stderr fd so we can restore it on exit.  Then point fd 2
    // at the log file.  This captures *all* writes to stderr — from tracing,
    // log, eprintln!(), or raw fd 2 writes from any dependency — and sends
    // them to the log file instead of corrupting the TUI.
    #[cfg(unix)]
    let saved_stderr_fd: i32 = unsafe { libc::dup(libc::STDERR_FILENO) };
    #[cfg(not(unix))]
    let _saved_stderr_fd: i32 = -1;
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        if let Ok(path_cstr) = CString::new(log_path.as_os_str().as_bytes()) {
            let log_fd = unsafe {
                libc::open(
                    path_cstr.as_ptr(),
                    libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
                    0o644,
                )
            };
            if log_fd >= 0 {
                unsafe { libc::dup2(log_fd, libc::STDERR_FILENO) };
                unsafe { libc::close(log_fd) };
            }
        }
    }

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)?;

    // Install panic hook to restore terminal + stderr on crash.
    // The flag prevents the hook from yanking the terminal out of raw/alternate
    // mode while the TUI render loop is still running on another thread.
    let tui_active = Arc::new(AtomicBool::new(false));
    let tui_active_hook = tui_active.clone();

    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Restore real stderr so the panic message is visible
        #[cfg(unix)]
        if saved_stderr_fd >= 0 {
            unsafe { libc::dup2(saved_stderr_fd, libc::STDERR_FILENO) };
            unsafe { libc::close(saved_stderr_fd) };
        }

        // Only restore terminal if the TUI render loop is NOT active.
        // When the TUI is running, the main loop will detect the crashed agent
        // task and handle cleanup gracefully.
        if !tui_active_hook.load(Ordering::SeqCst) {
            let _ = disable_raw_mode();
            let _ = execute!(io::stdout(), LeaveAlternateScreen, DisableBracketedPaste);
        }
        original_hook(info);
    }));
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // Channel for TUI commands → agent task
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<rusty_tui::app::TuiCommand>();
    // Channel for agent → TUI events (including permission requests)
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<AgentTaskEvent>();
    // Channel for agent task to return its message history for session save
    let (msg_return_tx, msg_return_rx) = oneshot::channel::<Vec<Message>>();

    // Spawn the agent task
    let perm_mode = config.permission_mode;
    let agent = Arc::new(tokio::sync::Mutex::new(agent));
    let update_event_tx = event_tx.clone(); // clone before move into agent task
    let agent_handle = tokio::spawn({
        let agent_arc = agent.clone();
        let session_handle = session_handle.clone();
        let sessions_dir_buf = sessions_dir.to_path_buf();
        async move {
            let mut agent = agent_arc.lock().await;
            agent.set_permission_mode(perm_mode);
            agent.set_permanent_allowlist(permanent_allowlist);

            // Set up permission callback
            let event_tx_cb = event_tx.clone();
            let perm_cb: rusty_agent::PermissionCallback = Arc::new(move |request| {
                let tx = event_tx_cb.clone();
                Box::pin(async move {
                    let (resp_tx, resp_rx) = oneshot::channel();
                    let _ = tx.send(AgentTaskEvent::PermissionRequest(PermissionPromptMsg {
                        request,
                        respond: resp_tx,
                    }));
                    resp_rx.await.unwrap_or(PermissionDecision::Deny("Channel closed".into()))
                })
            });
            agent.set_permission_callback(perm_cb);

            // Set up question callback
            let event_tx_q = event_tx.clone();
            let question_cb: rusty_agent::QuestionCallback = Arc::new(move |header, prompt| {
                let tx = event_tx_q.clone();
                let header = header.to_string();
                let prompt = prompt.to_string();
                Box::pin(async move {
                    let (resp_tx, resp_rx) = oneshot::channel();
                    let _ = tx.send(AgentTaskEvent::QuestionRequest(QuestionPromptMsg {
                        header,
                        prompt,
                        respond: resp_tx,
                    }));
                    resp_rx.await.unwrap_or_else(|_| "User did not answer.".to_string())
                })
            });
            agent.set_question_callback(question_cb);
            // Report the starting mode so the status bar shows it (e.g. --permissions plan).
            send_mode_events(&event_tx, &agent);
            // Show any existing tasks (e.g. when started with --resume)
            let _ = event_tx.send(AgentTaskEvent::Event(
                rusty_tui::app::AgentEvent::Tasks(agent.render_tasks()),
            ));
            drop(agent);

            let agent_arc = agent_arc;

            // Helper to start an agent.run() in a spawned task
            fn start_run(
                agent: Arc<tokio::sync::Mutex<Agent>>,
                event_tx: mpsc::UnboundedSender<AgentTaskEvent>,
                input: Vec<ContentBlock>,
                cancel: CancelToken,
            ) -> tokio::task::JoinHandle<()> {
                tokio::spawn(async move {
                    tracing::debug!("[start_run] spawned, locking agent...");
                    let mut agent = agent.lock().await;
                    tracing::debug!("[start_run] agent locked, starting run...");

                    let tx_text = event_tx.clone();
                    let text_cb: rusty_agent::r#loop::TextCallback = Box::new(move |text: &str| {
                        let _ = tx_text.send(AgentTaskEvent::Event(
                            rusty_tui::app::AgentEvent::TextDelta(text.to_string()),
                        ));
                    });
                    let tx_think = event_tx.clone();
                    let thinking_cb: rusty_agent::r#loop::ThinkingCallback = Box::new(move |text: &str| {
                        let _ = tx_think.send(AgentTaskEvent::Event(
                            rusty_tui::app::AgentEvent::ThinkingDelta(text.to_string()),
                        ));
                    });
                    let tx_tool = event_tx.clone();
                    let tool_cb: rusty_agent::r#loop::ToolCallback = Box::new(move |name: &str, status: rusty_agent::ToolStatus| {
                        let event = match status {
                            rusty_agent::ToolStatus::Running { arguments } => {
                                rusty_tui::app::AgentEvent::ToolStart {
                                    name: name.to_string(),
                                    arguments,
                                }
                            }
                            rusty_agent::ToolStatus::Done { output } => {
                                rusty_tui::app::AgentEvent::ToolDone {
                                    name: name.to_string(),
                                    is_error: false,
                                    output,
                                }
                            }
                            rusty_agent::ToolStatus::Error { output } => {
                                rusty_tui::app::AgentEvent::ToolDone {
                                    name: name.to_string(),
                                    is_error: true,
                                    output,
                                }
                            }
                        };
                        let _ = tx_tool.send(AgentTaskEvent::Event(event));
                    });
                    let tx_usage = event_tx.clone();
                    let usage_cb: rusty_agent::r#loop::UsageCallback = Box::new(move |input_tokens, output_tokens, current_context_tokens, cached_input_tokens| {
                        let _ = tx_usage.send(AgentTaskEvent::Event(
                            rusty_tui::app::AgentEvent::Usage { input_tokens, output_tokens, cached_input_tokens, current_context_tokens },
                        ));
                    });
                    let tx_thinking_level = event_tx.clone();
                    let thinking_level_cb: rusty_agent::r#loop::ThinkingLevelCallback = Box::new(move |level| {
                        let _ = tx_thinking_level.send(AgentTaskEvent::Event(
                            rusty_tui::app::AgentEvent::ThinkingLevel(level),
                        ));
                    });

                    let question_cb_ref = agent.question_callback().cloned();
                    let cancel_ref = cancel.clone();
                    let result = agent
                        .run(
                            input,
                            AgentCallbacks {
                                on_text: Some(&text_cb),
                                on_thinking: Some(&thinking_cb),
                                on_tool: Some(&tool_cb),
                                on_tool_event: None,
                                on_usage: Some(&usage_cb),
                                on_thinking_level: Some(&thinking_level_cb),
                                on_question: question_cb_ref.as_ref(),
                                cancel: Some(&cancel_ref),
                            },
                        )
                        .await;

                    match result {
                        Ok(_) => {
                            let _ = event_tx.send(AgentTaskEvent::Event(
                                rusty_tui::app::AgentEvent::ResponseComplete(String::new()),
                            ));
                        }
                        Err(e) => {
                            let _ = event_tx.send(AgentTaskEvent::Event(
                                rusty_tui::app::AgentEvent::Error(e.to_string()),
                            ));
                        }
                    }
                    // Save the conversation so far (success or error alike).
                    let _ = event_tx.send(AgentTaskEvent::Snapshot(agent.messages().to_vec()));
                    // Emit final plan mode state after the turn completes
                    let plan_mode = agent.is_planning();
                    send_mode_events(&event_tx, &agent);
                    // Refresh the task panel from the registry (catches sub-agent changes too)
                    let _ = event_tx.send(AgentTaskEvent::Event(
                        rusty_tui::app::AgentEvent::Tasks(agent.render_tasks()),
                    ));

                    // Follow-up suggestion (best effort, on the fast model). Build the
                    // request, release the agent, and run it in its own task so the
                    // next message can start straight away instead of waiting up to 15s.
                    let job = if plan_mode { None } else { agent.followup_suggestion_job() };
                    drop(agent);
                    if let Some(job) = job {
                        tokio::spawn(async move {
                            let suggestion = job.run().await;
                            tracing::debug!("[start_run] suggestion result: {:?}", suggestion);
                            let _ = event_tx.send(AgentTaskEvent::Event(
                                rusty_tui::app::AgentEvent::Suggestion(suggestion),
                            ));
                        });
                    }
                })
            }

            let mut current_run: Option<(tokio::task::JoinHandle<()>, CancelToken)> = None;
            let mut queued_chat: Option<Vec<ContentBlock>> = None;

            loop {
                tokio::select! {
                    biased;

                    // Current run finished
                    _result = async {
                        match &mut current_run {
                            Some((handle, _)) => handle.await,
                            None => std::future::pending().await,
                        }
                    }, if current_run.is_some() => {
                        if let Err(e) = _result {
                            if e.is_panic() {
                                let _ = event_tx.send(AgentTaskEvent::Event(
                                    rusty_tui::app::AgentEvent::Error(
                                        "Agent task panicked — check logs for details.".to_string()
                                    ),
                                ));
                            } else {
                                let _ = event_tx.send(AgentTaskEvent::Event(
                                    rusty_tui::app::AgentEvent::Error(
                                        format!("Agent task failed: {e}")
                                    ),
                                ));
                            }
                        }
                        current_run = None;
                        let _ = event_tx.send(AgentTaskEvent::ReadyForInput);

                        // Auto-start queued chat immediately
                        if let Some(input) = queued_chat.take() {
                            let cancel = CancelToken::new();
                            current_run = Some((start_run(agent_arc.clone(), event_tx.clone(), input, cancel.clone()), cancel));
                        }
                    }

                    // Receive commands — behavior depends on whether a run is active
                    cmd = cmd_rx.recv() => {
                        match cmd {
                            Some(rusty_tui::app::TuiCommand::Cancel) if current_run.is_some() => {
                                if let Some((_, cancel)) = &current_run {
                                    cancel.cancel();
                                }
                            }
                            Some(rusty_tui::app::TuiCommand::Chat(input)) if current_run.is_some() => {
                                queued_chat = Some(input);
                            }
                            Some(rusty_tui::app::TuiCommand::Compact) if current_run.is_some() => {
                                let _ = event_tx.send(AgentTaskEvent::Event(
                                    rusty_tui::app::AgentEvent::Error("Cannot compact while agent is running.".to_string()),
                                ));
                            }
                            Some(rusty_tui::app::TuiCommand::Clear) if current_run.is_some() => {
                                let _ = event_tx.send(AgentTaskEvent::Event(
                                    rusty_tui::app::AgentEvent::Error("Cannot clear while agent is running.".to_string()),
                                ));
                            }
                            Some(rusty_tui::app::TuiCommand::Chat(input)) => {
                                let cancel = CancelToken::new();
                                current_run = Some((start_run(agent_arc.clone(), event_tx.clone(), input, cancel.clone()), cancel));
                            }
                            Some(rusty_tui::app::TuiCommand::Compact) => {
                                let mut agent = agent_arc.lock().await;
                                match agent.compact().await {
                                    Ok(true) => {
                                        let _ = event_tx.send(AgentTaskEvent::Event(
                                            rusty_tui::app::AgentEvent::ResponseComplete("Conversation compacted.".to_string()),
                                        ));
                                    }
                                    Ok(false) => {
                                        let _ = event_tx.send(AgentTaskEvent::Event(
                                            rusty_tui::app::AgentEvent::ResponseComplete("Not enough messages to compact (need at least 4).".to_string()),
                                        ));
                                    }
                                    Err(e) => {
                                        let _ = event_tx.send(AgentTaskEvent::Event(
                                            rusty_tui::app::AgentEvent::Error(format!("Compaction failed: {e}")),
                                        ));
                                    }
                                }
                                let _ = event_tx.send(AgentTaskEvent::ReadyForInput);
                            }
                            Some(rusty_tui::app::TuiCommand::Clear) => {
                                let mut agent = agent_arc.lock().await;
                                agent.clear_state().await;
                                let _ = event_tx.send(AgentTaskEvent::Event(
                                    rusty_tui::app::AgentEvent::ResponseComplete(String::new()),
                                ));
                                let _ = event_tx.send(AgentTaskEvent::Event(
                                    rusty_tui::app::AgentEvent::PlanMode(false),
                                ));
                                send_mode_events(&event_tx, &agent);
                                let _ = event_tx.send(AgentTaskEvent::ReadyForInput);
                            }
                            Some(rusty_tui::app::TuiCommand::ResumeSession(id, messages)) => {
                                let mut agent = agent_arc.lock().await;
                                agent.messages_mut().clear();
                                for msg in messages {
                                    agent.messages_mut().push(msg);
                                }
                                // Switch tasks, notes, checkpoint and the save target to the
                                // resumed session.
                                if let Ok(mut sid) = session_handle.write() {
                                    *sid = id.clone();
                                }
                                agent.set_session_id(id.clone());
                                agent.set_notes_path(rusty_core::ConversationSession::notes_path(&sessions_dir_buf, &id));
                                agent.set_checkpoint_path(rusty_core::ConversationSession::checkpoint_path(&sessions_dir_buf, &id));
                                let _ = event_tx.send(AgentTaskEvent::Event(
                                    rusty_tui::app::AgentEvent::Tasks(agent.render_tasks()),
                                ));
                                let _ = event_tx.send(AgentTaskEvent::Event(
                                    rusty_tui::app::AgentEvent::ResponseComplete(String::new()),
                                ));
                                let _ = event_tx.send(AgentTaskEvent::ReadyForInput);
                            }
                            Some(rusty_tui::app::TuiCommand::SessionRename(_name)) => {}
                            Some(rusty_tui::app::TuiCommand::SwitchModel(model_key)) => {
                                let mut settings = Settings::load().await.unwrap_or_default();
                                match settings.models.iter().find(|m| m.name == model_key).cloned() {
                                    Some(entry) => {
                                        // Only a key meant for this entry: never one
                                        // saved for another provider.
                                        let api_key = settings.resolve_api_key_for(&entry.name).or_else(|| {
                                            rusty_core::is_local_base(&entry.api_base).then(String::new)
                                        });
                                        match api_key {
                                            Some(key) => {
                                                let provider_config = ProviderConfig {
                                                    api_key: key,
                                                    api_base: entry.api_base.clone(),
                                                    model: entry.model.clone(),
                                                    max_tokens: entry.max_tokens,
                                                    temperature: entry.temperature,
                                                    thinking_budget: entry.thinking_budget,
                                                    extra_headers: entry.extra_headers.clone(),
                                                };
                                                let new_fast = build_fast_provider(
                                                    entry.provider,
                                                    provider_config.api_key.clone(),
                                                    entry.api_base.clone(),
                                                    entry.extra_headers.clone(),
                                                    &entry.model,
                                                    entry_fast_model(&entry).as_deref(),
                                                    entry.temperature,
                                                );
                                                match rusty_provider::create_provider(entry.provider, provider_config) {
                                                    Ok(new_provider) => {
                                                        let new_fast = with_fallback(new_fast, &new_provider);
                                                        let mut agent = agent_arc.lock().await;
                                                        agent.set_provider(new_provider);
                                                        agent.set_fast_provider(new_fast);
                                                        agent.config_mut().fast_model = entry_fast_model(&entry);
                                                        agent.config_mut().model = entry.model.clone();
                                                        agent.config_mut().api_base = Some(entry.api_base.clone());
                                                        agent.config_mut().max_tokens = entry.max_tokens;
                                                        agent.config_mut().temperature = entry.temperature;
                                                        agent.config_mut().thinking_budget = entry.thinking_budget;
                                                        let new_context = rusty_core::resolve_context_window(entry.context_window, &entry.model);
                                                        agent.config_mut().context_window = entry.context_window;
                                                        drop(agent);
                                                        let _ = settings.switch_active_model(&model_key);
                                                        let _ = settings.save().await;
                                                        let _ = event_tx.send(AgentTaskEvent::Event(
                                                            rusty_tui::app::AgentEvent::ModelChanged(entry.model.clone(), new_context),
                                                        ));
                                                        let _ = event_tx.send(AgentTaskEvent::Event(
                                                            rusty_tui::app::AgentEvent::ResponseComplete(
                                                                format!("Switched to model: {} ({})", entry.name, entry.model)
                                                            ),
                                                        ));
                                                    }
                                                    Err(e) => {
                                                        let _ = event_tx.send(AgentTaskEvent::Event(
                                                            rusty_tui::app::AgentEvent::Error(format!("Failed to create provider: {e}")),
                                                        ));
                                                    }
                                                }
                                            }
                                            None => {
                                                let _ = event_tx.send(AgentTaskEvent::Event(
                                                    rusty_tui::app::AgentEvent::Error("No API key found for selected model.".to_string()),
                                                ));
                                            }
                                        }
                                    }
                                    None => {
                                        let _ = event_tx.send(AgentTaskEvent::Event(
                                            rusty_tui::app::AgentEvent::Error(format!("Model '{}' not found in registry.", model_key)),
                                        ));
                                    }
                                }
                                let _ = event_tx.send(AgentTaskEvent::ReadyForInput);
                            }
                            Some(rusty_tui::app::TuiCommand::SetThinkingLevel(level)) => {
                                let mut agent = agent_arc.lock().await;
                                agent.config_mut().thinking_level = level;
                                drop(agent);
                                settings.thinking_level = level;
                                let _ = settings.save().await;
                                let _ = event_tx.send(AgentTaskEvent::Event(
                                    rusty_tui::app::AgentEvent::ThinkingLevel(level),
                                ));
                                let _ = event_tx.send(AgentTaskEvent::Event(
                                    rusty_tui::app::AgentEvent::ResponseComplete(
                                        format!("Thinking level set to: {}", level.map(|l| l.to_string()).unwrap_or_else(|| "default".to_string()))
                                    ),
                                ));
                                let _ = event_tx.send(AgentTaskEvent::ReadyForInput);
                            }
                            Some(rusty_tui::app::TuiCommand::SetPermissionMode { mode, persist }) => {
                                let mut agent = agent_arc.lock().await;
                                agent.set_permission_mode(mode);
                                send_mode_events(&event_tx, &agent);
                                drop(agent);
                                // Only the settings panel saves a default. Shift+Tab and /plan are
                                // session-only, and Plan is never saved as the default.
                                if persist && mode != PermissionMode::Plan {
                                    settings.permission_mode = Some(mode);
                                    let _ = settings.save().await;
                                }
                                let _ = event_tx.send(AgentTaskEvent::ReadyForInput);
                            }
                            Some(rusty_tui::app::TuiCommand::AddModel(entry)) => {
                                let mut s = Settings::load().await.unwrap_or_default();
                                seed_default_models(&mut s);
                                if s.models.iter().any(|m| m.name == entry.name) {
                                    let _ = event_tx.send(AgentTaskEvent::Event(
                                        rusty_tui::app::AgentEvent::Error(format!("Model '{}' already exists.", entry.name)),
                                    ));
                                } else {
                                    s.models.push(entry.clone());
                                    let _ = s.save().await;
                                    let _ = event_tx.send(AgentTaskEvent::Event(
                                        rusty_tui::app::AgentEvent::ResponseComplete(format!("Model '{}' added.", entry.name)),
                                    ));
                                }
                                let _ = event_tx.send(AgentTaskEvent::ReadyForInput);
                            }
                            Some(rusty_tui::app::TuiCommand::UpdateModel(old_name, entry)) => {
                                let mut s = Settings::load().await.unwrap_or_default();
                                seed_default_models(&mut s);
                                if let Some(idx) = s.models.iter().position(|m| m.name == old_name) {
                                    s.models[idx] = entry.clone();
                                    // A rename keeps the entry's key (saved or in the
                                    // keyring) and, if it's in use, the active model.
                                    s.rename_entry_keys(&old_name, &entry.name);
                                    let _ = s.save().await;
                                    let _ = event_tx.send(AgentTaskEvent::Event(
                                        rusty_tui::app::AgentEvent::ResponseComplete(format!("Model '{}' updated.", entry.name)),
                                    ));
                                } else {
                                    let _ = event_tx.send(AgentTaskEvent::Event(
                                        rusty_tui::app::AgentEvent::Error(format!("Model '{}' not found.", old_name)),
                                    ));
                                }
                                let _ = event_tx.send(AgentTaskEvent::ReadyForInput);
                            }
                            Some(rusty_tui::app::TuiCommand::DeleteModel(name)) => {
                                let mut s = Settings::load().await.unwrap_or_default();
                                seed_default_models(&mut s);
                                // remove_model also drops the entry's key and refuses the active model.
                                if s.remove_model(&name) {
                                    let _ = s.save().await;
                                    let _ = event_tx.send(AgentTaskEvent::Event(
                                        rusty_tui::app::AgentEvent::ResponseComplete(format!("Model '{}' deleted.", name)),
                                    ));
                                } else {
                                    let _ = event_tx.send(AgentTaskEvent::Event(
                                        rusty_tui::app::AgentEvent::Error(format!("Model '{}' wasn't deleted.", name)),
                                    ));
                                }
                                let _ = event_tx.send(AgentTaskEvent::ReadyForInput);
                            }
                            Some(rusty_tui::app::TuiCommand::SetModelApiKey(name, key)) => {
                                let mut s = Settings::load().await.unwrap_or_default();
                                s.set_model_api_key(&name, &key);
                                let _ = s.save().await;
                                let _ = event_tx.send(AgentTaskEvent::Event(
                                    rusty_tui::app::AgentEvent::ResponseComplete(format!("API key set for '{}'.", name)),
                                ));
                                let _ = event_tx.send(AgentTaskEvent::ReadyForInput);
                            }
                            Some(rusty_tui::app::TuiCommand::TestConnection) => {
                                let agent = agent_arc.lock().await;
                                match agent.test_connection().await {
                                    Ok(text) => {
                                        let _ = event_tx.send(AgentTaskEvent::Event(
                                            rusty_tui::app::AgentEvent::ResponseComplete(format!(
                                                "Connection OK. Model responded with: {}", text.trim()
                                            )),
                                        ));
                                    }
                                    Err(e) => {
                                        let _ = event_tx.send(AgentTaskEvent::Event(
                                            rusty_tui::app::AgentEvent::Error(format!(
                                                "Connection test failed: {}", e
                                            )),
                                        ));
                                    }
                                }
                                let _ = event_tx.send(AgentTaskEvent::ReadyForInput);
                            }
                            Some(rusty_tui::app::TuiCommand::Cancel) => {}
                            None => {
                                if let Some((handle, _)) = current_run.take() {
                                    handle.abort();
                                }
                                break;
                            }
                        }
                    }
                }
            }

            // Return messages for session saving
            let agent = agent_arc.lock().await;
            let _ = msg_return_tx.send(agent.messages().to_vec());
        }
    });

    let mut tui_app = rusty_tui::app::AppState::default();
    tui_app.working_dir = Some(working_dir.display().to_string());
    tui_app.refresh_git_branch();
    tui_app.status.model = model.to_string();
    tui_app.status.context_window = config.effective_context_window();
    tui_app.status.thinking_level = config.thinking_level;

    // Spawn background update check (non-blocking)
    {
        let update_tx = update_event_tx;
        tokio::spawn(async move {
            match rusty_core::update::check_for_update().await {
                Ok(Some(result)) => {
                    let _ = update_tx.send(AgentTaskEvent::Event(rusty_tui::app::AgentEvent::UpdateAvailable(result)));
                }
                Ok(None) => {}
                Err(_) => {} // Silently ignore check failures
            }
        });
    }

    // Spawn dedicated crossterm event reading thread to avoid blocking the tokio runtime.
    // crossterm's event::poll/read are synchronous and can block on macOS, starving
    // the async runtime of CPU time and causing input drops under load.
    let (crossterm_tx, crossterm_rx) = mpsc::unbounded_channel::<Event>();
    std::thread::Builder::new()
        .name("crossterm-events".into())
        .spawn(move || {
            loop {
                match event::poll(Duration::from_millis(200)) {
                    Ok(true) => match event::read() {
                        Ok(evt) => {
                            if crossterm_tx.send(evt).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    },
                    Ok(false) => continue,
                    Err(_) => break,
                }
            }
        })
        .expect("failed to spawn crossterm event thread");

    let saver = SessionSaver {
        dir: sessions_dir.to_path_buf(),
        id: session_handle.clone(),
        model: config.model.clone(),
        working_dir: working_dir.display().to_string(),
        created_at: chrono::Utc::now(),
    };
    let tui_result = tui_main_loop(
        &mut terminal,
        &mut tui_app,
        &cmd_tx,
        &mut event_rx,
        crossterm_rx,
        agent_handle,
        working_dir,
        tui_active.clone(),
        sessions_dir,
        keymap,
        &saver,
    )
    .await;

    // Drop cmd_tx so the agent task sees channel close and finishes
    drop(cmd_tx);

    // Restore real stderr before tearing down the TUI
    #[cfg(unix)]
    if saved_stderr_fd >= 0 {
        unsafe { libc::dup2(saved_stderr_fd, libc::STDERR_FILENO) };
        unsafe { libc::close(saved_stderr_fd) };
    }

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableBracketedPaste)?;
    terminal.show_cursor()?;

    // Wait for agent task to return messages for session save
    let messages = msg_return_rx.await.unwrap_or_default();

    let session = saver.save(tui_app.session_name.clone(), messages, true).await?;
    info!("Session saved: {}", session.id);

    // Extract and persist session memories in the background
    let _ = extract_and_save_session_memories(&session, working_dir).await;

    tui_result
}

/// Convert a crossterm KeyEvent to a rusty_keymap KeyEvent.
fn crossterm_to_keymap_key(key: crossterm::event::KeyEvent) -> keymap_lib::KeyEvent {
    use crossterm::event::{KeyCode, KeyModifiers};

    let key_str = match key.code {
        KeyCode::Char(c) => c.to_string(),
        KeyCode::Enter => "enter".into(),
        KeyCode::Esc => "esc".into(),
        KeyCode::Backspace => "backspace".into(),
        KeyCode::Tab => "tab".into(),
        KeyCode::Up => "up".into(),
        KeyCode::Down => "down".into(),
        KeyCode::Left => "left".into(),
        KeyCode::Right => "right".into(),
        KeyCode::Home => "home".into(),
        KeyCode::End => "end".into(),
        KeyCode::PageUp => "pageup".into(),
        KeyCode::PageDown => "pagedown".into(),
        KeyCode::Delete => "delete".into(),
        KeyCode::Insert => "insert".into(),
        KeyCode::F(n) => format!("f{n}"),
        _ => return keymap_lib::KeyEvent::plain("__unmapped__"),
    };

    let mut mods = Vec::new();
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        mods.push(keymap_lib::Modifier::Ctrl);
    }
    if key.modifiers.contains(KeyModifiers::ALT) {
        mods.push(keymap_lib::Modifier::Alt);
    }
    if key.modifiers.contains(KeyModifiers::SHIFT) {
        mods.push(keymap_lib::Modifier::Shift);
    }

    keymap_lib::KeyEvent::new(key_str, mods)
}

/// Dispatch a keymap action name to the appropriate AppState mutation or command.
/// Returns Ok(true) if the action was handled, Ok(false) if not recognised.
fn dispatch_keymap_action(
    action: &str,
    app: &mut rusty_tui::app::AppState,
    cmd_tx: &mpsc::UnboundedSender<rusty_tui::app::TuiCommand>,
) -> bool {
    match action {
        "quit" | "exit" => {
            app.slash_command = Some("quit".into());
            true
        }
        "copy" => {
            app.slash_command = Some("copy".into());
            true
        }
        "compact" => {
            app.slash_command = Some("compact".into());
            true
        }
        "paste" => {
            // Paste from system clipboard
            if let Ok(mut ctx) = arboard::Clipboard::new() {
                if let Ok(text) = ctx.get_text() {
                    app.handle_bracketed_paste(text);
                }
            }
            true
        }
        "scroll-up" => {
            app.scroll_up(3);
            true
        }
        "scroll-down" => {
            app.scroll_down(3);
            true
        }
        "page-up" => {
            app.scroll_up(app.viewport_height.max(3));
            true
        }
        "page-down" => {
            app.scroll_down(app.viewport_height.max(3));
            true
        }
        "top" => {
            app.scroll_top();
            true
        }
        "bottom" => {
            app.scroll_bottom();
            true
        }
        "new-line" => {
            app.input.insert(app.cursor_pos, '\n');
            app.cursor_pos += 1;
            app.needs_redraw = true;
            true
        }
        _ if action.starts_with('/') => {
            if let Some(cmd) = rusty_tui::app::SlashCommand::parse(action) {
                app.execute_slash_command(cmd, cmd_tx);
            }
            true
        }
        _ => false,
    }
}

async fn tui_main_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut rusty_tui::app::AppState,
    cmd_tx: &mpsc::UnboundedSender<rusty_tui::app::TuiCommand>,
    event_rx: &mut mpsc::UnboundedReceiver<AgentTaskEvent>,
    mut crossterm_rx: mpsc::UnboundedReceiver<Event>,
    agent_handle: tokio::task::JoinHandle<()>,
    working_dir: &PathBuf,
    tui_active: Arc<AtomicBool>,
    sessions_dir: &Path,
    keymap: Option<keymap_lib::KeyMap>,
    saver: &SessionSaver,
) -> Result<()> {
    let mut agent_handle = Some(agent_handle);
    let mut prefix_active = false;
    let mut last_draw = std::time::Instant::now();
    // Keypresses draw immediately instead of waiting out the throttle, so
    // input echo stays snappy; streaming deltas still throttle to ~30 FPS.
    let mut force_draw = false;
    const MIN_DRAW_INTERVAL: std::time::Duration = std::time::Duration::from_millis(33);

    // Signal to the panic hook that the TUI render loop is active.
    // This prevents the hook from restoring the terminal mid-render.
    tui_active.store(true, Ordering::SeqCst);
    let tui_active_for_guard = tui_active.clone();
    struct TuiActiveGuard {
        flag: Arc<AtomicBool>,
    }
    impl Drop for TuiActiveGuard {
        fn drop(&mut self) {
            self.flag.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let _tui_guard = TuiActiveGuard { flag: tui_active_for_guard };

    loop {
        // Draw if needed, throttled to ~30 FPS
        if app.needs_redraw && (force_draw || last_draw.elapsed() >= MIN_DRAW_INTERVAL) {
            terminal.draw(|frame| {
                rusty_tui::ui::draw(app, frame.area(), frame.buffer_mut());
            })?;
            app.needs_redraw = false;
            force_draw = false;
            last_draw = std::time::Instant::now();
        }

        // Check if the agent task died (panic or unexpected exit)
        if let Some(ref handle) = agent_handle {
            if handle.is_finished() {
                let handle = agent_handle.take().unwrap();
                match handle.await {
                    Ok(()) => {
                        if app.is_streaming {
                            app.finish_streaming();
                        }
                    }
                    Err(e) => {
                        let msg = if e.is_panic() {
                            "Agent task panicked".to_string()
                        } else {
                            format!("Agent task aborted: {e}")
                        };
                        app.push_error(&msg);
                    }
                }
            }
        }

        if app.should_quit {
            return Ok(());
        }

        // Calculate wait until next draw deadline
        let wait_duration = if app.needs_redraw {
            MIN_DRAW_INTERVAL
                .saturating_sub(last_draw.elapsed())
                .max(Duration::from_millis(1))
        } else {
            Duration::from_millis(100)
        };

        tokio::select! {
            biased;

            // Terminal event from dedicated reading thread
            evt = crossterm_rx.recv() => {
                match evt {
                    Some(Event::Key(key)) => {
                        force_draw = true;
                        // Handle session picker Enter specially
                        if key.code == KeyCode::Enter && app.session_picker.is_some() {
                            handle_session_picker_select(app, cmd_tx, working_dir, sessions_dir).await;
                            continue;
                        }

                        // Keymap lookup: only in normal input mode (no modal overlays)
                        if let Some(ref km) = keymap {
                            if app.permission_prompt.is_none()
                                && app.session_picker.is_none()
                                && app.file_picker.is_none()
                                && !app.is_renaming
                            {
                                let km_key = crossterm_to_keymap_key(key);

                                // Check prefix key first
                                if km.has_prefix() && km.is_prefix(&km_key) {
                                    prefix_active = true;
                                    continue;
                                }

                                let lookup = km.lookup(&km_key, prefix_active);
                                // Reset prefix mode after any non-prefix keypress
                                if prefix_active {
                                    prefix_active = false;
                                }

                                if let Some((action, _consumed_prefix)) = lookup {
                                    if dispatch_keymap_action(&action, app, cmd_tx) {
                                        app.needs_redraw = true;
                                        continue;
                                    }
                                }
                                // No binding matched: fall through to default handling
                            }
                        }

                        // Handle Enter — send message or queue while streaming
                        if key.code == KeyCode::Enter
                            && !app.input.is_empty()
                            && app.permission_prompt.is_none()
                            && app.question_prompt.is_none()
                            && app.session_picker.is_none()
                            && app.file_picker.is_none()
                            && !app.key_now_is_paste_burst()
                        {
                            if !app.is_streaming {
                                app.accept_autocomplete();
                            }
                            let input = app.input.clone();
                            app.input_suggestion = None;

                            if app.is_streaming {
                                if input.starts_with('/') {
                                    app.push_system("Commands cannot be used while the agent is responding.");
                                    app.input.clear();
                                    app.cursor_pos = 0;
                                    app.needs_redraw = true;
                                } else {
                                    app.queue_current_input();
                                }
                            } else if let Some(slash) = rusty_tui::app::SlashCommand::parse(&input) {
                                app.input.clear();
                                app.cursor_pos = 0;
                                app.history.push(input.clone());
                                app.history_idx = None;
                                handle_slash_command(app, slash, &input, cmd_tx, working_dir, sessions_dir).await;
                                app.needs_redraw = true;
                            } else if input.starts_with('/') {
                                app.push_system(&format!(
                                    "Unknown command: {input}. Type /help for available commands."
                                ));
                                app.input.clear();
                                app.cursor_pos = 0;
                                app.needs_redraw = true;
                            } else {
                                // Regular chat message
                                app.messages.push(rusty_tui::app::ChatMessage {
                                    role: rusty_tui::app::MessageRole::User,
                                    content: input.clone(),
                                    tool_blocks: vec![],
                                    footer: None,
                                });
                                app.history.push(input.clone());
                                app.history_idx = None;
                                let blocks = app.build_content_blocks();
                                app.input.clear();
                                app.cursor_pos = 0;
                                app.clear_pasted_content();
            app.is_streaming = true;
            app.streaming_text.clear();
            app.streaming_tool_blocks.clear();
            app.streaming_text = "...".to_string();


                                app.scroll_anchor = None;
                                app.is_user_scrolled = false;
                                app.needs_redraw = true;
                                let _ = cmd_tx.send(rusty_tui::app::TuiCommand::Chat(blocks));
                            }
                        } else {
                            // Handle key (including permission prompt responses)
                            let had_perm = app.permission_prompt.is_some();
                            app.handle_key(key);
                            if app.take_cancel_requested() {
                                let _ = cmd_tx.send(rusty_tui::app::TuiCommand::Cancel);
                            }
                            if let Some(model_key) = app.model_switch_requested.take() {
                                let _ = cmd_tx.send(rusty_tui::app::TuiCommand::SwitchModel(model_key));
                            }
                            if let Some(level) = app.thinking_level_change_requested.take() {
                                let _ = cmd_tx.send(rusty_tui::app::TuiCommand::SetThinkingLevel(level));
                            }
                            if let Some((mode, persist)) = app.permission_mode_change_requested.take() {
                                let _ = cmd_tx.send(rusty_tui::app::TuiCommand::SetPermissionMode { mode, persist });
                            }
                            if had_perm {
                                app.needs_redraw = true;
                            }
                        }
                    }
                    Some(Event::Resize(_, _)) => {
                        app.needs_redraw = true;
                    }
                    Some(Event::Paste(text))
                        if app.permission_prompt.is_none()
                            && app.session_picker.is_none()
                            && app.file_picker.is_none()
                            && !app.is_renaming =>
                    {
                        app.handle_bracketed_paste(text);
                    }
                    Some(_) => {}
                    None => break, // crossterm thread exited
                }
            }
            // Agent event
            evt = event_rx.recv() => {
                match evt {
                    Some(AgentTaskEvent::Event(event)) => match event {
                        rusty_tui::app::AgentEvent::TextDelta(text) => {
                            app.push_streaming_text(&text);
                        }
                        rusty_tui::app::AgentEvent::ThinkingDelta(text) => {
                            app.push_thinking_text(&text);
                        }
                        rusty_tui::app::AgentEvent::ResponseComplete(msg) => {
                            app.finish_streaming();
                            if !msg.is_empty() && app.messages.last().map_or(true, |m| m.role != rusty_tui::app::MessageRole::Assistant) {
                                app.push_system(&msg);
                            }
                        }
                        rusty_tui::app::AgentEvent::Error(msg) => {
                            app.push_error(&msg);
                        }
                        rusty_tui::app::AgentEvent::ToolStart { name, arguments } => {
                            app.tool_started(&name, &arguments);
                        }
                        rusty_tui::app::AgentEvent::ToolDone { name, is_error, output } => {
                            app.tool_finished(&name, is_error, &output);
                        }
                        rusty_tui::app::AgentEvent::Usage { input_tokens, output_tokens, cached_input_tokens, current_context_tokens } => {
                            app.status.input_tokens = input_tokens;
                            app.status.output_tokens = output_tokens;
                            app.status.cached_input_tokens = cached_input_tokens;
                            app.status.current_context_tokens = current_context_tokens;
                            app.needs_redraw = true;
                        }
                        rusty_tui::app::AgentEvent::ThinkingLevel(level) => {
                            app.status.thinking_level = level;
                            app.needs_redraw = true;
                        }
                        rusty_tui::app::AgentEvent::ModelChanged(model, context_window) => {
                            app.status.model = model;
                            app.status.context_window = context_window;
                            app.needs_redraw = true;
                        }
                        rusty_tui::app::AgentEvent::UpdateAvailable(result) => {
                            app.update_available = Some(result.latest_version);
                            app.needs_redraw = true;
                        }
                        rusty_tui::app::AgentEvent::PlanMode(mode) => {
                            app.plan_mode = mode;
                            app.needs_redraw = true;
                        }
                        rusty_tui::app::AgentEvent::PermissionMode(mode) => {
                            app.permission_mode = mode;
                            app.plan_mode = mode == PermissionMode::Plan;
                            app.needs_redraw = true;
                        }
                        rusty_tui::app::AgentEvent::Tasks(rendered) => {
                            app.set_task_panel(&rendered);
                        }
                        rusty_tui::app::AgentEvent::Suggestion(suggestion) => {
                            // Ignore the LLM suggestion if the user has typed anything
                            // since the response completed (it's now stale).
                            if app.input != app.input_at_response_complete || app.is_streaming {
                                // stale (user typed or a new run started): drop silently
                            } else if let Some(s) = suggestion {
                                if !s.is_empty() {
                                    app.input_suggestion = Some(s);
                                    app.needs_redraw = true;
                                }
                            }
                        }
                    },
                    Some(AgentTaskEvent::PermissionRequest(msg)) => {
                        app.permission_prompt = Some(rusty_tui::app::PermissionPromptState::new(
                            msg.request,
                            msg.respond,
                        ));
                        app.needs_redraw = true;
                    }
                    Some(AgentTaskEvent::QuestionRequest(msg)) => {
                        app.question_prompt = Some(rusty_tui::app::QuestionPromptState {
                            header: msg.header,
                            prompt: msg.prompt,
                            respond: Some(msg.respond),
                        });
                        app.needs_redraw = true;
                    }
                    Some(AgentTaskEvent::Snapshot(messages)) => {
                        if !messages.is_empty() {
                            if let Err(e) = saver.save(app.session_name.clone(), messages, false).await {
                                tracing::warn!("Session autosave failed: {e}");
                            }
                        }
                    }
                    Some(AgentTaskEvent::ReadyForInput) => {
                        if let Some(input) = app.take_queued_message() {
                            let blocks = app.take_queued_blocks().unwrap_or_else(|| {
                                vec![ContentBlock::Text { text: input.clone() }]
                            });
                            app.messages.push(rusty_tui::app::ChatMessage {
                                role: rusty_tui::app::MessageRole::User,
                                content: input.clone(),
                                tool_blocks: vec![],
                                footer: None,
                            });
                            app.history.push(input.clone());
                            app.history_idx = None;
                            app.is_streaming = true;
                            app.streaming_text.clear();
                            app.streaming_tool_blocks.clear();
                            app.streaming_text = "...".to_string();
                            app.scroll_anchor = None;
                            app.is_user_scrolled = false;
                            app.needs_redraw = true;
                            let _ = cmd_tx.send(rusty_tui::app::TuiCommand::Chat(blocks));
                        }
                    }
                    None => break, // agent task channel closed
                }
            }
            // Wake up to draw if needed
            _ = tokio::time::sleep(wait_duration) => {}
        }
    }

    Ok(())
}

/// Handle a slash command from the TUI
async fn handle_slash_command(
    app: &mut rusty_tui::app::AppState,
    cmd: rusty_tui::app::SlashCommand,
    raw_input: &str,
    cmd_tx: &mpsc::UnboundedSender<rusty_tui::app::TuiCommand>,
    _working_dir: &PathBuf,
    sessions_dir: &Path,
) {
    match cmd {
        rusty_tui::app::SlashCommand::Help => {
            app.push_system(&rusty_tui::app::SlashCommand::help_text(true));
        }
        rusty_tui::app::SlashCommand::Init => {
            app.messages.push(rusty_tui::app::ChatMessage {
                role: rusty_tui::app::MessageRole::User,
                content: "/init (generate AGENTS.md)".to_string(),
                tool_blocks: vec![],
                footer: None,
            });
            app.is_streaming = true;
            app.streaming_text.clear();
            app.streaming_text = "...".to_string();
            app.scroll_anchor = None;
            app.is_user_scrolled = false;
            app.needs_redraw = true;
            let init_prompt = build_init_prompt();
            let _ = cmd_tx.send(rusty_tui::app::TuiCommand::Chat(vec![ContentBlock::Text { text: init_prompt }]));
        }
        rusty_tui::app::SlashCommand::Resume => {
            // Load sessions and show the picker
            match ConversationSession::list(sessions_dir).await {
                Ok(sessions) => {
                    if sessions.is_empty() {
                        app.push_system("No saved sessions to resume.");
                    } else {
                        app.session_picker =
                            Some(rusty_tui::app::SessionPickerState::from_sessions(sessions));
                    }
                }
                Err(e) => {
                    app.push_error(&format!("Failed to load sessions: {e}"));
                }
            }
            app.needs_redraw = true;
        }
        rusty_tui::app::SlashCommand::Sessions => {
            match ConversationSession::list(sessions_dir).await {
                Ok(sessions) => {
                    if sessions.is_empty() {
                        app.push_system("No saved sessions.");
                    } else {
                        let mut msg = String::from("Saved sessions:\n");
                        for s in &sessions {
                            let preview = s
                                .messages
                                .last()
                                .map(|m| {
                                    let text = m.get_all_text();
                                    let first_line = text.lines().next().unwrap_or(&text);
                                    if first_line.len() > 50 {
                                        let safe = first_line.floor_char_boundary(50);
                                        format!("{}...", &first_line[..safe])
                                    } else {
                                        first_line.to_string()
                                    }
                                })
                                .unwrap_or_default();
                            msg.push_str(&format!(
                                "  {} | {} msgs | {} | {}\n",
                                &s.id[..8],
                                s.messages.len(),
                                s.model,
                                s.updated_at.format("%Y-%m-%d %H:%M")
                            ));
                            if !preview.is_empty() {
                                msg.push_str(&format!("    {}\n", preview));
                            }
                        }
                        msg.push_str("\nUse /resume to open the session picker.");
                        app.push_system(&msg);
                    }
                }
                Err(e) => {
                    app.push_error(&format!("Failed to load sessions: {e}"));
                }
            }
        }
        rusty_tui::app::SlashCommand::Compact => {
            let _ = cmd_tx.send(rusty_tui::app::TuiCommand::Compact);
            app.push_system("Compacting conversation...");
            app.needs_redraw = true;
        }
        rusty_tui::app::SlashCommand::Clear => {
            app.messages.clear();
            app.streaming_text.clear();
            app.streaming_tool_blocks.clear();
            app.thinking_text.clear();
            app.saved_thinking.clear();
            app.thinking_line_count = 0;
            app.thinking_expanded = false;
            app.pending_tools.clear();
            app.pinned_todos = None;
            let _ = cmd_tx.send(rusty_tui::app::TuiCommand::Clear);
            app.push_system("Conversation cleared.");
            app.needs_redraw = true;
        }
        rusty_tui::app::SlashCommand::Copy => {
            // Find the last assistant message
            let last_response = app.messages.iter().rev().find(|m| m.role == rusty_tui::app::MessageRole::Assistant);
            match last_response {
                Some(msg) => match arboard::Clipboard::new() {
                    Ok(mut clipboard) => match clipboard.set_text(&msg.content) {
                        Ok(_) => app.push_system("Copied last response to clipboard."),
                        Err(e) => app.push_error(&format!("Failed to copy: {e}")),
                    },
                    Err(e) => app.push_error(&format!("Clipboard unavailable: {e}")),
                },
                None => app.push_system("No assistant response to copy."),
            }
            app.needs_redraw = true;
        }
        rusty_tui::app::SlashCommand::Model => {
            app.push_system(&format!("Current model: {}", app.status.model));
            app.needs_redraw = true;
        }
        rusty_tui::app::SlashCommand::Rename => {
            // app.input is cleared before dispatch, so use the raw command line.
            let input = raw_input.to_string();
            let new_name = input.strip_prefix("/rename").unwrap_or("").trim();
            if new_name.is_empty() {
                app.push_system("Usage: /rename <new session name>");
            } else {
                app.session_name = Some(new_name.to_string());
                app.push_system(&format!("Session renamed to: {new_name}"));
            }
            app.input.clear();
            app.cursor_pos = 0;
            app.needs_redraw = true;
        }
        rusty_tui::app::SlashCommand::Permissions => {
            let settings = rusty_core::Settings::load().await.unwrap_or_default();
            let input = raw_input.to_string();
            let args = input
                .strip_prefix("/permissions")
                .or_else(|| input.strip_prefix("/perms"))
                .unwrap_or("")
                .trim();

            if args.starts_with("remove ") {
                let tool_key = args.strip_prefix("remove ").unwrap().trim();
                if tool_key.is_empty() {
                    app.push_system("Usage: /permissions remove <tool_key>");
                } else {
                    match rusty_core::remove_permanent_permission(tool_key).await {
                        Ok(true) => {
                            app.push_system(&format!("Removed '{tool_key}' from always-approve list."))
                        }
                        Ok(false) => {
                            app.push_system(&format!(
                                "'{tool_key}' was not in the always-approve list."
                            ))
                        }
                        Err(e) => app.push_error(&e.to_string()),
                    }
                }
            } else if settings.allowed_tools.is_empty() {
                app.push_system("No tools in always-approve list.");
            } else {
                let mut msg = String::from("Always-approved tools:\n");
                for tool in &settings.allowed_tools {
                    msg.push_str(&format!("  • {tool}\n"));
                }
                msg.push_str("\nUse /permissions remove <tool_key> to revoke.");
                app.push_system(&msg);
            }

            app.input.clear();
            app.cursor_pos = 0;
            app.needs_redraw = true;
        }
        rusty_tui::app::SlashCommand::Quit => {
            app.should_quit = true;
        }
        rusty_tui::app::SlashCommand::Settings => {
            // Toggle the settings panel visibility
            if app.settings_overlay.is_some() {
                app.settings_overlay = None;
            } else {
                // Build the model list from the user's saved registry
                let settings = rusty_core::Settings::load().await.unwrap_or_default();
                let models = if settings.models.is_empty() {
                    rusty_tui::model_registry::default_model_list()
                } else {
                    settings.models.clone()
                };
                let active_name = settings.active_model.clone();
                let keys_saved = models
                    .iter()
                    .filter(|m| settings.api_keys.get(&m.name).is_some_and(|k| !k.is_empty()))
                    .map(|m| m.name.clone())
                    .collect();
                app.settings_overlay = Some(
                    rusty_tui::app::SettingsState::new(
                        models,
                        active_name,
                        settings.thinking_level,
                        app.permission_mode,
                    )
                    .with_keys_saved(keys_saved),
                );
            }
            app.input.clear();
            app.cursor_pos = 0;
            app.needs_redraw = true;
        }
        rusty_tui::app::SlashCommand::Version => {
            let current = rusty_core::update::current_version();
            let mut msg = format!("rusty v{current}");
            match app.update_available.as_ref() {
                Some(update) => {
                    msg.push_str(&format!("\nUpdate available: v{}", update));
                    msg.push_str("\nhttps://github.com/PDG-Global/rusty/releases");
                }
                None => {
                    msg.push_str("\nYou are running the latest version.");
                }
            }
            app.push_system(&msg);
            app.needs_redraw = true;
        }
        rusty_tui::app::SlashCommand::Plan => {
            let task = raw_input.trim().strip_prefix("/plan").unwrap_or("").trim().to_string();
            app.permission_mode = PermissionMode::Plan;
            app.plan_mode = true;
            let _ = cmd_tx.send(rusty_tui::app::TuiCommand::SetPermissionMode { mode: PermissionMode::Plan, persist: false });
            if task.is_empty() {
                app.push_system(PLAN_MODE_HELP);
            } else {
                app.push_system("Mode: plan");
                app.messages.push(rusty_tui::app::ChatMessage {
                    role: rusty_tui::app::MessageRole::User,
                    content: task.clone(),
                    tool_blocks: vec![],
                    footer: None,
                });
                app.is_streaming = true;
                app.streaming_text.clear();
                app.streaming_text = "...".to_string();
                app.scroll_anchor = None;
                app.is_user_scrolled = false;
                let _ = cmd_tx.send(rusty_tui::app::TuiCommand::Chat(vec![ContentBlock::Text { text: task }]));
            }
            app.needs_redraw = true;
        }
        rusty_tui::app::SlashCommand::Test => {
            app.push_system("Testing connection to current model...");
            app.needs_redraw = true;
            let _ = cmd_tx.send(rusty_tui::app::TuiCommand::TestConnection);
        }
    }
}

/// Handle session picker selection
async fn handle_session_picker_select(
    app: &mut rusty_tui::app::AppState,
    cmd_tx: &mpsc::UnboundedSender<rusty_tui::app::TuiCommand>,
    _working_dir: &PathBuf,
    sessions_dir: &Path,
) {
    let picker = match app.session_picker.take() {
        Some(p) => p,
        None => return,
    };

    if picker.sessions.is_empty() {
        return;
    }

    let selected_idx = picker.selected;
    let session_id = match picker.sessions.get(selected_idx) {
        Some(entry) => entry.id.clone(),
        None => return,
    };

    // Load the full session from disk
    match ConversationSession::load(sessions_dir, &session_id).await {
        Ok(Some(session)) => {
            let msg_count = session.messages.len();
            app.messages.clear();
            app.streaming_text.clear();
            app.streaming_tool_blocks.clear();
            app.thinking_text.clear();
            app.saved_thinking.clear();
            app.thinking_line_count = 0;
            app.thinking_expanded = false;
            app.pending_tools.clear();

            // Show loaded messages in the TUI
            for msg in &session.messages {
                let role = match msg.role {
                    rusty_core::Role::User => rusty_tui::app::MessageRole::User,
                    rusty_core::Role::Assistant => rusty_tui::app::MessageRole::Assistant,
                };
                app.messages.push(rusty_tui::app::ChatMessage {
                    role,
                    content: msg.get_all_text(),
                    tool_blocks: vec![],
                    footer: None,
                });
            }

            app.push_system(&format!(
                "Resumed session {} ({} messages).",
                &session_id[..8],
                msg_count
            ));

            // Send the messages to the agent task
            let _ = cmd_tx.send(rusty_tui::app::TuiCommand::ResumeSession(
                session_id,
                session.messages,
            ));
        }
        Ok(None) => {
            app.push_system(&format!("Session {} not found.", &session_id[..8]));
        }
        Err(e) => {
            app.push_error(&format!("Failed to load session: {e}"));
        }
    }

    app.needs_redraw = true;
}

/// /settings shows the built-in presets when nothing is saved yet; the first
/// add, edit or delete saves them so what's stored matches what was shown.
fn seed_default_models(s: &mut Settings) {
    if s.models.is_empty() {
        s.models = rusty_tui::model_registry::default_model_list();
    }
}

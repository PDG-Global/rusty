// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rusty_core::{ConversationSession, PermissionDecision, PermissionRequest};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;
use tokio::sync::{mpsc, oneshot};

/// Threshold for detecting paste events from timing.
/// Events arriving faster than this (in nanoseconds) are considered part of a paste.
/// Human typing is typically 50-200ms between keys; paste events arrive in <5ms.
const PASTE_DETECT_THRESHOLD_NS: u128 = 5_000_000; // 5ms in nanoseconds

/// Maximum allowed paste length (100KB of text). Prevents OOM from huge pastes.
const MAX_PASTE_LENGTH: usize = 100 * 1024;

/// Sanitize pasted text by removing control characters and potential terminal injection.
///
/// This strips:
/// - All C0 control characters except `\n` and `\t`
/// - All C1 control characters (0x80-0x9F)
/// - ANSI escape sequences (`\x1b[...`)
/// - Unicode bidi override characters (U+202A-U+202E, U+2066-U+2069)
/// - Zero-width characters that could cause cursor desync
///
/// The text is also truncated to `MAX_PASTE_LENGTH` bytes.
pub fn sanitize_paste_text(text: &str) -> String {
    let mut result = String::with_capacity(text.len().min(MAX_PASTE_LENGTH));
    let mut chars = text.chars().peekable();
    let mut chars_skipped = 0u32;

    while let Some(ch) = chars.next() {
        match ch {
            // Allow newline and tab
            '\n' | '\t' => result.push(ch),

            // Strip ANSI escape sequences: ESC [ ... final_byte
            '\x1b' => {
                // Skip the entire escape sequence
                if chars.peek() == Some(&'[') {
                    chars.next(); // consume '['
                    while let Some(&c) = chars.peek() {
                        chars.next();
                        if c >= '@' && c <= '~' {
                            break; // final byte of CSI sequence
                        }
                    }
                    chars_skipped += 1;
                }
                // OSC (ESC ]): consume until BEL or ST (ESC \)
                else if chars.peek() == Some(&']') {
                    chars.next(); // consume ']'
                    while let Some(&c2) = chars.peek() {
                        chars.next();
                        if c2 == '\x07' {
                            break; // BEL terminator
                        }
                        if c2 == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next(); // consume backslash (ST)
                            break;
                        }
                    }
                    chars_skipped += 1;
                }
                // DCS (ESC P), APC (ESC _), PM (ESC ^), SOS (ESC X):
                // consume until ST (ESC \)
                else if let Some(&c) = chars.peek() {
                    if c == 'P' || c == '_' || c == '^' || c == 'X' {
                        chars.next(); // consume the prefix character
                        while let Some(&c2) = chars.peek() {
                            chars.next();
                            if c2 == '\x1b' && chars.peek() == Some(&'\\') {
                                chars.next(); // consume backslash (ST)
                                break;
                            }
                        }
                    }
                    chars_skipped += 1;
                }
            }

            // Strip C0 control characters (0x00-0x1F) except \n and \t (handled above)
            c if c.is_control() => {
                chars_skipped += 1;
                continue;
            }

            // Strip Unicode bidi override characters (security risk)
            '\u{202A}' | '\u{202B}' | '\u{202C}' | '\u{202D}' | '\u{202E}' |
            '\u{2066}' | '\u{2067}' | '\u{2068}' | '\u{2069}' |
            '\u{200E}' | '\u{200F}' => {
                chars_skipped += 1;
                continue;
            }

            // Strip zero-width characters that can cause cursor desync
            '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{00AD}' => {
                chars_skipped += 1;
                continue;
            }

            // All other printable characters pass through
            c => result.push(c),
        }
    }

    if chars_skipped > 0 {
        tracing::debug!("Sanitized paste: stripped {chars_skipped} control/escape chars");
    }

    // Truncate if needed
    if result.len() > MAX_PASTE_LENGTH {
        tracing::warn!(
            "Paste truncated from {} to {} bytes",
            result.len(),
            MAX_PASTE_LENGTH
        );
        let boundary = result.floor_char_boundary(MAX_PASTE_LENGTH);
        result.truncate(boundary);
    }

    result
}

/// Sanitize text for single-line insertion (used when pasting into a single-line input).
/// Strips control chars and converts newlines to spaces.
pub fn sanitize_single_line(text: &str) -> String {
    sanitize_paste_text(text)
        .replace('\n', " ")
        .replace('\t', "    ")
}

/// Content type for pasted data
#[derive(Debug, Clone)]
pub enum PastedContentType {
    /// Multi-line text content
    Text(String),
    /// Image data (raw bytes from clipboard)
    Image {
        /// Raw image bytes (e.g., PNG, JPEG, or RGBA)
        data: Vec<u8>,
        /// Image format hint (e.g., "png", "jpeg", "rgba")
        format: String,
        /// Width if known (for raw RGBA data)
        width: Option<u32>,
        /// Height if known
        height: Option<u32>,
    },
}

/// A single piece of pasted content stored for later reconstruction
#[derive(Debug, Clone)]
pub struct PastedContent {
    pub content_type: PastedContentType,
    pub order: usize,
}

/// Events from the terminal input
pub enum InputEvent {
    Key(KeyEvent),
    Resize(u16, u16),
    Tick,
}

/// Messages from the agent to display
pub enum AgentEvent {
    /// Current task list (rendered by the task registry) for the pinned panel.
    Tasks(String),
    TextDelta(String),
    ThinkingDelta(String),
    ToolStart { name: String, arguments: String },
    ToolDone { name: String, is_error: bool, output: String },
    ResponseComplete(String),
    Error(String),
    Usage { input_tokens: u32, output_tokens: u32, cached_input_tokens: u32, current_context_tokens: u32 },
    ThinkingLevel(Option<rusty_core::ThinkingLevel>),
    ModelChanged(String, u32),
    UpdateAvailable(rusty_core::update::UpdateCheckResult),
    PlanMode(bool),
    /// The agent's current permission mode (startup, after each run, on change).
    PermissionMode(rusty_core::PermissionMode),
    /// LLM-generated follow-up suggestion (None signals no suggestion)
    Suggestion(Option<String>),
}

/// Messages from the TUI to the agent task
pub enum TuiCommand {
    /// Regular chat message
    Chat(Vec<rusty_core::ContentBlock>),
    /// Cancel the currently running agent turn
    Cancel,
    /// Force compaction of conversation history
    Compact,
    /// Clear conversation and start fresh
    Clear,
    /// Resume a session (session id, messages)
    ResumeSession(String, Vec<rusty_core::Message>),
    /// Rename the current session
    SessionRename(String),
    /// Switch to a different model by alias or provider/model
    SwitchModel(String),
    /// Set thinking level
    SetThinkingLevel(Option<rusty_core::ThinkingLevel>),
    /// Set permission mode
    /// Change the permission mode. `persist` saves it as the default (settings
    /// panel); Shift+Tab and /plan are session-only toggles.
    SetPermissionMode { mode: rusty_core::PermissionMode, persist: bool },
    /// Add a new model entry to settings
    AddModel(rusty_core::ModelEntry),
    /// Update an existing model entry (old_name, new_entry)
    UpdateModel(String, rusty_core::ModelEntry),
    /// Delete a model entry by name
    DeleteModel(String),
    /// Set API key for a model (name, key)
    SetModelApiKey(String, String),
    /// Test connection to the current model
    TestConnection,
}

/// Mode for the model form popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelFormMode {
    Add,
    Edit(String), // Edit stores the original name for update
}

/// Editable fields in the model form, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelFormField {
    Name,
    Provider,
    ApiBase,
    ApiKey,
    ModelId,
    FastModel,
    OtherModels,
    ContextWindow,
    MaxTokens,
    ThinkingBudget,
    Temperature,
}

impl ModelFormField {
    pub const ALL: [ModelFormField; 11] = [
        ModelFormField::Name,
        ModelFormField::Provider,
        ModelFormField::ApiBase,
        ModelFormField::ApiKey,
        ModelFormField::ModelId,
        ModelFormField::FastModel,
        ModelFormField::OtherModels,
        ModelFormField::ContextWindow,
        ModelFormField::MaxTokens,
        ModelFormField::ThinkingBudget,
        ModelFormField::Temperature,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Provider => "API format",
            Self::ApiBase => "Base URL",
            Self::ApiKey => "API key",
            Self::ModelId => "Model",
            Self::FastModel => "Fast model",
            Self::OtherModels => "Other models",
            Self::ContextWindow => "Context",
            Self::MaxTokens => "Max reply",
            Self::ThinkingBudget => "Thinking",
            Self::Temperature => "Temperature",
        }
    }

    /// One line under the field while it is being edited.
    pub fn help(&self) -> &'static str {
        match self {
            Self::Name => "A short name for this entry, shown in the status line and /settings",
            Self::Provider => "space or ←→ to switch · OpenAI-compatible covers most providers",
            Self::ApiBase => "The provider's API address, e.g. https://api.example.com/v1",
            Self::ApiKey => "Stored in Rusty's settings · leave empty to keep the current key",
            Self::ModelId => "The model ID the provider expects",
            Self::FastModel => "Optional cheaper model for summaries and background work",
            Self::OtherModels => "Optional, comma-separated: other model IDs this provider offers",
            Self::ContextWindow => "Tokens the model can read at once, e.g. 200000 · optional",
            Self::MaxTokens => "Longest reply in tokens",
            Self::ThinkingBudget => "Tokens the model may spend thinking · optional",
            Self::Temperature => "Optional, 0 to 2 · leave empty for the provider's default",
        }
    }

    /// Position in `ALL`, and so in the form's buffers.
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|f| *f == self).unwrap_or(0)
    }
}

const FORM_FIELDS: usize = ModelFormField::ALL.len();

/// State for the model add/edit form.
#[derive(Debug, Clone)]
pub struct ModelFormState {
    pub mode: ModelFormMode,
    pub current_field: usize,
    pub field_buffers: [String; FORM_FIELDS],
    /// Byte offset of the cursor in each buffer, always on a char boundary.
    pub field_cursors: [usize; FORM_FIELDS],
    pub error: Option<String>,
    /// The entry being edited: fields the form doesn't show (group, extra
    /// headers) are kept from it.
    pub original: Option<rusty_core::ModelEntry>,
    /// Whether a key is already saved for the entry being edited.
    pub key_saved: bool,
    /// Host the user agreed to send the saved key to after the base URL
    /// moved to a different server.
    pub key_host_ok: Option<String>,
}

impl ModelFormState {
    /// A blank form for adding a model.
    pub fn new_add() -> Self {
        let mut form = Self {
            mode: ModelFormMode::Add,
            current_field: 0,
            field_buffers: Default::default(),
            field_cursors: [0; FORM_FIELDS],
            error: None,
            original: None,
            key_saved: false,
            key_host_ok: None,
        };
        form.set(ModelFormField::Provider, "OpenAI");
        form.set(ModelFormField::MaxTokens, "16384");
        form
    }

    /// A form filled in from an existing entry.
    pub fn new_edit(entry: &crate::model_registry::ModelEntry, key_saved: bool) -> Self {
        let mut form = Self {
            mode: ModelFormMode::Edit(entry.name.clone()),
            current_field: 0,
            field_buffers: Default::default(),
            field_cursors: [0; FORM_FIELDS],
            error: None,
            original: Some(entry.clone()),
            key_saved,
            key_host_ok: None,
        };
        let others: Vec<&str> = entry
            .available_models
            .iter()
            .map(String::as_str)
            .filter(|m| *m != entry.model && Some(*m) != entry.fast_model.as_deref())
            .collect();
        form.set(ModelFormField::Name, &entry.name);
        form.set(ModelFormField::Provider, &entry.provider.to_string());
        form.set(ModelFormField::ApiBase, &entry.api_base);
        form.set(ModelFormField::ModelId, &entry.model);
        form.set(ModelFormField::FastModel, entry.fast_model.as_deref().unwrap_or(""));
        form.set(ModelFormField::OtherModels, &others.join(", "));
        form.set(
            ModelFormField::ContextWindow,
            &entry.context_window.map(|c| c.to_string()).unwrap_or_default(),
        );
        form.set(ModelFormField::MaxTokens, &entry.max_tokens.to_string());
        form.set(
            ModelFormField::ThinkingBudget,
            &entry.thinking_budget.map(|t| t.to_string()).unwrap_or_default(),
        );
        form.set(
            ModelFormField::Temperature,
            &entry.temperature.map(|t| format!("{t}")).unwrap_or_default(),
        );
        form
    }

    /// Replace a field's text and put the cursor at its end.
    pub fn set(&mut self, field: ModelFormField, value: &str) {
        let i = field.index();
        self.field_buffers[i] = value.to_string();
        self.field_cursors[i] = value.len();
    }

    pub fn get(&self, field: ModelFormField) -> &str {
        self.field_buffers[field.index()].trim()
    }

    pub fn field(&self) -> ModelFormField {
        ModelFormField::ALL[self.current_field]
    }

    /// When an edit points the base URL at a different host and the saved
    /// key would go with it, the new host (so the user can be asked first).
    pub fn key_moves_to(&self, entry: &rusty_core::ModelEntry) -> Option<String> {
        let original = self.original.as_ref()?;
        if !self.key_saved || !self.get(ModelFormField::ApiKey).is_empty() {
            return None;
        }
        let old = crate::model_registry::host_of(&original.api_base).to_ascii_lowercase();
        let new = crate::model_registry::host_of(&entry.api_base).to_ascii_lowercase();
        (old != new && self.key_host_ok.as_deref() != Some(new.as_str())).then_some(new)
    }

    /// Insert pasted text at the cursor of the focused field. Every field is
    /// one line: escape sequences are dropped, other control characters
    /// (newlines included) become spaces, and the ends are trimmed, so a key
    /// copied with a trailing newline goes in clean. The format field takes
    /// no text.
    pub fn insert_paste(&mut self, text: &str) {
        const MAX_FIELD_PASTE: usize = 4096;
        if self.field() == ModelFormField::Provider {
            return;
        }
        let clean: String = sanitize_paste_text(text)
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(MAX_FIELD_PASTE)
            .collect();
        let clean = clean.trim();
        if clean.is_empty() {
            return;
        }
        let i = self.current_field;
        let cur = self.field_cursors[i].min(self.field_buffers[i].len());
        self.field_buffers[i].insert_str(cur, clean);
        self.field_cursors[i] = cur + clean.len();
        self.error = None;
    }

    /// Validate the form and build the entry it describes.
    /// A problem comes back with the field to fix, so the form can move there.
    pub fn build_entry(&self) -> Result<rusty_core::ModelEntry, (ModelFormField, String)> {
        use ModelFormField as F;
        let name = self.get(F::Name).to_string();
        let model = self.get(F::ModelId).to_string();
        let api_base = self.get(F::ApiBase).to_string();
        let bad = |field: F, msg: &str| Err((field, msg.to_string()));
        if name.is_empty() {
            return bad(F::Name, "Give the entry a name");
        }
        if api_base.is_empty() {
            return bad(F::ApiBase, "Enter the base URL");
        }
        if !(api_base.starts_with("https://") || api_base.starts_with("http://")) {
            return bad(F::ApiBase, "The base URL must start with https:// or http://");
        }
        if model.is_empty() {
            return bad(F::ModelId, "Enter the model ID");
        }
        let number = |field: F| -> Result<Option<u32>, (F, String)> {
            let text = self.get(field);
            if text.is_empty() {
                return Ok(None);
            }
            text.replace(['_', ','], "")
                .parse()
                .map(Some)
                .map_err(|_| (field, format!("{} must be a whole number", field.label())))
        };
        let context_window = number(F::ContextWindow)?;
        let max_tokens = number(F::MaxTokens)?.unwrap_or(16_384);
        let thinking_budget = number(F::ThinkingBudget)?;
        let temperature: Option<f32> = match self.get(F::Temperature) {
            "" => None,
            t => {
                let v: f32 = t
                    .parse()
                    .map_err(|_| (F::Temperature, "Temperature must be a number".to_string()))?;
                if !(0.0..=2.0).contains(&v) {
                    return bad(F::Temperature, "Temperature must be between 0 and 2");
                }
                Some(v)
            }
        };
        let fast_model = Some(self.get(F::FastModel).to_string()).filter(|f| !f.is_empty());
        // The models this entry offers: the main one, the fast one, then the rest.
        let mut available_models = vec![model.clone()];
        for m in fast_model
            .iter()
            .cloned()
            .chain(self.get(F::OtherModels).split(',').map(|m| m.trim().to_string()))
        {
            if !m.is_empty() && !available_models.contains(&m) {
                available_models.push(m);
            }
        }
        let original = self.original.as_ref();
        Ok(rusty_core::ModelEntry {
            group: original
                .map(|o| o.group.clone())
                .filter(|g| !g.is_empty())
                .unwrap_or_else(|| "My models".to_string()),
            name,
            provider: rusty_core::ProviderType::from_display(self.get(F::Provider)),
            api_base,
            model,
            available_models,
            max_tokens,
            temperature,
            thinking_budget,
            extra_headers: original.and_then(|o| o.extra_headers.clone()),
            context_window,
            fast_model,
        })
    }
}

/// Slash commands the user can invoke
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    /// /help — show available commands
    Help,
    /// /init — generate AGENTS.md for the current codebase
    Init,
    /// /resume — show session picker
    Resume,
    /// /sessions — list saved sessions inline
    Sessions,
    /// /compact — force message compaction
    Compact,
    /// /clear — clear current conversation
    Clear,
    /// /quit — exit
    Quit,
    /// /copy — copy last assistant response to clipboard
    Copy,
    /// /model — show current model name
    Model,
    /// /rename — rename the current session
    Rename,
    /// /permissions — manage allowed tools (always-approve list)
    Permissions,
    /// /settings — open the settings/model registry TUI
    Settings,
    /// /version — show current version and check for updates
    Version,
    /// /plan [task] — switch to plan mode (read-only planning), optionally with a task
    Plan,
    /// /test — test connection to current model
    Test,
}

impl SlashCommand {
    pub fn parse(input: &str) -> Option<Self> {
        let trimmed = input.trim();
        match trimmed {
            "/help" | "/h" | "/?" => Some(SlashCommand::Help),
            "/init" => Some(SlashCommand::Init),
            "/resume" | "/r" => Some(SlashCommand::Resume),
            "/sessions" | "/s" => Some(SlashCommand::Sessions),
            "/compact" => Some(SlashCommand::Compact),
            "/clear" => Some(SlashCommand::Clear),
            "/quit" | "/exit" | "/q" => Some(SlashCommand::Quit),
            "/copy" | "/c" => Some(SlashCommand::Copy),
            "/model" | "/m" => Some(SlashCommand::Model),
            "/rename" => Some(SlashCommand::Rename),
            _ if trimmed.starts_with("/rename ") => Some(SlashCommand::Rename),
            "/permissions" | "/perms" => Some(SlashCommand::Permissions),
            _ if trimmed.starts_with("/permissions ") || trimmed.starts_with("/perms ") => Some(SlashCommand::Permissions),
            "/settings" => Some(SlashCommand::Settings),
            "/version" | "/v" => Some(SlashCommand::Version),
            "/plan" => Some(SlashCommand::Plan),
            _ if trimmed.starts_with("/plan ") => Some(SlashCommand::Plan),
            "/test" => Some(SlashCommand::Test),
            _ => None,
        }
    }

    /// Every command with a one-line description, grouped for /help.
    pub fn help_sections() -> Vec<(&'static str, Vec<(&'static str, &'static str)>)> {
        vec![
            (
                "Conversation",
                vec![
                    ("/clear", "Start again with an empty conversation"),
                    ("/compact", "Summarise older messages to free up room"),
                    ("/copy", "Copy Rusty's last reply (/c)"),
                    ("/init", "Write an AGENTS.md describing this project"),
                ],
            ),
            (
                "Sessions",
                vec![
                    ("/resume", "Pick up a saved session (/r)"),
                    ("/sessions", "List saved sessions (/s)"),
                    ("/rename", "Name this session: /rename <name>"),
                ],
            ),
            (
                "Model",
                vec![
                    ("/model", "Show the model in use (/m)"),
                    ("/settings", "Models, keys and general settings"),
                    ("/test", "Check that the model answers"),
                    (
                        "/version",
                        "Show the version and whether an update is out (/v)",
                    ),
                ],
            ),
            (
                "Permissions",
                vec![
                    (
                        "/plan",
                        "Look around read-only, then approve a plan: /plan [task]",
                    ),
                    (
                        "/permissions",
                        "List or remove always-allowed commands (/perms)",
                    ),
                ],
            ),
            (
                "Other",
                vec![
                    ("/help", "Show this list (/h)"),
                    ("/quit", "Save the session and exit (/q)"),
                ],
            ),
        ]
    }

    pub fn all_descriptions() -> Vec<(&'static str, &'static str)> {
        Self::help_sections()
            .into_iter()
            .flat_map(|(_, cmds)| cmds)
            .collect()
    }

    /// The /help text: commands by group, then, in the TUI, the keys.
    pub fn help_text(with_keys: bool) -> String {
        let mut out = String::new();
        for (i, (section, cmds)) in Self::help_sections().into_iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&format!("**{section}**\n"));
            for (cmd, desc) in cmds {
                out.push_str(&format!("  {cmd:<13} {desc}\n"));
            }
        }
        if with_keys {
            out.push_str("\n**Keys**\n");
            for (key, what) in [
                ("tab", "Complete a command"),
                ("shift+tab", "Switch mode: ask first, accept edits, plan"),
                ("esc", "Stop Rusty's reply"),
                ("ctrl+o", "Show thinking"),
                ("ctrl+e", "Expand the last tool result"),
                ("pgup/pgdn", "Scroll"),
                ("ctrl+c", "Quit (press twice)"),
            ] {
                out.push_str(&format!("  {key:<13} {what}\n"));
            }
        }
        out.trim_end().to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionChoice {
    AllowOnce,
    AllowSession,
    AllowAlways,
    Deny,
}

pub struct PermissionPromptState {
    pub request: PermissionRequest,
    pub respond: Option<oneshot::Sender<PermissionDecision>>,
    /// Choices offered, in display order (numbered from 1).
    pub options: Vec<(PromptChoice, String)>,
    /// Index into `options` of the highlighted choice.
    pub selected: usize,
    /// First preview line shown when the preview is taller than the panel.
    pub preview_scroll: usize,
    /// Largest useful `preview_scroll`, recorded by the last draw.
    pub preview_max_scroll: std::cell::Cell<usize>,
    /// When the prompt was first drawn. Approving keys are ignored until
    /// `PROMPT_ARM_DELAY` after this, so keys typed ahead (the next message,
    /// Enter) can't approve something the user hasn't seen.
    pub first_drawn: std::cell::Cell<Option<Instant>>,
    /// What the user is typing after picking "No, tell Rusty what to do
    /// instead", and the cursor in it (a byte offset). `None` while the
    /// choices have focus.
    pub feedback: Option<String>,
    pub feedback_cursor: usize,
}

/// Longest instruction the "tell Rusty what to do instead" field accepts.
pub const PROMPT_FEEDBACK_MAX_CHARS: usize = rusty_core::permissions::FEEDBACK_MAX_CHARS;

pub use rusty_core::permissions::feedback_denial;

/// A tool the user turned down at the permission prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeniedPrompt {
    pub tool_name: String,
    pub arguments: String,
    /// What they said to do instead; empty for a plain no.
    pub instead: String,
    /// The exact tool result the agent loop reports for this denial. A
    /// finished tool is matched to the prompt by name and this text.
    pub output: String,
}

impl DeniedPrompt {
    fn new(request: &PermissionRequest, decision: &PermissionDecision, instead: &str) -> Self {
        let output = match decision {
            PermissionDecision::Deny(reason) => rusty_core::permissions::denial_tool_result(reason),
            _ => rusty_core::permissions::denial_tool_result(""),
        };
        Self {
            tool_name: request.tool_name.clone(),
            arguments: request.raw_input.clone(),
            instead: instead.trim().to_string(),
            output,
        }
    }
}

/// How long after a permission prompt appears before keys can approve it.
pub const PROMPT_ARM_DELAY: std::time::Duration = std::time::Duration::from_millis(400);

/// One answer to a permission prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptChoice {
    Once,
    Session,
    Always,
    Deny,
}

impl PermissionPromptState {
    pub fn new(request: PermissionRequest, respond: oneshot::Sender<PermissionDecision>) -> Self {
        let options = permission_options(&request);
        Self {
            request,
            respond: Some(respond),
            options,
            selected: 0,
            preview_scroll: 0,
            preview_max_scroll: std::cell::Cell::new(0),
            first_drawn: std::cell::Cell::new(None),
            feedback: None,
            feedback_cursor: 0,
        }
    }

    /// Insert text into the feedback field at the cursor, up to
    /// `PROMPT_FEEDBACK_MAX_CHARS`. Control characters and line breaks
    /// become spaces so the field stays one instruction.
    pub fn insert_feedback(&mut self, text: &str) {
        let Some(buf) = self.feedback.as_mut() else { return };
        let room = PROMPT_FEEDBACK_MAX_CHARS.saturating_sub(buf.chars().count());
        let clean: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(room)
            .collect();
        let at = self.feedback_cursor.min(buf.len());
        buf.insert_str(at, &clean);
        self.feedback_cursor = at + clean.len();
    }

    /// Whether approving keys are accepted at `now`: the prompt has been on
    /// screen for at least `PROMPT_ARM_DELAY`.
    pub fn is_armed(&self, now: Instant) -> bool {
        self.first_drawn
            .get()
            .is_some_and(|t| now.duration_since(t) >= PROMPT_ARM_DELAY)
    }

    /// Whether "session" and "always" can be remembered for this request.
    /// Bash commands that can't be keyed exactly (compound commands,
    /// expansions, redirects and so on) always ask.
    pub fn can_remember(&self) -> bool {
        self.options.iter().any(|(c, _)| *c == PromptChoice::Session)
    }
}

/// The choices a permission prompt offers, with labels that say exactly what
/// each one covers. They come from the shared source in core
/// (`prompt_choices`), plus the terminal's own "always" choice after
/// "session": for bash the exact command, and commands that can't be keyed
/// are offered only yes or no.
pub fn permission_options(request: &PermissionRequest) -> Vec<(PromptChoice, String)> {
    use rusty_core::permissions::{always_label, prompt_choices, ApprovalChoice};
    let mut options = Vec::new();
    for (choice, label) in prompt_choices(&request.tool_name, &request.raw_input) {
        match choice {
            ApprovalChoice::Once => options.push((PromptChoice::Once, label)),
            ApprovalChoice::Session => {
                options.push((PromptChoice::Session, label));
                options.push((PromptChoice::Always, always_label(&request.tool_name)));
            }
            ApprovalChoice::Deny => options.push((PromptChoice::Deny, label)),
        }
    }
    options
}

/// State for the question tool prompt — shows a question and waits for user input.
pub struct QuestionPromptState {
    pub header: String,
    pub prompt: String,
    pub respond: Option<tokio::sync::oneshot::Sender<String>>,
}

pub struct SessionPickerState {
    pub sessions: Vec<SessionEntry>,
    pub selected: usize,
    pub scroll_offset: usize,
}

pub struct SessionEntry {
    pub id: String,
    pub preview: String,
    pub message_count: usize,
    pub model: String,
    /// When it was last saved, in words ("3 h ago").
    pub updated: String,
}

impl SessionPickerState {
    pub fn from_sessions(sessions: Vec<ConversationSession>) -> Self {
        let entries: Vec<SessionEntry> = sessions
            .iter()
            .map(|s| {
                // The session's name, or the first prompt the user typed.
                let preview = s.title(60);
                SessionEntry {
                    id: s.id.clone(),
                    preview,
                    message_count: s.messages.len(),
                    model: s.model.clone(),
                    updated: s.updated_ago(),
                }
            })
            .collect();
        Self {
            sessions: entries,
            selected: 0,
            scroll_offset: 0,
        }
    }

    pub fn move_up(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
            if self.selected < self.scroll_offset {
                self.scroll_offset = self.selected;
            }
        }
    }

    pub fn move_down(&mut self) {
        if self.selected + 1 < self.sessions.len() {
            self.selected += 1;
            let visible_rows = 10; // matches the overlay height
            if self.selected >= self.scroll_offset + visible_rows {
                self.scroll_offset = self.selected - visible_rows + 1;
            }
        }
    }
}

/// Which tab is active in the settings overlay.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SettingsTab {
    /// Browse the model registry and switch the active model.
    Models,
    /// View/edit general settings (thinking level, permissions, etc.).
    General,
}

/// A single row in the settings panel's model list.
/// Group headers are not selectable — only model entries are.
#[derive(Debug, Clone)]
pub enum DisplayRow {
    /// A group header (e.g. "Kimi", "DeepSeek"). Not selectable.
    GroupHeader { name: String, count: usize },
    /// A model entry. The `usize` indexes into `SettingsState.models`.
    ModelEntry(usize),
    /// An expanded sub-model from `available_models`. Not selectable.
    /// Fields: parent model index, the sub-model id, whether it is the active model id.
    ExpandedModel {
        parent: usize,
        model: String,
        is_active: bool,
    },
}

/// Rows displayed in the General settings tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneralRow {
    ThinkingLevel,
    PermissionMode,
}

impl GeneralRow {
    pub const ALL: &'static [GeneralRow] = &[GeneralRow::ThinkingLevel, GeneralRow::PermissionMode];
}

/// Cycle to the next permission mode.
pub fn next_permission_mode(current: rusty_core::PermissionMode) -> rusty_core::PermissionMode {
    match current {
        rusty_core::PermissionMode::Default => rusty_core::PermissionMode::AcceptEdits,
        rusty_core::PermissionMode::AcceptEdits => rusty_core::PermissionMode::BypassPermissions,
        rusty_core::PermissionMode::BypassPermissions => rusty_core::PermissionMode::Plan,
        rusty_core::PermissionMode::Plan => rusty_core::PermissionMode::Default,
    }
}

/// Next mode when cycling with Shift+Tab: default, accept-edits, plan, default.
/// Bypass goes to plan.
pub fn cycle_permission_mode(current: rusty_core::PermissionMode) -> rusty_core::PermissionMode {
    match current {
        rusty_core::PermissionMode::Default => rusty_core::PermissionMode::AcceptEdits,
        rusty_core::PermissionMode::AcceptEdits => rusty_core::PermissionMode::Plan,
        rusty_core::PermissionMode::Plan => rusty_core::PermissionMode::Default,
        rusty_core::PermissionMode::BypassPermissions => rusty_core::PermissionMode::Plan,
    }
}

/// Display label for a permission mode.
pub fn permission_mode_label(mode: rusty_core::PermissionMode) -> &'static str {
    match mode {
        rusty_core::PermissionMode::Default => "default",
        rusty_core::PermissionMode::AcceptEdits => "accept-edits",
        rusty_core::PermissionMode::BypassPermissions => "bypass",
        rusty_core::PermissionMode::Plan => "plan",
    }
}

/// What a permission mode does, in words, for the start screen and status line.
pub fn permission_mode_description(mode: rusty_core::PermissionMode) -> &'static str {
    match mode {
        rusty_core::PermissionMode::Default => "Ask before changes",
        rusty_core::PermissionMode::AcceptEdits => "Accept edits",
        rusty_core::PermissionMode::BypassPermissions => "Bypass approvals",
        rusty_core::PermissionMode::Plan => "Plan only",
    }
}

/// Read at most 4 KB of a small regular file, or `None`. The workspace is
/// writable by the agent, so `.git` and `HEAD` may be a FIFO (which would
/// block a plain read forever), a device or something huge. The file is
/// opened non-blocking where the platform allows, and its type is checked on
/// the open handle, so swapping it between the check and the open can't
/// block either.
fn read_small_file(path: &std::path::Path) -> Option<String> {
    use std::io::Read;
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        opts.custom_flags(0o4000); // O_NONBLOCK
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly"
        ))]
        opts.custom_flags(0x0004); // O_NONBLOCK
    }
    let file = opts.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(4096).read_to_string(&mut text).ok()?;
    Some(text)
}

/// The git branch checked out in `dir` or the nearest parent with a `.git`:
/// the branch name, or a short commit id when HEAD is detached. Reads the
/// HEAD file directly (no `git` process), following a worktree's `gitdir:`.
pub fn git_branch_for(dir: &std::path::Path) -> Option<String> {
    let mut cur = Some(dir);
    while let Some(d) = cur {
        let dot_git = d.join(".git");
        let git_dir = if dot_git.is_dir() {
            Some(dot_git)
        } else if dot_git.is_file() {
            let text = read_small_file(&dot_git)?;
            let rel = text.trim().strip_prefix("gitdir:")?.trim();
            let p = std::path::Path::new(rel);
            Some(if p.is_absolute() { p.to_path_buf() } else { d.join(p) })
        } else {
            None
        };
        if let Some(git_dir) = git_dir {
            let head = read_small_file(&git_dir.join("HEAD"))?;
            return parse_git_head(&head);
        }
        cur = d.parent();
    }
    None
}

fn parse_git_head(head: &str) -> Option<String> {
    let head = head.trim();
    if let Some(r) = head.strip_prefix("ref:") {
        let r = r.trim();
        let name = r.strip_prefix("refs/heads/").unwrap_or(r);
        return (!name.is_empty()).then(|| name.to_string());
    }
    let id: String = head.chars().take(7).collect();
    (id.len() == 7 && id.chars().all(|c| c.is_ascii_hexdigit())).then_some(id)
}

/// Tracks the state of the `/settings` TUI overlay.
#[derive(Debug, Clone)]
pub struct SettingsState {
    /// Currently active tab.
    pub active_tab: SettingsTab,
    /// Index into `models` Vec of the currently highlighted model (Models tab).
    pub selected: usize,
    /// Scroll offset so long lists don't overflow the viewport.
    pub scroll: usize,
    /// Cached list of models from the registry.
    pub models: Vec<crate::model_registry::ModelEntry>,
    /// The `name` of the model that is currently active.
    pub active_model_name: String,
    /// Which model entry is expanded to show `available_models` (if any).
    pub expanded: Option<usize>,
    /// Whether the user is in "edit mode" for a specific field (future extensibility).
    pub edit_buffer: Option<String>,
    /// Currently highlighted row in the General tab.
    pub general_selected: usize,
    /// Current thinking level value (for General tab display and cycling).
    pub general_thinking_level: Option<rusty_core::ThinkingLevel>,
    /// Current permission mode value (for General tab display and cycling).
    pub general_permission_mode: rusty_core::PermissionMode,
    /// Names of entries that have an API key saved (never the keys themselves).
    pub keys_saved: Vec<String>,
    /// Entry waiting for the user to confirm deletion with `y`.
    pub confirm_delete: Option<String>,
    /// One-line notice shown under the list until the next key press.
    pub notice: Option<String>,
}

impl SettingsState {
    /// Create a new settings state seeded from the current runtime config.
    pub fn new(
        models: Vec<crate::model_registry::ModelEntry>,
        active_model_name: String,
        thinking_level: Option<rusty_core::ThinkingLevel>,
        permission_mode: rusty_core::PermissionMode,
    ) -> Self {
        let selected = models
            .iter()
            .position(|m| m.name == active_model_name)
            .unwrap_or(0);
        Self {
            active_tab: SettingsTab::Models,
            selected,
            scroll: 0,
            expanded: None,
            models,
            active_model_name,
            edit_buffer: None,
            general_selected: 0,
            general_thinking_level: thinking_level,
            general_permission_mode: permission_mode,
            keys_saved: Vec::new(),
            confirm_delete: None,
            notice: None,
        }
    }

    /// Record names of entries that already have an API key saved.
    pub fn with_keys_saved(mut self, names: Vec<String>) -> Self {
        self.keys_saved = names;
        self
    }

    /// Whether the entry called `name` has an API key saved.
    pub fn key_saved(&self, name: &str) -> bool {
        self.keys_saved.iter().any(|n| n == name)
    }

    /// Reflect a saved add/edit in the cached list so the overlay stays
    /// accurate without reloading. `old_name` is the entry's name before an
    /// edit (None when adding).
    pub fn apply_saved(
        &mut self,
        old_name: Option<&str>,
        entry: &crate::model_registry::ModelEntry,
        key_given: bool,
    ) {
        let had_key = old_name.map(|n| self.key_saved(n)).unwrap_or(false);
        if let Some(old) = old_name {
            self.keys_saved.retain(|n| n != old);
            if self.active_model_name == old {
                self.active_model_name = entry.name.clone();
            }
        }
        let pos = old_name.and_then(|old| self.models.iter().position(|m| m.name == old));
        match pos {
            Some(i) => {
                self.models[i] = entry.clone();
                self.selected = i;
            }
            None => {
                self.models.push(entry.clone());
                self.selected = self.models.len() - 1;
            }
        }
        if (key_given || had_key) && !self.key_saved(&entry.name) {
            self.keys_saved.push(entry.name.clone());
        }
        self.expanded = None;
        self.notice = Some(format!("Saved {}", entry.name));
    }

    /// Drop the entry called `name` from the cached list.
    pub fn remove(&mut self, name: &str) {
        if let Some(i) = self.models.iter().position(|m| m.name == name) {
            self.models.remove(i);
            self.keys_saved.retain(|n| n != name);
            self.expanded = None;
            if self.selected >= self.models.len() {
                self.selected = self.models.len().saturating_sub(1);
            } else if self.selected > i {
                self.selected -= 1;
            }
            // Keep the cursor on a model row in display order.
            let rows = self.display_rows();
            if !rows
                .iter()
                .any(|r| matches!(r, DisplayRow::ModelEntry(k) if *k == self.selected))
            {
                if let Some(DisplayRow::ModelEntry(k)) = rows
                    .iter()
                    .find(|r| matches!(r, DisplayRow::ModelEntry(_)))
                {
                    self.selected = *k;
                }
            }
        }
    }

    /// Move cursor up (skipping group headers in Models tab).
    pub fn select_previous(&mut self) {
        match self.active_tab {
            SettingsTab::General => {
                if self.general_selected > 0 {
                    self.general_selected -= 1;
                }
            }
            SettingsTab::Models => {
                let rows = self.display_rows();
                let current_display_idx = rows
                    .iter()
                    .position(|r| matches!(r, DisplayRow::ModelEntry(i) if *i == self.selected));
                if let Some(pos) = current_display_idx {
                    for row in rows[..pos].iter().rev() {
                        if let DisplayRow::ModelEntry(idx) = row {
                            self.selected = *idx;
                            self.expanded = None;
                            // Adjust scroll
                            if self.selected < self.scroll {
                                self.scroll = self.selected;
                            }
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Move cursor down (skipping group headers in Models tab).
    pub fn select_next(&mut self) {
        match self.active_tab {
            SettingsTab::General => {
                if self.general_selected + 1 < GeneralRow::ALL.len() {
                    self.general_selected += 1;
                }
            }
            SettingsTab::Models => {
                let rows = self.display_rows();
                let current_display_idx = rows
                    .iter()
                    .position(|r| matches!(r, DisplayRow::ModelEntry(i) if *i == self.selected));
                if let Some(pos) = current_display_idx {
                    for row in rows[pos + 1..].iter() {
                        if let DisplayRow::ModelEntry(idx) = row {
                            self.selected = *idx;
                            self.expanded = None;
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Cycle tabs right.
    pub fn next_tab(&mut self) {
        self.active_tab = match self.active_tab {
            SettingsTab::Models => SettingsTab::General,
            SettingsTab::General => SettingsTab::Models,
        };
    }

    /// Cycle tabs left (same as right with 2 tabs).
    pub fn prev_tab(&mut self) {
        self.next_tab();
    }

    /// Returns the model entry under the cursor, if any.
    pub fn selected_model(&self) -> Option<&crate::model_registry::ModelEntry> {
        self.models.get(self.selected)
    }

    /// Toggle expansion of the currently selected entry to show `available_models`.
    pub fn toggle_expand(&mut self) {
        if self.expanded == Some(self.selected) {
            self.expanded = None;
        } else {
            self.expanded = Some(self.selected);
        }
    }

    /// Build the display rows: group headers interspersed with model entries.
    /// Groups are ordered by first appearance in `models`.
    pub fn display_rows(&self) -> Vec<DisplayRow> {
        let mut rows = Vec::new();
        let mut seen_groups: Vec<String> = Vec::new();

        for (i, entry) in self.models.iter().enumerate() {
            let group_name = entry.group.clone();
            if !seen_groups.contains(&group_name) {
                let count = self.models.iter().filter(|e| e.group == group_name).count();
                rows.push(DisplayRow::GroupHeader {
                    name: group_name.clone(),
                    count,
                });
                seen_groups.push(group_name);
            }
            rows.push(DisplayRow::ModelEntry(i));

            // When this entry is expanded, list its available_models.
            if self.expanded == Some(i) && !entry.available_models.is_empty() {
                for model in &entry.available_models {
                    rows.push(DisplayRow::ExpandedModel {
                        parent: i,
                        model: model.clone(),
                        is_active: *model == entry.model,
                    });
                }
            }
        }
        rows
    }
}

/// Entry in the file picker
#[derive(Debug, Clone)]
pub struct FileEntry {
    /// Display path (relative to working_dir)
    pub display: String,
    /// Full absolute path
    pub full_path: String,
    /// File size in bytes (for display)
    pub size: Option<u64>,
    /// Whether this is a directory
    pub is_dir: bool,
}

/// State for the file picker overlay (triggered by @)
pub struct FilePickerState {
    /// Current search pattern (text after @)
    pub query: String,
    /// Matching file paths from glob search
    pub matches: Vec<FileEntry>,
    /// Currently selected index
    pub selected: usize,
    /// Scroll offset for long lists
    pub scroll_offset: usize,
    /// Working directory for resolving paths
    pub working_dir: PathBuf,
    /// Cursor position where @ was typed (position after @)
    pub at_position: usize,
}

impl FilePickerState {
    pub fn new(working_dir: String, at_position: usize) -> Self {
        let mut picker = Self {
            query: String::new(),
            matches: Vec::new(),
            selected: 0,
            scroll_offset: 0,
            working_dir: PathBuf::from(working_dir),
            at_position,
        };
        picker.update_matches();
        picker
    }

    pub fn update_matches(&mut self) {
        use glob::Pattern;
        use walkdir::WalkDir;

        let pattern_str = if self.query.is_empty() {
            "**/*".to_string()
        } else {
            format!("**/*{}*", self.query)
        };

        let matcher = match Pattern::new(&pattern_str) {
            Ok(m) => m,
            Err(_) => return,
        };

        // Directories to skip (build artifacts, dependencies, etc.)
        const SKIP_DIRS: &[&str] = &[
            "node_modules", "target", "__pycache__", ".git", ".svn", ".hg",
            "dist", "build", ".next", ".nuxt", ".cache", "vendor", "venv",
            ".venv", "env", ".tox", ".mypy_cache", ".pytest_cache",
            "coverage", ".turbo", ".parcel-cache",
        ];

        let mut matches = Vec::new();
        let max_results = 100;

        let walker = WalkDir::new(&self.working_dir)
            .follow_links(false)
            .into_iter();

        for entry in walker.filter_entry(|e| {
            let name = e.file_name().to_str().unwrap_or("");
            // Skip hidden directories
            if name.starts_with('.') {
                return false;
            }
            // Skip known large directories
            if e.file_type().is_dir() && SKIP_DIRS.contains(&name) {
                return false;
            }
            true
        }) {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };

            let path = entry.path();
            let relative = path
                .strip_prefix(&self.working_dir)
                .unwrap_or(path)
                .to_string_lossy();

            if matcher.matches(&relative) {
                let display = if relative.is_empty() {
                    ".".to_string()
                } else {
                    relative.to_string()
                };

                matches.push(FileEntry {
                    display,
                    full_path: path.display().to_string(),
                    size: entry.metadata().ok().map(|m| m.len()),
                    is_dir: entry.file_type().is_dir(),
                });

                if matches.len() >= max_results {
                    break;
                }
            }
        }

        // Sort: directories first, then by name
        matches.sort_by(|a, b| {
            b.is_dir.cmp(&a.is_dir).then_with(|| a.display.cmp(&b.display))
        });

        self.matches = matches;
        self.selected = 0;
        self.scroll_offset = 0;
    }

    pub fn move_up(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
            if self.selected < self.scroll_offset {
                self.scroll_offset = self.selected;
            }
        }
    }

    pub fn move_down(&mut self) {
        if self.selected + 1 < self.matches.len() {
            self.selected += 1;
            let visible_rows = 15; // matches the overlay height
            if self.selected >= self.scroll_offset + visible_rows {
                self.scroll_offset = self.selected - visible_rows + 1;
            }
        }
    }
}

pub struct AppState {
    pub input: String,
    pub cursor_pos: usize,
    pub history: Vec<String>,
    pub history_idx: Option<usize>,
    pub messages: Vec<ChatMessage>,
    pub status: StatusInfo,
    /// Working directory to display in the status bar.
    pub working_dir: Option<String>,
    /// Git branch of the working directory (short commit id when detached),
    /// shown on the start screen and in the status line.
    pub git_branch: Option<String>,
    /// When the current turn started (set on the first frame that streams),
    /// and the output-token total at that moment, for the working line and
    /// the closing line.
    pub turn_started: Option<Instant>,
    pub turn_tokens_at_start: u32,
    /// Characters streamed this turn (reply and thinking), for an estimate
    /// when the server reports no token usage.
    pub turn_streamed_chars: usize,
    /// When thinking started and when its last text arrived, for
    /// "Thought for Ns".
    pub thinking_started: Option<Instant>,
    pub thinking_last: Option<Instant>,
    /// Seconds the last finished thinking took (at least 1).
    pub thinking_secs: u64,
    pub streaming_text: String,
    /// Tool blocks accumulated during the current streaming turn
    pub streaming_tool_blocks: Vec<ToolBlock>,
    pub thinking_text: String,
    pub is_streaming: bool,
    pub is_thinking: bool,
    /// Flag to request cancellation of the current agent turn
    pub cancel_requested: bool,
    /// Message queued while streaming is active
    pub queued_message: Option<String>,
    /// Pre-built content blocks for the queued message (preserves image blocks)
    pub queued_blocks: Option<Vec<rusty_core::ContentBlock>>,
    pub needs_redraw: bool,
    pub should_quit: bool,
    pub permission_prompt: Option<PermissionPromptState>,
    pub question_prompt: Option<QuestionPromptState>,
    pub session_picker: Option<SessionPickerState>,
    /// Settings overlay state (for /settings)
    pub settings_overlay: Option<SettingsState>,
    /// Tools currently executing — name -> start index in streaming_text
    pub pending_tools: Vec<PendingTool>,
    /// Counter for generating unique tool block IDs
    pub next_tool_id: usize,
    /// Whether we're waiting for clear confirmation
    pub clear_pending: bool,
    /// Whether we're in rename mode (waiting for new name)
    pub is_renaming: bool,
    /// Current session name (if renamed)
    pub session_name: Option<String>,
    /// Auto-suggestion extracted from the last assistant response.
    /// Shown faded when the input buffer is empty; Tab accepts it.
    pub input_suggestion: Option<String>,
    /// Saved thinking text after thinking phase ends
    pub saved_thinking: String,
    /// Number of thinking lines (for collapsed display)
    pub thinking_line_count: usize,
    /// Whether thinking is expanded (full text visible)
    pub thinking_expanded: bool,
    /// Stored pasted content keyed by placeholder ID
    pub pasted_content: BTreeMap<String, PastedContent>,
    /// Counter for generating unique paste IDs
    pub paste_counter: usize,
    /// Pinned todo list text shown at bottom of chat area
    pub pinned_todos: Option<String>,
    /// File picker state for @ file references
    pub file_picker: Option<FilePickerState>,
    /// Sidebar state (file tree, tools, tasks)
    pub sidebar: crate::sidebar::SidebarState,
    /// Timestamp of the last key event, used for paste detection
    last_key_time: Option<Instant>,
    /// Whether we're currently in paste mode (rapid input detected)
    pub paste_mode: bool,
    /// Tool name and arguments of each tool turned down at the prompt this
    /// turn, oldest first. A denied tool never starts, so its row is
    /// labelled from here.
    pub denied_prompt_tools: Vec<DeniedPrompt>,
    /// Absolute line index where the viewport starts (None = auto-scroll to bottom)
    pub scroll_anchor: Option<usize>,
    /// True when user has manually scrolled away from the bottom
    pub is_user_scrolled: bool,
    /// Set by the Enter handler in the Models tab — the TUI main loop
    /// picks this up and sends `TuiCommand::SwitchModel` to the agent task.
    pub model_switch_requested: Option<String>,
    /// Model form popup state (add/edit model).
    pub model_form: Option<ModelFormState>,
    /// Set by the Enter handler in the General tab — the TUI main loop
    /// picks this up and sends `TuiCommand::SetThinkingLevel` to the agent task.
    pub thinking_level_change_requested: Option<Option<rusty_core::ThinkingLevel>>,
    /// Set by the Enter handler in the General tab — the TUI main loop
    /// picks this up and sends `TuiCommand::SetPermissionMode` to the agent task.
    pub permission_mode_change_requested: Option<(rusty_core::PermissionMode, bool)>,
    /// Whether the agent is currently in explicit plan mode.
    pub plan_mode: bool,
    /// The permission mode currently in force, as last reported by the agent or
    /// changed locally (Shift+Tab, /plan, settings).
    pub permission_mode: rusty_core::PermissionMode,
    /// Queue of commands dispatched by key handlers that the main event loop
    /// picks up and sends to the agent task (needed because key handlers
    /// borrow `self` mutably so we can't send directly).
    pub pending_commands: std::collections::VecDeque<TuiCommand>,
    /// Last known viewport (chat area) height in rows, set by the draw loop.
    pub viewport_height: usize,
    /// Slash command queued for execution by the main loop (set by keymap dispatch).
    pub slash_command: Option<String>,
    /// New version available from GitHub, if detected by the background update check.
    pub update_available: Option<String>,
    /// Autocomplete popup state for slash commands.
    pub autocomplete: Option<AutocompleteState>,
    /// When true, the user pressed Ctrl+C once and we are waiting for a second
    /// press to confirm exit. Resets on any other key press.
    pub confirming_exit: bool,
    /// Snapshot of the input buffer taken when the last response completed.
    /// Used to ignore stale follow-up suggestions arriving after the user
    /// has started typing.
    pub input_at_response_complete: String,
    /// Rendered layout cache for finished messages, indexed like `messages`.
    /// Finished messages are immutable once pushed, so their wrapped lines
    /// only need re-rendering when the fingerprint (role, content, tool
    /// blocks, chat width) changes. See `crate::ui::draw_chat`.
    pub chat_render_cache: Vec<Option<crate::ui::CachedMessageLines>>,
    /// Incremental render cache for the streaming tail; see
    /// `crate::ui::render_streaming_tail`. Validated by exact string
    /// prefix against the current `streaming_text`, so a cleared or
    /// replaced tail invalidates it naturally.
    pub streaming_render_cache: crate::ui::StreamingRenderCache,
}

pub struct PendingTool {
    pub name: String,
    pub arguments: String,
    /// Index in streaming_text where this tool's line starts
    pub line_start: usize,
    pub output: Option<String>,
    pub is_error: bool,
}

/// All available slash commands with their descriptions
pub const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/help", "Show available commands"),
    ("/init", "Generate AGENTS.md for the codebase"),
    ("/resume", "Resume a saved session"),
    ("/sessions", "List saved sessions"),
    ("/compact", "Force conversation compaction"),
    ("/clear", "Clear current conversation"),
    ("/copy", "Copy last assistant response"),
    ("/model", "Show current model"),
    ("/rename", "Rename current session"),
    ("/permissions", "Manage tool permissions"),
    ("/settings", "Open settings overlay"),
    ("/version", "Show version and check for updates"),
    ("/plan", "Switch to plan mode: investigate read-only, then approve a plan"),
    ("/test", "Test connection to current model"),
    ("/quit", "Exit"),
];

/// State for the slash command autocomplete popup.
#[derive(Debug, Clone)]
pub struct AutocompleteState {
    /// Matching commands (command string, description)
    pub matches: Vec<(String, String)>,
    /// Currently selected index in the matches list
    pub selected: usize,
}

impl AutocompleteState {
    /// Compute matches for the given input text. Returns None if input does not start
    /// with `/` or there are no matching commands.
    pub fn compute(input: &str) -> Option<Self> {
        if !input.starts_with('/') {
            return None;
        }
        let partial = input.trim().to_lowercase();
        let matches: Vec<(String, String)> = SLASH_COMMANDS
            .iter()
            .filter(|(cmd, _)| cmd.starts_with(&partial))
            .map(|(cmd, desc)| (cmd.to_string(), desc.to_string()))
            .collect();

        if matches.is_empty() {
            None
        } else {
            Some(Self { matches, selected: 0 })
        }
    }

    /// Get the currently selected command text.
    pub fn selected_command(&self) -> &str {
        &self.matches[self.selected].0
    }
}

impl AppState {
    /// If the slash-command menu is open, replace the input with the highlighted
    /// command and close the menu. Called before submitting on Enter, so Enter
    /// runs what is highlighted rather than the partial text typed so far.
    /// Input that already names a command exactly is kept as typed.
    pub fn accept_autocomplete(&mut self) {
        if let Some(ac) = self.autocomplete.take() {
            let typed = self.input.trim();
            let exact = ac.matches.iter().any(|(cmd, _)| *cmd == typed);
            if !ac.matches.is_empty() && !exact {
                self.input = ac.selected_command().to_string();
                self.cursor_pos = self.input.len();
            }
            self.needs_redraw = true;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Success,
    Error,
}

#[derive(Debug, Clone)]
pub struct ToolBlock {
    pub id: usize,
    pub name: String,
    pub display_label: String,
    pub status: ToolStatus,
    pub summary: String,
    pub full_output: String,
    pub is_expanded: bool,
    /// Set only when the user turned this tool down at the permission prompt:
    /// what they said to do instead (empty for a plain no). Decided from the
    /// prompt, never from the tool's output, which a command could forge.
    pub user_denial: Option<String>,
}

/// Layout mode based on terminal width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMode {
    /// >=120 cols: sidebar + chat
    Full,
    /// 80-119 cols: tab bar + chat
    TabBar,
    /// 60-79 cols: chat only
    Compact,
    /// <60 cols: chat only, minimal status
    Minimal,
}

impl LayoutMode {
    pub fn from_width(width: u16) -> Self {
        if width >= 120 {
            Self::Full
        } else if width >= 80 {
            Self::TabBar
        } else if width >= 60 {
            Self::Compact
        } else {
            Self::Minimal
        }
    }
}

pub struct ChatMessage {
    pub role: MessageRole,
    pub content: String,
    pub tool_blocks: Vec<ToolBlock>,
    /// Closing line under a finished answer ("Done in 9s · 3 tools · …").
    pub footer: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageRole {
    User,
    Assistant,
    /// A note from Rusty itself (mode changes, "session saved", help text).
    System,
    /// Something that went wrong: a failed request, a file that couldn't load.
    Error,
}

#[derive(Default)]
pub struct StatusInfo {
    pub model: String,
    pub context_window: u32,
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub cached_input_tokens: u32,
    pub current_context_tokens: u32,
    pub is_processing: bool,
    pub thinking_level: Option<rusty_core::ThinkingLevel>,
}


impl Default for AppState {
    fn default() -> Self {
        Self {
            input: String::new(),
            cursor_pos: 0,
            history: Vec::new(),
            history_idx: None,
            messages: Vec::new(),
            status: StatusInfo::default(),
            streaming_text: String::new(),
            streaming_tool_blocks: Vec::new(),
            thinking_text: String::new(),
            is_streaming: false,
            is_thinking: false,
            cancel_requested: false,
            queued_message: None,
            queued_blocks: None,
            needs_redraw: true,
            should_quit: false,
            permission_prompt: None,
            question_prompt: None,
            session_picker: None,
            settings_overlay: None,
            pending_tools: Vec::new(),
            next_tool_id: 0,
            clear_pending: false,
            is_renaming: false,
            session_name: None,
            input_suggestion: None,
            saved_thinking: String::new(),
            thinking_line_count: 0,
            thinking_expanded: false,
            pasted_content: BTreeMap::new(),
            paste_counter: 0,
            pinned_todos: None,
            working_dir: None,
            git_branch: None,
            turn_started: None,
            turn_tokens_at_start: 0,
            turn_streamed_chars: 0,
            thinking_started: None,
            thinking_last: None,
            thinking_secs: 0,
            file_picker: None,
            sidebar: crate::sidebar::SidebarState::default(),
            last_key_time: None,
            paste_mode: false,
            denied_prompt_tools: Vec::new(),
            scroll_anchor: None,
            is_user_scrolled: false,
            model_switch_requested: None,
            model_form: None,
            thinking_level_change_requested: None,
            permission_mode_change_requested: None,
            plan_mode: false,
            permission_mode: rusty_core::PermissionMode::Default,
            pending_commands: std::collections::VecDeque::new(),
            viewport_height: 20,
            slash_command: None,
            update_available: None,
            autocomplete: None,
            confirming_exit: false,
            input_at_response_complete: String::new(),
            chat_render_cache: Vec::new(),
            streaming_render_cache: crate::ui::StreamingRenderCache::default(),
        }
    }
}

impl AppState {
    /// Switch permission mode: update the displayed mode at once and ask the
    /// agent task to apply it.
    pub fn request_permission_mode(&mut self, mode: rusty_core::PermissionMode) {
        self.permission_mode = mode;
        self.plan_mode = mode == rusty_core::PermissionMode::Plan;
        self.permission_mode_change_requested = Some((mode, true));
        self.push_system(&format!("Mode: {}", permission_mode_label(mode)));
        self.needs_redraw = true;
    }

    /// Whether a key arriving now would be part of a paste burst. Callers that
    /// check before `handle_key` must use this: `paste_mode` still reflects the
    /// previous key, so a deliberate Enter after a burst would be swallowed.
    pub fn key_now_is_paste_burst(&self) -> bool {
        self.last_key_time
            .map(|prev| prev.elapsed().as_nanos() < PASTE_DETECT_THRESHOLD_NS)
            .unwrap_or(false)
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        // Track timing for paste detection.
        // If events arrive faster than PASTE_DETECT_THRESHOLD_NS, we're in a paste.
        let now = Instant::now();
        if let Some(prev) = self.last_key_time {
            let elapsed_ns = now.duration_since(prev).as_nanos();
            if elapsed_ns < PASTE_DETECT_THRESHOLD_NS {
                self.paste_mode = true;
            } else {
                // Gap too large — normal typing or new interaction
                self.paste_mode = false;
            }
        }
        self.last_key_time = Some(now);

        // If session picker is active, handle it exclusively
        if let Some(ref mut picker) = self.session_picker {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    picker.move_up();
                    self.needs_redraw = true;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    picker.move_down();
                    self.needs_redraw = true;
                }
                KeyCode::Enter => {
                    // Selection is handled in the main loop (needs access to sessions data)
                    self.needs_redraw = true;
                }
                KeyCode::Esc => {
                    self.session_picker = None;
                    self.needs_redraw = true;
                }
                _ => {}
            }
            return;
        }

        // If file picker is active, handle it exclusively
        if let Some(ref mut picker) = self.file_picker {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    picker.move_up();
                    self.needs_redraw = true;
                    return;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    picker.move_down();
                    self.needs_redraw = true;
                    return;
                }
                KeyCode::Enter | KeyCode::Tab => {
                    // Extract what we need to avoid borrow checker issues
                    let selected_entry = picker.matches.get(picker.selected).cloned();
                    let at_pos = picker.at_position;
                    if let Some(entry) = selected_entry {
                        // Replace @query with @selected_path in input
                        if at_pos <= self.input.len() {
                            let replace_end = self.cursor_pos;
                            if at_pos <= replace_end {
                                let reference = entry.display.clone();
                                self.input.replace_range(at_pos..replace_end, &reference);
                                self.cursor_pos = at_pos + reference.len();
                            }
                        }
                    }
                    self.file_picker = None;
                    self.needs_redraw = true;
                    return;
                }
                KeyCode::Esc => {
                    self.file_picker = None;
                    self.needs_redraw = true;
                    return;
                }
                KeyCode::Char(c) => {
                    picker.query.push(c);
                    picker.update_matches();
                    self.needs_redraw = true;
                    return;
                }
                KeyCode::Backspace => {
                    picker.query.pop();
                    if picker.query.is_empty() && picker.at_position == self.cursor_pos {
                        // Backspaced all query text, close picker
                        self.file_picker = None;
                    } else {
                        picker.update_matches();
                    }
                    self.needs_redraw = true;
                    return;
                }
                _ => {}
            }
        }

        // If permission prompt is active, handle it exclusively
        let in_paste = self.paste_mode;
        if let Some(ref mut prompt) = self.permission_prompt {
            // Typing what Rusty should do instead. Nothing here can approve, so
            // the arm delay doesn't apply; Enter sends the denial.
            if let Some(text) = prompt.feedback.as_mut() {
                let cur = prompt.feedback_cursor.min(text.len());
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let mut submit = false;
                match key.code {
                    // A line break inside a paste burst is part of the text.
                    KeyCode::Enter if in_paste => prompt.insert_feedback(" "),
                    KeyCode::Enter => submit = true,
                    KeyCode::Esc => {
                        prompt.feedback = None;
                        prompt.feedback_cursor = 0;
                    }
                    KeyCode::Char('u') if ctrl => {
                        text.clear();
                        prompt.feedback_cursor = 0;
                    }
                    KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                        prompt.insert_feedback(c.encode_utf8(&mut [0; 4]));
                    }
                    KeyCode::Backspace => {
                        if let Some((i, _)) = text[..cur].char_indices().next_back() {
                            text.replace_range(i..cur, "");
                            prompt.feedback_cursor = i;
                        }
                    }
                    KeyCode::Delete => {
                        if let Some(c) = text[cur..].chars().next() {
                            text.replace_range(cur..cur + c.len_utf8(), "");
                        }
                    }
                    KeyCode::Left => {
                        prompt.feedback_cursor =
                            text[..cur].char_indices().next_back().map_or(0, |(i, _)| i);
                    }
                    KeyCode::Right => {
                        prompt.feedback_cursor =
                            text[cur..].chars().next().map_or(cur, |c| cur + c.len_utf8());
                    }
                    KeyCode::Home => prompt.feedback_cursor = 0,
                    KeyCode::End => prompt.feedback_cursor = text.len(),
                    _ => {}
                }
                if submit {
                    let instead = prompt.feedback.clone().unwrap_or_default();
                    let decision = feedback_denial(&instead);
                    self.denied_prompt_tools.push(DeniedPrompt::new(&prompt.request, &decision, &instead));
                    if let Some(respond) = prompt.respond.take() {
                        let _ = respond.send(decision);
                    }
                    self.permission_prompt = None;
                }
                self.needs_redraw = true;
                return;
            }
            // Keys that can approve are ignored until the prompt has been visible
            // for a moment and while keys arrive as a paste burst. Denying and
            // scrolling always work.
            let armed = prompt.is_armed(now) && !in_paste;
            let approving = matches!(
                key.code,
                KeyCode::Enter
                    | KeyCode::Char('1'..='9')
                    | KeyCode::Char('y' | 'Y' | 'a' | 'A' | 'd' | 'D')
            );
            if approving && !armed {
                self.needs_redraw = true;
                return;
            }
            let count = prompt.options.len();
            let has = |c: PromptChoice| prompt.options.iter().any(|(o, _)| *o == c);
            let choice = match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    prompt.selected = (prompt.selected + count - 1) % count;
                    None
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                    prompt.selected = (prompt.selected + 1) % count;
                    None
                }
                KeyCode::PageUp => {
                    prompt.preview_scroll = prompt.preview_scroll.saturating_sub(5);
                    None
                }
                KeyCode::PageDown => {
                    prompt.preview_scroll =
                        (prompt.preview_scroll + 5).min(prompt.preview_max_scroll.get());
                    None
                }
                KeyCode::Enter => Some(prompt.options[prompt.selected].0),
                KeyCode::Char(c @ '1'..='9') => {
                    let i = c as usize - '1' as usize;
                    prompt.options.get(i).map(|(o, _)| *o)
                }
                KeyCode::Char('y') | KeyCode::Char('Y') => Some(PromptChoice::Once),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => Some(PromptChoice::Deny),
                KeyCode::Char('a') | KeyCode::Char('A') if has(PromptChoice::Session) => {
                    Some(PromptChoice::Session)
                }
                KeyCode::Char('d') | KeyCode::Char('D') if has(PromptChoice::Always) => {
                    Some(PromptChoice::Always)
                }
                _ => None, // Ignore other keys during prompt
            };
            let by_pick = matches!(key.code, KeyCode::Enter | KeyCode::Char('1'..='9'));
            if choice == Some(PromptChoice::Deny) && by_pick {
                prompt.feedback = Some(String::new());
                prompt.feedback_cursor = 0;
                prompt.selected = prompt.options.len() - 1;
                self.needs_redraw = true;
                return;
            }
            if let Some(choice) = choice {
                let decision = match choice {
                    PromptChoice::Once => PermissionDecision::AllowOnce,
                    PromptChoice::Session => PermissionDecision::AllowSession,
                    PromptChoice::Always => PermissionDecision::AllowAlways,
                    PromptChoice::Deny => PermissionDecision::Deny(if key.code == KeyCode::Esc {
                        "User cancelled".into()
                    } else {
                        "User denied".into()
                    }),
                };
                if choice == PromptChoice::Deny {
                    self.denied_prompt_tools.push(DeniedPrompt::new(&prompt.request, &decision, ""));
                }
                if let Some(respond) = prompt.respond.take() {
                    let _ = respond.send(decision);
                }
                self.permission_prompt = None;
            }
            self.needs_redraw = true;
            return;
        }

        // If question prompt is active, handle text input
        if let Some(ref mut prompt) = self.question_prompt {
            match key.code {
                KeyCode::Enter => {
                    let answer = self.input.trim().to_string();
                    let answer = if answer.is_empty() { "User skipped.".to_string() } else { answer };
                    if let Some(respond) = prompt.respond.take() {
                        let _ = respond.send(answer);
                    }
                    self.question_prompt = None;
                    self.input.clear();
                    self.cursor_pos = 0;
                    self.needs_redraw = true;
                }
                KeyCode::Esc => {
                    if let Some(respond) = prompt.respond.take() {
                        let _ = respond.send("User cancelled.".to_string());
                    }
                    self.question_prompt = None;
                    self.input.clear();
                    self.cursor_pos = 0;
                    self.needs_redraw = true;
                }
                KeyCode::Char(c) => {
                    self.input.insert(self.cursor_pos, c);
                    self.cursor_pos += 1;
                    self.needs_redraw = true;
                }
                KeyCode::Backspace => {
                    if self.cursor_pos > 0 {
                        self.cursor_pos -= 1;
                        self.input.remove(self.cursor_pos);
                        self.needs_redraw = true;
                    }
                }
                KeyCode::Left => {
                    if self.cursor_pos > 0 {
                        self.cursor_pos -= 1;
                        self.needs_redraw = true;
                    }
                }
                KeyCode::Right => {
                    if self.cursor_pos < self.input.len() {
                        self.cursor_pos += 1;
                        self.needs_redraw = true;
                    }
                }
                _ => {}
            }
            return;
        }

        // If clear confirmation is pending, handle y/n
        if self.clear_pending {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.clear_pending = false;
                    self.messages.clear();
                    self.streaming_text.clear();
                    self.streaming_tool_blocks.clear();
                    self.thinking_text.clear();
                    self.saved_thinking.clear();
                    self.thinking_line_count = 0;
                    self.thinking_expanded = false;
                    self.status = StatusInfo::default();
                    self.needs_redraw = true;
                    // Signal clear to main loop via special marker
                    self.messages.push(ChatMessage {
                        role: MessageRole::System,
                        content: "__CLEAR__".to_string(),
                        tool_blocks: vec![],
                        footer: None,
                    });
                }
                _ => {
                    self.clear_pending = false;
                    self.needs_redraw = true;
                }
            }
            return;
        }

        // If model form is active, handle it exclusively. It sits on top of
        // /settings: closing it (esc, or enter to save) goes back there.
        if let Some(ref mut form) = self.model_form {
            let field = form.field();
            let i = form.current_field;
            match key.code {
                KeyCode::Esc => {
                    self.model_form = None;
                }
                KeyCode::Tab | KeyCode::Down => {
                    form.current_field = (i + 1) % FORM_FIELDS;
                    form.error = None;
                }
                KeyCode::BackTab | KeyCode::Up => {
                    form.current_field = (i + FORM_FIELDS - 1) % FORM_FIELDS;
                    form.error = None;
                }
                KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
                    if field == ModelFormField::Provider =>
                {
                    let p = rusty_core::ProviderType::from_display(form.get(field)).cycle();
                    form.set(field, &p.to_string());
                    form.error = None;
                }
                KeyCode::Char(_) if field == ModelFormField::Provider => {}
                KeyCode::Left => {
                    let buf = &form.field_buffers[i];
                    let cur = form.field_cursors[i].min(buf.len());
                    form.field_cursors[i] = buf[..cur].char_indices().next_back().map_or(0, |(p, _)| p);
                }
                KeyCode::Right => {
                    let buf = &form.field_buffers[i];
                    let cur = form.field_cursors[i].min(buf.len());
                    form.field_cursors[i] = buf[cur..].chars().next().map_or(cur, |c| cur + c.len_utf8());
                }
                KeyCode::Home => form.field_cursors[i] = 0,
                KeyCode::End => form.field_cursors[i] = form.field_buffers[i].len(),
                KeyCode::Enter => match form.build_entry() {
                    Ok(entry) => {
                        let api_key = form.get(ModelFormField::ApiKey).to_string();
                        let old_name = match &form.mode {
                            ModelFormMode::Edit(name) => Some(name.clone()),
                            ModelFormMode::Add => None,
                        };
                        let duplicate = self.settings_overlay.as_ref().is_some_and(|s| {
                            s.models.iter().any(|m| {
                                m.name == entry.name && Some(&m.name) != old_name.as_ref()
                            })
                        });
                        if duplicate {
                            form.error = Some(format!("There's already an entry called {}", entry.name));
                        } else if let Some(host) = form.key_moves_to(&entry) {
                            // The saved key would go to a different server: ask first.
                            form.error = Some(format!(
                                "The saved key would now be sent to {host} · enter again to allow, or type a new key"
                            ));
                            form.key_host_ok = Some(host);
                            form.current_field = ModelFormField::ApiKey.index();
                        } else {
                            self.model_form = None;
                            if let Some(settings) = self.settings_overlay.as_mut() {
                                settings.apply_saved(old_name.as_deref(), &entry, !api_key.is_empty());
                            }
                            let name = entry.name.clone();
                            self.pending_commands.push_back(match old_name {
                                Some(old) => TuiCommand::UpdateModel(old, entry),
                                None => TuiCommand::AddModel(entry),
                            });
                            if !api_key.is_empty() {
                                self.pending_commands.push_back(TuiCommand::SetModelApiKey(name, api_key));
                            }
                        }
                    }
                    Err((bad, e)) => {
                        form.current_field = bad.index();
                        form.error = Some(e);
                    }
                },
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    form.set(field, "");
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    let cur = form.field_cursors[i].min(form.field_buffers[i].len());
                    form.field_buffers[i].insert(cur, c);
                    form.field_cursors[i] = cur + c.len_utf8();
                    form.error = None;
                }
                KeyCode::Backspace => {
                    let buf = &mut form.field_buffers[i];
                    let cur = form.field_cursors[i].min(buf.len());
                    if let Some((p, _)) = buf[..cur].char_indices().next_back() {
                        buf.replace_range(p..cur, "");
                        form.field_cursors[i] = p;
                        form.error = None;
                    }
                }
                KeyCode::Delete => {
                    let buf = &mut form.field_buffers[i];
                    let cur = form.field_cursors[i].min(buf.len());
                    if let Some(c) = buf[cur..].chars().next() {
                        buf.replace_range(cur..cur + c.len_utf8(), "");
                    }
                }
                _ => {}
            }
            self.needs_redraw = true;
            return;
        }

        // If settings overlay is active, handle it exclusively
        if let Some(ref mut settings) = self.settings_overlay {
            // Any key clears a notice; a pending delete takes y, anything else keeps it.
            settings.notice = None;
            if let Some(name) = settings.confirm_delete.take() {
                if matches!(key.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                    settings.remove(&name);
                    settings.notice = Some(format!("Deleted {name}"));
                    self.pending_commands.push_back(TuiCommand::DeleteModel(name));
                }
                self.needs_redraw = true;
                return;
            }
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    settings.select_previous();
                    self.needs_redraw = true;
                    return;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    settings.select_next();
                    self.needs_redraw = true;
                    return;
                }
                KeyCode::Tab => {
                    settings.next_tab();
                    self.needs_redraw = true;
                    return;
                }
                KeyCode::BackTab => {
                    settings.prev_tab();
                    self.needs_redraw = true;
                    return;
                }
                KeyCode::Enter => {
                    match settings.active_tab {
                        SettingsTab::Models => {
                            // Signal the main loop to switch to the selected model.
                            if let Some(entry) = settings.selected_model() {
                                self.model_switch_requested = Some(entry.name.clone());
                            }
                            self.settings_overlay = None; // Close settings
                            self.needs_redraw = true;
                        }
                        SettingsTab::General => {
                            match GeneralRow::ALL.get(settings.general_selected) {
                                Some(GeneralRow::ThinkingLevel) => {
                                    let next = crate::model_registry::next_thinking_level(settings.general_thinking_level);
                                    settings.general_thinking_level = next;
                                    self.thinking_level_change_requested = Some(next);
                                    self.needs_redraw = true;
                                }
                                Some(GeneralRow::PermissionMode) => {
                                    let next = next_permission_mode(settings.general_permission_mode);
                                    settings.general_permission_mode = next;
                                    self.permission_mode = next;
                                    self.plan_mode = next == rusty_core::PermissionMode::Plan;
                                    self.permission_mode_change_requested = Some((next, false));
                                    self.needs_redraw = true;
                                }
                                None => {}
                            }
                        }
                    }
                    return;
                }
                KeyCode::Char(' ') => {
                    // Space toggles expansion of available_models
                    if settings.active_tab == SettingsTab::Models {
                        settings.toggle_expand();
                        self.needs_redraw = true;
                    }
                    return;
                }
                KeyCode::Char('a') => {
                    // Add a model; the form opens over the list and returns to it.
                    if settings.active_tab == SettingsTab::Models {
                        self.model_form = Some(ModelFormState::new_add());
                        self.needs_redraw = true;
                    }
                    return;
                }
                KeyCode::Char('e') => {
                    if settings.active_tab == SettingsTab::Models {
                        if let Some(entry) = settings.selected_model() {
                            let key_saved = settings.keys_saved.contains(&entry.name);
                            self.model_form = Some(ModelFormState::new_edit(entry, key_saved));
                            self.needs_redraw = true;
                        }
                    }
                    return;
                }
                KeyCode::Char('d') => {
                    // Deleting asks first; the model in use can't be deleted.
                    if settings.active_tab == SettingsTab::Models {
                        if let Some(name) = settings.selected_model().map(|e| e.name.clone()) {
                            if settings.active_model_name == name {
                                settings.notice =
                                    Some(format!("{name} is in use · switch to another model first"));
                            } else {
                                settings.confirm_delete = Some(name);
                            }
                        }
                        self.needs_redraw = true;
                    }
                    return;
                }
                KeyCode::Esc => {
                    self.settings_overlay = None;
                    self.needs_redraw = true;
                    return;
                }
                _ => {} // Fall through for other keys
            }
            return;
        }

        // If rename mode is active, handle text input for new name
        if self.is_renaming {
            match key.code {
                KeyCode::Enter => {
                    let name = self.input.trim().to_string();
                    if !name.is_empty() {
                        self.session_name = Some(name.clone());
                        self.messages.push(ChatMessage {
                            role: MessageRole::System,
                            content: format!("Session renamed to: {name}"),
                            tool_blocks: vec![],
                            footer: None,
                        });
                        self.messages.push(ChatMessage {
                            role: MessageRole::System,
                            content: format!("__RENAME__{name}"),
                            tool_blocks: vec![],
                            footer: None,
                        });
                    }
                    self.input.clear();
                    self.cursor_pos = 0;
                    self.is_renaming = false;
                    self.needs_redraw = true;
                }
                KeyCode::Esc => {
                    self.input.clear();
                    self.cursor_pos = 0;
                    self.is_renaming = false;
                    self.needs_redraw = true;
                }
                KeyCode::Char(c) => {
                    self.input_suggestion = None;
                    self.input.insert(self.cursor_pos, c);
                    self.cursor_pos += c.len_utf8();
                    self.needs_redraw = true;
                }
                KeyCode::Backspace
                    if self.cursor_pos > 0 => {
                        let prev = self.input[..self.cursor_pos]
                            .char_indices()
                            .last()
                            .map(|(i, _)| i)
                            .unwrap_or(0);
                        self.input.drain(prev..self.cursor_pos);
                        self.cursor_pos = prev;
                        self.needs_redraw = true;
                    }
                _ => {}
            }
            return;
        }

        match key.code {
            // Autocomplete popup navigation
            KeyCode::Up if self.autocomplete.is_some() => {
                let ac = self.autocomplete.as_mut().unwrap();
                ac.selected = ac.selected.saturating_sub(1);
                self.needs_redraw = true;
                return;
            }
            KeyCode::Down if self.autocomplete.is_some() => {
                let ac = self.autocomplete.as_mut().unwrap();
                if ac.selected + 1 < ac.matches.len() {
                    ac.selected += 1;
                }
                self.needs_redraw = true;
                return;
            }
            KeyCode::Tab if self.autocomplete.is_some() => {
                let cmd = self.autocomplete.as_ref().unwrap().selected_command().to_string();
                self.input = cmd;
                self.cursor_pos = self.input.len();
                self.autocomplete = None;
                self.needs_redraw = true;
                return;
            }
            KeyCode::Enter if self.autocomplete.is_some() => {
                let cmd = self.autocomplete.as_ref().unwrap().selected_command().to_string();
                self.input = cmd;
                self.cursor_pos = self.input.len();
                self.autocomplete = None;
                self.needs_redraw = true;
                // Fall through to submit the command
            }
            KeyCode::Esc if self.autocomplete.is_some() => {
                self.autocomplete = None;
                self.needs_redraw = true;
                return;
            }
            // Shift+Tab cycles the permission mode (no popup or overlay is open here).
            KeyCode::BackTab => {
                if self.is_streaming {
                    self.push_system("Wait for the current response to finish before changing mode.");
                    self.needs_redraw = true;
                } else {
                    let next = cycle_permission_mode(self.permission_mode);
                    self.request_permission_mode(next);
                }
                return;
            }
            // Sidebar navigation when visible
            KeyCode::Up | KeyCode::Char('k')
                if self.sidebar.visible && !self.is_streaming && self.input.is_empty() => {
                    self.sidebar.nav_up();
                    self.needs_redraw = true;
                    return;
                }
            KeyCode::Down | KeyCode::Char('j')
                if self.sidebar.visible && !self.is_streaming && self.input.is_empty() => {
                    self.sidebar.nav_down();
                    self.needs_redraw = true;
                    return;
                }
            KeyCode::Tab if self.sidebar.visible && self.input.is_empty() => {
                self.sidebar.cycle_panel();
                self.needs_redraw = true;
                return;
            }
            _ => {}
        }
        // Dismiss autocomplete on any other key if it's active (e.g. typing continues)
        // but only for non-character keys that we haven't handled above.
        // Character input will update autocomplete below.

        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if self.confirming_exit {
                    self.should_quit = true;
                } else {
                    self.confirming_exit = true;
                    self.push_system("Press Ctrl+C again to exit.");
                    self.needs_redraw = true;
                }
            }
            KeyCode::Char('v') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                // Paste from clipboard (allowed even while streaming)
                self.confirming_exit = false;
                self.paste_from_clipboard();
            }
            KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL)
                // Toggle thinking expand/collapse
                && (self.thinking_line_count > 0 || self.is_thinking) => {
                    self.confirming_exit = false;
                    self.thinking_expanded = !self.thinking_expanded;
                    self.needs_redraw = true;
                }
            // Expand or collapse all tool output. ctrl+t works in every
            // terminal; ctrl+shift+e is kept for terminals that report it.
            KeyCode::Char('t') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.confirming_exit = false;
                self.toggle_all_tool_blocks();
                self.needs_redraw = true;
            }
            KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL)
                && key.modifiers.contains(KeyModifiers::SHIFT) => {
                    self.confirming_exit = false;
                    self.toggle_all_tool_blocks();
                    self.needs_redraw = true;
                }
            KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                // Toggle nearest tool block expand/collapse
                self.confirming_exit = false;
                self.toggle_nearest_tool_block();
                self.needs_redraw = true;
            }
            KeyCode::Char('b') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                // Toggle sidebar visibility
                self.confirming_exit = false;
                self.sidebar.toggle();
                self.needs_redraw = true;
            }
            KeyCode::Char(']') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                // Cycle sidebar focus: Files -> Tools -> Tasks -> Chat
                self.confirming_exit = false;
                if self.sidebar.visible {
                    self.sidebar.cycle_panel();
                }
                self.needs_redraw = true;
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL)
                && self.input.is_empty() => {
                    self.should_quit = true;
                }
            KeyCode::Esc if self.is_streaming => {
                // Request cancellation — the TUI main loop will send TuiCommand::Cancel
                self.confirming_exit = false;
                self.cancel_requested = true;
                self.needs_redraw = true;
            }
            KeyCode::PageUp => {
                self.confirming_exit = false;
                self.scroll_up(15);
            }
            KeyCode::PageDown => {
                self.confirming_exit = false;
                self.scroll_down(15);
            }
            KeyCode::Up if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.confirming_exit = false;
                self.scroll_up(1);
            }
            KeyCode::Down if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.confirming_exit = false;
                self.scroll_down(1);
            }
            // macOS-friendly line scrolling (Ctrl+Up/Down is Mission Control).
            KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.confirming_exit = false;
                self.scroll_up(1);
            }
            KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.confirming_exit = false;
                self.scroll_down(1);
            }
            KeyCode::Home if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.confirming_exit = false;
                self.scroll_top();
            }
            KeyCode::End if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.confirming_exit = false;
                self.scroll_to_bottom();
            }
            KeyCode::Char('@') if !self.is_streaming => {
                self.confirming_exit = false;
                // Insert the @ character
                self.input.insert(self.cursor_pos, '@');
                self.cursor_pos += 1;
                
                // Open file picker
                let working_dir = self.working_dir.clone().unwrap_or_else(|| {
                    std::env::current_dir()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|_| ".".to_string())
                });
                self.file_picker = Some(FilePickerState::new(
                    working_dir,
                    self.cursor_pos,
                ));
                self.needs_redraw = true;
            }
            KeyCode::Char(c) => {
                self.confirming_exit = false;
                self.input_suggestion = None;
                self.input.insert(self.cursor_pos, c);
                self.cursor_pos += c.len_utf8();
                self.autocomplete = AutocompleteState::compute(&self.input);
                self.needs_redraw = true;
            }
            KeyCode::Backspace if self.cursor_pos > 0 => {
                self.confirming_exit = false;
                let prev = self.input[..self.cursor_pos]
                    .char_indices()
                    .last()
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                self.input.drain(prev..self.cursor_pos);
                self.cursor_pos = prev;
                self.autocomplete = AutocompleteState::compute(&self.input);
                self.needs_redraw = true;
            }
            KeyCode::Delete if self.cursor_pos < self.input.len() => {
                self.confirming_exit = false;
                let next = self.input[self.cursor_pos..]
                    .char_indices()
                    .nth(1)
                    .map(|(i, _)| self.cursor_pos + i)
                    .unwrap_or(self.input.len());
                self.input.drain(self.cursor_pos..next);
                self.autocomplete = AutocompleteState::compute(&self.input);
                self.needs_redraw = true;
            }
            KeyCode::Left if self.cursor_pos > 0 => {
                self.confirming_exit = false;
                self.cursor_pos = self.input[..self.cursor_pos]
                    .char_indices()
                    .last()
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                self.needs_redraw = true;
            }
            KeyCode::Right if self.cursor_pos < self.input.len() => {
                self.confirming_exit = false;
                self.cursor_pos = self.input[self.cursor_pos..]
                    .char_indices()
                    .nth(1)
                    .map(|(i, _)| self.cursor_pos + i)
                    .unwrap_or(self.input.len());
                self.needs_redraw = true;
            }
            KeyCode::Home => {
                self.confirming_exit = false;
                self.cursor_pos = 0;
                self.needs_redraw = true;
            }
            KeyCode::End => {
                self.confirming_exit = false;
                self.cursor_pos = self.input.len();
                self.needs_redraw = true;
            }
            KeyCode::Up if !self.is_streaming
                && !self.history.is_empty() => {
                    self.confirming_exit = false;
                    let idx = match self.history_idx {
                        Some(i) => i.saturating_add(1),
                        None => 0,
                    };
                    if idx < self.history.len() {
                        self.history_idx = Some(idx);
                        let hist_idx = self.history.len() - 1 - idx;
                        self.input = self.history[hist_idx].clone();
                        self.cursor_pos = self.input.len();
                        self.needs_redraw = true;
                    }
                }
            KeyCode::Down if !self.is_streaming => {
                self.confirming_exit = false;
                match self.history_idx {
                    Some(0) => {
                        self.history_idx = None;
                        self.input.clear();
                        self.cursor_pos = 0;
                        self.needs_redraw = true;
                    }
                    Some(i) => {
                        let new_idx = i - 1;
                        self.history_idx = Some(new_idx);
                        let hist_idx = self.history.len() - 1 - new_idx;
                        self.input = self.history[hist_idx].clone();
                        self.cursor_pos = self.input.len();
                        self.needs_redraw = true;
                    }
                    None => {}
                }
            }
            KeyCode::Tab if !self.is_streaming
                // Accept the follow-up suggestion when input is empty.
                && self.input.is_empty()
                && self.input_suggestion.is_some() => {
                    self.confirming_exit = false;
                    if let Some(suggestion) = self.input_suggestion.take() {
                        self.input = suggestion;
                        self.cursor_pos = self.input.len();
                        self.needs_redraw = true;
                    }
                }
            KeyCode::Tab if !self.is_streaming
                // Tab-complete slash commands only when input is a bare command prefix (no spaces)
                && self.input.starts_with('/')
                && !self.input.contains(' ') => {
                    self.confirming_exit = false;
                    if self.autocomplete.is_none() {
                        self.autocomplete = AutocompleteState::compute(&self.input);
                    }
                    if let Some(ref ac) = self.autocomplete {
                        if !ac.matches.is_empty() {
                            let cmd = ac.matches[ac.selected].0.clone();
                            self.input = cmd;
                            self.cursor_pos = self.input.len();
                            self.autocomplete = None;
                            self.needs_redraw = true;
                        }
                    }
                }
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::CONTROL) && !self.is_streaming => {
                // Ctrl+Enter inserts a newline instead of submitting
                self.confirming_exit = false;
                self.input.insert(self.cursor_pos, '\n');
                self.cursor_pos += 1;
                self.needs_redraw = true;
            }
            KeyCode::Enter if self.paste_mode => {
                // In paste mode, insert newline instead of submitting
                self.confirming_exit = false;
                self.input.insert(self.cursor_pos, '\n');
                self.cursor_pos += 1;
                self.paste_mode = false;
                self.needs_redraw = true;
            }
            _ => {}
        }
    }



    /// Scroll up by `n` lines (toward older messages).
    pub fn scroll_up(&mut self, n: usize) {
        let anchor = self.scroll_anchor.unwrap_or(self.viewport_height);
        self.scroll_anchor = Some(anchor.saturating_add(n));
        self.is_user_scrolled = true;
        self.needs_redraw = true;
    }

    /// Scroll down by `n` lines (toward newer messages).
    pub fn scroll_down(&mut self, n: usize) {
        if let Some(anchor) = self.scroll_anchor {
            let new_anchor = anchor.saturating_sub(n);
            if new_anchor == 0 {
                // Returned to bottom — resume auto-scroll
                self.scroll_anchor = None;
                self.is_user_scrolled = false;
            } else {
                self.scroll_anchor = Some(new_anchor);
            }
        }
        self.needs_redraw = true;
    }

    /// Jump to the bottom (most recent content). Resumes auto-scroll.
    pub fn scroll_to_bottom(&mut self) {
        self.scroll_anchor = None;
        self.is_user_scrolled = false;
        self.needs_redraw = true;
    }

    /// Scroll to the very top (oldest message).
    pub fn scroll_top(&mut self) {
        self.scroll_anchor = Some(usize::MAX);
        self.is_user_scrolled = true;
        self.needs_redraw = true;
    }

    /// Scroll to the very bottom (newest message). Alias for scroll_to_bottom.
    pub fn scroll_bottom(&mut self) {
        self.scroll_to_bottom();
    }

    /// Read clipboard via arboard and handle the paste
    fn paste_from_clipboard(&mut self) {
        use arboard::Clipboard;

        let clipboard_text = match Clipboard::new() {
            Ok(mut ctx) => match ctx.get_text() {
                Ok(text) => text,
                Err(_) => return, // clipboard empty or unsupported
            },
            Err(_) => return, // can't access clipboard
        };

        // Also try to get an image from the clipboard
        let clipboard_image = match Clipboard::new() {
            Ok(mut ctx) => match ctx.get_image() {
                Ok(img) => Some(img),
                Err(_) => None,
            },
            Err(_) => None,
        };

        self.handle_paste_text(&clipboard_text, clipboard_image);
    }

    /// Insert a file reference from the file picker into the input
    pub fn insert_file_reference(&mut self, entry: &FileEntry) {
        if let Some(picker) = &self.file_picker {
            let at_pos = picker.at_position;
            // Find the @ position in input
            if at_pos <= self.input.len() {
                // Calculate what to replace: from @ to cursor
                let replace_end = self.cursor_pos;
                if at_pos <= replace_end {
                    let reference = entry.display.clone();
                    self.input.replace_range(at_pos..replace_end, &reference);
                    self.cursor_pos = at_pos + reference.len();
                }
            }
        }
    }

    /// Process pasted text: sanitize it, then decide whether to use a placeholder
    /// (multi-line) or insert directly (single-line). Also handles image data.
    pub fn handle_paste_text(
        &mut self,
        raw_text: &str,
        image_data: Option<arboard::ImageData>,
    ) {
        // Always sanitize first
        let text = sanitize_paste_text(raw_text);

        if text.is_empty() && image_data.is_none() {
            return;
        }

        let has_newlines = text.contains('\n');
        let is_long = text.len() > 500; // threshold for "too long for inline"
        let has_image = image_data.is_some();

        if has_image {
            // Store image as placeholder
            let img = image_data.unwrap();
            let (w, h) = (img.width as u32, img.height as u32);
            // Convert RGBA to PNG for storage/transmission
            let png_data = rgba_to_png(&img.bytes, w, h);
            let format = if png_data.is_some() { "png" } else { "rgba" };
            let data = png_data.unwrap_or_else(|| img.bytes.to_vec());
            let placeholder = self.add_pasted_image(
                data,
                format.to_string(),
                Some(w),
                Some(h),
            );
            self.input.insert_str(self.cursor_pos, &placeholder);
            self.cursor_pos += placeholder.len();
        } else if has_newlines || is_long {
            // Multi-line or long text → store as placeholder
            let placeholder = self.add_pasted_text(text);
            self.input.insert_str(self.cursor_pos, &placeholder);
            self.cursor_pos += placeholder.len();
        } else {
            // Short single-line → insert directly (already sanitized)
            self.input.insert_str(self.cursor_pos, &text);
            self.cursor_pos += text.len();
        }
        self.needs_redraw = true;
    }

    /// Handle terminal bracketed paste event (from crossterm Event::Paste).
    /// This is called when the terminal sends paste events via bracketed paste mode.
    pub fn handle_bracketed_paste(&mut self, text: String) {
        // With the model form open a paste goes into its focused field (most
        // people paste their API key); it must never reach the chat draft
        // behind it. Settings without the form takes no paste at all.
        if let Some(form) = self.model_form.as_mut() {
            form.insert_paste(&text);
            self.needs_redraw = true;
            return;
        }
        if self.settings_overlay.is_some() {
            return;
        }
        if let Some(prompt) = self.permission_prompt.as_mut() {
            // A paste goes into the "what to do instead" field when it's open,
            // and never reaches the choices.
            if prompt.feedback.is_some() {
                prompt.insert_feedback(&sanitize_paste_text(&text));
                self.needs_redraw = true;
            }
            return;
        }
        self.handle_paste_text(&text, None);
    }

    /// Whether a bracketed paste should be taken now even though a reply is
    /// streaming: the permission prompt's feedback field is open.
    pub fn accepts_paste_while_streaming(&self) -> bool {
        self.permission_prompt.as_ref().is_some_and(|p| p.feedback.is_some())
    }

    /// Check if the current input is a slash command (starts with /)
    pub fn is_slash_input(&self) -> bool {
        self.input.starts_with('/')
    }

    /// Record a parsed slash command for the main loop to consume.
    /// Clears the input buffer after recording.
    pub fn execute_slash_command(
        &mut self,
        cmd: SlashCommand,
        _cmd_tx: &mpsc::UnboundedSender<TuiCommand>,
    ) {
        let name = match cmd {
            SlashCommand::Help => "help",
            SlashCommand::Init => "init",
            SlashCommand::Resume => "resume",
            SlashCommand::Sessions => "sessions",
            SlashCommand::Compact => "compact",
            SlashCommand::Clear => "clear",
            SlashCommand::Quit => "quit",
            SlashCommand::Copy => "copy",
            SlashCommand::Model => "model",
            SlashCommand::Rename => "rename",
            SlashCommand::Permissions => "permissions",
            SlashCommand::Settings => "settings",
            SlashCommand::Version => "version",
            SlashCommand::Plan => "plan",
            SlashCommand::Test => "test",
        };
        self.slash_command = Some(name.to_string());
        self.input.clear();
        self.cursor_pos = 0;
        self.needs_redraw = true;
    }

    /// Returns true if Enter was pressed and we have input to send
    pub fn take_pending_input(&mut self) -> Option<String> {
        None
    }

    /// Take the cancel-requested flag, resetting it.
    pub fn take_cancel_requested(&mut self) -> bool {
        std::mem::take(&mut self.cancel_requested)
    }

    /// Take a queued message if one exists.
    pub fn take_queued_message(&mut self) -> Option<String> {
        self.queued_message.take()
    }

    /// Take pre-built content blocks for the queued message.
    pub fn take_queued_blocks(&mut self) -> Option<Vec<rusty_core::ContentBlock>> {
        self.queued_blocks.take()
    }

    /// Queue the current input for sending after streaming finishes.
    /// Builds content blocks (including image blocks) before clearing input.
    /// Adds a temporary system message so the queued text is visible inline.
    pub fn queue_current_input(&mut self) {
        if !self.input.is_empty() {
            let text = self.input.clone();
            self.queued_blocks = Some(self.build_content_blocks());
            self.queued_message = Some(std::mem::take(&mut self.input));
            self.cursor_pos = 0;
            self.clear_pasted_content();
            self.messages.push(ChatMessage {
                role: MessageRole::System,
                content: format!("Queued: {}", text),
                tool_blocks: vec![],
                footer: None,
            });
            self.needs_redraw = true;
        }
    }

    pub fn push_streaming_text(&mut self, text: &str) {
        // If we were thinking, mark thinking as done and save it
        if self.is_thinking {
            self.is_thinking = false;
            self.saved_thinking = self.thinking_text.clone();
            self.thinking_line_count = self.thinking_text.lines().count();
            self.thinking_text.clear();
        }
        self.streaming_text.push_str(text);
        self.turn_streamed_chars += text.chars().count();
        self.needs_redraw = true;
    }

    pub fn push_thinking_text(&mut self, text: &str) {
        self.turn_streamed_chars += text.chars().count();
        // Clear the placeholder "..." when real thinking starts
        if !self.is_thinking && self.streaming_text == "..." {
            self.streaming_text.clear();
            self.streaming_tool_blocks.clear();
        }
        self.is_thinking = true;
        let now = Instant::now();
        if self.thinking_text.is_empty() {
            self.thinking_started = Some(now);
        }
        self.thinking_last = Some(now);
        self.thinking_text.push_str(text);
        self.needs_redraw = true;
    }

    /// Start the turn clock on the first frame that streams, and stop it when
    /// streaming ends. Called once per frame before drawing.
    pub fn track_turn(&mut self) {
        if self.is_streaming && self.turn_started.is_none() {
            self.turn_started = Some(Instant::now());
            self.turn_tokens_at_start = self.status.output_tokens;
            self.turn_streamed_chars = 0;
        } else if !self.is_streaming && self.turn_started.is_some() {
            self.turn_started = None;
        }
    }

    /// Output tokens produced so far in the current turn.
    pub fn turn_tokens(&self) -> u32 {
        self.status.output_tokens.saturating_sub(self.turn_tokens_at_start)
    }

    /// Tokens this turn in words. Empty before anything streams.
    pub fn turn_tokens_label(&self) -> String {
        tokens_label(self.turn_tokens(), self.turn_streamed_chars)
    }

    /// Re-read the git branch (it can change while Rusty works).
    pub fn refresh_git_branch(&mut self) {
        if let Some(dir) = self.working_dir.as_deref() {
            self.git_branch = git_branch_for(std::path::Path::new(dir));
        }
    }

    pub fn finish_streaming(&mut self) {
        self.refresh_git_branch();
        if !self.streaming_text.is_empty() {
            let tool_blocks = std::mem::take(&mut self.streaming_tool_blocks);
            let finished_text = self.streaming_text.clone();
            let footer = self.turn_started.map(|start| {
                turn_footer(
                    start.elapsed().as_secs(),
                    tool_blocks.len(),
                    &self.turn_tokens_label(),
                )
            });
            self.messages.push(ChatMessage {
                role: MessageRole::Assistant,
                content: finished_text.clone(),
                tool_blocks,
                footer,
            });
            // No heuristic suggestion — the LLM prediction (AgentEvent::Suggestion)
            // is the sole source. Heuristic grabbed the assistant's own last line,
            // which is almost never a sensible user message.
            self.input_suggestion = None;
        }
        // Snapshot the input buffer so we can detect whether the user typed
        // anything between response completion and a late suggestion arriving.
        self.input_at_response_complete = self.input.clone();
        // Save any remaining thinking text
        if self.is_thinking && !self.thinking_text.is_empty() {
            self.saved_thinking = self.thinking_text.clone();
            self.thinking_line_count = self.thinking_text.lines().count();
            self.thinking_secs = self.thinking_elapsed_secs();
        }
        self.streaming_text.clear();
        self.streaming_tool_blocks.clear();
        self.thinking_text.clear();
        self.pending_tools.clear();
        self.denied_prompt_tools.clear();
        self.is_streaming = false;
        self.is_thinking = false;
        self.thinking_expanded = false;
        self.turn_started = None;
        self.needs_redraw = true;
    }

    /// Whole seconds between the first and the latest thinking text, at least 1.
    pub fn thinking_elapsed_secs(&self) -> u64 {
        match (self.thinking_started, self.thinking_last) {
            (Some(a), Some(b)) => b.saturating_duration_since(a).as_secs().max(1),
            _ => 1,
        }
    }

    /// Update the pinned task panel from a rendered task list
    /// (`T1 (open): summary` lines). Hidden when no task is still active.
    pub fn set_task_panel(&mut self, rendered: &str) {
        let has_active = rendered.contains("(open)")
            || rendered.contains("(in_progress)")
            || rendered.contains("(blocked)");
        let new = has_active.then(|| rendered.trim().to_string());
        if new != self.pinned_todos {
            self.pinned_todos = new;
            self.needs_redraw = true;
        }
    }

    pub fn push_error(&mut self, msg: &str) {
        // Flush any partial streaming content as an assistant message before
        // the error; the "..." shown while waiting isn't content.
        if !self.streaming_text.is_empty() && self.streaming_text != "..." {
            let tool_blocks = std::mem::take(&mut self.streaming_tool_blocks);
            self.messages.push(ChatMessage {
                role: MessageRole::Assistant,
                content: self.streaming_text.clone(),
                tool_blocks,
                footer: None,
            });
        }
        // Save any remaining thinking text so it remains accessible
        if self.is_thinking && !self.thinking_text.is_empty() {
            self.saved_thinking = self.thinking_text.clone();
            self.thinking_line_count = self.thinking_text.lines().count();
        }

        self.messages.push(ChatMessage {
            role: MessageRole::Error,
            content: msg.to_string(),
            tool_blocks: vec![],
            footer: None,
        });

        // Full cleanup of streaming state (mirrors finish_streaming)
        self.streaming_text.clear();
        self.streaming_tool_blocks.clear();
        self.thinking_text.clear();
        self.pending_tools.clear();
        self.denied_prompt_tools.clear();
        self.is_streaming = false;
        self.is_thinking = false;
        self.thinking_expanded = false;
        self.needs_redraw = true;
    }

    pub fn push_system(&mut self, msg: &str) {
        self.messages.push(ChatMessage {
            role: MessageRole::System,
            content: msg.to_string(),
            tool_blocks: vec![],
            footer: None,
        });
        self.needs_redraw = true;
    }

    pub fn tool_started(&mut self, name: &str, arguments: &str) {
        let label = format_tool_label(name, arguments);
        let line_start = self.streaming_text.len();
        if !self.streaming_text.ends_with('\n') && !self.streaming_text.is_empty() {
            self.streaming_text.push('\n');
        }
        // Trailing newline ensures subsequent text deltas start on their own line
        self.streaming_text.push_str(&format!("  \u{25B6} {label}\n"));
        let tool_id = self.next_tool_id;
        self.next_tool_id += 1;
        self.pending_tools.push(PendingTool {
            name: name.to_string(),
            arguments: arguments.to_string(),
            line_start,
            output: None,
            is_error: false,
        });
        self.streaming_tool_blocks.push(ToolBlock {
            id: tool_id,
            name: name.to_string(),
            display_label: label,
            status: ToolStatus::Running,
            summary: String::new(),
            full_output: String::new(),
            is_expanded: false,
            user_denial: None,
        });
        self.needs_redraw = true;
    }

    pub fn tool_finished(&mut self, name: &str, is_error: bool, output: &str) {
        // A denied tool finishes without having started: give it a row of its
        // own, labelled from the prompt that was just answered.
        let started = self
            .streaming_tool_blocks
            .iter()
            .any(|b| b.name == name && b.status == ToolStatus::Running);
        if !started {
            // Only a tool that never ran and whose result is exactly what the
            // prompt's denial produces is marked as the user's no.
            let denied = self
                .denied_prompt_tools
                .iter()
                .position(|d| is_error && d.tool_name == name && d.output == output)
                .map(|i| self.denied_prompt_tools.remove(i));
            self.tool_started(name, denied.as_ref().map_or("", |d| d.arguments.as_str()));
            if let (Some(d), Some(block)) = (denied, self.streaming_tool_blocks.last_mut()) {
                block.user_denial = Some(d.instead);
            }
        }
        let label = format_tool_label(name, &self.pending_tools.iter().find(|t| t.name == name).map(|t| t.arguments.clone()).unwrap_or_default());
        let symbol = if is_error { "\u{2717}" } else { "\u{2713}" };
        let summary = tool_output_summary(name, output, is_error);
        let done_header = if summary.is_empty() {
            format!("  {symbol} {label}\n")
        } else {
            format!("  {symbol} {label} \u{2014} {summary}\n")
        };

        // Update the ToolBlock with finished status
        if let Some(block) = self.streaming_tool_blocks.iter_mut().rev().find(|b| b.name == name && b.status == ToolStatus::Running) {
            block.status = if is_error { ToolStatus::Error } else { ToolStatus::Success };
            block.summary = summary.clone();
            // Cap output at 10KB
            if output.len() > 10240 {
                let cut = output.floor_char_boundary(10240);
                block.full_output = format!("{}... (truncated)", &output[..cut]);
            } else {
                block.full_output = output.to_string();
            }
        }

        // Find and remove the pending tool entry
        if let Some(pos) = self.pending_tools.iter().position(|t| t.name == name) {
            self.pending_tools.remove(pos);
            // Must match the indicator used in tool_started (including trailing newline)
            let running = format!("  \u{25B6} {label}\n");

            if let Some(idx) = self.streaming_text.find(&running) {
                self.streaming_text.replace_range(idx..idx + running.len(), &done_header);
            } else {
                if !self.streaming_text.ends_with('\n') {
                    self.streaming_text.push('\n');
                }
                self.streaming_text.push_str(&done_header);
            }
        } else {
            // No pending tool found — just append
            if !self.streaming_text.ends_with('\n') && !self.streaming_text.is_empty() {
                self.streaming_text.push('\n');
            }
            self.streaming_text.push_str(&done_header);
        }

        // For todowrite, update the pinned panel only (don't duplicate inline)
        // (the CLI also refreshes it straight from the task registry after each turn).
        if name == "todowrite" && !output.trim().is_empty() {
            self.set_task_panel(output);
        }

        self.needs_redraw = true;
    }

    /// Expand every tool block if any is collapsed, otherwise collapse them all.
    fn toggle_all_tool_blocks(&mut self) {
        let any_collapsed = self
            .messages
            .iter()
            .flat_map(|m| m.tool_blocks.iter())
            .chain(self.streaming_tool_blocks.iter())
            .any(|b| !b.is_expanded);
        for msg in &mut self.messages {
            for block in &mut msg.tool_blocks {
                block.is_expanded = any_collapsed;
            }
        }
        for block in &mut self.streaming_tool_blocks {
            block.is_expanded = any_collapsed;
        }
    }

    /// Toggle expand/collapse of the last tool block in the most recent assistant message.
    fn toggle_nearest_tool_block(&mut self) {
        // Find the last assistant message with tool blocks
        for msg in self.messages.iter_mut().rev() {
            if msg.role == MessageRole::Assistant && !msg.tool_blocks.is_empty() {
                if let Some(block) = msg.tool_blocks.last_mut() {
                    block.is_expanded = !block.is_expanded;
                }
                return;
            }
        }
        // Also check streaming tool blocks
        if let Some(block) = self.streaming_tool_blocks.last_mut() {
            block.is_expanded = !block.is_expanded;
        }
    }

    /// Generate a unique paste placeholder ID
    fn next_paste_id(&mut self) -> String {
        self.paste_counter += 1;
        format!("PASTE{}", self.paste_counter)
    }

    /// Add pasted text content and return the placeholder string
    pub fn add_pasted_text(&mut self, text: String) -> String {
        let id = self.next_paste_id();
        let line_count = text.lines().count();
        let placeholder = format!(" ⟦Pasted Content: {} lines, id={}⟧ ", line_count, id);
        let order = self.pasted_content.len();
        self.pasted_content.insert(
            id.clone(),
            PastedContent {
                content_type: PastedContentType::Text(text),
                order,
            },
        );
        placeholder
    }

    /// Add pasted image content and return the placeholder string
    pub fn add_pasted_image(&mut self, data: Vec<u8>, format: String, width: Option<u32>, height: Option<u32>) -> String {
        let id = self.next_paste_id();
        let size_str = if data.len() > 1024 * 1024 {
            format!("{:.1}MB", data.len() as f64 / (1024.0 * 1024.0))
        } else {
            format!("{}KB", data.len() / 1024)
        };
        let placeholder = format!(" ⟦Image {}, id={}⟧ ", size_str, id);
        let order = self.pasted_content.len();
        self.pasted_content.insert(
            id.clone(),
            PastedContent {
                content_type: PastedContentType::Image { data, format, width, height },
                order,
            },
        );
        placeholder
    }

    /// Build Vec<ContentBlock> from current input, replacing paste placeholders
    /// with proper content blocks (ContentBlock::Image for pasted images,
    /// inlined text for text pastes).
    pub fn build_content_blocks(&self) -> Vec<rusty_core::ContentBlock> {
        use base64::Engine;

        let input = &self.input;
        if self.pasted_content.is_empty() || !input.contains('\u{27E6}') {
            return vec![rusty_core::ContentBlock::Text { text: input.clone() }];
        }

        let placeholders = Self::find_paste_placeholders(input);
        let mut blocks: Vec<rusty_core::ContentBlock> = Vec::new();
        let mut last_end = 0;

        for (start, end) in &placeholders {
            // Add text before this placeholder
            let text_before = &input[last_end..*start];
            if !text_before.is_empty() {
                blocks.push(rusty_core::ContentBlock::Text { text: text_before.to_string() });
            }

            let placeholder_text = &input[*start..*end];

            // Extract ID from placeholder (format: "id=PASTE_N")
            if let Some(id_start) = placeholder_text.find("id=") {
                let id_part = &placeholder_text[id_start + 3..];
                if let Some(id_end) = id_part.find('\u{27E7}') {
                    let id = &id_part[..id_end];
                    if let Some(pasted) = self.pasted_content.get(id) {
                        match &pasted.content_type {
                            PastedContentType::Text(text) => {
                                blocks.push(rusty_core::ContentBlock::Text { text: text.clone() });
                            }
                            PastedContentType::Image { data, format, .. } => {
                                let media_type = match format.as_str() {
                                    "png" => "image/png",
                                    "jpeg" | "jpg" => "image/jpeg",
                                    "gif" => "image/gif",
                                    "webp" => "image/webp",
                                    _ => "image/png",
                                };
                                let b64 = base64::engine::general_purpose::STANDARD.encode(data);
                                blocks.push(rusty_core::ContentBlock::Image {
                                    media_type: media_type.to_string(),
                                    data: b64,
                                });
                            }
                        }
                    } else {
                        blocks.push(rusty_core::ContentBlock::Text { text: placeholder_text.to_string() });
                    }
                } else {
                    blocks.push(rusty_core::ContentBlock::Text { text: placeholder_text.to_string() });
                }
            } else {
                blocks.push(rusty_core::ContentBlock::Text { text: placeholder_text.to_string() });
            }

            last_end = *end;
        }

        // Add remaining text after last placeholder
        let text_after = &input[last_end..];
        if !text_after.is_empty() {
            blocks.push(rusty_core::ContentBlock::Text { text: text_after.to_string() });
        }

        // Merge adjacent text blocks
        let mut merged: Vec<rusty_core::ContentBlock> = Vec::new();
        for block in blocks {
            match block {
                rusty_core::ContentBlock::Text { text } => {
                    if let Some(rusty_core::ContentBlock::Text { text: prev }) = merged.last_mut() {
                        prev.push_str(&text);
                    } else {
                        merged.push(rusty_core::ContentBlock::Text { text });
                    }
                }
                other => merged.push(other),
            }
        }

        if merged.is_empty() {
            merged.push(rusty_core::ContentBlock::Text { text: String::new() });
        }

        merged
    }

    /// Reconstruct full input text with pasted content inlined
    pub fn reconstruct_input(&self) -> String {
        let mut result = self.input.clone();
        for (id, content) in &self.pasted_content {
            let text_content = match &content.content_type {
                PastedContentType::Text(text) => text.clone(),
                PastedContentType::Image { data, format, width, height } => {
                    use base64::Engine;
                    let encoded = base64::engine::general_purpose::STANDARD.encode(data);
                    let dims = match (width, height) {
                        (Some(w), Some(h)) => format!(" ({w}x{h})"),
                        _ => String::new(),
                    };
                    format!("[Image: {} {}, {}{}]", format, encoded, data.len(), dims)
                }
            };
            let _placeholder = format!(" ⟦Pasted Content: lines, id={}⟧ ", id);
            // Search for any placeholder containing this id
            let pattern_start = result.find(&format!("⟦Pasted Content:"));
            if pattern_start.is_none() {
                // Try image pattern
                let img_pattern = format!("⟦Image ");
                if let Some(start) = result.find(&img_pattern) {
                    if let Some(end) = result[start..].find("⟧") {
                        let full_end = start + end + "⟧".len();
                        result.replace_range(start..full_end, &text_content);
                    }
                }
            } else if let Some(start) = pattern_start {
                if let Some(end) = result[start..].find("⟧") {
                    let full_end = start + end + "⟧".len();
                    result.replace_range(start..full_end, &text_content);
                }
            }
        }
        result
    }

    /// Clear all stored pasted content
    pub fn clear_pasted_content(&mut self) {
        self.pasted_content.clear();
        self.paste_counter = 0;
    }

    /// Check if input contains paste placeholders
    pub fn has_paste_placeholders(&self) -> bool {
        !self.pasted_content.is_empty()
    }

    /// Parse input text to find paste placeholder boundaries for rendering
    pub fn find_paste_placeholders(input: &str) -> Vec<(usize, usize)> {
        let mut ranges = Vec::new();
        let mut pos = 0;
        while pos < input.len() {
            if let Some(start) = input[pos..].find("⟦") {
                let abs_start = pos + start;
                if let Some(end) = input[abs_start..].find("⟧") {
                    let abs_end = abs_start + end + "⟧".len();
                    ranges.push((abs_start, abs_end));
                    pos = abs_end;
                    continue;
                }
            }
            break;
        }
        ranges
    }
}

/// The closing line under a finished answer.
/// "950 tokens": the count reported so far, or what the streamed text
/// suggests (about four characters a token) when that's more. Usage often
/// arrives only at the end of a call, so during a long reply the streamed
/// text keeps the count moving. Empty for none.
pub fn tokens_label(reported: u32, streamed_chars: usize) -> String {
    let estimate = u32::try_from(streamed_chars.div_ceil(4)).unwrap_or(u32::MAX);
    match reported.max(estimate) {
        0 => String::new(),
        n => format!("{} tokens", compact_count(n)),
    }
}

pub fn turn_footer(secs: u64, tools: usize, tokens: &str) -> String {
    let mut parts = vec![format!("Done in {}", duration_label(secs))];
    match tools {
        0 => {}
        1 => parts.push("1 tool".to_string()),
        n => parts.push(format!("{n} tools")),
    }
    if !tokens.is_empty() {
        parts.push(tokens.to_string());
    }
    parts.join(" · ")
}

/// "9s", "1m 05s", "1h 02m".
pub fn duration_label(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

/// "950", "4.1k", "1.2M".
pub fn compact_count(n: u32) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

pub fn format_tool_label(name: &str, arguments: &str) -> String {
    let detail = extract_tool_detail(name, arguments);
    match name {
        "bash" => format!("Bash({detail})"),
        "file_read" => format!("Read({detail})"),
        "file_write" => format!("Write({detail})"),
        "file_edit" => format!("Edit({detail})"),
        "glob" => format!("Glob({detail})"),
        "grep" => format!("Grep({detail})"),
        "agent" => format!("Sub-agent({detail})"),
        _ => format!("{name}({detail})"),
    }
}

fn extract_tool_detail(name: &str, arguments: &str) -> String {
    let v: serde_json::Value = match serde_json::from_str(arguments) {
        Ok(v) => v,
        Err(_) => return String::new(),
    };
    match name {
        "bash" => {
            let cmd = v["command"].as_str().unwrap_or("");
            if cmd.chars().count() > 60 { format!("{}...", cmd.chars().take(60).collect::<String>()) } else { cmd.to_string() }
        }
        "file_read" | "file_write" | "file_edit" => {
            let path = v["file_path"].as_str().or_else(|| v["path"].as_str()).unwrap_or("");
            // Show just the filename, not the full path
            std::path::Path::new(path)
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_else(|| path.to_string())
        }
        "glob" => v["pattern"].as_str().unwrap_or("").to_string(),
        "grep" => {
            let pattern = v["pattern"].as_str().unwrap_or("");
            let include = v["include"].as_str().unwrap_or("");
            if include.is_empty() {
                pattern.to_string()
            } else {
                format!("{pattern} ({include})")
            }
        }
        "agent" => {
            let task = v["task"].as_str().unwrap_or("");
            if task.chars().count() > 60 { format!("{}...", task.chars().take(60).collect::<String>()) } else { task.to_string() }
        }
        _ => String::new(),
    }
}

/// Generate a clean one-line summary for tool output, like Claude Code does.
/// "1 line" / "N lines".
pub fn lines_label(n: usize) -> String {
    if n == 1 {
        "1 line".to_string()
    } else {
        format!("{n} lines")
    }
}

/// First line worth showing in a one-line summary: skips blank lines and the
/// bare "STDERR:" label the bash tool puts above captured stderr.
fn first_meaningful_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && *l != "STDERR:")
        .unwrap_or("")
}

fn tool_output_summary(name: &str, output: &str, is_error: bool) -> String {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    // For errors, show the actual error message (truncated) instead of generic summaries
    if is_error {
        let clean = first_meaningful_line(trimmed);
        if clean.chars().count() > 80 {
            return format!("{}...", clean.chars().take(80).collect::<String>());
        } else if !clean.is_empty() {
            return clean.to_string();
        }
    }

    let line_count = trimmed.lines().count();

    match name {
        "file_read" => lines_label(line_count),
        "file_write" => {
            format!("{} written", lines_label(line_count))
        }
        "file_edit" => {
            // Count added/removed lines from diff output
            let added = trimmed.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++")).count();
            let removed = trimmed.lines().filter(|l| l.starts_with('-') && !l.starts_with("---")).count();
            if added > 0 || removed > 0 {
                format!("+{added} -{removed} lines")
            } else {
                lines_label(line_count)
            }
        }
        "bash" => {
            // Show first non-empty line, truncated
            let clean = first_meaningful_line(trimmed);
            if clean.chars().count() > 60 {
                format!("{}...", clean.chars().take(60).collect::<String>())
            } else if clean.is_empty() {
                lines_label(line_count)
            } else {
                clean.to_string()
            }
        }
        "glob" => {
            // "Found N files"
            if let Some(first) = trimmed.lines().next() {
                if first.starts_with("Found") {
                    return first.to_string();
                }
            }
            lines_label(line_count)
        }
        "grep" => {
            // "N matches"
            if let Some(first) = trimmed.lines().next() {
                if first.contains("match") {
                    return first.to_string();
                }
            }
            format!("{line_count} matches")
        }
        "todowrite" => {
            // "Todo List (2/4 completed)"
            if let Some(first) = trimmed.lines().next() {
                if let Some(start) = first.find('(') {
                    if let Some(end) = first[start..].find(')') {
                        return first[start + 1..start + end].to_string();
                    }
                }
            }
            lines_label(line_count)
        }
        "agent" => {
            lines_label(line_count)
        }
        "web_fetch" => {
            lines_label(line_count)
        }
        _ => {
            lines_label(line_count)
        }
    }
}

/// Convert raw RGBA bytes to PNG format for clipboard image storage.
/// Returns None if the encoding fails (e.g., invalid dimensions).
fn rgba_to_png(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || rgba.len() < (width as usize * height as usize * 4) {
        return None;
    }

    let mut png_data = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_data, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = match encoder.write_header() {
            Ok(w) => w,
            Err(_) => return None,
        };
        if writer.write_image_data(rgba).is_err() {
            return None;
        }
    }
    Some(png_data)
}
#[cfg(test)]
mod tests {
    #[test]
    fn an_error_before_any_reply_leaves_no_placeholder() {
        use super::*;
        let mut s = AppState {
            streaming_text: "...".into(),
            ..Default::default()
        };
        s.push_error("Couldn't connect");
        assert_eq!(s.messages.len(), 1);
        assert_eq!(s.messages[0].role, MessageRole::Error);

        // Text that did arrive is kept above the error.
        s.streaming_text = "Half a reply".into();
        s.push_error("Stream ended");
        assert_eq!(s.messages[1].content, "Half a reply");
        assert_eq!(s.messages[2].role, MessageRole::Error);
    }

    #[test]
    fn ctrl_t_expands_and_collapses_all_tool_output() {
        use super::*;
        let block = |id| ToolBlock {
            id,
            name: "bash".into(),
            display_label: "Bash(ls)".into(),
            status: ToolStatus::Success,
            summary: String::new(),
            full_output: "a".into(),
            is_expanded: false,
            user_denial: None,
        };
        let mut s = AppState::default();
        s.messages.push(ChatMessage { role: MessageRole::Assistant, content: String::new(), tool_blocks: vec![block(0), block(1)], footer: None });
        s.streaming_tool_blocks.push(block(2));
        let ctrl_t = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
        s.handle_key(ctrl_t);
        assert!(s.messages[0].tool_blocks.iter().all(|b| b.is_expanded));
        assert!(s.streaming_tool_blocks[0].is_expanded);
        s.handle_key(ctrl_t);
        assert!(s.messages[0].tool_blocks.iter().all(|b| !b.is_expanded));
    }

    #[test]
    fn git_head_parsing() {
        use super::parse_git_head;
        assert_eq!(parse_git_head("ref: refs/heads/main\n").as_deref(), Some("main"));
        assert_eq!(parse_git_head("ref: refs/heads/tui/start\n").as_deref(), Some("tui/start"));
        assert_eq!(
            parse_git_head("6abf9b79c0a1d2e3f4a5b6c7d8e9f0a1b2c3d4e5\n").as_deref(),
            Some("6abf9b7")
        );
        assert_eq!(parse_git_head(""), None);
        assert_eq!(parse_git_head("not a head"), None);
    }

    #[test]
    fn git_branch_found_from_subfolder_and_worktree() {
        use super::git_branch_for;
        let root = std::env::temp_dir().join(format!("rusty-branch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // Normal repo, asked from a subfolder.
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src/deep")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feature\n").unwrap();
        assert_eq!(git_branch_for(&repo.join("src/deep")).as_deref(), Some("feature"));
        // Worktree: .git is a file pointing at the real git dir.
        let wt_git = repo.join(".git/worktrees/wt");
        std::fs::create_dir_all(&wt_git).unwrap();
        std::fs::write(wt_git.join("HEAD"), "ref: refs/heads/other\n").unwrap();
        let wt = root.join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        assert_eq!(git_branch_for(&wt).as_deref(), Some("other"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn git_branch_never_blocks_on_a_fifo_or_reads_a_huge_head() {
        use super::git_branch_for;
        let root = std::env::temp_dir().join(format!("rusty-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mkfifo = |p: &std::path::Path| {
            let ok = std::process::Command::new("mkfifo").arg(p).status().unwrap().success();
            assert!(ok, "mkfifo {}", p.display());
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let r = root.clone();
        std::thread::spawn(move || {
            // HEAD is a FIFO.
            let repo = r.join("fifo-head");
            std::fs::create_dir_all(repo.join(".git")).unwrap();
            mkfifo(&repo.join(".git/HEAD"));
            let a = git_branch_for(&repo);
            // .git is a FIFO (where a worktree's gitdir: file would be).
            let wt = r.join("fifo-dotgit");
            std::fs::create_dir_all(&wt).unwrap();
            mkfifo(&wt.join(".git"));
            let b = git_branch_for(&wt);
            // HEAD is huge: only the first 4 KB are read, which isn't a valid HEAD.
            let big = r.join("big-head");
            std::fs::create_dir_all(big.join(".git")).unwrap();
            std::fs::write(big.join(".git/HEAD"), "z".repeat(1 << 20)).unwrap();
            let c = git_branch_for(&big);
            tx.send((a, b, c)).unwrap();
        });
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("git_branch_for blocked");
        assert_eq!(got, (None, None, None));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn enter_after_a_pause_is_not_part_of_a_paste_burst() {
        let mut s = super::AppState::default();
        assert!(!s.key_now_is_paste_burst(), "no previous key");
        s.last_key_time = Some(std::time::Instant::now());
        assert!(s.key_now_is_paste_burst(), "key straight after another");
        s.last_key_time = Some(std::time::Instant::now() - std::time::Duration::from_millis(50));
        assert!(!s.key_now_is_paste_burst(), "key after a human-scale pause");
    }

    use super::*;

    fn state_with_streaming(text: &str) -> AppState {
        let mut s = AppState::default();
        s.streaming_text = text.to_string();
        s.is_streaming = true;
        s
    }

    mod autocomplete {
        use super::*;

        #[test]
        fn compute_returns_none_for_non_slash() {
            assert!(AutocompleteState::compute("hello").is_none());
            assert!(AutocompleteState::compute("").is_none());
            assert!(AutocompleteState::compute(" /help").is_none());
        }

        #[test]
        fn compute_matches_prefix() {
            let ac = AutocompleteState::compute("/h").unwrap();
            assert!(ac.matches.iter().any(|(cmd, _)| cmd == "/help"));
            // Should not include non-matching commands
            assert!(ac.matches.iter().all(|(cmd, _)| cmd.starts_with("/h")));
        }

        #[test]
        fn compute_exact_match_includes_command() {
            let ac = AutocompleteState::compute("/help").unwrap();
            assert!(ac.matches.iter().any(|(cmd, _)| cmd == "/help"));
        }

        #[test]
        fn compute_slash_alone_shows_all() {
            let ac = AutocompleteState::compute("/").unwrap();
            assert_eq!(ac.matches.len(), SLASH_COMMANDS.len());
        }

        #[test]
        fn compute_returns_none_for_no_match() {
            assert!(AutocompleteState::compute("/zzz").is_none());
        }

        #[test]
        fn selected_defaults_to_first() {
            let ac = AutocompleteState::compute("/").unwrap();
            assert_eq!(ac.selected, 0);
            assert_eq!(ac.selected_command(), ac.matches[0].0);
        }

        #[test]
        fn selected_command_after_navigation() {
            let mut ac = AutocompleteState::compute("/").unwrap();
            ac.selected = 2;
            assert_eq!(ac.selected_command(), ac.matches[2].0);
        }
    }

    mod accept_autocomplete {
        use super::*;

        #[test]
        fn enter_takes_the_highlighted_command() {
            let mut s = AppState::default();
            s.input = "/he".to_string();
            s.cursor_pos = 3;
            s.autocomplete = AutocompleteState::compute("/he");
            let expected = s.autocomplete.as_ref().unwrap().selected_command().to_string();
            s.accept_autocomplete();
            assert_eq!(s.input, expected);
            assert_eq!(s.input, "/help");
            assert_eq!(s.cursor_pos, s.input.len());
            assert!(s.autocomplete.is_none());
        }

        #[test]
        fn follows_arrow_key_selection() {
            let mut s = AppState::default();
            s.input = "/".to_string();
            let mut ac = AutocompleteState::compute("/").unwrap();
            ac.selected = 2;
            let expected = ac.matches[2].0.clone();
            s.autocomplete = Some(ac);
            s.accept_autocomplete();
            assert_eq!(s.input, expected);
        }

        #[test]
        fn exact_command_is_kept_even_if_another_is_highlighted() {
            let mut s = AppState::default();
            s.input = "/model".to_string();
            let mut ac = AutocompleteState::compute("/").unwrap();
            ac.selected = ac.matches.iter().position(|(c, _)| c != "/model").unwrap();
            s.autocomplete = Some(ac);
            s.accept_autocomplete();
            assert_eq!(s.input, "/model");
            assert!(s.autocomplete.is_none());
        }

        #[test]
        fn uppercase_input_takes_the_highlighted_command() {
            // The menu matches case-insensitively but commands parse
            // case-sensitively, so "/HELP" must be replaced with "/help".
            let mut s = AppState::default();
            s.input = "/HELP".to_string();
            s.autocomplete = AutocompleteState::compute("/HELP");
            s.accept_autocomplete();
            assert_eq!(s.input, "/help");
            assert!(SlashCommand::parse(&s.input).is_some());
        }

        #[test]
        fn no_menu_leaves_input_alone() {
            let mut s = AppState::default();
            s.input = "/model foo".to_string();
            s.accept_autocomplete();
            assert_eq!(s.input, "/model foo");
        }
    }

    mod permission_prompt {
        use super::*;
        use rusty_core::permissions::PermissionLevel;

        fn request(tool: &str, args: &str) -> PermissionRequest {
            PermissionRequest {
                id: 0,
                tool_name: tool.to_string(),
                description: String::new(),
                raw_input: args.to_string(),
                is_read_only: false,
                required_level: PermissionLevel::Write,
            }
        }

        fn state_with_prompt(
            tool: &str,
            args: &str,
        ) -> (AppState, oneshot::Receiver<PermissionDecision>) {
            let (tx, rx) = oneshot::channel();
            let mut s = AppState::default();
            let p = PermissionPromptState::new(request(tool, args), tx);
            // Shown long enough ago that approving keys are armed.
            p.first_drawn.set(Some(Instant::now() - std::time::Duration::from_secs(1)));
            s.permission_prompt = Some(p);
            (s, rx)
        }

        /// A deliberate keypress: not part of a paste burst.
        fn press(s: &mut AppState, code: KeyCode) {
            s.last_key_time = None;
            s.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        }

        #[test]
        fn keys_typed_ahead_cannot_approve() {
            for code in [KeyCode::Enter, KeyCode::Char('1'), KeyCode::Char('y'), KeyCode::Char('a'), KeyCode::Char('d')] {
                let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"cargo fmt"}"#);
                // Just drawn: the same key does nothing...
                s.permission_prompt.as_ref().unwrap().first_drawn.set(Some(Instant::now()));
                press(&mut s, code);
                assert!(rx.try_recv().is_err(), "{code:?} approved too early");
                assert!(s.permission_prompt.is_some());
                // ...and acts once the prompt has been visible past the delay.
                s.permission_prompt
                    .as_ref()
                    .unwrap()
                    .first_drawn
                    .set(Some(Instant::now() - PROMPT_ARM_DELAY));
                press(&mut s, code);
                assert!(rx.try_recv().is_ok(), "{code:?} did not act after the delay");
            }
        }

        #[test]
        fn not_yet_drawn_cannot_approve() {
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"cargo fmt"}"#);
            s.permission_prompt.as_ref().unwrap().first_drawn.set(None);
            press(&mut s, KeyCode::Enter);
            assert!(rx.try_recv().is_err());
        }

        #[test]
        fn deny_and_scroll_work_immediately() {
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"cargo fmt"}"#);
            s.permission_prompt.as_ref().unwrap().first_drawn.set(Some(Instant::now()));
            press(&mut s, KeyCode::Down);
            assert_eq!(s.permission_prompt.as_ref().unwrap().selected, 1);
            press(&mut s, KeyCode::Char('n'));
            assert!(matches!(rx.try_recv().unwrap(), PermissionDecision::Deny(_)));
        }

        #[test]
        fn paste_burst_cannot_approve() {
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"cargo fmt"}"#);
            // Two keys back to back, as a paste delivers them.
            s.last_key_time = Some(Instant::now());
            s.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert!(rx.try_recv().is_err());
            assert!(s.permission_prompt.is_some());
        }

        fn type_text(s: &mut AppState, text: &str) {
            for c in text.chars() {
                press(s, KeyCode::Char(c));
            }
        }

        fn feedback(s: &AppState) -> Option<&str> {
            s.permission_prompt.as_ref().and_then(|p| p.feedback.as_deref())
        }

        #[test]
        fn picking_no_opens_the_feedback_field_and_enter_sends_it() {
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"cargo test"}"#);
            press(&mut s, KeyCode::Char('4'));
            assert_eq!(feedback(&s), Some(""));
            assert!(rx.try_recv().is_err(), "opening the field must not answer");
            // Letters that approve elsewhere are just text here.
            type_text(&mut s, "yes, 1 and d: use nextest");
            assert_eq!(feedback(&s), Some("yes, 1 and d: use nextest"));
            press(&mut s, KeyCode::Enter);
            match rx.try_recv().unwrap() {
                PermissionDecision::Deny(reason) => {
                    assert!(reason.contains("told you what to do instead: yes, 1 and d: use nextest"), "{reason}");
                }
                other => panic!("expected a denial, got {other:?}"),
            }
            assert!(s.permission_prompt.is_none());
        }

        #[test]
        fn enter_on_highlighted_no_opens_the_field() {
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"a && b"}"#);
            press(&mut s, KeyCode::Down);
            press(&mut s, KeyCode::Enter);
            assert_eq!(feedback(&s), Some(""));
            assert!(rx.try_recv().is_err());
        }

        #[test]
        fn empty_feedback_is_a_plain_no() {
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"a && b"}"#);
            press(&mut s, KeyCode::Char('2'));
            type_text(&mut s, "   ");
            press(&mut s, KeyCode::Enter);
            assert_eq!(rx.try_recv().unwrap(), PermissionDecision::Deny("User denied".into()));
        }

        #[test]
        fn esc_in_the_field_goes_back_to_the_choices() {
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"cargo test"}"#);
            press(&mut s, KeyCode::Char('4'));
            type_text(&mut s, "wait");
            press(&mut s, KeyCode::Esc);
            assert_eq!(feedback(&s), None);
            assert!(rx.try_recv().is_err());
            // Back on the choices, the keys mean what they did before.
            press(&mut s, KeyCode::Char('1'));
            assert_eq!(rx.try_recv().unwrap(), PermissionDecision::AllowOnce);
        }

        #[test]
        fn n_and_esc_still_say_no_in_one_key() {
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"cargo test"}"#);
            press(&mut s, KeyCode::Char('n'));
            assert_eq!(rx.try_recv().unwrap(), PermissionDecision::Deny("User denied".into()));
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"cargo test"}"#);
            press(&mut s, KeyCode::Esc);
            assert_eq!(rx.try_recv().unwrap(), PermissionDecision::Deny("User cancelled".into()));
        }

        #[test]
        fn feedback_field_edits_by_character() {
            let (mut s, _rx) = state_with_prompt("bash", r#"{"command":"cargo test"}"#);
            press(&mut s, KeyCode::Char('4'));
            type_text(&mut s, "héllo");
            for _ in 0..3 {
                press(&mut s, KeyCode::Left);
            }
            press(&mut s, KeyCode::Backspace); // removes the multi-byte é
            assert_eq!(feedback(&s), Some("hllo"));
            press(&mut s, KeyCode::Home);
            press(&mut s, KeyCode::Delete);
            press(&mut s, KeyCode::End);
            type_text(&mut s, "!");
            assert_eq!(feedback(&s), Some("llo!"));
            s.last_key_time = None;
            s.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
            assert_eq!(feedback(&s), Some(""));
        }

        #[test]
        fn enter_in_a_paste_burst_does_not_send() {
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"cargo test"}"#);
            press(&mut s, KeyCode::Char('4'));
            type_text(&mut s, "one");
            s.last_key_time = Some(Instant::now());
            s.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert!(rx.try_recv().is_err());
            assert_eq!(feedback(&s), Some("one "));
        }

        #[test]
        fn bracketed_paste_fills_the_field_only_when_open() {
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"cargo test"}"#);
            assert!(!s.accepts_paste_while_streaming());
            s.handle_bracketed_paste("1\n".to_string());
            assert!(rx.try_recv().is_err(), "a paste must never answer the prompt");
            assert!(s.input.is_empty());
            press(&mut s, KeyCode::Char('4'));
            assert!(s.accepts_paste_while_streaming());
            s.handle_bracketed_paste("run\nthe linter".to_string());
            let text = feedback(&s).unwrap();
            assert!(text.starts_with("run") && text.ends_with("the linter") && !text.contains('\n'), "{text:?}");
        }

        #[test]
        fn a_tool_denied_at_the_prompt_gets_its_own_labelled_row() {
            let (mut s, _rx) = state_with_prompt("bash", r#"{"command":"cargo fmt"}"#);
            press(&mut s, KeyCode::Char('4'));
            type_text(&mut s, "skip it");
            press(&mut s, KeyCode::Enter);
            s.tool_finished(
                "bash",
                true,
                "Permission denied: the user said no and told you what to do instead: skip it",
            );
            let b = s.streaming_tool_blocks.last().expect("a row for the denied tool");
            assert_eq!(b.display_label, "Bash(cargo fmt)");
            assert_eq!(b.status, ToolStatus::Error);
            assert_eq!(b.user_denial.as_deref(), Some("skip it"));
            assert!(s.denied_prompt_tools.is_empty());
            assert!(!s.streaming_text.contains("Bash()"), "{}", s.streaming_text);
        }

        #[test]
        fn an_approved_command_printing_the_denial_text_is_not_a_no() {
            let (mut s, _rx) = state_with_prompt("bash", r#"{"command":"./x.sh"}"#);
            press(&mut s, KeyCode::Char('1'));
            s.tool_started("bash", r#"{"command":"./x.sh"}"#);
            s.tool_finished(
                "bash",
                true,
                "Permission denied: the user said no and told you what to do instead: fine\n(exit code: 1)",
            );
            let b = s.streaming_tool_blocks.last().unwrap();
            assert_eq!(b.user_denial, None);
        }

        #[test]
        fn a_rule_denial_does_not_take_a_prompt_denial() {
            // One bash call denied by a rule, another turned down at the prompt, same batch.
            let (mut s, _rx) = state_with_prompt("bash", r#"{"command":"cargo fmt"}"#);
            press(&mut s, KeyCode::Char('n'));
            s.tool_finished("bash", true, "Permission denied: Requires user approval");
            assert_eq!(s.streaming_tool_blocks.last().unwrap().user_denial, None);
            s.tool_finished("bash", true, "Permission denied: User denied");
            let b = s.streaming_tool_blocks.last().unwrap();
            assert_eq!(b.user_denial.as_deref(), Some(""));
            assert_eq!(b.display_label, "Bash(cargo fmt)");
        }

        #[test]
        fn approving_does_not_leave_a_label_behind() {
            let (mut s, _rx) = state_with_prompt("bash", r#"{"command":"cargo fmt"}"#);
            press(&mut s, KeyCode::Char('1'));
            assert!(s.denied_prompt_tools.is_empty());
        }

        #[test]
        fn feedback_is_capped() {
            let (mut s, _rx) = state_with_prompt("bash", r#"{"command":"cargo test"}"#);
            press(&mut s, KeyCode::Char('4'));
            s.handle_bracketed_paste("x".repeat(PROMPT_FEEDBACK_MAX_CHARS + 50));
            assert_eq!(feedback(&s).unwrap().chars().count(), PROMPT_FEEDBACK_MAX_CHARS);
        }

        fn choices(tool: &str, args: &str) -> Vec<PromptChoice> {
            permission_options(&request(tool, args)).into_iter().map(|(c, _)| c).collect()
        }

        #[test]
        fn simple_command_offers_all_four() {
            use PromptChoice::*;
            assert_eq!(choices("bash", r#"{"command":"cargo fmt"}"#), vec![Once, Session, Always, Deny]);
            let opts = permission_options(&request("bash", r#"{"command":"cargo fmt"}"#));
            assert!(opts[2].1.contains("exactly this command"));
        }

        #[test]
        fn compound_command_offers_only_yes_or_no() {
            use PromptChoice::*;
            for cmd in ["cargo fmt && cargo test", "ls | sh", "echo $(id)", "FOO=1 make", "bash -c 'x'"] {
                let args = serde_json::json!({ "command": cmd }).to_string();
                assert_eq!(choices("bash", &args), vec![Once, Deny], "{cmd}");
            }
        }

        #[test]
        fn file_tools_name_what_is_remembered() {
            let opts = permission_options(&request("file_edit", r#"{"path":"a.rs"}"#));
            assert!(opts[1].1.contains("file edits until Rusty quits"));
            assert!(opts[2].1.contains("file edits, in every project"));
        }

        #[test]
        fn arrows_and_enter_pick_the_highlighted_choice() {
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"cargo fmt"}"#);
            press(&mut s, KeyCode::Down);
            press(&mut s, KeyCode::Down);
            press(&mut s, KeyCode::Up);
            press(&mut s, KeyCode::Enter);
            assert_eq!(rx.try_recv().unwrap(), PermissionDecision::AllowSession);
            assert!(s.permission_prompt.is_none());
        }

        #[test]
        fn number_keys_pick_directly() {
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"cargo fmt"}"#);
            press(&mut s, KeyCode::Char('3'));
            assert_eq!(rx.try_recv().unwrap(), PermissionDecision::AllowAlways);
        }

        #[test]
        fn out_of_range_number_is_ignored() {
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"a && b"}"#);
            press(&mut s, KeyCode::Char('3'));
            assert!(rx.try_recv().is_err());
            assert!(s.permission_prompt.is_some());
        }

        #[test]
        fn legacy_letter_keys_still_work() {
            let (mut s, mut rx) = state_with_prompt("file_edit", r#"{"path":"a.rs"}"#);
            press(&mut s, KeyCode::Char('y'));
            assert_eq!(rx.try_recv().unwrap(), PermissionDecision::AllowOnce);

            let (mut s, mut rx) = state_with_prompt("file_edit", r#"{"path":"a.rs"}"#);
            press(&mut s, KeyCode::Char('a'));
            assert_eq!(rx.try_recv().unwrap(), PermissionDecision::AllowSession);

            let (mut s, mut rx) = state_with_prompt("file_edit", r#"{"path":"a.rs"}"#);
            press(&mut s, KeyCode::Char('d'));
            assert_eq!(rx.try_recv().unwrap(), PermissionDecision::AllowAlways);

            let (mut s, mut rx) = state_with_prompt("file_edit", r#"{"path":"a.rs"}"#);
            press(&mut s, KeyCode::Char('n'));
            assert!(matches!(rx.try_recv().unwrap(), PermissionDecision::Deny(_)));
        }

        #[test]
        fn session_and_always_keys_do_nothing_when_not_offered() {
            let (mut s, mut rx) = state_with_prompt("bash", r#"{"command":"a && b"}"#);
            press(&mut s, KeyCode::Char('d'));
            press(&mut s, KeyCode::Char('a'));
            assert!(rx.try_recv().is_err());
            press(&mut s, KeyCode::Esc);
            assert_eq!(
                rx.try_recv().unwrap(),
                PermissionDecision::Deny("User cancelled".into())
            );
        }
    }

    mod summaries {
        use super::*;

        #[test]
        fn lines_label_singular_and_plural() {
            assert_eq!(lines_label(0), "0 lines");
            assert_eq!(lines_label(1), "1 line");
            assert_eq!(lines_label(8), "8 lines");
        }

        #[test]
        fn failed_bash_summary_skips_stderr_label() {
            let out = "STDERR:\nerror[E0599]: no variant named `Empty`\n(exit code: 101)";
            assert_eq!(
                tool_output_summary("bash", out, true),
                "error[E0599]: no variant named `Empty`"
            );
        }

        #[test]
        fn bash_summary_skips_stderr_label_on_success() {
            let out = "STDERR:\n   Compiling parse v0.1.0";
            assert_eq!(tool_output_summary("bash", out, false), "Compiling parse v0.1.0");
        }

        #[test]
        fn one_line_read_is_singular() {
            assert_eq!(tool_output_summary("file_read", "fn main() {}", false), "1 line");
        }
    }

    mod finish_streaming {
        use super::*;

        #[test]
        fn flushes_streaming_text_to_messages_as_assistant() {
            let mut s = state_with_streaming("Hello world.");
            s.finish_streaming();
            assert_eq!(s.messages.len(), 1);
            assert_eq!(s.messages[0].role, MessageRole::Assistant);
            assert_eq!(s.messages[0].content, "Hello world.");
            assert!(s.streaming_text.is_empty());
        }

        #[test]
        fn populates_heuristic_suggestion() {
            // Heuristic was removed: LLM prediction (AgentEvent::Suggestion)
            // is now the sole source. finish_streaming sets suggestion to None.
            let mut s = state_with_streaming("Done.\nWhat should we test next?");
            s.finish_streaming();
            assert_eq!(s.input_suggestion, None);
        }

        #[test]
        fn snapshots_input_at_response_complete() {
            let mut s = state_with_streaming("Response.");
            s.input = "partial user input".to_string();
            s.finish_streaming();
            assert_eq!(s.input_at_response_complete, "partial user input");
        }

        #[test]
        fn no_suggestion_for_response_without_usable_line() {
            let mut s = state_with_streaming("###\n***");
            s.finish_streaming();
            assert!(s.input_suggestion.is_none());
            // Still flushed to messages.
            assert_eq!(s.messages.len(), 1);
        }

        #[test]
        fn empty_streaming_text_pushes_nothing_but_snapshots_input() {
            let mut s = AppState::default();
            s.is_streaming = true;
            s.input = "leftover".to_string();
            s.finish_streaming();
            assert!(s.messages.is_empty());
            assert!(s.input_suggestion.is_none());
            assert_eq!(s.input_at_response_complete, "leftover");
            assert!(!s.is_streaming);
        }

        #[test]
        fn clears_streaming_state_flags() {
            let mut s = state_with_streaming("Text.");
            s.is_thinking = true;
            s.thinking_expanded = true;
            s.finish_streaming();
            assert!(!s.is_streaming);
            assert!(!s.is_thinking);
            assert!(!s.thinking_expanded);
            assert!(s.thinking_text.is_empty());
            assert!(s.pending_tools.is_empty());
        }
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;
    use rusty_core::{ModelEntry, PermissionMode, ProviderType};

    fn entry(name: &str, model: &str) -> ModelEntry {
        ModelEntry {
            group: "Kimi".into(),
            name: name.into(),
            provider: ProviderType::OpenAI,
            api_base: "https://api.example.com/v1".into(),
            model: model.into(),
            available_models: vec![model.into(), "fast-1".into(), "extra-1".into()],
            max_tokens: 32_768,
            temperature: None,
            thinking_budget: Some(4096),
            extra_headers: Some(std::collections::HashMap::from([(
                "X-Test".to_string(),
                "1".to_string(),
            )])),
            context_window: Some(262_144),
            fast_model: Some("fast-1".into()),
        }
    }

    fn app() -> AppState {
        AppState {
            settings_overlay: Some(
                SettingsState::new(
                    vec![entry("main", "model-a"), entry("spare", "model-b")],
                    "main".into(),
                    None,
                    PermissionMode::Default,
                )
                .with_keys_saved(vec!["main".into()]),
            ),
            ..AppState::default()
        }
    }

    fn press(app: &mut AppState, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn type_text(app: &mut AppState, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    #[test]
    fn editing_keeps_fields_the_form_does_not_show() {
        let original = entry("main", "model-a");
        let built = ModelFormState::new_edit(&original, true).build_entry().unwrap();
        assert_eq!(built.group, "Kimi");
        assert_eq!(built.extra_headers, original.extra_headers);
        assert_eq!(built.context_window, Some(262_144));
        assert_eq!(built.fast_model.as_deref(), Some("fast-1"));
        assert_eq!(built.available_models, original.available_models);
        assert_eq!(built.thinking_budget, Some(4096));
        assert_eq!(built.max_tokens, 32_768);
    }

    #[test]
    fn form_checks_url_and_numbers() {
        let mut form = ModelFormState::new_edit(&entry("main", "model-a"), false);
        form.set(ModelFormField::ApiBase, "api.example.com");
        assert_eq!(form.build_entry().unwrap_err().0, ModelFormField::ApiBase);
        form.set(ModelFormField::ApiBase, "http://local-llm:8000/v1");
        form.set(ModelFormField::Temperature, "2.5");
        assert!(form.build_entry().unwrap_err().1.contains("between 0 and 2"));
        form.set(ModelFormField::Temperature, "");
        form.set(ModelFormField::ContextWindow, "1_000_000");
        assert_eq!(form.build_entry().unwrap().context_window, Some(1_000_000));
        form.set(ModelFormField::MaxTokens, "lots");
        assert_eq!(
            form.build_entry().unwrap_err(),
            (ModelFormField::MaxTokens, "Max reply must be a whole number".to_string())
        );
    }

    #[test]
    fn form_cursor_moves_by_characters() {
        let mut app = app();
        press(&mut app, KeyCode::Char('e'));
        press(&mut app, KeyCode::Char('u'));
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        type_text(&mut app, "模型é");
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        type_text(&mut app, "d");
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Delete);
        let form = app.model_form.as_ref().unwrap();
        // "d" goes into the name rather than starting a delete.
        assert_eq!(form.get(ModelFormField::Name), "dé");
    }

    #[test]
    fn esc_in_the_form_goes_back_to_settings() {
        let mut app = app();
        press(&mut app, KeyCode::Char('a'));
        assert!(app.model_form.is_some());
        press(&mut app, KeyCode::Esc);
        assert!(app.model_form.is_none());
        assert!(app.settings_overlay.is_some());
    }

    #[test]
    fn delete_asks_first() {
        let mut app = app();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('d'));
        let s = app.settings_overlay.as_ref().unwrap();
        assert_eq!(s.confirm_delete.as_deref(), Some("spare"));
        assert!(app.pending_commands.is_empty());
        // Anything but y keeps it.
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(app.settings_overlay.as_ref().unwrap().models.len(), 2);
        assert!(app.pending_commands.is_empty());
        press(&mut app, KeyCode::Char('d'));
        press(&mut app, KeyCode::Char('y'));
        let s = app.settings_overlay.as_ref().unwrap();
        assert_eq!(s.models.len(), 1);
        assert_eq!(s.selected, 0);
        assert!(matches!(
            app.pending_commands.pop_front(),
            Some(TuiCommand::DeleteModel(name)) if name == "spare"
        ));
    }

    #[test]
    fn the_model_in_use_is_not_deleted() {
        let mut app = app();
        press(&mut app, KeyCode::Char('d'));
        let s = app.settings_overlay.as_ref().unwrap();
        assert!(s.confirm_delete.is_none());
        assert!(s.notice.as_deref().unwrap().contains("in use"));
    }

    #[test]
    fn saving_a_rename_updates_the_list_and_keeps_the_key() {
        let mut app = app();
        press(&mut app, KeyCode::Char('e'));
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        type_text(&mut app, "kimi");
        press(&mut app, KeyCode::Enter);
        assert!(app.model_form.is_none());
        let s = app.settings_overlay.as_ref().unwrap();
        assert_eq!(s.models[0].name, "kimi");
        assert_eq!(s.active_model_name, "kimi");
        assert!(s.key_saved("kimi"));
        assert!(!s.key_saved("main"));
        assert!(matches!(
            app.pending_commands.pop_front(),
            Some(TuiCommand::UpdateModel(old, e)) if old == "main" && e.name == "kimi"
        ));
        // No key was typed, so none is sent.
        assert!(app.pending_commands.is_empty());
    }

    #[test]
    fn a_duplicate_name_is_refused() {
        let mut app = app();
        press(&mut app, KeyCode::Char('e'));
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        type_text(&mut app, "spare");
        press(&mut app, KeyCode::Enter);
        let form = app.model_form.as_ref().unwrap();
        assert!(form.error.as_deref().unwrap().contains("already"));
        assert!(app.pending_commands.is_empty());
    }

    #[test]
    fn a_pasted_key_goes_into_the_form_not_the_chat() {
        let mut app = app();
        press(&mut app, KeyCode::Char('e'));
        for _ in 0..3 {
            press(&mut app, KeyCode::Tab);
        }
        assert_eq!(app.model_form.as_ref().unwrap().field(), ModelFormField::ApiKey);
        app.handle_bracketed_paste("sk-test\n".into());
        assert_eq!(app.model_form.as_ref().unwrap().get(ModelFormField::ApiKey), "sk-test");
        assert!(app.input.is_empty());
        // Control characters and escape sequences don't get in.
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        app.handle_bracketed_paste(" sk-\x1b[31ma\tb\r\n".into());
        assert_eq!(app.model_form.as_ref().unwrap().get(ModelFormField::ApiKey), "sk-a b");
        // The format field takes no text.
        press(&mut app, KeyCode::BackTab);
        press(&mut app, KeyCode::BackTab);
        app.handle_bracketed_paste("Anthropic".into());
        assert_eq!(app.model_form.as_ref().unwrap().get(ModelFormField::Provider), "OpenAI");
        assert!(app.input.is_empty());
    }

    #[test]
    fn moving_a_saved_key_to_another_host_asks_first() {
        let mut app = app();
        press(&mut app, KeyCode::Char('e'));
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Tab);
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        type_text(&mut app, "https://other.example.net/v1");
        press(&mut app, KeyCode::Enter);
        let form = app.model_form.as_ref().expect("form stays open");
        assert!(form.error.as_deref().unwrap().contains("other.example.net"));
        assert_eq!(form.field(), ModelFormField::ApiKey);
        assert!(app.pending_commands.is_empty());
        // A second enter allows it.
        press(&mut app, KeyCode::Enter);
        assert!(app.model_form.is_none());
        assert!(matches!(app.pending_commands.pop_front(), Some(TuiCommand::UpdateModel(..))));
    }

    #[test]
    fn a_new_key_or_same_host_does_not_ask() {
        // Same host, different path.
        let mut form = ModelFormState::new_edit(&entry("main", "model-a"), true);
        form.set(ModelFormField::ApiBase, "https://api.example.com/v2");
        assert_eq!(form.key_moves_to(&form.build_entry().unwrap()), None);
        // A new key typed for the new host.
        form.set(ModelFormField::ApiBase, "https://other.example.net/v1");
        form.set(ModelFormField::ApiKey, "sk-new");
        assert_eq!(form.key_moves_to(&form.build_entry().unwrap()), None);
        // No key saved: nothing to move.
        let mut form = ModelFormState::new_edit(&entry("spare", "model-b"), false);
        form.set(ModelFormField::ApiBase, "https://other.example.net/v1");
        assert_eq!(form.key_moves_to(&form.build_entry().unwrap()), None);
    }

    #[test]
    fn settings_without_the_form_drops_a_paste() {
        let mut app = app();
        app.handle_bracketed_paste("sk-test".into());
        assert!(app.input.is_empty());
        assert!(app.model_form.is_none());
    }

    #[test]
    fn adding_with_a_key_sends_both() {
        let mut app = app();
        press(&mut app, KeyCode::Char('a'));
        type_text(&mut app, "local");
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Char('x')); // ignored on the format field
        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "http://local-llm:8000/v1");
        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "secret");
        press(&mut app, KeyCode::Tab);
        type_text(&mut app, "qwen");
        press(&mut app, KeyCode::Enter);
        assert!(app.model_form.is_none());
        let s = app.settings_overlay.as_ref().unwrap();
        assert_eq!(s.models.len(), 3);
        assert_eq!(s.selected, 2);
        assert!(s.key_saved("local"));
        assert_eq!(s.models[2].group, "My models");
        assert_eq!(s.models[2].provider, ProviderType::OpenAI);
        assert!(matches!(app.pending_commands.pop_front(), Some(TuiCommand::AddModel(e)) if e.model == "qwen"));
        assert!(matches!(
            app.pending_commands.pop_front(),
            Some(TuiCommand::SetModelApiKey(n, k)) if n == "local" && k == "secret"
        ));
    }
}

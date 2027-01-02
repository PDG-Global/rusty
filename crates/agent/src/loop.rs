// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

use futures::future::join_all;
use futures::StreamExt;
use rusty_core::permissions::{
    classify_bash_command, make_allow_key, ApprovalMode, BashClassification, PermissionDecision,
    PermissionLevel, PermissionRequest,
};
use rusty_core::{
    CancelToken, Config, ContentBlock, Message, PermissionMode, Role, RustyError, UsageInfo,
};
use rusty_core::{level_to_budget, ThinkingLevel};
use rusty_provider::{LlmProvider, MessageRequest, StreamEvent};
use rusty_tools::{Tool, ToolContext, ToolResult};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;
use tracing::{debug, trace, warn};

use crate::compact::maybe_compact;

/// Max characters for a tool result stored in conversation history.
/// Large outputs are truncated to prevent context bloat.
const MAX_TOOL_OUTPUT_CHARS: usize = 16_000;

/// Max retries for transient/retryable API errors.
const MAX_RETRIES: u32 = 3;

/// Truncate text at a line boundary to keep output readable.
/// Unlike a raw byte-slice, this never cuts mid-line or mid-UTF8 char.
fn smart_truncate_output(text: &str, max_chars: usize) -> String {
    if text.len() <= max_chars {
        return text.to_string();
    }

    // Find a safe byte boundary at or before max_chars to avoid panicking
    // when max_chars falls in the middle of a multi-byte UTF-8 character.
    let safe = text.floor_char_boundary(max_chars);
    let slice = &text[..safe];
    let cut_at = slice.rfind('\n').unwrap_or(safe);

    format!(
        "{}\n\n... (output truncated, showing {} of {} chars)",
        &text[..cut_at],
        cut_at,
        text.len(),
    )
}

/// Callback for streaming text deltas to the UI
pub type TextCallback = Box<dyn Fn(&str) + Send + Sync>;
/// Callback for streaming thinking/reasoning deltas
pub type ThinkingCallback = Box<dyn Fn(&str) + Send + Sync>;
/// Callback for the question tool — receives (header, full_prompt), returns user's answer
pub type QuestionCallback = rusty_tools::QuestionCallback;

/// Status of a tool execution, sent to the TUI
pub enum ToolStatus {
    Running { arguments: String },
    Done { output: String },
    Error { output: String },
}

/// Callback for tool execution status — receives name and status
pub type ToolCallback = Box<dyn Fn(&str, ToolStatus) + Send + Sync>;

/// Structured tool event with the call's id — for machine-readable
/// consumers that must correlate a tool use with its result.
pub enum ToolEvent {
    Started {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    Finished {
        id: String,
        name: String,
        output: String,
        is_error: bool,
    },
}

/// Callback for structured tool events — receives start/finish events
/// carrying the call's id, in execution order.
pub type ToolEventCallback = Box<dyn Fn(ToolEvent) + Send + Sync>;
/// Callback for token usage updates — receives (total_input, total_output, current_context_tokens, cached_tokens)
pub type UsageCallback = Box<dyn Fn(u32, u32, u32, u32) + Send + Sync>;
/// Callback for thinking level changes
pub type ThinkingLevelCallback = Box<dyn Fn(Option<ThinkingLevel>) + Send + Sync>;
/// Callback for permission requests — receives a request, returns a decision future
pub type PermissionCallback = Arc<
    dyn Fn(PermissionRequest) -> Pin<Box<dyn Future<Output = PermissionDecision> + Send>>
        + Send
        + Sync,
>;

pub struct Agent {
    provider: Arc<dyn LlmProvider>,
    /// Cheaper model of the same provider for background work (follow-up
    /// suggestions, checkpoints, compaction summaries). Main turns never use it.
    fast_provider: Option<Arc<dyn LlmProvider>>,
    tools: HashMap<String, Arc<dyn Tool>>,
    config: Config,
    working_dir: PathBuf,
    messages: Vec<Message>,
    system_prompt: String,
    /// Base system prompt without plan context (used to rebuild with fresh plan each turn).
    base_system_prompt: String,
    total_usage: UsageInfo,
    /// The input token count from the most recent API call (current context size).
    /// Unlike `total_usage.input_tokens`, this is NOT accumulated across turns.
    current_context_tokens: u32,
    permission_mode: PermissionMode,
    approval_mode: ApprovalMode,
    max_turns: u32,
    permission_callback: Option<PermissionCallback>,
    question_callback: Option<QuestionCallback>,
    session_allowlist: HashSet<String>,
    permanent_allowlist: HashSet<String>,
    /// Task registry (SQLite-backed). Replaces the old Plan system.
    task_registry: Option<Arc<rusty_core::task::TaskRegistry>>,
    /// Session ID for task registry queries.
    session_id: String,
    /// The mode to return to once planning ends. Recorded whenever Plan is
    /// entered from another mode; Default if unknown.
    pre_plan_mode: PermissionMode,
    /// How many consecutive turns the model has stopped without making any
    /// write/execute changes. Used to escalate nudges when the model is stuck
    /// in a research loop.
    consecutive_read_turns: u32,
    /// Total file_read tool calls executed this run. Used to prevent context
    /// bloat from endless research loops where the model reads every file.
    file_reads_this_run: u32,
    /// Tool calls already executed in the current turn. Prevents duplicate
    /// tool calls within a single LLM step (e.g. reading the same file twice).
    dedup_keys_this_turn: HashSet<String>,
    /// Turns since the last todowrite tool call. Used to inject a gentle
    /// reminder when the model has not updated its task list recently.
    turns_since_todowrite: u32,
    /// Highest checkpoint tier executed in the current context growth cycle.
    /// Resets after tier 3 (full compaction) shrinks the context.
    last_checkpoint_tier: crate::compact::CheckpointTier,
    /// Path to the session-scoped notes scratchpad file.
    notes_path: Option<PathBuf>,
    /// Path to the session-scoped checkpoint file.
    checkpoint_path: Option<PathBuf>,
    /// Background checkpoint writer state.
    writer_state: crate::checkpoint_writer::CheckpointWriterState,
    /// Number of times the task gate has forced a re-entry this run.
    /// Capped at MAX_TASK_GATE_REENTRIES to prevent infinite loops.
    task_gate_reentries: u32,
}

/// Maximum times the task gate can force a re-entry before allowing the agent
/// to stop with incomplete tasks. Raised from 3 to give complex multi-step tasks
/// more room to complete.
const MAX_TASK_GATE_REENTRIES: u32 = 6;

/// Reason given when plan mode denies a write or execute call.
pub const PLAN_MODE_DENIAL: &str =
    "Plan mode is read-only. Investigate, then call exit_plan_mode with your plan.";

/// System prompt section added while planning.
const PLAN_MODE_PROMPT: &str = "## Plan Mode\n\n\
    You are planning, not implementing. Research the codebase using read-only tools; \
    explore sub-agents are allowed. Do not attempt edits or other changes: they will be \
    denied. When you are ready, call exit_plan_mode with the complete plan in the `plan` \
    field, written in markdown as numbered steps. The user will then approve it, or send \
    feedback for you to revise the plan.";

/// Max "keep going" nudges per run when the model stops after making progress.
const MAX_AUTO_CONTINUES: u32 = 3;

/// Max retries per run when the model returns an empty (or reasoning-only) response.
const MAX_EMPTY_RESPONSE_RETRIES: u32 = 2;

/// Max automatic continuations per run when a text response is cut off by max_tokens.
const MAX_TRUNCATION_CONTINUES: u32 = 3;

/// Abort a turn if the stream produces no content (text, thinking or tool deltas)
/// for this long. Guards against keepalive-only streams without capping long generations.
const MAX_NO_PROGRESS_DURATION: Duration = Duration::from_secs(300);

#[derive(Default)]
pub struct AgentCallbacks<'a> {
    pub on_text: Option<&'a TextCallback>,
    pub on_thinking: Option<&'a ThinkingCallback>,
    pub on_tool: Option<&'a ToolCallback>,
    pub on_tool_event: Option<&'a ToolEventCallback>,
    pub on_usage: Option<&'a UsageCallback>,
    pub on_thinking_level: Option<&'a ThinkingLevelCallback>,
    pub on_question: Option<&'a QuestionCallback>,
    pub cancel: Option<&'a CancelToken>,
}

impl Agent {
    pub fn new(
        provider: Arc<dyn LlmProvider>,
        tools: Vec<Box<dyn Tool>>,
        config: Config,
        working_dir: PathBuf,
        system_prompt: String,
    ) -> Self {
        let tool_map: HashMap<String, Arc<dyn Tool>> = tools
            .into_iter()
            .map(|t| (t.name().to_string(), Arc::from(t)))
            .collect();

        let max_turns = config.max_turns;

        Self {
            provider,
            fast_provider: None,
            tools: tool_map,
            config,
            working_dir,
            messages: Vec::new(),
            base_system_prompt: system_prompt.clone(),
            system_prompt,
            total_usage: UsageInfo::default(),
            current_context_tokens: 0,
            permission_mode: PermissionMode::Default,
            approval_mode: ApprovalMode::Default,
            max_turns,
            permission_callback: None,
            question_callback: None,
            session_allowlist: HashSet::new(),
            permanent_allowlist: HashSet::new(),
            task_registry: None,
            session_id: String::new(),
            pre_plan_mode: PermissionMode::Default,
            consecutive_read_turns: 0,
            file_reads_this_run: 0,
            dedup_keys_this_turn: HashSet::new(),
            turns_since_todowrite: 0,
            last_checkpoint_tier: crate::compact::CheckpointTier::None,
            notes_path: None,
            checkpoint_path: None,
            writer_state: crate::checkpoint_writer::CheckpointWriterState::new(),
            task_gate_reentries: 0,
        }
    }

    /// Set the permission mode. Entering Plan from another mode records that
    /// mode so approval (or `exit_plan_mode()`) can restore it.
    ///
    /// The `BypassPermissions` + `Yolo` combination is refused: the
    /// startup gate forbids it (bypass removes the permission checks and
    /// yolo the approval prompts, leaving nothing), and a later mode
    /// change must not slip past that gate. The mode is left unchanged.
    pub fn set_permission_mode(&mut self, mode: PermissionMode) {
        if mode == PermissionMode::BypassPermissions && self.approval_mode == ApprovalMode::Yolo {
            warn!(
                "refusing to enter BypassPermissions under yolo: together the two \
                 modes leave nothing to guard the paths that get code execution later"
            );
            return;
        }
        if mode == PermissionMode::Plan && self.permission_mode != PermissionMode::Plan {
            self.pre_plan_mode = self.permission_mode;
        } else if mode != PermissionMode::Plan {
            // Leaving plan mode other than through approval forgets the earlier
            // mode, so a later approval can't restore a stale bypass.
            self.pre_plan_mode = PermissionMode::Default;
        }
        self.permission_mode = mode;
    }

    pub fn permission_mode(&self) -> PermissionMode {
        self.permission_mode
    }

    /// How the prompt tier answers.
    pub fn approval_mode(&self) -> ApprovalMode {
        self.approval_mode
    }

    /// Set how the interactive approval tier answers. `Yolo` skips the
    /// prompt tier only — plan mode, protected-path refusals, rule denies
    /// and the OS sandbox run before it and are untouched.
    ///
    /// `Yolo` is refused while `BypassPermissions` is the current mode or
    /// the mode planning will return to, for the same reason the startup
    /// gate forbids the combination (see [`Self::set_permission_mode`]);
    /// the mode is left unchanged.
    pub fn set_approval_mode(&mut self, mode: ApprovalMode) {
        if mode == ApprovalMode::Yolo
            && (self.permission_mode == PermissionMode::BypassPermissions
                || self.pre_plan_mode == PermissionMode::BypassPermissions)
        {
            warn!(
                "refusing yolo with BypassPermissions current or pending: together the two \
                 modes leave nothing to guard the paths that get code execution later"
            );
            return;
        }
        self.approval_mode = mode;
    }

    /// The mode that planning will return to.
    pub fn pre_plan_mode(&self) -> PermissionMode {
        self.pre_plan_mode
    }

    /// True while the agent is in plan mode (read-only investigation).
    pub fn is_planning(&self) -> bool {
        self.permission_mode == PermissionMode::Plan
    }

    pub fn set_max_turns(&mut self, max_turns: u32) {
        self.max_turns = max_turns;
    }

    pub fn enter_plan_mode(&mut self) {
        self.set_permission_mode(PermissionMode::Plan);
    }

    /// Leave plan mode without approval flow, restoring the previous mode.
    pub fn exit_plan_mode(&mut self) {
        if self.is_planning() {
            // Through the setter: the bypass + yolo pair is refused there
            // whatever route the modes took to get here. The setters
            // already make the pair unreachable; this keeps every mode
            // change on the one checked route.
            self.set_permission_mode(self.pre_plan_mode);
        }
    }

    pub fn set_permission_callback(&mut self, cb: PermissionCallback) {
        self.permission_callback = Some(cb);
    }

    pub fn set_question_callback(&mut self, cb: QuestionCallback) {
        self.question_callback = Some(cb);
    }

    pub fn question_callback(&self) -> Option<&QuestionCallback> {
        self.question_callback.as_ref()
    }

    pub fn set_permanent_allowlist(&mut self, allowlist: HashSet<String>) {
        self.permanent_allowlist = allowlist;
    }

    /// Set the task registry for this agent.
    pub fn set_task_registry(&mut self, registry: Arc<rusty_core::task::TaskRegistry>, session_id: String) {
        self.task_registry = Some(registry);
        self.session_id = session_id;
    }

    /// Switch the session this agent tracks tasks under (e.g. after /resume).
    pub fn set_session_id(&mut self, session_id: String) {
        self.session_id = session_id;
    }

    /// True when the session has a task list and every task in it is finished.
    /// The model has then tracked the work to completion, so a "keep going"
    /// nudge would only cost an extra turn.
    fn all_tasks_complete(&self) -> bool {
        let Some(registry) = &self.task_registry else {
            return false;
        };
        let tasks = registry.list(&self.session_id, None, true).unwrap_or_default();
        !tasks.is_empty() && tasks.iter().all(|t| t.status.is_terminal())
    }

    /// The current session's task list, rendered as `T1 (open): summary` lines.
    pub fn render_tasks(&self) -> String {
        self.task_registry
            .as_ref()
            .map(|r| r.render_for_tool_output(&self.session_id))
            .unwrap_or_default()
    }

    /// Set the path to the session-scoped notes scratchpad file.
    pub fn set_notes_path(&mut self, path: PathBuf) {
        self.notes_path = Some(path);
    }

    /// Set the path to the session-scoped checkpoint file.
    pub fn set_checkpoint_path(&mut self, path: PathBuf) {
        self.checkpoint_path = Some(path);
    }

    /// Refresh the system prompt, including the current task list so the model
    /// always sees up-to-date task state (it survives compaction and resume).
    async fn refresh_system_prompt(&mut self) {
        let mut prompt = self.base_system_prompt.clone();
        // Inject permission-mode guidance so the model knows whether it should
        // be autonomous or wait for approvals.
        if let Some(mode_text) =
            rusty_core::permissions::permission_mode_prompt(self.permission_mode)
        {
            prompt.push_str("\n\n");
            prompt.push_str(mode_text);
        }
        if self.is_planning() {
            prompt.push_str("\n\n");
            prompt.push_str(PLAN_MODE_PROMPT);
        }

        if let Some(registry) = &self.task_registry {
            let tasks = registry.format_for_prompt(&self.session_id);
            if !tasks.is_empty() {
                prompt.push_str("\n\n");
                prompt.push_str(&tasks);
                prompt.push_str(
                    "\nUpdate this list with todowrite when a task changes state, batching \
                     changes into one call.",
                );
            }
        }

        // Checkpoint context is injected as a synthetic user message at the
        // rebuild boundary (in the compaction block of `run()`), not here.
        // This matches MiMo Code's architecture where rebuild context is a
        // user message, not part of the system prompt.

        self.system_prompt = prompt;
    }

    /// Set (or clear) the fast provider used for background work.
    pub fn set_fast_provider(&mut self, provider: Option<Arc<dyn LlmProvider>>) {
        self.fast_provider = provider;
    }

    /// Provider for background work: the fast one if set, else the main provider.
    fn background_provider(&self) -> &dyn LlmProvider {
        match &self.fast_provider {
            Some(p) => &**p,
            None => &*self.provider,
        }
    }

    /// Replace the LLM provider at runtime (used for model switching).
    pub fn set_provider(&mut self, provider: Arc<dyn LlmProvider>) {
        self.provider = provider;
    }

    /// Mutable access to the agent's config (e.g. to update model name).
    pub fn config_mut(&mut self) -> &mut Config {
        &mut self.config
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn messages_mut(&mut self) -> &mut Vec<Message> {
        &mut self.messages
    }

    /// Reset conversation and task state (used by /clear).
    pub async fn clear_state(&mut self) {
        self.messages.clear();
        self.exit_plan_mode();
        self.file_reads_this_run = 0;
        // Task registry persists across clears — tasks are not wiped on /clear.
    }

    /// Force-compact the conversation history, summarizing older messages.
    /// Returns true if compaction actually happened.
    pub async fn compact(&mut self) -> Result<bool, RustyError> {
        // Take messages out to avoid borrow conflicts with provider
        let mut msgs = std::mem::take(&mut self.messages);
        let plan_text = if let Some(registry) = &self.task_registry {
            let text = registry.render_for_tool_output(&self.session_id);
            if text.is_empty() || text == "No tasks." {
                None
            } else {
                Some(text)
            }
        } else {
            None
        };
        let result = crate::compact::force_compact(
            &mut msgs,
            self.background_provider(),
            &self.system_prompt,
            plan_text.as_deref(),
            self.notes_path.as_deref(),
            self.checkpoint_path.as_deref(),
        )
        .await;
        self.messages = msgs;
        // Reset checkpoint tier after forced compaction
        self.last_checkpoint_tier = crate::compact::CheckpointTier::None;
        result
    }

    pub fn total_usage(&self) -> &UsageInfo {
        &self.total_usage
    }

    /// Rough token estimation for the current prompt.
    /// Counts all message content (including tool results and tool use blocks),
    /// the system prompt, and tool definitions with overhead.
    fn estimate_input_tokens(&self) -> u32 {
        let mut chars = 0usize;

        // System prompt
        chars += self.system_prompt.len();

        // Messages: count ALL content blocks, not just text
        for msg in &self.messages {
            // Role overhead (~4 tokens per message)
            chars += 16;
            match &msg.content {
                rusty_core::MessageContent::Text(text) => {
                    chars += text.len();
                }
                rusty_core::MessageContent::Blocks(blocks) => {
                    for block in blocks {
                        match block {
                            rusty_core::ContentBlock::Text { text } => {
                                chars += text.len();
                            }
                            rusty_core::ContentBlock::Thinking { thinking } => {
                                chars += thinking.len();
                            }
                            rusty_core::ContentBlock::ToolUse { id, name, input } => {
                                // Tool call overhead
                                chars += id.len() + name.len();
                                chars += input.to_string().len();
                                chars += 32; // wrapper overhead
                            }
                            rusty_core::ContentBlock::ToolResult {
                                content,
                                tool_use_id,
                                ..
                            } => {
                                chars += content.len();
                                chars += tool_use_id.len();
                                chars += 32; // wrapper overhead
                            }
                            rusty_core::ContentBlock::Image { .. } => {
                                chars += 256; // rough estimate for image data
                            }
                        }
                    }
                }
            }
        }

        // Tool definitions: name + description + JSON schema + overhead
        for tool in self.tools.values() {
            chars += tool.name().len();
            chars += tool.description().len();
            chars += tool.input_schema().to_string().len();
            chars += 64; // wrapper overhead per tool
        }

        // Simple heuristic: ~4 chars per token, with a 1.2x multiplier for
        // JSON serialization and API overhead.
        ((chars as f64 * 1.2 / 4.0).ceil() as u32).max(1)
    }

    /// Send a minimal non-streaming request to verify the provider connection.
    /// Returns the model's response text on success, or an error describing
    /// what went wrong (auth, endpoint, model ID, etc.).
    pub async fn test_connection(&self) -> Result<String, RustyError> {
        let request = MessageRequest {
            model: self.config.model.clone(),
            system: None,
            messages: vec![Message::user("Respond with exactly the word pong.")],
            tools: vec![],
            max_tokens: 16,
            temperature: Some(0.0),
            thinking_budget: None,
        };
        let response = self.provider.create_message(request).await?;
        let text = response
            .content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("");
        Ok(text)
    }

    /// Predict the user's most likely next message based on the last turn.
    /// Makes a lightweight non-streaming LLM call with only the last user +
    /// assistant pair. Returns `None` if the call fails, times out, or produces
    /// nothing usable. Matches MiMo Code's predict() architecture.
    /// Generate a short prediction of the user's next message (best effort).
    pub async fn generate_followup_suggestion(&self) -> Option<String> {
        self.followup_suggestion_job()?.run().await
    }

    /// Build the follow-up suggestion request without running it, so callers can
    /// release the agent before the (slow) background call.
    pub fn followup_suggestion_job(&self) -> Option<FollowupJob> {
        debug!("[suggest] generate_followup_suggestion called, messages={}", self.messages.len());

        // Find the last user message and its answering assistant message.
        let last_user_idx = self.messages.iter().rposition(|m| m.role == Role::User)?;
        let last_user = &self.messages[last_user_idx];
        // The assistant response is the message right after the last user message.
        let last_assistant = self.messages.get(last_user_idx + 1).filter(|m| m.role == Role::Assistant)?;

        let system = "You predict the single most likely next message a user will send to a \
            coding assistant, based on the conversation so far. Output only that next message \
            as one short, natural first-person request (what the user would type). \
            No preamble, no quotes, no explanation, no markdown. Keep it under 100 characters.";

        let nudge = Message::user(
            "Based on the conversation above, write the user's most likely next message:",
        );

        let provider = self.fast_provider.clone().unwrap_or_else(|| self.provider.clone());
        // Use the background provider's own model name, never the main model.
        let request = MessageRequest {
            model: provider.model().to_string(),
            system: Some(system.to_string()),
            messages: vec![last_user.clone(), last_assistant.clone(), nudge],
            tools: vec![],
            max_tokens: 80,
            temperature: Some(0.4),
            thinking_budget: None,
        };
        Some(FollowupJob { provider, request })
    }

    /// Extract details of incomplete tasks from the most recent `todowrite` call.
    /// Returns a vec of (status, content) pairs for tasks that are not completed/cancelled.
    #[allow(dead_code)] // replaced by task_gate_check; kept for future use
    fn incomplete_task_details(&self) -> Vec<(String, String)> {
        for msg in self.messages.iter().rev().take(10) {
            if msg.role != Role::Assistant {
                continue;
            }
            for block in msg.content_blocks() {
                if let ContentBlock::ToolUse { name, input, .. } = block {
                    if name == "todowrite" {
                        if let Some(todos) = input.get("todos").and_then(|v| v.as_array()) {
                            let incomplete: Vec<(String, String)> = todos
                                .iter()
                                .filter_map(|t| {
                                    // Default to "pending" when status is missing (it's
                                    // optional in the schema and most models omit it).
                                    let status = t
                                        .get("status")
                                        .and_then(|s| s.as_str())
                                        .unwrap_or("pending");
                                    if status == "completed" || status == "cancelled" {
                                        return None;
                                    }
                                    let content = t.get("content")?.as_str()?.to_string();
                                    Some((status.to_string(), content))
                                })
                                .collect();
                            if !incomplete.is_empty() {
                                return incomplete;
                            }
                            return vec![];
                        }
                    }
                }
            }
        }
        vec![]
    }

    /// Task gate check: reads incomplete tasks directly from the registry and decides
    /// whether to force a re-entry. Returns `Some(reentry_message)` if the agent
    /// should continue, or `None` if it's allowed to stop.
    ///
    /// This is the Rusty equivalent of MiMo's TaskGate.decide(). It reads from
    /// the authoritative registry (not message history), lists specific
    /// incomplete tasks, and enforces a re-entry cap.
    async fn task_gate_check(&mut self) -> Option<String> {
        let incomplete = if let Some(registry) = &self.task_registry {
            registry.incomplete_details(&self.session_id)
        } else {
            return None;
        };

        if self.task_gate_reentries >= MAX_TASK_GATE_REENTRIES {
            warn!(
                "Task gate: cap exceeded ({}), allowing stop with {} incomplete tasks",
                MAX_TASK_GATE_REENTRIES,
                incomplete.len(),
            );
            return None;
        }

        let result = task_gate_decide(&incomplete);
        if result.is_some() {
            self.task_gate_reentries += 1;
        }
        result
    }

    /// Run the exit_plan_mode approval flow. Returns the tool result and, when
    /// the run must end (no way to ask the user), the text to return to the caller.
    async fn handle_exit_plan_mode(
        &mut self,
        arguments: &str,
        on_text: Option<&TextCallback>,
        on_question: Option<&QuestionCallback>,
    ) -> (ToolResult, Option<String>) {
        if !self.is_planning() {
            return (
                ToolResult::error(
                    "Not in plan mode. exit_plan_mode only presents a plan for approval while planning."
                        .to_string(),
                ),
                None,
            );
        }
        let input: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
        let plan = input["plan"].as_str().unwrap_or("").trim().to_string();
        if plan.is_empty() {
            return (
                ToolResult::error("Provide the full plan in the plan field.".to_string()),
                None,
            );
        }

        if let Some(cb) = on_text {
            cb(&format!("\n\n**Proposed plan**\n\n{plan}\n\n"));
        }

        let Some(ask) = on_question else {
            return (
                ToolResult::success(
                    "Plan recorded. Waiting for the user to approve it before any changes are made."
                        .to_string(),
                ),
                Some(plan),
            );
        };

        // Returning to bypass is only offered, explicitly, to a session that was in
        // bypass before planning; the other choices are always honoured as chosen.
        let bypass_offered = self.pre_plan_mode == PermissionMode::BypassPermissions;
        let mut prompt = String::from(
            "Approve this plan?\n\
             1. Approve and auto-accept edits\n\
             2. Approve and ask before edits\n\
             3. Keep planning (type feedback)",
        );
        if bypass_offered {
            prompt.push_str("\n4. Approve and return to bypass mode (no approvals)");
        }
        let answer = ask("Plan approval", &prompt).await;

        let new_mode = match parse_plan_answer(&answer) {
            PlanAnswer::Feedback(feedback) => {
                let feedback = if feedback.is_empty() {
                    "no details given".to_string()
                } else {
                    feedback
                };
                return (
                    ToolResult::success(format!(
                        "The user wants changes before approving: {feedback}. \
                         Revise the plan and call exit_plan_mode again."
                    )),
                    None,
                );
            }
            PlanAnswer::AutoAcceptEdits => PermissionMode::AcceptEdits,
            PlanAnswer::AskBeforeEdits => PermissionMode::Default,
            PlanAnswer::ReturnToBypass if bypass_offered => PermissionMode::BypassPermissions,
            PlanAnswer::ReturnToBypass => {
                return (
                    ToolResult::success(
                        "The user's answer was not one of the offered options. Stay in plan mode \
                         and call exit_plan_mode again."
                            .to_string(),
                    ),
                    None,
                );
            }
        };
        // Through the setter: the bypass + yolo pair is refused there
        // whatever route the modes took to get here.
        self.set_permission_mode(new_mode);
        self.pre_plan_mode = PermissionMode::Default;
        self.create_tasks_from_plan(&plan);
        debug!("Plan approved; permission mode is now {:?}", new_mode);
        (
            ToolResult::success(format!(
                "Plan approved. Permission mode is now {}. Implement the plan now, \
                 keeping the task list updated.",
                mode_label(new_mode)
            )),
            None,
        )
    }

    /// Turn the plan's top-level items into tasks, unless the session already
    /// has unfinished ones.
    fn create_tasks_from_plan(&self, plan: &str) {
        let Some(registry) = &self.task_registry else {
            return;
        };
        if !registry.incomplete_details(&self.session_id).is_empty() {
            return;
        }
        for item in plan_to_tasks(plan) {
            if let Err(e) = registry.create(&self.session_id, &item, None, None) {
                warn!("Failed to create task from plan: {e}");
            }
        }
    }

    /// Log incomplete tasks on exit. Tasks persist in the registry across sessions
    /// and are NOT auto-completed — the agent or user can resume them later.
    fn finalize_plan(&self) {
        if let Some(registry) = &self.task_registry {
            let incomplete = registry.incomplete_details(&self.session_id);
            if !incomplete.is_empty() {
                debug!(
                    "Agent exiting with {} incomplete task(s): {}",
                    incomplete.len(),
                    incomplete
                        .iter()
                        .map(|(s, c)| format!("[{}] {}", s, c))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
    }

    /// Run the agent loop: send messages, handle streaming, execute tools, repeat.
    /// Pass a `CancelToken` via callbacks to allow mid-turn cancellation (immediate via `tokio::select!`).
    pub async fn run(
        &mut self,
        content: Vec<ContentBlock>,
        callbacks: AgentCallbacks<'_>,
    ) -> Result<String, RustyError> {
        let AgentCallbacks {
            on_text,
            on_thinking,
            on_tool,
            on_tool_event,
            on_usage,
            on_thinking_level,
            on_question: _,
            cancel,
        } = callbacks;
        if let Some(c) = cancel {
            c.reset();
        }
        self.consecutive_read_turns = 0;
        self.task_gate_reentries = 0;
        self.messages.push(Message::user_blocks(content));

        // Track whether any turn in this run had write/execute tools.
        // Persisted across turns so the stop-reason check can see it.
        let mut had_write_or_execute_this_run = false;

        // Track whether any tools were used at all (for fallback continuation).
        let mut made_progress_this_run = false;
        // Bounded counters for automatic continuation, to avoid loops.
        let mut auto_continues: u32 = 0;
        let mut empty_response_retries: u32 = 0;
        let mut truncation_continues: u32 = 0;
        // Text from earlier turns that were cut off by max_tokens and auto-continued.
        let mut truncated_prefix = String::new();
        // Track if plan mode blocked a write/execute tool this turn, and for how many
        // turns in a row.
        let mut plan_mode_blocked_this_turn = false;
        let mut consecutive_plan_blocks: u32 = 0;
        // Set when a turn ended with text and no tool calls (e.g. before a
        // continuation nudge). The next turn's text then starts a new paragraph
        // on screen instead of running on from the previous sentence.
        let mut break_before_next_text = false;

        for turn in 0..self.max_turns {
            // Reset per-turn deduplication tracking.
            self.dedup_keys_this_turn.clear();

            // Plan mode is never left implicitly: exit_plan_mode hands control back so
            // the user can review the plan before anything is written. If the model
            // keeps trying write/execute tools instead, stop and let the user decide.
            if plan_mode_blocked_this_turn && self.is_planning() {
                consecutive_plan_blocks += 1;
                if consecutive_plan_blocks >= 2 {
                    warn!("Plan mode blocked write/execute tools on consecutive turns; stopping for user review");
                    self.finalize_plan();
                    return Ok(
                        "Stopped: still in plan mode. Review the plan, then ask me to proceed."
                            .to_string(),
                    );
                }
            } else {
                consecutive_plan_blocks = 0;
            }
            plan_mode_blocked_this_turn = false;
            if let Some(c) = cancel {
                if c.is_cancelled() {
                    self.finalize_plan();
                    return Ok("Turn cancelled by user.".to_string());
                }
            }
            debug!("Agent turn {}/{}", turn + 1, self.max_turns);

            // Refresh system prompt
            self.refresh_system_prompt().await;

            // Increment turns since last todowrite
            self.turns_since_todowrite += 1;

            // Gentle reminder: if the model hasn't updated its task list in a while,
            // nudge it to consider using todowrite. This mirrors kimi-code's
            // TodoListReminderInjector behaviour.
            if self.turns_since_todowrite >= 10 && !self.is_planning() {
                if let Some(registry) = &self.task_registry {
                    let incomplete = registry.incomplete_details(&self.session_id);
                    if !incomplete.is_empty() {
                        let reminder = concat!(
                            "\n\nThe todo list has not been updated recently. \
                             If you are working on tasks that benefit from progress tracking, \
                             consider using todowrite to update task status. \
                             Also consider clearing or renaming tasks if they have become stale. \
                             This is a gentle reminder; ignore it if not applicable. \
                             Make sure that you NEVER mention this reminder to the user."
                        );
                        self.system_prompt.push_str(reminder);
                    }
                }
            }

            // Warn when approaching max turns
            if turn == self.max_turns.saturating_sub(3) && self.max_turns > 5 {
                warn!("Approaching max turns limit ({}/{})", turn + 1, self.max_turns);
            }

            // Maybe compact before sending
            let context_window = self.config.effective_context_window();
            let plan_text = if let Some(registry) = &self.task_registry {
                let text = registry.render_for_tool_output(&self.session_id);
                if text.is_empty() || text == "No tasks." {
                    None
                } else {
                    Some(text)
                }
            } else {
                None
            };
            // Check for background writer results
            while let Some(result) = self.writer_state.try_recv_result() {
                match result {
                    crate::checkpoint_writer::WriterResult::Success { chars } => {
                        debug!("Background checkpoint writer completed ({} chars)", chars);
                        if self.last_checkpoint_tier.as_u8() < crate::compact::CheckpointTier::Extracted.as_u8() {
                            self.last_checkpoint_tier = crate::compact::CheckpointTier::Extracted;
                        }
                    }
                    crate::checkpoint_writer::WriterResult::Failed(e) => {
                        warn!("Background checkpoint writer failed: {e}");
                    }
                    crate::checkpoint_writer::WriterResult::Skipped(reason) => {
                        debug!("Background checkpoint writer skipped: {reason}");
                    }
                }
            }

            // Tier 1: Micro-compaction (inline, cheap)
            let estimated_tokens = crate::compact::estimate_tokens(&self.messages);
            let t1_threshold = (context_window as f64 * 0.25) as usize;
            if estimated_tokens >= t1_threshold
                && self.last_checkpoint_tier.as_u8() < crate::compact::CheckpointTier::Micro.as_u8()
            {
                debug!("Tier 1 micro-compaction: ~{} tokens", estimated_tokens);
                if crate::compact::micro_compact(&mut self.messages) {
                    self.last_checkpoint_tier = crate::compact::CheckpointTier::Micro;
                }
            }

            // Tier 2: Background checkpoint extraction (non-blocking)
            let t2_threshold = (context_window as f64 * 0.50) as usize;
            if estimated_tokens >= t2_threshold
                && self.last_checkpoint_tier.as_u8() < crate::compact::CheckpointTier::Extracted.as_u8()
                && !self.writer_state.is_running().await
            {
                debug!("Tier 2: spawning background checkpoint writer (~{} tokens)", estimated_tokens);
                let spawned = crate::checkpoint_writer::spawn_checkpoint_writer(
                    self.messages.clone(),
                    self.fast_provider.clone().unwrap_or_else(|| self.provider.clone()),
                    self.system_prompt.clone(),
                    self.checkpoint_path.clone().unwrap_or_else(|| PathBuf::from("/dev/null")),
                    self.notes_path.clone(),
                    self.writer_state.running.clone(),
                    self.writer_state.result_tx.clone(),
                );
                if spawned {
                    // Don't update tier yet — wait for writer to complete
                    debug!("Background checkpoint writer spawned");
                }
            }

            // Tier 3: Full compaction (inline, blocking)
            let t3_threshold = (context_window as f64 * 0.75) as usize;
            // Token-based only: a message-count trigger forced a blocking summary call
            // on conversations that were long but nowhere near the context limit.
            let needs_t3 = estimated_tokens >= t3_threshold;
            if needs_t3 && self.last_checkpoint_tier.as_u8() < crate::compact::CheckpointTier::Compacted.as_u8() {
                debug!("Tier 3 full compaction: {} messages (~{} tokens)", self.messages.len(), estimated_tokens);
                // Auto-compaction is best-effort: on failure history is left untouched,
                // so keep going rather than aborting the user's run.
                let new_tier = match maybe_compact(
                    &mut self.messages,
                    match &self.fast_provider {
                        Some(p) => &**p,
                        None => &*self.provider,
                    },
                    &self.system_prompt,
                    context_window,
                    plan_text.as_deref(),
                    self.last_checkpoint_tier,
                    self.notes_path.as_deref(),
                    self.checkpoint_path.as_deref(),
                ).await {
                    Ok(tier) => tier,
                    Err(e) => {
                        warn!("Auto-compaction failed, continuing without it: {e}");
                        self.last_checkpoint_tier
                    }
                };
                if new_tier.as_u8() > self.last_checkpoint_tier.as_u8() {
                    self.last_checkpoint_tier = new_tier;
                    // After full compaction, reset tier so the cycle can start fresh
                    if new_tier == crate::compact::CheckpointTier::Compacted {
                        self.last_checkpoint_tier = crate::compact::CheckpointTier::None;
                    }
                }
                if new_tier == crate::compact::CheckpointTier::Compacted {
                    // Insert a rich rebuild boundary message — the single source
                    // of truth for post-compaction recovery. Matches MiMo Code's
                    // insertRebuildBoundary pattern: checkpoint + notes + recent
                    // user messages + seam framing + tail-aware reminder.
                    let rebuild_ctx = crate::compact::render_rebuild_context(
                        self.checkpoint_path.as_deref(),
                        self.notes_path.as_deref(),
                        &self.messages,
                    )
                    .await;
                    self.messages.push(Message::user(rebuild_ctx));
                }
            }

            // Sorted so the request prefix is identical across turns and sessions,
            // which keeps provider prompt caches warm (HashMap order is random).
            let mut tool_defs: Vec<_> = self.tools.values().map(|t| t.definition()).collect();
            tool_defs.sort_by(|a, b| a.name.cmp(&b.name));

            // Only send thinking budget when the model explicitly supports it
            // (i.e. the model entry declared a thinking_budget).
            // This prevents sending reasoning_budget to providers that don't support it (e.g. Kimi).
            let thinking_budget = turn_thinking_budget(
                self.config.thinking_budget,
                &self.messages,
                self.is_planning(),
            );
            let level = thinking_budget
                .map(rusty_core::budget_to_level)
                .unwrap_or(rusty_core::ThinkingLevel::Minimal);

            if let Some(cb) = on_thinking_level {
                cb(if thinking_budget.is_some() { Some(level) } else { None });
            }

            // Ensure max_tokens always exceeds the per-turn thinking budget + headroom to prevent API hangs.
            let max_tokens = self.config.max_tokens.max(thinking_budget.map(|b| b + 4096).unwrap_or(0));
            let request = MessageRequest {
                model: self.config.model.clone(),
                system: Some(self.system_prompt.clone()),
                messages: self.messages.clone(),
                tools: tool_defs,
                max_tokens,
                temperature: self.config.temperature,
                thinking_budget,
            };

            debug!(
                "Calling LLM API (model: {}, messages: {}, sys_prompt: {} chars, max_tokens: {}, thinking_budget: {:?})",
                self.config.model,
                self.messages.len(),
                self.system_prompt.len(),
                max_tokens,
                thinking_budget,
            );
            let mut stream = match self.call_with_retry(&request, on_text, cancel).await {
                Ok(s) => s,
                Err(RustyError::Cancelled) => {
                    self.finalize_plan();
                    return Ok("Cancelled.".to_string());
                }
                Err(e) => {
                    warn!("LLM API call failed after retries: {e}");
                    self.finalize_plan();
                    return Err(e);
                }
            };

            let mut assistant_text = String::new();
            let mut tool_calls: Vec<ToolCallState> = Vec::new();
            let mut got_api_usage = false;
            // Reply, thinking and tool-call text streamed by this call, for an
            // estimate when the provider reports no usage.
            let mut streamed_chars = 0usize;

            // In addition to the 120s per-event timeout, abort if no real content
            // arrives for MAX_NO_PROGRESS_DURATION. This catches APIs that keep the
            // connection alive with events that carry no content, without capping
            // long generations that are making progress.
            let turn_start = std::time::Instant::now();
            let api_call_start = turn_start;
            let mut first_event_time: Option<std::time::Instant> = None;
            let mut last_progress = turn_start;

            let stop_reason = loop {
                let remaining = MAX_NO_PROGRESS_DURATION.saturating_sub(last_progress.elapsed());
                let per_event_timeout = Duration::from_secs(120).min(remaining);
                if per_event_timeout.is_zero() {
                    warn!("LLM stream produced no content for {:?}; aborting turn", MAX_NO_PROGRESS_DURATION);
                    self.finalize_plan();
                    return Err(RustyError::Api(
                        "Model stream stalled: no content received for 5 minutes.".to_string(),
                    ));
                }

                let next_event = if let Some(c) = cancel {
                    tokio::select! {
                        event = timeout(per_event_timeout, stream.next()) => event,
                        _ = c.cancelled() => {
                            self.finalize_plan();
                            return Ok("Turn cancelled by user.".to_string());
                        }
                    }
                } else {
                    timeout(per_event_timeout, stream.next()).await
                };

                match next_event {
                    Ok(Some(event)) => {
                        if first_event_time.is_none() {
                            first_event_time = Some(std::time::Instant::now());
                            let ttft = api_call_start.elapsed();
                            debug!("LLM first token received after {:?}", ttft);
                        }
                        trace!("Agent received stream event: {:?}", event);
                        let event = event?;
                        if matches!(
                            event,
                            StreamEvent::TextDelta(_)
                                | StreamEvent::ThinkingDelta(_)
                                | StreamEvent::ToolCallDelta { .. }
                        ) {
                            last_progress = std::time::Instant::now();
                        }
                        match event {
                            StreamEvent::TextDelta(text) => {
                                streamed_chars += text.chars().count();
                                assistant_text.push_str(&text);
                                if let Some(cb) = on_text {
                                    if break_before_next_text {
                                        cb("\n\n");
                                    }
                                    cb(&text);
                                }
                                break_before_next_text = false;
                            }
                            StreamEvent::ThinkingDelta(thinking) => {
                                streamed_chars += thinking.chars().count();
                                if let Some(cb) = on_thinking {
                                    cb(&thinking);
                                }
                            }
                            StreamEvent::ToolCallDelta {
                                index,
                                id,
                                name,
                                arguments_delta,
                            } => {
                                while tool_calls.len() <= index {
                                    tool_calls.push(ToolCallState::default());
                                }
                                let tc = &mut tool_calls[index];
                                if let Some(id) = id {
                                    tc.id = id;
                                }
                                if let Some(name) = name {
                                    tc.name = normalize_tool_name(&name);
                                }
                                streamed_chars += arguments_delta.chars().count();
                                tc.arguments.push_str(&arguments_delta);
                            }
                            StreamEvent::Usage(usage) => {
                                got_api_usage = true;
                                // Use the API's prompt_tokens as the authoritative context size.
                                // Don't accumulate input_tokens across turns — each turn's prompt_tokens
                                // already includes all prior messages, so accumulating would double-count.
                                self.current_context_tokens = usage.input_tokens;
                                // For total_usage, track the max context seen (not a sum)
                                self.total_usage.input_tokens = usage.input_tokens;
                                self.total_usage.output_tokens += usage.output_tokens;
                                self.total_usage.cached_tokens += usage.cached_tokens;
                                if let Some(cb) = on_usage {
                                    cb(self.total_usage.input_tokens, self.total_usage.output_tokens, self.current_context_tokens, self.total_usage.cached_tokens);
                                }
                            }
                            StreamEvent::Done { stop_reason } => break stop_reason,
                            StreamEvent::Error(msg) => {
                                self.finalize_plan();
                                return Err(RustyError::Api(msg));
                            }
                        }
                    }
                    Ok(None) => {
                        trace!("Agent stream ended naturally");
                        // Stream ended naturally (no more events).
                        break None;
                    }
                    Err(_) => {
                        warn!("LLM stream timed out after {}s with no events; aborting turn", per_event_timeout.as_secs());
                        trace!("Agent stream timed out after {}s", per_event_timeout.as_secs());
                        self.finalize_plan();
                        return Err(RustyError::Api(format!(
                            "Model stream timed out: no events for {}s.",
                            per_event_timeout.as_secs()
                        )));
                    }
                }
            };

            // A truncated turn (max_tokens) is continued mid-sentence, so no break.
            if !assistant_text.is_empty() {
                break_before_next_text =
                    tool_calls.is_empty() && stop_reason.as_deref() != Some("max_tokens");
            }

            let turn_duration = turn_start.elapsed();
            let streaming_time = first_event_time.map(|t| t.elapsed());
            debug!(
                "LLM turn complete in {:?} (TTFT: {:?}, streaming: {:?}, stop_reason: {:?}, text_len: {}, tool_calls: {})",
                turn_duration,
                first_event_time.map(|t| t.duration_since(api_call_start)),
                streaming_time,
                stop_reason,
                assistant_text.len(),
                tool_calls.len()
            );

            // Fix any tool calls with empty IDs — some providers (Kimi) may not
            // send IDs in streaming deltas, leaving tc.id as empty string.
            // Generate synthetic IDs based on index. This must happen before
            // building messages so both ToolUse and ToolResult use the same ID.
            for (i, tc) in tool_calls.iter_mut().enumerate() {
                if tc.id.trim().is_empty() {
                    warn!("Tool call {} ({}) has empty ID after streaming — generating synthetic ID", i, tc.name);
                    tc.id = format!("call_{i}");
                }
            }

            if !tool_calls.is_empty() {
                debug!(
                    "Finalized tool call IDs: {:?}",
                    tool_calls.iter().enumerate().map(|(i, tc)| (i, &tc.name, &tc.id)).collect::<Vec<_>>()
                );
            }

            // Estimate tokens only if the provider didn't report usage
            // (common with OpenAI-compatible providers that don't support stream_options).
            // Also fall back to estimation if the reported usage seems implausibly low
            // (some APIs send usage: {"input_tokens": 0} which would show 0% context).
            let estimated_input = self.estimate_input_tokens();
            let estimated_output = estimate_output_tokens(streamed_chars);
            let effective_input = if !got_api_usage || self.current_context_tokens < estimated_input / 2 {
                estimated_input
            } else {
                self.current_context_tokens
            };
            if !got_api_usage || effective_input != self.current_context_tokens {
                self.current_context_tokens = effective_input;
                if effective_input > self.total_usage.input_tokens {
                    self.total_usage.input_tokens = effective_input;
                }
                if !got_api_usage {
                    // Nothing reported for this call: add an estimate of what
                    // it produced to the running total (it used to replace the
                    // total, so a long session showed one call's worth).
                    self.total_usage.output_tokens = self
                        .total_usage
                        .output_tokens
                        .saturating_add(estimated_output);
                }
                if let Some(cb) = on_usage {
                    cb(self.total_usage.input_tokens, self.total_usage.output_tokens, self.current_context_tokens, self.total_usage.cached_tokens);
                }
            }

            // Build assistant message
            let mut blocks = Vec::new();
            if !assistant_text.is_empty() {
                blocks.push(ContentBlock::Text {
                    text: assistant_text.clone(),
                });
            }

            // If there are tool calls, execute them
            if !tool_calls.is_empty() {
                if let Some(c) = cancel {
                    if c.is_cancelled() {
                        self.finalize_plan();
                        return Ok("Turn cancelled by user.".to_string());
                    }
                }
                for tc in &tool_calls {
                    let input: serde_json::Value = serde_json::from_str(&tc.arguments)
                        .ok()
                        .filter(|v: &serde_json::Value| v.is_object())
                        .unwrap_or(serde_json::json!({}));
                    blocks.push(ContentBlock::ToolUse {
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        input,
                    });
                }

                // Detect malformed tool calls: empty name/id (can happen with some
                // providers that omit the function name in streaming deltas) or
                // truncated arguments when max_tokens is hit.
                let empty_name: Vec<_> = tool_calls
                    .iter()
                    .filter(|tc| tc.name.trim().is_empty() || tc.id.trim().is_empty())
                    .collect();
                if !empty_name.is_empty() {
                    warn!(
                        "Skipping {} tool call(s) with empty name/id — provider sent malformed deltas",
                        empty_name.len()
                    );
                    self.messages.push(Message::user(
                        "One or more tool calls in your previous response were malformed (missing a name or ID). \
                         Please retry the request."
                            .to_string(),
                    ));
                    continue;
                }

                if stop_reason.as_deref() == Some("max_tokens") {
                    let bad: Vec<_> = tool_calls
                        .iter()
                        .filter(|tc| {
                            !tc.arguments.trim().is_empty()
                                && serde_json::from_str::<serde_json::Value>(&tc.arguments)
                                    .ok()
                                    .filter(|v| v.is_object())
                                    .is_none()
                        })
                        .collect();
                    if !bad.is_empty() {
                        warn!(
                            "Skipping {} tool call(s) with truncated arguments due to max_tokens",
                            bad.len()
                        );
                        self.messages.push(Message::user(
                            "Your previous response was truncated because it exceeded the output token limit. \
                             The tool call(s) you started had incomplete arguments and could not be executed. \
                             Please retry with a smaller request, for example write large files in smaller \
                             chunks instead of all at once."
                                .to_string(),
                        ));
                        continue;
                    }
                }

                self.messages.push(Message::assistant_blocks(blocks.clone()));

                // Execute tools concurrently.
                // Permission checks happen first (sequential, may prompt user),
                // then all approved tools run in parallel via tokio::spawn.
                let ctx = ToolContext {
                    working_dir: self.working_dir.clone(),
                    permission_mode: self.permission_mode,
                    approval_mode: self.approval_mode,
                    cancel: callbacks.cancel.cloned(),
                    on_question: callbacks.on_question.cloned(),
                };

                // Phase 1: Check permissions for all tool calls (sequential)
                let mut permission_results: Vec<(&ToolCallState, PermissionDecision)> = Vec::new();
                for tc in &tool_calls {
                    let decision = self.check_permission_for_tool(tc, &ctx).await;
                    debug!(
                        "Permission check: tool={}, mode={:?}, decision={:?}, callback={}",
                        tc.name,
                        self.permission_mode,
                        decision,
                        if self.permission_callback.is_some() { "set" } else { "NONE" }
                    );
                    match &decision {
                        PermissionDecision::AllowSession => {
                            if let Some(key) = make_allow_key(&tc.name, &tc.arguments) {
                                self.session_allowlist.insert(key);
                            }
                        }
                        PermissionDecision::AllowAlways => {
                            // Commands that are never remembered (see
                            // make_allow_key) treat "always" as "once": nothing
                            // is saved, so they prompt again next time.
                            if let Some(key) = make_allow_key(&tc.name, &tc.arguments) {
                                self.session_allowlist.insert(key.clone());
                                if let Err(e) =
                                    rusty_core::config::add_permanent_permission(&key).await
                                {
                                    warn!("Failed to save permanent permission: {e}");
                                }
                            } else {
                                debug!(
                                    "Tool {} is not eligible for saved allow entries; \
                                     'always allow' acts as 'allow once'",
                                    tc.name
                                );
                            }
                        }
                        _ => {}
                    }
                    permission_results.push((tc, decision));
                }

                // Phase 2: Fire "Running" callbacks and spawn approved tools concurrently
                let mut spawn_handles: Vec<Option<_>> = Vec::new();
                let mut is_duplicate: Vec<bool> = Vec::new();
                for (tc, decision) in &permission_results {
                    if let PermissionDecision::Deny(reason) = decision {
                        warn!("Tool {} denied: {}", tc.name, reason);
                        // Track if plan mode blocked a write/execute tool
                        if self.is_planning() {
                            if self.tools.contains_key(&tc.name) {
                                let level = self.effective_level(&tc.name, &tc.arguments);
                                if level == PermissionLevel::Write || level == PermissionLevel::Execute {
                                    plan_mode_blocked_this_turn = true;
                                }
                            }
                        }
                        spawn_handles.push(None);
                        is_duplicate.push(false);
                        continue;
                    }

                    // Deduplicate: skip exact duplicate tool calls within the same turn.
                    let dedup_key = format!("{}:{}", tc.name, tc.arguments);
                    if self.dedup_keys_this_turn.contains(&dedup_key) {
                        warn!("Skipping duplicate tool call: {}", tc.name);
                        spawn_handles.push(None);
                        is_duplicate.push(true);
                        continue;
                    }
                    self.dedup_keys_this_turn.insert(dedup_key);

                    // Track any tool usage for fallback continuation
                    made_progress_this_run = true;

                    // Track write/execute usage for research-loop detection
                    if self.tools.contains_key(&tc.name) {
                        let level = self.effective_level(&tc.name, &tc.arguments);
                        if level == PermissionLevel::Write || level == PermissionLevel::Execute {
                            had_write_or_execute_this_run = true;
                        }
                    }

                    if let Some(cb) = on_tool {
                        cb(&tc.name, ToolStatus::Running {
                            arguments: tc.arguments.clone(),
                        });
                    }
                    if let Some(cb) = on_tool_event {
                        cb(ToolEvent::Started {
                            id: tc.id.clone(),
                            name: tc.name.clone(),
                            input: serde_json::from_str(&tc.arguments)
                                .unwrap_or_else(|_| serde_json::Value::String(tc.arguments.clone())),
                        });
                    }

                    // exit_plan_mode is handled by the loop itself (approval flow).
                    if tc.name == "exit_plan_mode" {
                        spawn_handles.push(None);
                        is_duplicate.push(false);
                        continue;
                    }

                    // Clone what we need for the spawned task
                    let tool_name = tc.name.clone();
                    let tool_args = tc.arguments.clone();
                    let tool_arc = self.tools.get(&tc.name).cloned();
                    let tool_ctx = ctx.clone();

                    let handle = tokio::spawn(async move {
                        let Some(tool) = tool_arc else {
                            return Err(RustyError::Tool(format!("Unknown tool: {tool_name}")));
                        };
                        let input = parse_tool_arguments(&tool_name, &tool_args)?;
                        tool.execute(input, &tool_ctx).await
                    });
                    spawn_handles.push(Some(handle));
                    is_duplicate.push(false);
                }

                // Phase 3: Collect results and fire callbacks
                let results: Vec<Option<Result<ToolResult, RustyError>>> = join_all(
                    spawn_handles.into_iter().map(|h| async {
                        match h {
                            Some(handle) => match handle.await {
                                Ok(r) => Some(r),
                                Err(e) => Some(Err(RustyError::Other(format!("Tool task panicked: {e}")))),
                            },
                            None => None,
                        }
                    })
                ).await;

                let mut end_with_plan: Option<String> = None;
                let mut guard_violation: Option<String> = None;
                for (((tc, decision), result), dup) in permission_results.iter().zip(results).zip(is_duplicate) {
                    // Duplicate calls get a synthetic result instead of re-executing.
                    if dup {
                        let dup_result = ToolResult::success(format!(
                            "Duplicate tool call skipped: you already called {} with these arguments in this turn. \
                             Re-use the result from your previous call.",
                            tc.name
                        ));
                        if let Some(cb) = on_tool {
                            cb(&tc.name, ToolStatus::Done {
                                output: dup_result.content.clone(),
                            });
                        }
                        if let Some(cb) = on_tool_event {
                            cb(ToolEvent::Finished {
                                id: tc.id.clone(),
                                name: tc.name.clone(),
                                output: dup_result.content.clone(),
                                is_error: false,
                            });
                        }
                        self.messages.push(Message::user_blocks(vec![
                            ContentBlock::ToolResult {
                                tool_use_id: tc.id.clone(),
                                content: dup_result.content,
                                is_error: Some(false),
                            },
                        ]));
                        continue;
                    }
                    // exit_plan_mode runs the approval flow instead of a tool body.
                    let result = if tc.name == "exit_plan_mode"
                        && !matches!(decision, PermissionDecision::Deny(_))
                    {
                        let (r, end_plan) = self
                            .handle_exit_plan_mode(&tc.arguments, on_text, callbacks.on_question)
                            .await;
                        if end_plan.is_some() {
                            end_with_plan = end_plan;
                        }
                        Some(Ok(r))
                    } else {
                        result
                    };
                    let tool_result = match result {
                        Some(Ok(r)) => r,
                        Some(Err(e)) => {
                            if let RustyError::ProtectedSetViolation(_) = e {
                                // The command changed the protected set: it
                                // was restored by the guard, the result below
                                // is the denial, and the run ends after all
                                // results of this turn are recorded.
                                warn!("Tool {} set off the protected-set guard: {}", tc.name, e);
                                guard_violation = Some(e.to_string());
                            }
                            debug!("Tool {} failed: {}", tc.name, e);
                            ToolResult::error(e.to_string())
                        }
                        None => {
                            // Permission denied (already logged). Pass the reason on so the
                            // model knows what to do instead (e.g. call exit_plan_mode).
                            let content = match decision {
                                PermissionDecision::Deny(reason) => {
                                    rusty_core::permissions::denial_tool_result(reason)
                                }
                                _ => rusty_core::permissions::denial_tool_result(""),
                            };
                            if let Some(cb) = on_tool {
                                cb(&tc.name, ToolStatus::Error {
                                    output: content.clone(),
                                });
                            }
                            if let Some(cb) = on_tool_event {
                                cb(ToolEvent::Finished {
                                    id: tc.id.clone(),
                                    name: tc.name.clone(),
                                    output: content.clone(),
                                    is_error: true,
                                });
                            }
                            self.messages.push(Message::user_blocks(vec![
                                ContentBlock::ToolResult {
                                    tool_use_id: tc.id.clone(),
                                    content,
                                    is_error: Some(true),
                                },
                            ]));
                            continue;
                        }
                    };

                    if let Some(cb) = on_tool {
                        if tool_result.is_error {
                            cb(&tc.name, ToolStatus::Error {
                                output: tool_result.content.clone(),
                            });
                        } else {
                            cb(&tc.name, ToolStatus::Done {
                                output: tool_result.content.clone(),
                            });
                        }
                    }
                    if let Some(cb) = on_tool_event {
                        cb(ToolEvent::Finished {
                            id: tc.id.clone(),
                            name: tc.name.clone(),
                            output: tool_result.content.clone(),
                            is_error: tool_result.is_error,
                        });
                    }

                    // Truncate large tool outputs before storing in history.
                    // Use line-boundary-aware truncation to keep output readable.
                    let stored_content = if tool_result.content.len() > MAX_TOOL_OUTPUT_CHARS {
                        smart_truncate_output(&tool_result.content, MAX_TOOL_OUTPUT_CHARS)
                    } else {
                        tool_result.content.clone()
                    };

                    self.messages.push(Message::user_blocks(vec![
                        ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: stored_content,
                            is_error: Some(tool_result.is_error),
                        },
                    ]));

                    // Update plan mode state based on special plan tools
                    if tc.name == "enter_plan_mode" && !tool_result.is_error {
                        self.set_permission_mode(PermissionMode::Plan);
                        debug!("Entered plan mode (will return to {:?})", self.pre_plan_mode);
                    }

                    // Count successful file reads for context protection
                    if tc.name == "file_read" && !tool_result.is_error {
                        self.file_reads_this_run += 1;
                    }

                    // Reset todo reminder counter when the model updates its task list
                    if tc.name == "todowrite" && !tool_result.is_error {
                        self.turns_since_todowrite = 0;
                    }
                }

                // The protected set changed under a command and was restored:
                // nothing that follows may build on it, so the run ends here.
                if let Some(violation) = guard_violation {
                    return Err(RustyError::ProtectedSetViolation(violation));
                }

                // No way to ask for approval: the plan is recorded and the run ends.
                if let Some(plan) = end_with_plan {
                    self.finalize_plan();
                    return Ok(plan);
                }

                // Continue the loop — the model needs to see tool results
                continue;
            }

            // No tool calls — store assistant message and return
            if !blocks.is_empty() {
                self.messages.push(Message::assistant_blocks(blocks));
            }

            // Check stop reason
            match stop_reason.as_deref() {
                Some("end_turn") | Some("tool_use") | Some("stop") | None => {
                    // Empty or reasoning-only response: the model produced nothing
                    // actionable. Ask it to continue rather than silently ending the run.
                    if assistant_text.trim().is_empty()
                        && empty_response_retries < MAX_EMPTY_RESPONSE_RETRIES
                    {
                        empty_response_retries += 1;
                        warn!("Model returned an empty response; asking it to continue ({empty_response_retries}/{MAX_EMPTY_RESPONSE_RETRIES})");
                        self.messages.push(Message::user(
                            "Your last response was empty. Continue working on the request, \
                             or if it is complete, briefly confirm what was done."
                                .to_string(),
                        ));
                        continue;
                    }

                    // Capture before resetting: the fallback nudge below depends on it.
                    let wrote_since_last_stop = had_write_or_execute_this_run;
                    if had_write_or_execute_this_run {
                        self.consecutive_read_turns = 0;
                        had_write_or_execute_this_run = false;
                    } else {
                        self.consecutive_read_turns += 1;
                    }

                    // If the model is asking the user a question, let it stop.
                    // Don't inject the task gate or fallback continuation — the model
                    // is waiting for user input, not signalling completion.
                    let asking_question = asks_user_question(&assistant_text);

                    // Task gate: if there are incomplete tasks in the Plan and the model
                    // didn't explicitly exit plan mode, inject a re-entry message listing
                    // the specific tasks. Capped at MAX_TASK_GATE_REENTRIES to prevent
                    // infinite loops. Modeled after MiMo's TaskGate.decide().
                    if !self.is_planning() && !asking_question {
                        if let Some(gate_msg) = self.task_gate_check().await {
                            self.messages.push(Message::user(gate_msg));
                            continue;
                        }
                    }

                    // Fallback continuation: the model used tools this run but stopped
                    // without incomplete todowrite tasks (and not with a fully completed list). Nudge it to keep going (bounded) if it
                    // wrote/executed since its last stop, or if its text announces more
                    // work ("Next, I'll..."). This catches the common case where the model
                    // does partial work without creating a task list.
                    if !self.is_planning()
                        && made_progress_this_run
                        && !self.all_tasks_complete()
                        && (wrote_since_last_stop || announces_more_work(&assistant_text))
                        && auto_continues < MAX_AUTO_CONTINUES
                        && !asking_question
                    {
                        auto_continues += 1;
                        warn!("Model stopped mid-run with no incomplete tasks; nudging ({auto_continues}/{MAX_AUTO_CONTINUES})");
                        self.messages.push(Message::user(
                            "If you have more work to do to fully complete the request, continue now \
                             without waiting for confirmation. Otherwise, confirm the task is complete."
                                .to_string(),
                        ));
                        continue;
                    }

                    self.finalize_plan();
                    return Ok(truncated_prefix + &assistant_text);
                }
                Some("max_tokens") => {
                    if truncation_continues < MAX_TRUNCATION_CONTINUES {
                        truncation_continues += 1;
                        warn!("Hit max_tokens limit; auto-continuing ({truncation_continues}/{MAX_TRUNCATION_CONTINUES})");
                        truncated_prefix.push_str(&assistant_text);
                        self.messages.push(Message::user(
                            "Your previous response was cut off by the output token limit. \
                             Continue exactly where you left off, without repeating anything."
                                .to_string(),
                        ));
                        continue;
                    }
                    warn!("Hit max_tokens limit; auto-continue budget exhausted");
                    let warning = format!(
                        "{truncated_prefix}{assistant_text}\n\n[Response truncated: hit max_tokens limit. Consider using /compact if context is full.]"
                    );
                    self.finalize_plan();
                    return Ok(warning);
                }
                Some(other) => {
                    debug!("Unexpected stop reason: {other}");
                    self.finalize_plan();
                    return Ok(truncated_prefix + &assistant_text);
                }
            }
        }

        // Hit max turns — ask the model to summarize progress
        warn!("Max turns ({}) exceeded, requesting summary", self.max_turns);

        let summary_request = MessageRequest {
            model: self.config.model.clone(),
            system: Some(self.system_prompt.clone()),
            messages: {
                let mut msgs = self.messages.clone();
                msgs.push(Message::user(
                    "The turn limit has been reached. Please provide a brief summary of what was accomplished and what tasks remain incomplete. Be concise."
                ));
                msgs
            },
            tools: vec![],
            max_tokens: 1024,
            temperature: self.config.temperature,
            thinking_budget: self.config.thinking_budget.map(|_| level_to_budget(ThinkingLevel::Minimal)),
        };

        let mut stream = match self.provider.create_message_stream(summary_request).await {
            Ok(s) => s,
            Err(e) => {
                self.finalize_plan();
                return Err(e);
            }
        };

        let mut summary = String::new();
        loop {
            let next_event = if let Some(c) = cancel {
                tokio::select! {
                    event = stream.next() => event,
                    _ = c.cancelled() => {
                        self.finalize_plan();
                        return Ok("Turn cancelled by user.".to_string());
                    }
                }
            } else {
                stream.next().await
            };
            let Some(event) = next_event else { break };
            match event? {
                StreamEvent::TextDelta(text) => {
                    summary.push_str(&text);
                    if let Some(cb) = on_text {
                        cb(&text);
                    }
                }
                StreamEvent::Done { .. } => break,
                _ => {}
            }
        }

        if !summary.is_empty() {
            self.messages.push(Message::assistant(&summary));
        }
        self.finalize_plan();
        Ok(summary)
    }

    /// Call the LLM API with automatic retry for transient errors.
    /// Retries up to MAX_RETRIES times for rate limits and server errors.
    /// Checks the cancel token between retries and during backoff sleeps so the
    /// user can abort even when the API is unreachable.
    async fn call_with_retry(
        &self,
        request: &MessageRequest,
        on_text: Option<&TextCallback>,
        cancel: Option<&CancelToken>,
    ) -> Result<Pin<Box<dyn futures::Stream<Item = Result<StreamEvent, RustyError>> + Send>>, RustyError>
    {
        let mut last_err = None;

        for attempt in 0..=MAX_RETRIES {
            if attempt > 0 {
                let delay = std::time::Duration::from_secs(2u64.pow(attempt - 1));
                debug!("Retrying LLM API call (attempt {}/{}) after {delay:?}", attempt, MAX_RETRIES);
                if let Some(cb) = on_text {
                    cb(&format!("\n[Retrying API call (attempt {}/{})...]\n", attempt + 1, MAX_RETRIES + 1));
                }
                if let Some(c) = cancel {
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {},
                        _ = c.cancelled() => {
                            return Err(RustyError::Cancelled);
                        }
                    }
                } else {
                    tokio::time::sleep(delay).await;
                }
            }

            // Make the API request cancellable
            let result = if let Some(c) = cancel {
                tokio::select! {
                    r = self.provider.create_message_stream(request.clone()) => r,
                    _ = c.cancelled() => {
                        return Err(RustyError::Cancelled);
                    }
                }
            } else {
                self.provider.create_message_stream(request.clone()).await
            };

            match result {
                Ok(stream) => return Ok(stream),
                Err(e) => {
                    if e.is_retryable() && attempt < MAX_RETRIES {
                        // For rate limits, use the retry_after hint
                        if let RustyError::RateLimit { retry_after: Some(secs) } = &e {
                            let delay = std::time::Duration::from_secs(*secs);
                            debug!("Rate limited, waiting {delay:?} before retry");
                            if let Some(c) = cancel {
                                tokio::select! {
                                    _ = tokio::time::sleep(delay) => {},
                                    _ = c.cancelled() => {
                                        return Err(RustyError::Cancelled);
                                    }
                                }
                            } else {
                                tokio::time::sleep(delay).await;
                            }
                        }
                        warn!("Retryable API error (attempt {}): {e}", attempt + 1);
                        last_err = Some(e);
                        continue;
                    }
                    return Err(e);
                }
            }
        }

        Err(last_err.unwrap_or_else(|| RustyError::Api("Max retries exceeded".into())))
    }

    /// Check permissions for a tool call without executing it.
    /// Returns the permission decision. Used by the concurrent execution path
    /// where permission checks happen before spawning tasks.
    async fn check_permission_for_tool(
        &self,
        tc: &ToolCallState,
        _ctx: &ToolContext,
    ) -> PermissionDecision {
        let effective_level = self.effective_level(&tc.name, &tc.arguments);
        self.check_permission_tiered(&tc.name, &tc.arguments, effective_level)
            .await
    }

    /// Permission level of a specific call: read-only bash commands and explore
    /// sub-agents (which only get read-only tools) count as read-only.
    fn effective_level(&self, name: &str, arguments: &str) -> PermissionLevel {
        let normalized = normalize_tool_name(name);
        let input = || -> serde_json::Value {
            serde_json::from_str(arguments).unwrap_or(serde_json::Value::Null)
        };
        match normalized.as_str() {
            "bash" => match classify_bash_command(input()["command"].as_str().unwrap_or("")) {
                BashClassification::ReadOnly => PermissionLevel::ReadOnly,
                BashClassification::Write | BashClassification::Execute => PermissionLevel::Execute,
            },
            // Resuming runs the stored sub-agent with its original type, ignoring
            // `subagent_type`, so only a fresh explore sub-agent is read-only.
            "agent"
                if input()["resume"].as_str().unwrap_or("").is_empty()
                    && input()["subagent_type"].as_str().unwrap_or("explore") == "explore" =>
            {
                PermissionLevel::ReadOnly
            }
            _ => self
                .tools
                .get(&normalized)
                .map(|t| t.permission_level())
                .unwrap_or(PermissionLevel::Execute),
        }
    }

    async fn check_permission_tiered(
        &self,
        tool_name: &str,
        arguments: &str,
        effective_level: PermissionLevel,
    ) -> PermissionDecision {
        // 1. Plan mode (single source of truth: PermissionMode::Plan). Read-only and
        //    no-permission tools and exit_plan_mode are allowed; everything else is
        //    denied. This precedes the bypass check so plan restrictions hold even
        //    when the session would otherwise bypass permissions.
        if self.is_planning() {
            if tool_name == "exit_plan_mode"
                || effective_level == PermissionLevel::ReadOnly
                || effective_level == PermissionLevel::None
            {
                return PermissionDecision::AllowOnce;
            }
            return PermissionDecision::Deny(PLAN_MODE_DENIAL.into());
        }

        // 2. Protected files: a write to one is always put to the user, in
        //    every mode (accept-edits and bypass only skip ordinary prompts),
        //    and never matched by an allowlist. With no one to ask, it's denied.
        if effective_level == PermissionLevel::Write {
            if let Some(path) = protected_write_target(tool_name, arguments, &self.working_dir) {
                return self.ask_user(tool_name, arguments, effective_level, Some(&path)).await;
            }
        }

        // 3. Bypass mode: allow everything else.
        if self.permission_mode == PermissionMode::BypassPermissions {
            return PermissionDecision::AllowOnce;
        }

        // 4. Read-only / None tools — auto-allow, but block excessive file reads
        if effective_level == PermissionLevel::ReadOnly
            || effective_level == PermissionLevel::None
        {
            if tool_name == "file_read" && self.file_reads_this_run >= 20 {
                return PermissionDecision::Deny(
                    "Context protection: you have already read 20 files this run. \
                     Stop reading and start editing. Use the context you already have."
                        .into(),
                );
            }
            return PermissionDecision::AllowOnce;
        }

        // 5. AcceptEdits mode — allow Write, but prompt for Execute
        if self.permission_mode == PermissionMode::AcceptEdits
            && effective_level == PermissionLevel::Write
        {
            return PermissionDecision::AllowOnce;
        }

        // 6. Check permanent allowlist
        // 7. Check session allowlist
        // Saved entries match only exact, state-independent commands
        // (make_allow_key returns None for anything else, which falls
        // through to the prompt below).
        if let Some(key) = make_allow_key(tool_name, arguments) {
            if self.permanent_allowlist.contains(&key) {
                return PermissionDecision::AllowOnce;
            }
            if self.session_allowlist.contains(&key) {
                return PermissionDecision::AllowOnce;
            }
        }

        // 8. Interactive prompt via callback
        self.ask_user(tool_name, arguments, effective_level, None).await
    }

    /// Put a tool call to the user through the permission callback. Without
    /// one (headless runs, sub-agents) the call is denied. `protected` names
    /// the protected file a write targets, so the prompt says why it's asking.
    async fn ask_user(
        &self,
        tool_name: &str,
        arguments: &str,
        level: PermissionLevel,
        protected: Option<&str>,
    ) -> PermissionDecision {
        // Yolo answers the prompt tier here, before the callback: it is
        // "no prompting", not "no rules". A protected-file write is still
        // refused — its only resolution path is the prompt, and yolo does
        // not grant what a prompt exists to guard.
        if self.approval_mode == ApprovalMode::Yolo {
            return match protected {
                Some(path) => PermissionDecision::Deny(format!(
                    "{tool_name} targets a protected file ({path}). \
                     Writes to it need approval and yolo mode does not grant it."
                )),
                None => PermissionDecision::AllowOnce,
            };
        }
        let Some(ref cb) = self.permission_callback else {
            return PermissionDecision::Deny(match protected {
                Some(path) => format!(
                    "{tool_name} targets a protected file ({path}). Writes to it need the user's approval, and there is no one to ask here."
                ),
                None => "No permission callback configured".into(),
            });
        };
        let mut description = rusty_core::permissions::build_tool_description(tool_name, arguments);
        if let Some(path) = protected {
            description.push_str(&format!(" (protected file: {path})"));
        }
        cb(PermissionRequest {
            id: 0,
            tool_name: tool_name.to_string(),
            description,
            raw_input: arguments.to_string(),
            is_read_only: false,
            required_level: level,
        })
        .await
    }
}

/// Choose the thinking budget for the next request.
///
/// With no configured budget this stays `None`. Otherwise the full budget is used
/// when the model is reacting to the user's own input (first turn, nudges, gates,
/// continuations), when any trailing tool result failed, or in plan mode. The
/// minimal budget is used only when the trailing messages are purely successful
/// tool results. It never drops to `None`, as some models are thinking-only.
/// A prepared follow-up suggestion request; see `Agent::followup_suggestion_job`.
pub struct FollowupJob {
    provider: Arc<dyn LlmProvider>,
    request: MessageRequest,
}

impl FollowupJob {
    pub async fn run(self) -> Option<String> {
        debug!("[suggest] calling LLM for prediction...");
        // Wrap in a timeout to prevent blocking the UI.
        let response = match tokio::time::timeout(
            Duration::from_secs(15),
            self.provider.create_message(self.request),
        )
        .await
        {
            Ok(Ok(r)) => {
                debug!("[suggest] LLM response received");
                r
            }
            Ok(Err(e)) => {
                debug!("[suggest] LLM call failed: {e}");
                return None;
            }
            Err(_) => {
                debug!("[suggest] LLM call timed out after 15s");
                return None;
            }
        };

        let mut text = response
            .content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("");

        // Strip thinking blocks (some models wrap reasoning in <think> tags).
        if let Some(start) = text.find("<think>") {
            if let Some(end) = text.find("</think>") {
                let after = &text[end + 7..];
                text = after.trim().to_string();
            } else {
                // No closing tag — strip everything from <think> onward.
                text = text[..start].trim().to_string();
            }
        }

        // Take only the first non-empty line (MiMo pattern).
        let first_line = text
            .lines()
            .map(|l| l.trim())
            .find(|l| !l.is_empty())
            .unwrap_or("")
            .to_string();
        text = first_line;

        if text.is_empty() || text.eq_ignore_ascii_case("NONE") {
            debug!("[suggest] empty or NONE, returning None");
            return None;
        }

        // Strip surrounding quotes if the model added them.
        if (text.starts_with('"') && text.ends_with('"'))
            || (text.starts_with('\'') && text.ends_with('\''))
            || (text.starts_with('\u{201C}') && text.ends_with('\u{201D}'))
            || (text.starts_with('\u{2018}') && text.ends_with('\u{2019}'))
        {
            let count = text.chars().count();
            if count > 2 {
                // Slice by chars: curly quotes are multi-byte.
                text = text.chars().skip(1).take(count - 2).collect::<String>().trim().to_string();
            }
        }

        // Cap to a reasonable length for the input line.
        const MAX_LEN: usize = 120;
        let count = text.chars().count();
        if count > MAX_LEN {
            let truncated: String = text.chars().take(MAX_LEN.saturating_sub(1)).collect();
            text = format!("{truncated}\u{2026}");
        }

        debug!("[suggest] returning prediction: {}", text);
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }
}

/// How the user answered the plan approval prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanAnswer {
    AutoAcceptEdits,
    AskBeforeEdits,
    /// Only honoured when the session was in bypass before planning.
    ReturnToBypass,
    /// Anything else: stay in plan mode and revise (empty when no detail given).
    Feedback(String),
}

/// Interpret the answer to the plan approval prompt.
pub fn parse_plan_answer(answer: &str) -> PlanAnswer {
    let trimmed = answer.trim();
    let key = trimmed
        .trim_end_matches(|c: char| c == '.' || c == '!' || c == ')')
        .to_lowercase();
    match key.as_str() {
        "1" | "approve" | "approved" | "yes" | "y" | "ok" | "approve and auto-accept edits"
        | "auto-accept" | "auto accept" => PlanAnswer::AutoAcceptEdits,
        "2" | "approve and ask before edits" | "ask before edits" => PlanAnswer::AskBeforeEdits,
        "3" | "keep planning" | "" => PlanAnswer::Feedback(String::new()),
        "4" | "bypass" | "approve and return to bypass mode" => PlanAnswer::ReturnToBypass,
        _ => PlanAnswer::Feedback(trimmed.to_string()),
    }
}

fn mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Default => "default",
        PermissionMode::AcceptEdits => "accept-edits",
        PermissionMode::BypassPermissions => "bypass",
        PermissionMode::Plan => "plan",
    }
}

/// Extract the top-level numbered or bulleted items from a markdown plan.
/// Items indented deeper than the shallowest list item (sub-bullets) are ignored.
pub fn plan_to_tasks(plan: &str) -> Vec<String> {
    fn item_text(line: &str) -> Option<(usize, &str)> {
        let indent = line.len() - line.trim_start().len();
        let rest = line.trim_start();
        let text = if let Some(r) = rest
            .strip_prefix("- ")
            .or_else(|| rest.strip_prefix("* "))
            .or_else(|| rest.strip_prefix("+ "))
        {
            r
        } else {
            let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
            if digits == 0 {
                return None;
            }
            let after = &rest[digits..];
            after
                .strip_prefix(". ")
                .or_else(|| after.strip_prefix(") "))?
        };
        let text = text.trim();
        if text.is_empty() {
            None
        } else {
            Some((indent, text))
        }
    }
    let items: Vec<(usize, &str)> = plan.lines().filter_map(item_text).collect();
    let Some(min_indent) = items.iter().map(|(i, _)| *i).min() else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter(|(i, _)| *i == min_indent)
        .map(|(_, t)| t.to_string())
        .take(30)
        .collect()
}

fn turn_thinking_budget(configured: Option<u32>, messages: &[Message], plan_mode: bool) -> Option<u32> {
    let full = configured?;
    if plan_mode {
        return Some(full);
    }
    let is_result_only = |m: &Message| {
        m.role == Role::User
            && matches!(&m.content, rusty_core::MessageContent::Blocks(b)
                if !b.is_empty() && b.iter().all(|c| matches!(c, ContentBlock::ToolResult { .. })))
    };
    // Each tool result is stored as its own message, so examine the whole trailing run.
    let mut seen_result = false;
    for m in messages.iter().rev() {
        if !is_result_only(m) {
            break;
        }
        seen_result = true;
        if let rusty_core::MessageContent::Blocks(blocks) = &m.content {
            if blocks
                .iter()
                .any(|c| matches!(c, ContentBlock::ToolResult { is_error: Some(true), .. }))
            {
                return Some(full);
            }
        }
    }
    if seen_result {
        Some(full.min(level_to_budget(ThinkingLevel::Minimal)))
    } else {
        Some(full)
    }
}

/// The protected file a write-capable call targets, if any: the `path` of
/// the file tools, or any file an `apply_patch` adds, updates or deletes
/// (read with the tool's own patch parser).
fn protected_write_target(tool_name: &str, arguments: &str, working_dir: &Path) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(arguments).ok()?;
    let protected = |p: &str| is_protected_target(p, working_dir).then(|| p.to_string());
    match tool_name {
        "file_write" | "file_edit" => {
            v["path"].as_str().or_else(|| v["file_path"].as_str()).and_then(protected)
        }
        "apply_patch" => {
            let patch = v["patch"].as_str().or_else(|| v["content"].as_str())?;
            rusty_tools::apply_patch::patch_target_paths(patch)
                .iter()
                .find_map(|p| protected(p))
        }
        _ => None,
    }
}

/// Whether a write to `path` lands in a protected file, judged both by the
/// path as given and by where it really leads once symlinks are followed
/// (a link inside the project can point into `.git/hooks`, for example).
fn is_protected_target(path: &str, working_dir: &Path) -> bool {
    use rusty_core::permissions::is_protected_path;
    if is_protected_path(path) {
        return true;
    }
    let raw = Path::new(path);
    let joined = if raw.is_absolute() { raw.to_path_buf() } else { working_dir.join(raw) };
    let resolved = resolve_symlinks(&joined);
    // Judge the resolved path from the project root when it's inside the
    // project, so the folders the project sits in don't count.
    let root = working_dir.canonicalize().unwrap_or_else(|_| working_dir.to_path_buf());
    let judged = resolved.strip_prefix(&root).unwrap_or(&resolved);
    is_protected_path(&judged.to_string_lossy())
}

/// Where `path` leads: symlinks followed, including a final link whose
/// target doesn't exist yet. The longest existing part is canonicalised and
/// the rest appended as written.
fn resolve_symlinks(path: &Path) -> PathBuf {
    let mut path = path.to_path_buf();
    // A dangling link as the last component: follow it by hand (bounded).
    for _ in 0..16 {
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_symlink() => match std::fs::read_link(&path) {
                Ok(target) => {
                    path = match path.parent() {
                        Some(parent) if target.is_relative() => parent.join(target),
                        _ => target,
                    };
                }
                Err(_) => break,
            },
            _ => break,
        }
    }
    for ancestor in path.ancestors() {
        if let Ok(canonical) = ancestor.canonicalize() {
            let rest = path.strip_prefix(ancestor).unwrap_or(Path::new(""));
            return canonical.join(rest);
        }
    }
    path
}

/// Pure decision function: given a list of incomplete tasks (status, content),
/// returns `Some(reentry_message)` if the gate should fire, or `None` if the
/// agent is allowed to stop.  Extracted from Agent for testability.
fn task_gate_decide(incomplete: &[(String, String)]) -> Option<String> {
    if incomplete.is_empty() {
        return None;
    }

    let mut msg = String::from(
        "You are about to finish, but these tasks are still unfinished:\n",
    );
    for (status, content) in incomplete {
        msg.push_str(&format!("- [{}] {}\n", status, content));
    }
    msg.push_str(
        "For EACH: complete the work then mark it completed via todowrite, \
         or cancel it if it is genuinely not needed. \
         Then continue or respond.",
    );
    Some(msg)
}

/// Detect whether the model's response text is asking the user a question.
/// When this returns true, the continuation system should NOT nudge the model
/// to keep going — the model is waiting for user input.
/// Return roughly the last `max_bytes` bytes of `text`, cut on a char boundary.
fn tail_chars(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Parse streamed tool-call arguments. Empty arguments mean "no arguments" (`{}`);
/// anything else must be a JSON object, otherwise the model gets an explicit error
/// instead of the tool silently running with empty input.
fn parse_tool_arguments(tool_name: &str, arguments: &str) -> Result<serde_json::Value, RustyError> {
    if arguments.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    match serde_json::from_str::<serde_json::Value>(arguments) {
        Ok(v) if v.is_object() => Ok(v),
        Ok(_) => Err(RustyError::Tool(format!(
            "Invalid arguments for {tool_name}: expected a JSON object. Retry the call with valid arguments."
        ))),
        Err(e) => Err(RustyError::Tool(format!(
            "Invalid JSON arguments for {tool_name}: {e}. Retry the call with valid JSON."
        ))),
    }
}

/// Heuristic: does the model's final text announce work it hasn't done yet?
fn announces_more_work(text: &str) -> bool {
    let tail = tail_chars(text.trim(), 300).to_lowercase();
    if tail.is_empty() {
        return false;
    }
    let patterns = [
        "i'll now",
        "i will now",
        "let me now",
        "now i'll",
        "now i will",
        "now let me",
        "next, i'll",
        "next i'll",
        "next, i will",
        "next i will",
        "next, let me",
        "i'll proceed",
        "i will proceed",
        "proceeding to",
        "moving on to",
    ];
    // Only consider text that ends mid-intent (e.g. "Now let me update the tests:")
    let ends_like_intent = tail.ends_with(':') || tail.ends_with("...") || tail.ends_with('…');
    patterns.iter().any(|p| tail.contains(p)) || ends_like_intent
}

fn asks_user_question(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }

    // Ends with a question mark (possibly followed by whitespace/newlines)
    if trimmed.ends_with('?') {
        return true;
    }

    // Ends with a numbered option list (e.g., "1. Foo\n2. Bar")
    let last_lines: Vec<&str> = trimmed.lines().rev().take(5).collect();
    let has_numbered_options = last_lines.iter().any(|l| {
        let t = l.trim_start();
        t.starts_with("1.") || t.starts_with("1)") || t.starts_with("- 1.")
    });
    if has_numbered_options {
        return true;
    }

    // Check for question patterns in the last ~200 chars
    let tail_lower = tail_chars(trimmed, 200).to_lowercase();

    let patterns = [
        "would you like",
        "should i ",
        "which do you prefer",
        "which one do you",
        "do you want me to",
        "how should i",
        "what would you",
        "shall i ",
        "do you prefer",
        "would you prefer",
        "pick one",
        "choose one",
        "let me know which",
        "let me know if",
        "tell me which",
        "what do you think",
    ];

    patterns.iter().any(|p| tail_lower.contains(p))
}

/// Tokens for `chars` characters of streamed output, at about four a token.
fn estimate_output_tokens(chars: usize) -> u32 {
    u32::try_from(chars.div_ceil(4)).unwrap_or(u32::MAX)
}

/// Normalize a tool name from the model to match our registered tools.
/// Handles case differences and common aliases (e.g. Claude-style `read` → `file_read`).
fn normalize_tool_name(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    match lower.as_str() {
        "read" => "file_read".to_string(),
        "write" => "file_write".to_string(),
        "edit" => "file_edit".to_string(),
        _ => lower,
    }
}

#[derive(Default)]
struct ToolCallState {
    id: String,
    name: String,
    arguments: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── smart_truncate_output ────────────────────────────────────────

    #[test]
    fn truncate_short_text_unchanged() {
        let text = "hello";
        assert_eq!(smart_truncate_output(text, 100), "hello");
    }

    #[test]
    fn truncate_exact_length_unchanged() {
        let text = "abcde";
        assert_eq!(smart_truncate_output(text, 5), "abcde");
    }

    #[test]
    fn truncate_at_line_boundary() {
        let text = "line1\nline2\nline3";
        // max_chars=12 → slice = "line1\nline2\n", rfind('\n') = 11
        let result = smart_truncate_output(text, 12);
        assert!(result.contains("line1\nline2"));
        assert!(result.contains("truncated"));
    }

    #[test]
    fn truncate_no_newlines_cuts_at_max() {
        let text = "abcdefghijklmnop";
        let result = smart_truncate_output(text, 8);
        // No '\n' found → cut_at = 8
        assert!(result.starts_with("abcdefgh"));
        assert!(result.contains("truncated"));
    }

    #[test]
    fn truncate_preserves_utf8() {
        // "café" is 5 bytes in UTF-8 (é = 2 bytes)
        let text = "café\nline2";
        let result = smart_truncate_output(text, 6);
        // Should not panic on UTF-8 boundary
        assert!(result.contains("café"));
    }

    #[test]
    fn truncate_mid_utf8_char_does_not_panic() {
        // Each CJK character is 3 bytes in UTF-8.
        // max_chars=5 lands in the middle of the second char (bytes 3..5).
        // Before the fix this would panic with "byte index N is not a char boundary".
        let text = "你好世界test";
        let result = smart_truncate_output(text, 5);
        assert!(result.contains("truncated"));
    }

    #[test]
    fn truncate_emoji_mid_char() {
        // Emoji are 4 bytes. max_chars=6 lands mid-emoji (bytes 4..6).
        let text = "hi😀😀😀end";
        let result = smart_truncate_output(text, 6);
        assert!(result.contains("truncated"));
    }

    #[test]
    fn truncate_empty_text() {
        let result = smart_truncate_output("", 100);
        assert_eq!(result, "");
    }

    // ── task_gate_decide ───────────────────────────────────────────

    #[test]
    fn task_gate_decide_empty_list() {
        let incomplete: Vec<(String, String)> = vec![];
        assert!(task_gate_decide(&incomplete).is_none());
    }

    #[test]
    fn task_gate_decide_with_incomplete_tasks() {
        let incomplete = vec![
            ("open".to_string(), "Implement auth".to_string()),
            ("in_progress".to_string(), "Add tests".to_string()),
        ];
        let msg = task_gate_decide(&incomplete).unwrap();
        assert!(msg.contains("still unfinished"));
        assert!(msg.contains("[open] Implement auth"));
        assert!(msg.contains("[in_progress] Add tests"));
        assert!(msg.contains("todowrite"));
    }

    #[test]
    fn task_gate_decide_single_task() {
        let incomplete = vec![("open".to_string(), "Fix bug".to_string())];
        let msg = task_gate_decide(&incomplete).unwrap();
        assert!(msg.contains("[open] Fix bug"));
        assert!(msg.contains("complete the work"));
    }

    #[test]
    fn task_gate_decide_message_format() {
        let incomplete = vec![
            ("open".to_string(), "Task A".to_string()),
            ("blocked".to_string(), "Task B".to_string()),
        ];
        let msg = task_gate_decide(&incomplete).unwrap();
        // Should have one line per task + header + footer
        let lines: Vec<&str> = msg.lines().collect();
        assert_eq!(lines.len(), 4); // header + 2 tasks + footer
        assert!(lines[0].contains("You are about to finish"));
        assert!(lines[1].starts_with("- "));
        assert!(lines[2].starts_with("- "));
        assert!(lines[3].contains("For EACH"));
    }

    // ── asks_user_question ──────────────────────────────────────────

    #[test]
    fn question_detection_ends_with_question_mark() {
        assert!(asks_user_question("Which framework should I use?"));
        assert!(asks_user_question("What do you think?  \n"));
        assert!(asks_user_question("Should I proceed?\n\n"));
    }

    #[test]
    fn question_detection_not_question() {
        assert!(!asks_user_question("I've completed the task."));
        assert!(!asks_user_question("Here's the summary of changes."));
        assert!(!asks_user_question("The build passes now."));
    }

    #[test]
    fn question_detection_empty_text() {
        assert!(!asks_user_question(""));
        assert!(!asks_user_question("   "));
    }

    #[test]
    fn question_detection_multibyte_tail_does_not_panic() {
        // Multibyte chars straddling the 200-byte tail cut must not panic.
        let text = "é".repeat(150);
        assert!(!asks_user_question(&text));
    }

    #[test]
    fn parse_tool_arguments_empty_is_empty_object() {
        assert_eq!(parse_tool_arguments("t", "").unwrap(), serde_json::json!({}));
        assert_eq!(parse_tool_arguments("t", "  ").unwrap(), serde_json::json!({}));
    }

    #[test]
    fn parse_tool_arguments_valid_object() {
        let v = parse_tool_arguments("t", r#"{"path":"a.rs"}"#).unwrap();
        assert_eq!(v["path"], "a.rs");
    }

    #[test]
    fn parse_tool_arguments_rejects_malformed() {
        assert!(parse_tool_arguments("t", r#"{"path":"a.rs""#).is_err());
        assert!(parse_tool_arguments("t", "[1,2]").is_err());
    }

    #[test]
    fn announces_more_work_detects_intent() {
        assert!(announces_more_work("Updated the config. Now let me update the tests:"));
        assert!(announces_more_work("Done with step 1. Next, I'll wire up the CLI."));
        assert!(!announces_more_work("All changes are complete and tests pass."));
        assert!(!announces_more_work(""));
    }

    #[test]
    fn question_detection_pattern_matching() {
        assert!(asks_user_question("I can implement this in two ways. Would you like me to use React or Vue?"));
        assert!(asks_user_question("Should I proceed with the migration?"));
        assert!(asks_user_question("Which one do you prefer for the database?"));
        assert!(asks_user_question("How should I handle the error cases?"));
        assert!(asks_user_question("Do you want me to add tests as well?"));
    }

    #[test]
    fn question_detection_numbered_options() {
        assert!(asks_user_question(
            "Here are the options:\n1. React\n2. Vue\n3. Angular"
        ));
        assert!(asks_user_question(
            "Pick one:\n1. Fast approach\n2. Thorough approach"
        ));
    }
}

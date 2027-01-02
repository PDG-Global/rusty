// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::atomic_write_async;

use crate::{ContentBlock, Message};

/// Sanitize loaded session messages to fix tool_call_id issues from older versions.
/// Drops ToolResult blocks with empty tool_use_id or that don't match a valid
/// ToolUse in the preceding assistant message.
fn sanitize_messages(messages: &mut Vec<Message>) {
    let mut last_valid_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut removed = 0;

    for msg in messages.iter_mut() {
        match &msg.content {
            crate::MessageContent::Blocks(blocks) => {
                // Track valid IDs from assistant messages
                if msg.role == crate::Role::Assistant {
                    last_valid_ids.clear();
                    for block in blocks {
                        if let ContentBlock::ToolUse { id, .. } = block {
                            if !id.trim().is_empty() {
                                last_valid_ids.insert(id.clone());
                            }
                        }
                    }
                }
                // Filter user messages with tool results
                if msg.role == crate::Role::User {
                    let has_results = blocks.iter().any(|b| matches!(b, ContentBlock::ToolResult { .. }));
                    if has_results {
                        let original_len = blocks.len();
                        let filtered: Vec<ContentBlock> = blocks
                            .iter()
                            .filter(|b| {
                                if let ContentBlock::ToolResult { tool_use_id, .. } = b {
                                    if tool_use_id.trim().is_empty() {
                                        removed += 1;
                                        return false;
                                    }
                                    if !last_valid_ids.is_empty()
                                        && !last_valid_ids.contains(tool_use_id)
                                    {
                                        removed += 1;
                                        return false;
                                    }
                                }
                                true
                            })
                            .cloned()
                            .collect();
                        if filtered.len() != original_len {
                            msg.content = crate::MessageContent::Blocks(filtered);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if removed > 0 {
        tracing::warn!("Sanitized {removed} orphaned tool results from loaded session");
    }
}

/// Sessions older than this are cleaned up automatically.
const SESSION_TTL_DAYS: i64 = 30;

/// How the summary message Rusty adds after compacting a conversation starts.
pub const COMPACTION_SUMMARY_PREFIX: &str =
    "This session is being continued from a previous conversation";

/// Maximum number of sessions retained per project. Oldest are evicted on save.
const MAX_SESSIONS_PER_PROJECT: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationSession {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub messages: Vec<Message>,
    pub model: String,
    /// Deprecated: kept for backward compatibility with old session files.
    /// New sessions no longer persist this field.
    #[serde(default, skip_serializing)]
    pub working_dir: String,
}

impl ConversationSession {
    /// A one-line title for session lists: the session's name if it has one,
    /// else the first line of the first prompt the user typed. Messages Rusty
    /// adds itself (tool results, the summary after compaction) are skipped.
    /// Made safe to show and cut to `max_chars`.
    pub fn title(&self, max_chars: usize) -> String {
        let named = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty());
        let text = named.map(str::to_string).or_else(|| {
            self.messages
                .iter()
                .filter(|m| m.role == crate::Role::User)
                .filter_map(|m| m.get_text())
                .map(str::trim)
                .find(|t| !t.is_empty() && !t.starts_with(COMPACTION_SUMMARY_PREFIX))
                .map(|t| t.lines().next().unwrap_or("").trim().to_string())
        });
        let text = crate::escape::visible_text(&text.unwrap_or_default());
        if text.chars().count() > max_chars {
            let cut: String = text.chars().take(max_chars.saturating_sub(1)).collect();
            format!("{}…", cut.trim_end())
        } else {
            text
        }
    }

    /// When the session was last saved, in a few words.
    pub fn updated_ago(&self) -> String {
        ago_words(self.updated_at, chrono::Utc::now())
    }

    pub fn new(model: String, working_dir: String) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            messages: Vec::new(),
            model,
            working_dir,
        }
    }

    fn session_path(sessions_dir: &Path, id: &str) -> PathBuf {
        sessions_dir.join(format!("{id}.json"))
    }

    /// Path to the session-scoped notes scratchpad file.
    pub fn notes_path(sessions_dir: &Path, id: &str) -> PathBuf {
        sessions_dir.join(format!("{id}.notes.md"))
    }

    /// Path to the session-scoped checkpoint file for incremental extraction.
    pub fn checkpoint_path(sessions_dir: &Path, id: &str) -> PathBuf {
        sessions_dir.join(format!("{id}.checkpoint.md"))
    }

    pub async fn save(&self, sessions_dir: &Path) -> anyhow::Result<()> {
        self.write(sessions_dir).await?;
        // Evict old / excess sessions to keep storage bounded.
        Self::cleanup(sessions_dir).await;
        Ok(())
    }

    /// Write the session file without the cleanup pass, for frequent saves
    /// (after every turn) where reading every other session would stall.
    pub async fn write(&self, sessions_dir: &Path) -> anyhow::Result<()> {
        let path = Self::session_path(sessions_dir, &self.id);
        let content = serde_json::to_vec_pretty(self)?;
        atomic_write_async(&path, &content).await?;
        Ok(())
    }

    pub async fn load(sessions_dir: &Path, id: &str) -> anyhow::Result<Option<Self>> {
        let path = Self::session_path(sessions_dir, id);
        if !path.exists() {
            return Ok(None);
        }
        let content = tokio::fs::read_to_string(&path).await?;
        let mut session: Self = serde_json::from_str(&content)?;
        sanitize_messages(&mut session.messages);
        Ok(Some(session))
    }

    pub async fn list(sessions_dir: &Path) -> anyhow::Result<Vec<Self>> {
        if !sessions_dir.exists() {
            return Ok(Vec::new());
        }
        let mut sessions = Vec::new();
        let mut entries = tokio::fs::read_dir(sessions_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Ok(content) = tokio::fs::read_to_string(&path).await {
                    if let Ok(session) = serde_json::from_str::<Self>(&content) {
                        sessions.push(session);
                    }
                }
            }
        }
        sessions.sort_by_key(|b| std::cmp::Reverse(b.updated_at));
        Ok(sessions)
    }

    /// Remove expired sessions and enforce the per-project cap.
    ///
    /// Sessions older than `SESSION_TTL_DAYS` are deleted first, then the
    /// oldest sessions beyond `MAX_SESSIONS_PER_PROJECT` are evicted.
    pub async fn cleanup(sessions_dir: &Path) {
        if !sessions_dir.exists() {
            return;
        }
        let cutoff = chrono::Utc::now() - chrono::Duration::days(SESSION_TTL_DAYS);

        let mut sessions: Vec<(PathBuf, Self)> = Vec::new();
        let mut entries = match tokio::fs::read_dir(sessions_dir).await {
            Ok(e) => e,
            Err(_) => return,
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Ok(content) = tokio::fs::read_to_string(&path).await {
                    if let Ok(session) = serde_json::from_str::<Self>(&content) {
                        sessions.push((path, session));
                    }
                }
            }
        }

        // Sort newest-first so we keep the most recent ones.
        sessions.sort_by(|a, b| b.1.updated_at.cmp(&a.1.updated_at));

        let mut kept = 0usize;
        for (path, session) in &sessions {
            let expired = session.updated_at < cutoff;
            let over_cap = kept >= MAX_SESSIONS_PER_PROJECT;
            if expired || over_cap {
                let _ = tokio::fs::remove_file(path).await;
                // Also clean up sidecar files (notes, checkpoint)
                let notes = Self::notes_path(path.parent().unwrap_or(sessions_dir), &session.id);
                let _ = tokio::fs::remove_file(notes).await;
                let checkpoint = Self::checkpoint_path(path.parent().unwrap_or(sessions_dir), &session.id);
                let _ = tokio::fs::remove_file(checkpoint).await;
            } else {
                kept += 1;
            }
        }
    }
}

/// How long before `now` `then` was: "just now", "5 min ago", "3 h ago",
/// "yesterday", "4 days ago", then the local date.
pub fn ago_words(
    then: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let secs = (now - then).num_seconds();
    match secs {
        s if s < 60 => "just now".to_string(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        s if s < 2 * 86_400 => "yesterday".to_string(),
        s if s < 7 * 86_400 => format!("{} days ago", s / 86_400),
        _ => then
            .with_timezone(&chrono::Local)
            .format("%-d %b %Y")
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ago_words_reads_like_speech() {
        use super::ago_words;
        let now = chrono::DateTime::parse_from_rfc3339("2026-06-15T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let before = |secs: i64| ago_words(now - chrono::Duration::seconds(secs), now);
        assert_eq!(before(-5), "just now");
        assert_eq!(before(59), "just now");
        assert_eq!(before(60), "1 min ago");
        assert_eq!(before(59 * 60), "59 min ago");
        assert_eq!(before(3 * 3600), "3 h ago");
        assert_eq!(before(30 * 3600), "yesterday");
        assert_eq!(before(4 * 86_400), "4 days ago");
        assert!(before(40 * 86_400).ends_with("2026"));
    }

    #[test]
    fn title_is_the_name_or_the_first_typed_prompt() {
        let mut s = ConversationSession::new("m".into(), String::new());
        assert_eq!(s.title(60), "");
        s.messages.push(Message::user(format!(
            "{COMPACTION_SUMMARY_PREFIX} that was compacted"
        )));
        s.messages
            .push(Message::user("  Fix the login bug\nand add a test"));
        s.messages.push(Message::assistant("Sure"));
        s.messages.push(Message::user(
            "Your last response was empty. Continue working on the request",
        ));
        assert_eq!(s.title(60), "Fix the login bug");
        assert_eq!(s.title(8), "Fix the…");
        s.messages.insert(1, Message::user("bad \u{1b}[2J title"));
        assert!(!s.title(60).contains('\u{1b}'));
        s.name = Some("Login work".into());
        assert_eq!(s.title(60), "Login work");
        s.name = Some("   ".into());
        assert!(s.title(60).starts_with("bad"));
    }

    use super::*;

    // ── ConversationSession::new ─────────────────────────────────────

    #[test]
    fn new_session_has_correct_model_and_dir() {
        let session = ConversationSession::new("test-model".into(), "/tmp/work".into());
        assert_eq!(session.model, "test-model");
        assert_eq!(session.working_dir, "/tmp/work");
        assert!(session.name.is_none());
        assert!(session.messages.is_empty());
        assert!(!session.id.is_empty());
    }

    #[test]
    fn new_session_has_valid_uuid() {
        let session = ConversationSession::new("m".into(), "d".into());
        // Should parse as a valid UUID
        assert!(uuid::Uuid::parse_str(&session.id).is_ok());
    }

    #[test]
    fn new_session_timestamps_are_recent() {
        let before = chrono::Utc::now();
        let session = ConversationSession::new("m".into(), "d".into());
        let after = chrono::Utc::now();

        assert!(session.created_at >= before);
        assert!(session.created_at <= after);
        // Allow up to 1ms difference — timestamps are set via separate Utc::now() calls
        let diff = (session.created_at - session.updated_at).num_microseconds().unwrap_or(0).abs();
        assert!(diff < 1000, "created_at and updated_at differ by {diff}μs");
    }

    #[tokio::test]
    async fn save_load_roundtrip_preserves_messages() {
        use crate::{ContentBlock, Message, MessageContent};

        let dir = tempfile::tempdir().unwrap();
        let mut session = ConversationSession::new("test-model".into(), "/tmp/work".into());
        session.name = Some("resume-me".into());
        session.messages.push(Message::user("first request"));
        session.messages.push(Message::assistant_blocks(vec![ContentBlock::ToolUse {
            id: "call-1".into(),
            name: "read".into(),
            input: serde_json::json!({"path": "src/main.rs"}),
        }]));
        session.messages.push(Message::user_blocks(vec![ContentBlock::ToolResult {
            tool_use_id: "call-1".into(),
            content: "file body".into(),
            is_error: Some(false),
        }]));
        session.messages.push(Message::assistant("done"));
        let id = session.id.clone();

        session.save(dir.path()).await.unwrap();
        let loaded = ConversationSession::load(dir.path(), &id)
            .await
            .unwrap()
            .expect("session loads");
        assert_eq!(loaded.id, id);
        assert_eq!(loaded.model, "test-model");
        assert_eq!(loaded.name.as_deref(), Some("resume-me"));
        assert_eq!(loaded.messages.len(), 4);
        assert!(matches!(
            &loaded.messages[0].content,
            MessageContent::Text(t) if t == "first request"
        ));
        assert!(matches!(
            &loaded.messages[3].content,
            MessageContent::Text(t) if t == "done"
        ));
        // The tool call/result pair survives intact for resume.
        match &loaded.messages[1].content {
            MessageContent::Blocks(blocks) => match &blocks[0] {
                ContentBlock::ToolUse { id, name, .. } => {
                    assert_eq!(id, "call-1");
                    assert_eq!(name, "read");
                }
                _ => panic!("expected ToolUse"),
            },
            _ => panic!("expected Blocks"),
        }
        match &loaded.messages[2].content {
            MessageContent::Blocks(blocks) => match &blocks[0] {
                ContentBlock::ToolResult {
                    tool_use_id, content, ..
                } => {
                    assert_eq!(tool_use_id, "call-1");
                    assert_eq!(content, "file body");
                }
                _ => panic!("expected ToolResult"),
            },
            _ => panic!("expected Blocks"),
        }
    }

    #[tokio::test]
    async fn load_missing_session_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ConversationSession::load(dir.path(), "no-such-id")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn load_sanitizes_orphaned_tool_results() {
        use crate::{ContentBlock, Message};

        let dir = tempfile::tempdir().unwrap();
        let mut session = ConversationSession::new("m".into(), "d".into());
        session.messages.push(Message::assistant_blocks(vec![
            ContentBlock::ToolUse {
                id: "valid-1".into(),
                name: "read".into(),
                input: serde_json::json!({}),
            },
        ]));
        session.messages.push(Message::user_blocks(vec![
            ContentBlock::ToolResult {
                tool_use_id: "valid-1".into(),
                content: "keep me".into(),
                is_error: Some(false),
            },
            ContentBlock::ToolResult {
                tool_use_id: "".into(),
                content: "empty id".into(),
                is_error: Some(false),
            },
            ContentBlock::ToolResult {
                tool_use_id: "unknown-9".into(),
                content: "no matching call".into(),
                is_error: Some(false),
            },
        ]));
        let id = session.id.clone();
        session.save(dir.path()).await.unwrap();

        let loaded = ConversationSession::load(dir.path(), &id)
            .await
            .unwrap()
            .expect("session loads");
        let results: Vec<&ContentBlock> = match &loaded.messages[1].content {
            crate::MessageContent::Blocks(blocks) => blocks
                .iter()
                .filter(|b| matches!(b, ContentBlock::ToolResult { .. }))
                .collect(),
            _ => panic!("expected Blocks"),
        };
        assert_eq!(results.len(), 1, "only the valid tool result survives");
        match results[0] {
            ContentBlock::ToolResult { tool_use_id, .. } => {
                assert_eq!(tool_use_id, "valid-1");
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn new_sessions_have_unique_ids() {
        let s1 = ConversationSession::new("m".into(), "d".into());
        let s2 = ConversationSession::new("m".into(), "d".into());
        assert_ne!(s1.id, s2.id);
    }
}

// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

use async_trait::async_trait;
use rusty_core::{CancelToken, PermissionLevel, RustyError};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tracing::warn;

use crate::{background::BackgroundManager, Tool, ToolContext, ToolResult};

/// Result from spawning or resuming a sub-agent.
pub struct SubagentResult {
    /// Unique identifier for this sub-agent instance.
    pub agent_id: String,
    /// The sub-agent type that was actually used (explore, coder, etc.).
    pub subagent_type: String,
    /// Final text result from the sub-agent.
    pub result: String,
    /// Whether this was a resumed instance.
    pub resumed: bool,
}

/// Function type for spawning or resuming sub-agents.
/// Parameters: task, subagent_type, resume_agent_id, working_dir, cancel_token
pub type SubAgentFn = Arc<
    dyn Fn(
            String,
            String,
            String,
            PathBuf,
            Option<CancelToken>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<SubagentResult, RustyError>> + Send>,
        > + Send
        + Sync,
>;

/// Spawn a sub-agent to handle a complex subtask.
pub struct AgentTool {
    pub spawn_fn: SubAgentFn,
    pub background_manager: Option<Arc<BackgroundManager>>,
}

#[async_trait]
impl Tool for AgentTool {
    fn name(&self) -> &str {
        "agent"
    }

    fn description(&self) -> &str {
        "Spawn a sub-agent to handle a complex subtask. The sub-agent runs independently with its own context. Use for delegating research, multi-step tasks, or parallel exploration.\n\n\
         Available agent types (pass via subagent_type):\n\
         - explore: Read-only exploration. Tools: Read, Glob, Grep, WebFetch. Use for searches, code analysis, and fact-finding.\n\
         - coder: General coding. Tools: Read, Write, Edit, Bash, Glob, Grep, WebFetch, ApplyPatch. Use for implementation tasks.\n\n\
         Guidelines:\n\
         - Prefer 'explore' for research and investigation tasks.\n\
         - Prefer 'coder' for tasks that require file modifications.\n\
         - Provide a concise description (3-5 words) for UI display.\n\
         - To resume a previous subagent, pass its agent_id via the resume parameter.\n\
         - To run in background (fire-and-forget), set run_in_background to true. Query results later with task_output. (Refused under yolo: the sub-agent then runs in the foreground.)"
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "task": {
                    "type": "string",
                    "description": "The task description for the sub-agent"
                },
                "context": {
                    "type": "string",
                    "description": "Additional context or constraints for the sub-agent"
                },
                "subagent_type": {
                    "type": "string",
                    "enum": ["explore", "coder"],
                    "description": "Type of subagent to spawn. 'explore' is read-only (safer, cheaper). 'coder' can write files. Defaults to 'explore'.",
                    "default": "explore"
                },
                "description": {
                    "type": "string",
                    "description": "Short task description (3-5 words) for UI display"
                },
                "resume": {
                    "type": "string",
                    "description": "Optional agent ID to resume instead of creating a new instance"
                },
                "run_in_background": {
                    "type": "boolean",
                    "description": "If true, spawn the subagent without blocking. Returns a task_id to query later with task_output.",
                    "default": false
                }
            },
            "required": ["task"]
        })
    }

    fn permission_level(&self) -> PermissionLevel {
        PermissionLevel::Write
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolResult, RustyError> {
        // Some models pass the task in `context` or omit `task` entirely.
        // Fall back to `context` so a single-argument call still works.
        let (task, context) = match (input["task"].as_str(), input["context"].as_str()) {
            (Some(t), Some(c)) if !t.trim().is_empty() => (t, c),
            (Some(t), None) if !t.trim().is_empty() => (t, ""),
            (None, Some(c)) if !c.trim().is_empty() => (c, ""),
            (Some(t), Some(c)) if t.trim().is_empty() && !c.trim().is_empty() => (c, ""),
            _ => {
                return Err(RustyError::Tool(
                    "Missing 'task' parameter. Provide a clear task description for the sub-agent."
                        .into(),
                ));
            }
        };

        let task = task.trim();
        let subagent_type = input["subagent_type"].as_str().unwrap_or("explore");
        let resume = input["resume"].as_str().unwrap_or("");
        let description = input["description"].as_str().unwrap_or("background task");
        let run_in_background = input["run_in_background"].as_bool().unwrap_or(false);

        // Validate subagent_type
        let subagent_type = match subagent_type {
            "coder" => "coder",
            "explore" | "" => "explore",
            _ => "explore",
        };

        let full_task = if context.is_empty() {
            task.to_string()
        } else {
            format!("{task}\n\nAdditional context: {context}")
        };

        // Under yolo a background request is refused and the sub-agent
        // runs in the foreground: a detached sub-agent's guard would race
        // the parent's restore of the same tree, and a protected-set
        // violation must end the parent run — only the foreground path
        // propagates it. The result says the run was forced foreground.
        let forced_foreground = run_in_background
            && ctx.approval_mode == rusty_core::permissions::ApprovalMode::Yolo;
        if forced_foreground {
            warn!("refusing run_in_background under yolo: the sub-agent runs in the foreground");
        }

        // Background mode: spawn without awaiting
        if run_in_background && !forced_foreground {
            let manager = self.background_manager.as_ref().ok_or_else(|| {
                RustyError::Tool("Background mode not available".into())
            })?;

            let task_id = manager.register(description.to_string());
            let spawn_fn = self.spawn_fn.clone();
            let full_task = full_task.clone();
            let subagent_type = subagent_type.to_string();
            let resume = resume.to_string();
            let working_dir = ctx.working_dir.clone();
            let cancel = ctx.cancel.clone();
            let manager = manager.clone();
            let task_id_for_spawn = task_id.clone();

            tokio::spawn(async move {
                match spawn_fn(full_task, subagent_type, resume, working_dir, cancel).await {
                    Ok(result) => {
                        let status = if result.resumed { "resumed" } else { "completed" };
                        let output = format!(
                            "agent_id: {}\n\
                             actual_subagent_type: {}\n\
                             status: {}\n\n\
                             [summary]\n\
                             {}",
                            result.agent_id, result.subagent_type, status, result.result
                        );
                        manager.complete(&task_id_for_spawn, output).await;
                    }
                    Err(e) => {
                        // A background sub-agent is detached from the
                        // parent run by design (the task model), so a
                        // protected-set violation ends its own run and
                        // fails its task here with the violation named.
                        if let RustyError::ProtectedSetViolation(_) = e {
                            manager
                                .fail(
                                    &task_id_for_spawn,
                                    format!(
                                        "Subagent ended on a protected-set violation: {e} \
                                         (the protected set was restored and the sub-agent's \
                                         run stopped)"
                                    ),
                                )
                                .await;
                        } else {
                            manager.fail(&task_id_for_spawn, format!("Subagent failed: {e}")).await;
                        }
                    }
                }
            });

            let output = format!(
                "task_id: {}\n\
                 status: running\n\n\
                 The subagent is running in the background. Use task_output with the task_id to check its status and retrieve the result.",
                task_id
            );
            return Ok(ToolResult::success(output));
        }

        // Foreground mode: await the subagent directly
        match (self.spawn_fn)(
            full_task,
            subagent_type.to_string(),
            resume.to_string(),
            ctx.working_dir.clone(),
            ctx.cancel.clone(),
        )
        .await
        {
            Ok(result) => {
                let status = if result.resumed { "resumed" } else { "completed" };
                let mut output = format!(
                    "agent_id: {}\n\
                     actual_subagent_type: {}\n\
                     status: {}\n\n\
                     [summary]\n\
                     {}",
                    result.agent_id, result.subagent_type, status, result.result
                );
                if forced_foreground {
                    output = format!(
                        "(run_in_background is refused under yolo: this sub-agent ran in the \
                         foreground)\n\n{output}"
                    );
                }
                Ok(ToolResult::success(output))
            }
            Err(e) => {
                if let RustyError::ProtectedSetViolation(_) = e {
                    // A sub-agent's protected-set guard fired: its set was
                    // restored and its own run ended. The parent run ends
                    // here too: nothing that follows may build on the
                    // change the sub-agent made.
                    return Err(e);
                }
                let output = format!(
                    "status: failed\n\n\
                     subagent error: {e}"
                );
                Ok(ToolResult::error(output))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_subagent_violation_propagates_to_the_parent_run() {
        // A sub-agent's protected-set violation must end the parent run
        // (the loop sees the real error and stops), not be swallowed into
        // an ordinary failed result the parent carries on from.
        let spawn_fn: SubAgentFn = Arc::new(
            |_task: String,
             _kind: String,
             _resume: String,
             _wd: PathBuf,
             _cancel: Option<CancelToken>|
             -> std::pin::Pin<
                Box<
                    dyn std::future::Future<
                            Output = Result<SubagentResult, RustyError>,
                        > + Send,
                >,
            > { Box::pin(async { Err(RustyError::ProtectedSetViolation("probe".into())) }) },
        );
        let tool = AgentTool {
            spawn_fn,
            background_manager: None,
        };
        let ctx = ToolContext {
            working_dir: PathBuf::from("."),
            permission_mode: rusty_core::PermissionMode::Default,
            approval_mode: rusty_core::permissions::ApprovalMode::Default,
            cancel: None,
            on_question: None,
        };
        let err = tool.execute(json!({"task": "probe"}), &ctx).await.unwrap_err();
        assert!(
            matches!(err, RustyError::ProtectedSetViolation(_)),
            "the violation must reach the caller, got: {err}"
        );
    }

    #[tokio::test]
    async fn background_subagents_are_forced_foreground_under_yolo() {
        // run_in_background under yolo must not spawn a detached
        // sub-agent: its guard would race the parent's restore of the
        // same tree, and a protected-set violation has to end the parent
        // run — only the foreground path propagates it. The request is
        // refused as background and the run happens in the foreground,
        // visibly: no task_id is handed out.
        let spawn_fn: SubAgentFn = Arc::new(
            |_task: String,
             _kind: String,
             _resume: String,
             _wd: PathBuf,
             _cancel: Option<CancelToken>|
             -> std::pin::Pin<
                Box<
                    dyn std::future::Future<
                            Output = Result<SubagentResult, RustyError>,
                        > + Send,
                >,
            > {
                Box::pin(async {
                    Ok(SubagentResult {
                        agent_id: "a1".into(),
                        subagent_type: "explore".into(),
                        result: "done".into(),
                        resumed: false,
                    })
                })
            },
        );
        let tool = AgentTool {
            spawn_fn,
            background_manager: None,
        };
        let ctx = ToolContext {
            working_dir: PathBuf::from("."),
            permission_mode: rusty_core::PermissionMode::Default,
            approval_mode: rusty_core::permissions::ApprovalMode::Yolo,
            cancel: None,
            on_question: None,
        };
        let out = tool
            .execute(json!({"task": "probe", "run_in_background": true}), &ctx)
            .await
            .unwrap();
        assert!(
            out.content.contains("ran in the foreground"),
            "the forced foreground must be visible in the result, got: {}",
            out.content
        );
        assert!(
            !out.content.contains("task_id"),
            "no background task must be registered, got: {}",
            out.content
        );
    }

    #[tokio::test]
    async fn a_forced_foreground_violation_still_ends_the_parent_run() {
        // The reason background is refused under yolo: the violation must
        // reach the parent run, and only the foreground path carries it.
        let spawn_fn: SubAgentFn = Arc::new(
            |_task: String,
             _kind: String,
             _resume: String,
             _wd: PathBuf,
             _cancel: Option<CancelToken>|
             -> std::pin::Pin<
                Box<
                    dyn std::future::Future<
                            Output = Result<SubagentResult, RustyError>,
                        > + Send,
                >,
            > { Box::pin(async { Err(RustyError::ProtectedSetViolation("probe".into())) }) },
        );
        let tool = AgentTool {
            spawn_fn,
            background_manager: None,
        };
        let ctx = ToolContext {
            working_dir: PathBuf::from("."),
            permission_mode: rusty_core::PermissionMode::Default,
            approval_mode: rusty_core::permissions::ApprovalMode::Yolo,
            cancel: None,
            on_question: None,
        };
        let err = tool
            .execute(json!({"task": "probe", "run_in_background": true}), &ctx)
            .await
            .unwrap_err();
        assert!(
            matches!(err, RustyError::ProtectedSetViolation(_)),
            "the violation must reach the caller even from a background request, got: {err}"
        );
    }
}

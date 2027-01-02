---
title: Sub-Agents
description: Spawn independent sub-agents for complex tasks
---


## Overview

The `agent` tool spawns a sub-agent to handle a complex subtask independently. Sub-agents run in their own context with their own message history, making them ideal for delegating research, parallel exploration, or multi-step work.

## Parameters

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `task` | string | Yes | The task description for the sub-agent |
| `context` | string | No | Additional context or constraints |
| `subagent_type` | string | No | `explore` (default) or `coder` |
| `description` | string | No | Short label (3-5 words) shown in the UI |
| `resume` | string | No | ID of an earlier sub-agent to continue instead of starting a new one |
| `run_in_background` | boolean | No | Start the sub-agent without waiting for it. Returns a task ID for `task_output`. |

## Sub-Agent Types

| Type | Tools | Notes |
|------|-------|-------|
| `explore` | `file_read`, `glob`, `grep`, `web_fetch` | Read-only. Runs on the fast model when one is configured. Starting one counts as a read-only call, so it needs no approval and is allowed in plan mode. |
| `coder` | `file_read`, `file_write`, `file_edit`, `apply_patch`, `bash`, `glob`, `grep`, `web_fetch`, plus `question` and the plan-mode tools | Can change files and run commands. Starting one counts as a write. |

## How Sub-Agents Work

1. The parent agent invokes the `agent` tool with a task description.
2. A new `Agent` instance is spawned in a separate Tokio task, with its own message history.
3. No sub-agent gets the `agent` tool itself, which prevents recursive spawning.
4. Sub-agents use the parent's permission mode, except that `default` becomes `accept-edits`. They have no one to ask, so any call that would need a prompt is denied. In accept-edits mode, for example, a coder sub-agent can edit files in the working directory, but bash commands that would ask are denied. Writes to protected files are always denied.
5. A sub-agent stops after 50 turns or 30 minutes.
6. When the sub-agent completes, its final response is returned to the parent agent, along with an ID that `resume` can use later. Rusty keeps the 10 most recent sub-agents for resuming.

## Background Sub-Agents

With `run_in_background: true`, the `agent` tool returns a task ID right away and the sub-agent keeps working. The parent can then use:

| Tool | Parameters | Description |
|------|------------|-------------|
| `task_output` | `task_id` | Check the status of a background sub-agent and get its result when it's done |
| `task_stop` | `task_id` | Mark a running background sub-agent as stopped |

## Use Cases

**Research tasks:** Delegate a research question that requires multiple steps of investigation.

```json
{
  "task": "Find all usages of the `RustyError` enum across the codebase and categorize them by variant.",
  "context": "Focus on error handling patterns in the agent and tools crates."
}
```

**Parallel exploration:** Spawn multiple sub-agents to explore different parts of the codebase simultaneously.

```json
{
  "task": "Explain the streaming implementation in the provider crate.",
  "context": "Look at openai.rs and types.rs. Focus on SSE parsing and event accumulation.",
  "run_in_background": true
}
```

**Implementation work:** Hand a self-contained change to a coder sub-agent.

```json
{
  "task": "Add unit tests for the glob tool's path handling.",
  "subagent_type": "coder",
  "description": "glob path tests"
}
```

## Constraints

- Sub-agents cannot spawn further sub-agents (no recursive nesting).
- Sub-agents never show permission prompts: calls that would ask are denied.
- Sub-agents share the same working directory, and the same working-directory checks, as the parent.
- Sub-agent results are returned as a single text response; intermediate steps are not visible to the parent.

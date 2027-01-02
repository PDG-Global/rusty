---
title: Tools Overview
description: Overview of all tools available to Rusty
---


## Built-in Tools

Rusty provides a set of built-in tools that the LLM can invoke during a conversation. Each tool has a defined permission level and purpose.

| Tool | Permission | Description |
|------|------------|-------------|
| `file_read` | ReadOnly | Read file contents with optional offset and limit |
| `file_write` | Write | Create or overwrite files |
| `file_edit` | Write | Exact string match-and-replace editing |
| `apply_patch` | Write | Apply multi-file patches (add, update, delete files) |
| `bash` | Execute (read-only commands count as ReadOnly) | Execute shell commands |
| `grep` | ReadOnly | Regex search across files |
| `glob` | ReadOnly | File pattern matching |
| `web_fetch` | ReadOnly | Fetch content from URLs (with SSRF protection) |
| `todowrite` | None | Structured task list management |
| `note` | None | Session-scoped scratchpad for recording observations |
| `memory` | None | Per-project persistent memory (save, search, list, delete) |
| `agent` | Write (a new explore sub-agent counts as ReadOnly) | Spawn sub-agents for complex tasks |
| `task_output` | None | Check on a background sub-agent and get its result |
| `task_stop` | None | Stop a background sub-agent |
| `question` | None | Ask you a question, with options to pick from |
| `enter_plan_mode` | None | Switch to plan mode for read-only investigation |
| `exit_plan_mode` | None | Present a plan for your approval and leave plan mode |

## Permission Levels

Tools operate under one of four permission levels:

- **None**: No special permissions required. Always allowed.
- **ReadOnly**: Can read data but cannot modify files or system state.
- **Write**: Can create or modify files in the working directory.
- **Execute**: Can run system commands. The bash tool is classified per command.

See [Permissions](/configuration/permissions/) for how each level is handled in each mode.

## Working-Directory Checks

All file tools check paths with `resolve_path()`. Paths are canonicalized (resolving symlinks and `..` components) and must stay within the working directory. Paths outside it are rejected, in every permission mode. Writes to protected files, such as credentials, shell start-up files and `.git/hooks`, always ask first.

The checks are hardened against TOCTOU symlink races:

- **Pre-write verification** via `verify_not_escaping_symlink()` checks before file creation.
- **Post-write re-verification** via `verify_no_symlink_escape()` confirms after write.
- Avoids `path.exists()` before `canonicalize()` to prevent race conditions.

The bash tool uses `check_bash_paths()` to validate path-like tokens and redirect targets in commands before execution. Bypass mode skips this check.

:::caution
These checks are not an OS sandbox. Bash commands run with your user's permissions, and the path check only sees paths written in the command itself.
:::

## Tool Definitions

Each tool exposes:

- **Name**: Unique identifier
- **Description**: What the tool does
- **Input schema**: JSON Schema defining accepted parameters
- **Permission level**: What permissions the tool requires

The LLM receives tool definitions at the start of a conversation and can invoke them by name with structured arguments.

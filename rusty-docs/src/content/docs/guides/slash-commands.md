---
title: Slash Commands
description: Built-in commands for controlling Rusty during a session
---


## Overview

Slash commands are special commands you can type in the input box (both TUI and stdin REPL modes) to control Rusty without sending a message to the LLM. Type `/` to see available commands with tab completion.

## Command Reference

| Command | Aliases | Description |
|---------|---------|-------------|
| `/help` | `/h`, `/?` | List the commands by group; in TUI mode, also the main keys |
| `/init` | | Generate an AGENTS.md file for the current codebase |
| `/resume` | `/r` | Resume a saved session (interactive picker in TUI mode) |
| `/sessions` | `/s` | List all saved sessions |
| `/compact` | | Force conversation compaction |
| `/clear` | | Clear the current conversation |
| `/copy` | `/c` | Copy the last assistant response to the clipboard |
| `/model` | `/m` | Show the current model |
| `/rename` | | Rename the current session |
| `/permissions` | `/perms` | List or revoke always-approved tool permissions |
| `/settings` | | Open settings: models, keys and the active model (TUI only) |
| `/plan` | | Switch to plan mode, optionally with a task |
| `/test` | | Test the connection to the current model |
| `/version` | `/v` | Show the version and check for updates |
| `/quit` | `/exit`, `/q` | Exit (saves session) |

## Command Details

### /compact

Forces conversation compaction. Normally, compaction triggers automatically at 25%, 50%, and 75% of context window usage. Use this command to compact manually when you want to free up context space before hitting the automatic thresholds.

### /copy

Copies the last assistant response to the system clipboard. Useful for pasting code suggestions into your editor.

### /model

Displays the current model name.

### /permissions

Lists the always-approved entries saved in `allowed_tools` in `~/.rusty/settings.json`. Revoke one with `/permissions remove <entry>`.

Bash entries are `bash:cmd:` followed by the exact command. Entries for other tools are the bare tool name. For example:

```
bash:cmd:git status
bash:cmd:cargo check
file_write
```

See [Permissions](/configuration/permissions/) for which commands can be saved.

### /settings

Opens the settings overlay (TUI mode only). This provides a visual editor for:

- **Model registry**: Browse and switch between configured models, add and edit model entries and their keys
- **General settings**: Default permission mode and thinking level

### /plan

Switches to plan mode. Rusty investigates with read-only tools, proposes a numbered plan with `exit_plan_mode`, and waits for your approval before changing anything. Follow the command with a task (`/plan add a --json flag`) to start planning right away. See [Plan Mode](/configuration/permissions/#plan-mode).

### /test

Sends a short request to the current model and reports whether the connection works.

### /version

Shows the installed version and checks whether a newer release is available.

### /resume

In TUI mode, opens a picker of saved sessions. Each one shows its title (its name, or the first prompt you typed), when it was last used and its model; the one under the cursor also shows its message count and short ID. Use the arrow keys and enter to resume one. In stdin REPL mode, lists the saved sessions and asks for a number.

### /init

Generates an AGENTS.md file tailored to the current codebase. This file helps the LLM understand the project structure, coding conventions, and common patterns. The generated file is placed in the project root.

### /rename

Renames the current session. Accepts a new name as an argument. Session names make it easier to find sessions later when using `/resume` or `/sessions`.

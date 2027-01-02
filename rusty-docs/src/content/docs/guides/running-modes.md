---
title: Running Modes
description: TUI, headless, and stdin REPL modes
---


## Overview

Rusty supports three running modes to suit different workflows and environments.

## TUI Mode (Default)

The default mode launches a full terminal UI built with Ratatui. This provides:

- Streaming responses with real-time display
- Interactive permission prompts
- Slash command support with tab completion
- Markdown rendering (bold, italic, code blocks, tables)
- Status bar showing model, permission mode, and token usage
- Scrollable message history
- Session save on exit
- Settings screen for models, keys and the active model (`/settings`)
- Plan mode: Shift+Tab or `/plan`, read-only investigation, then plan approval

```bash
rusty
RUSTY_API_KEY=YOUR_KEY rusty --preset kimi
rusty --permissions plan
```

### Keyboard Shortcuts

| Key | Action |
|-----|--------|
| `Enter` | Send message |
| `Up/Down` | Recall earlier input |
| `PageUp/PageDown` | Scroll the transcript |
| `Tab` | Autocomplete slash commands |
| `Shift+Tab` | Cycle mode: default, accept-edits, plan |
| `Esc` | Cancel the current response |
| `Ctrl+C` | Exit (press twice) |
| `Ctrl+D` | Exit (when the input is empty) |

Use `--keymap <FILE>` to load custom key bindings from a JSON file.

## Headless Mode

Headless mode (`--prompt`) runs a single prompt and prints the response. No interactive UI is displayed. Useful for scripting, CI pipelines, and non-interactive workflows.

```bash
rusty --prompt "Explain the error handling in this codebase"
rusty --preset xiaomi --prompt "List all public API functions"
```

Options available in headless mode:

| Flag | Description |
|------|-------------|
| `--prompt` | The prompt to send (required, triggers headless mode) |
| `--max-turns` | Maximum agent loop iterations |
| `--max-tokens` | Maximum tokens in the response |
| `--permissions` | Permission mode |

There is no one to answer prompts in this mode, so any tool call that would ask is denied, and writes to protected files are always refused. Use `--permissions accept-edits` to let file edits through. `bypass` also lets bash commands run without asking, including commands that touch paths outside the working directory, so only use it in a disposable environment such as a container or VM.

The session is saved automatically after the response completes.

## Stdin REPL Mode

Stdin mode provides an interactive line-by-line REPL without the TUI. Supports slash commands but does not have the full terminal UI rendering. Useful when the TUI is not available or when running in a simple terminal.

```bash
rusty --headless
```

Features:

- Line-by-line input
- Slash command support (`/help`, `/model`, `/sessions`, etc.)
- Streaming text output
- Session save on exit

## Choosing a Mode

| Use Case | Recommended Mode |
|----------|------------------|
| Interactive coding session | TUI |
| Scripting and automation | Headless |
| Simple terminal or SSH session | Stdin REPL |
| CI/CD pipelines | Headless, with `--permissions bypass` only in a disposable container or VM |
| Quick one-off question | Headless |
| Long-running development work | TUI with session resume |
| Planning and task tracking | TUI plan mode (Shift+Tab or `/plan`) |

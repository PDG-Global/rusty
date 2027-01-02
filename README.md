# Rusty

A lightweight AI coding agent that runs in your terminal. Connects to OpenAI-compatible and Anthropic APIs, streams responses, and executes tools like file editing, bash commands, and web search.

## Features

- Streaming LLM responses with real-time terminal UI
- File read/write/edit tools that only work inside the working directory
- Multi-file patches (apply_patch tool: add, update and delete files in one call)
- Bash command execution with read-only/write classification and approval prompts
- Regex search and glob file matching
- Web page fetching
- Structured task list management (todowrite tool)
- Sub-agent spawning for complex tasks
- A cheaper "fast model" for background work (compaction, suggestions, explore sub-agents)
- Auto-compaction for long conversations
- Session persistence and resume
- Tiered permission system (default, accept-edits, plan, bypass)
- Interactive first-run setup wizard and a `/settings` screen for models and keys
- API key storage in the OS keyring (macOS Keychain, Windows Credential Manager, Linux Secret Service) or the settings file
- Presets for Xiaomi MiMo, Kimi, DeepSeek, Zhipu GLM, MiniMax, OpenAI, Anthropic and Ollama, plus any OpenAI-compatible endpoint

## Installation

```bash
cargo install --path crates/cli
```

Or build from source:

```bash
cargo build --release
```

The binary will be at `target/release/rusty`.

## Quick Start

On first run, rusty launches an interactive setup wizard that guides you through selecting a provider, entering your API key, and choosing where to store it:

```bash
rusty
```

To re-run the setup wizard at any time:

```bash
rusty --setup
```

## Usage

### Interactive TUI mode

```bash
# The model you set up in the wizard or /settings
rusty

# A preset, with the key from the environment
RUSTY_API_KEY=YOUR_KEY rusty --preset kimi

# An OpenAI-compatible server on this machine (Ollama, vLLM, llama.cpp, ...): no key needed
rusty --preset ollama
rusty --api-base http://localhost:8000/v1 --model qwen3-coder

# One elsewhere on your network needs a key (any value, if it doesn't check)
RUSTY_API_KEY=YOUR_KEY rusty --api-base http://local-llm:8000/v1 --model qwen3-coder
```

Prefer the setup wizard or `RUSTY_API_KEY` over `--api-key`: a key on the command line ends up in your shell history and is visible to other users in the process list.

### Non-interactive mode

```bash
rusty --prompt "Explain this codebase"
```

### Headless stdin mode

```bash
rusty --headless
```

### Plan mode

Press Shift+Tab to cycle default, accept-edits and plan, or type `/plan` (optionally followed by a task). Rusty investigates read-only, proposes a numbered plan with `exit_plan_mode`, and waits for your approval before executing it. Start in plan mode with `rusty --permissions plan`.

### Resume a session

```bash
rusty --resume SESSION_ID
```

### List sessions

```bash
rusty --list-sessions
```

## Configuration

### Where requests and keys go

Rusty sends requests to one endpoint, chosen in this order:

1. `--api-base`, if given.
2. The active model entry (set up in the wizard or `/settings`).
3. With no active entry: the `--preset` endpoint, then `OPENAI_BASE_URL`.

There is no built-in default. If none of these is set, Rusty says so and stops.

The API key is chosen for that endpoint, in this order:

1. `--api-key`, then `RUSTY_API_KEY`. These are explicit and go to whatever endpoint Rusty is using.
2. `OPENAI_API_KEY`, but only if the endpoint is `https://api.openai.com` or the `OPENAI_BASE_URL` you exported. A shell-wide OpenAI key is never sent to another provider.
3. A key saved in Rusty: the active entry's key while requests still go to that entry's server, otherwise the key of a saved entry on the same server. A key is saved for one entry, whether it's in the settings file or the OS keyring, and never goes to another entry.

Keys and an entry's custom headers stay with the server they were saved for. "Same server" means the same scheme, host and port. If `--api-base` or `--preset` points somewhere no key is saved for, Rusty stops before sending anything and asks for `--api-key` or `RUSTY_API_KEY`. The exception is a server on this machine (`localhost`, `127.0.0.1` or `::1`), such as Ollama: with no key for it, Rusty sends the request with no key at all.

### Settings File

`~/.rusty/settings.json` holds your model entries. The setup wizard and `/settings` write it, so you rarely need to edit it by hand:

```json
{
  "models": [
    {
      "group": "Kimi",
      "name": "kimi-global",
      "api_base": "https://api.kimi.ai/coding/v1",
      "model": "k3.1-pro",
      "fast_model": "k3.2-flash",
      "context_window": 1048576
    },
    {
      "group": "Local",
      "name": "local",
      "api_base": "http://local-llm:8000/v1",
      "model": "qwen3-coder"
    }
  ],
  "active_model": "kimi-global",
  "credential_store": "keyring",
  "allowed_tools": ["bash:cmd:git status", "bash:cmd:cargo check"]
}
```

Keys are saved per entry. The setup wizard stores its key in the OS keyring when one is available (`"credential_store": "keyring"`). Keys saved in `/settings`, or by the wizard when there's no keyring, go in this file under `api_keys`, in plain text. Rusty keeps the `~/.rusty` folder private to your user (mode 0700 on Unix) and creates the file as 0600. See the [settings reference](https://docs.rustycli.com/configuration/settings/) for every field.

### Environment Variables

| Variable | Purpose |
|---|---|
| `RUSTY_API_KEY` | API key for whatever endpoint Rusty uses |
| `OPENAI_API_KEY` | API key, only sent to `https://api.openai.com` or `OPENAI_BASE_URL` |
| `OPENAI_BASE_URL` | Endpoint to use when no model entry is active |
| `RUST_LOG` | Logging level (`debug`, `info`, `warn`; default `warn`) |
| `RUSTY_LOG_DIR` | Where log files go (default: the platform cache directory) |

### Presets

`--preset` takes a short name or an entry name. The wizard and `/settings` offer the same presets, including both the Global and China endpoints.

| `--preset` | Entry | API base | Model | Fast model |
|---|---|---|---|---|
| `xiaomi`, `mimo` | `xiaomi-cn` | `https://token-plan-cn.xiaomimimo.com/v1` | `mimo-v2.6-pro` | `mimo-v2.6-flash` |
| | `xiaomi-global` | `https://token-plan-sgp.xiaomimimo.com/v1` | `mimo-v2.6-pro` | `mimo-v2.6-flash` |
| `kimi`, `moonshot` | `kimi-cn` | `https://api.kimi.com/coding/v1` | `k3.1-pro` | `k3.2-flash` |
| | `kimi-global` | `https://api.kimi.ai/coding/v1` | `k3.1-pro` | `k3.2-flash` |
| `deepseek` | `deepseek-global` | `https://api.deepseek.com` | `deepseek-v4-pro` | `deepseek-flash` |
| | `deepseek-cn` | `https://api.deepseek.com` | `deepseek-v4-pro` | `deepseek-flash` |
| `zhipu`, `glm` | `zhipu-global` | `https://api.z.ai/api/coding/paas/v4` | `glm-5.4` | `glm-5.3-flash` |
| | `zhipu-cn` | `https://open.bigmodel.cn/api/coding/paas/v4` | `glm-5.4` | `glm-5.3-flash` |
| `minimax` | `minimax-global` | `https://api.minimax.io/v1` | `MiniMax-M4` | `MiniMax-M3.1-Flash` |
| | `minimax-cn` | `https://api.minimax.cn/v1` | `MiniMax-M4` | `MiniMax-M3.1-Flash` |
| | `openai` | `https://api.openai.com/v1` | `gpt-6.2-sol` | `gpt-6-luna` |
| `claude` | `anthropic` | `https://api.anthropic.com/v1` | `claude-sonnet-5-6` | `claude-haiku-5-5` |
| | `ollama` | `http://localhost:11434/v1` | `qwen3-coder:30b` | none |

Override the model with `--model` and the fast model with `--fast-model`, or turn fast-model routing off with `--no-fast-model`.

## CLI Options

```
-p, --prompt <TEXT>             Initial prompt (non-interactive mode)
-m, --model <MODEL>             Model to use
    --api-base <URL>            API base URL
    --preset <PRESET>           API provider preset, or an entry name such as kimi-global
    --fast-model <MODEL>        Fast model for background work
    --no-fast-model             Use the main model for background work too
    --api-key <KEY>             API key (prefer RUSTY_API_KEY or the wizard)
    --cwd <DIR>                 Working directory
    --permissions <MODE>        Permission mode (default/accept-edits/bypass/plan)
    --setup                     Run interactive setup wizard
    --resume <ID>               Resume session by ID
    --list-sessions             List saved sessions
-v, --verbose                   Verbose output
    --max-turns <N>             Max turns before stopping
    --max-tokens <N>            Max tokens per response
    --temperature <F>           Temperature
    --thinking-budget <N>       Reasoning token budget
    --thinking-level <LEVEL>    Thinking level (minimal, normal, deep, extended)
    --headless                  No TUI, just print responses
    --keymap <FILE>             JSON keymap file for custom key bindings
```

## Permission Modes

- **default**: Read-only tools run freely. File writes and bash commands that change things ask first.
- **accept-edits**: File writes inside the working directory run without asking. Bash commands that change things still ask.
- **plan**: Read-only. Rusty investigates and proposes a plan, and nothing is written or run until you approve it.
- **bypass**: No prompts except for protected files (below). Every other tool call runs as soon as the model makes it, including bash commands that touch paths outside the working directory. The file tools still refuse paths outside the working directory, but bash does not. There is no OS-level sandbox yet, so only use bypass in a disposable environment such as a container or VM.

In every mode, including accept-edits and bypass, the file tools ask before writing a protected file: credentials and shell start-up files (`~/.ssh`, `~/.aws`, `.netrc`, `.zshrc` and similar), Rusty's own settings, and files that run code in a repository (`.envrc`, `.git/config`, `.git/hooks/`, `.vscode/`, `.github/workflows/`, `.mcp.json`). Symlinks are followed before the check. With no one to ask (a `--prompt` run), those writes are refused.

Bash commands run with your user's permissions, and this check doesn't cover them. The approval prompts are a check on what the model does, not a sandbox.

## Slash Commands

Available in TUI and headless stdin modes:

| Command | Alias | Description |
|---|---|---|
| `/help` | `/h`, `/?` | List commands |
| `/init` | | Generate AGENTS.md for the codebase |
| `/resume` | `/r` | Resume a saved session |
| `/sessions` | `/s` | List saved sessions |
| `/compact` | | Force conversation compaction |
| `/clear` | | Clear the current conversation |
| `/copy` | `/c` | Copy last response to clipboard |
| `/model` | `/m` | Show current model |
| `/rename` | | Rename current session |
| `/permissions` | `/perms` | Manage always-approved tools list |
| `/settings` | | Open settings: models, keys and the active model |
| `/plan` | | Switch to plan mode, optionally with a task |
| `/test` | | Test the connection to the current model |
| `/version` | `/v` | Show the version and check for updates |
| `/quit` | `/exit`, `/q` | Exit (saves session) |

## Tools

The agent has access to these built-in tools:

| Tool | Description |
|---|---|
| `file_read` | Read file contents with optional offset/limit |
| `file_write` | Create or overwrite files |
| `file_edit` | Exact string match-and-replace editing |
| `apply_patch` | Add, update and delete files with a `*** Begin Patch` patch |
| `bash` | Execute shell commands |
| `grep` | Regex search across files |
| `glob` | File pattern matching |
| `web_fetch` | Fetch web page content |
| `todowrite` | Manage a structured task list |
| `agent` | Spawn a sub-agent for complex subtasks |
| `task_output`, `task_stop` | Read from or stop a background sub-agent |
| `question` | Ask you a question with options to pick from |
| `note`, `memory` | Keep notes during a session and project memory across sessions |
| `enter_plan_mode`, `exit_plan_mode` | Switch to plan mode, and present a plan for approval |

## Architecture

```
crates/
├── core/       Foundation: types, config, permissions, errors, credentials, setup wizard
├── provider/   OpenAI-compatible and Anthropic HTTP/SSE streaming clients
├── tools/      File I/O, bash, search, web fetch, patches, task list, sub-agents
├── agent/      Agent loop, compaction, sub-agent spawning
├── tui/        ratatui-based terminal UI
└── cli/        Binary entry point, CLI args, run modes
```

See [AGENTS.md](AGENTS.md) for detailed architecture documentation.

## Development

```bash
# Check compilation
cargo check --workspace

# Run tests
cargo test --workspace

# Build release
cargo build --release

# Format code
cargo fmt

# Lint
cargo clippy
```

## Security

Please don't report security problems in public issues. Use GitHub's private vulnerability reporting instead: on the repository's **Security** tab, choose **Report a vulnerability**. See [SECURITY.md](SECURITY.md).

## License

Copyright (C) 2026 PDG Global Limited

SPDX-License-Identifier: AGPL-3.0-or-later

This project is licensed under the GNU Affero General Public License v3.0 or later.
See [LICENSE](LICENSE) for the full license text.

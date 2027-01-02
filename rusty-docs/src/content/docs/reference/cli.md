---
title: CLI Flags
---


# CLI Flags

All flags can be passed to the `rusty` binary. Flags override values from the settings file and the active model entry for that run.

```bash title="terminal"
rusty [OPTIONS]
```

## General

| Flag | Description |
|------|-------------|
| `--setup` | Run the interactive setup wizard |
| `-v`, `--verbose` | Enable verbose output |
| `--keymap <FILE>` | JSON keymap file for custom key bindings |
| `-h`, `--help` | Print help |
| `-V`, `--version` | Print version |

## Model & Provider

| Flag | Description |
|------|-------------|
| `-m`, `--model <MODEL>` | Model to use (e.g. `k3.1-pro`, `gpt-6.2-sol`) |
| `--preset <PRESET>` | Provider preset: `xiaomi`, `kimi`, `deepseek`, `zhipu`, `minimax`, `claude`, or an entry name such as `kimi-global`, `openai`, `anthropic`, `ollama` (see [Presets](/configuration/presets/)) |
| `--fast-model <MODEL>` | Fast model for background work (compaction, suggestions, explore sub-agents) |
| `--no-fast-model` | Use the main model for background work too |
| `--api-key <KEY>` | API key. Prefer `RUSTY_API_KEY` or the setup wizard: a key on the command line ends up in your shell history and the process list. |
| `--api-base <URL>` | API base URL |
| `--max-tokens <N>` | Max tokens per response |
| `--temperature <F>` | Sampling temperature |
| `--thinking-budget <N>` | Reasoning token budget |
| `--thinking-level <LEVEL>` | Thinking level: `minimal`, `normal`, `deep`, `extended` |

## Session

| Flag | Description |
|------|-------------|
| `--resume <ID>` | Resume a saved session by ID |
| `--list-sessions` | List saved sessions and exit |

## Run Mode

| Flag | Description |
|------|-------------|
| `-p`, `--prompt <TEXT>` | Single prompt mode. Prints the response and exits. |
| `--headless` | Interactive REPL without TUI (stdin/stdout) |

## Permissions

| Flag | Description |
|------|-------------|
| `--permissions <MODE>` | Permission mode: `default`, `accept-edits`, `bypass`, `plan` |

## Agent

| Flag | Description |
|------|-------------|
| `--max-turns <N>` | Max agent turns before stopping |
| `--cwd <DIR>` | Working directory |

## Environment Variables

| Variable | Description |
|----------|-------------|
| `RUSTY_API_KEY` | API key for whatever endpoint Rusty uses |
| `OPENAI_API_KEY` | API key, only sent to `https://api.openai.com` or `OPENAI_BASE_URL` |
| `OPENAI_BASE_URL` | Endpoint to use when no model entry is active |
| `RUST_LOG` | Logging level (`debug`, `info`, `warn`; default `warn`) |
| `RUSTY_LOG_DIR` | Where log files go (default: the platform cache directory) |

:::tip
`--api-key` and `RUSTY_API_KEY` go to whatever endpoint Rusty is using, so only use them with an endpoint you trust. Use `--preset` for quick provider switching without editing config.
:::

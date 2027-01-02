---
title: Settings
description: Rusty configuration files and runtime settings
---


## Settings File

Rusty stores its persistent configuration at `~/.rusty/settings.json`. The setup wizard creates it on first run, and the wizard and `/settings` write it, so you rarely need to edit it by hand. Rusty keeps `~/.rusty` readable only by your user (mode 0700) and writes `settings.json` with mode 0600 on Unix.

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
  "allowed_tools": [
    "bash:cmd:git status",
    "bash:cmd:cargo check"
  ],
  "thinking_level": "normal"
}
```

### Fields

| Field | Type | Description |
|-------|------|-------------|
| `models` | array | Model registry entries (see Model Registry below) |
| `active_model` | string | Name of the active model entry |
| `api_keys` | object | Keys saved in the settings file, keyed by entry name (plain text) |
| `credential_store` | enum | `"keyring"` or `"settings_file"` (the default). Where the setup wizard stored its key. |
| `keyring_entry` | string | The entry the OS keyring's key belongs to. The keyring holds one key, and it only goes to this entry. |
| `allowed_tools` | string[] | Permanently allowed tool calls (see [Permissions](/configuration/permissions/)) |
| `thinking_level` | enum | `"minimal"`, `"normal"`, `"deep"` or `"extended"` |
| `permission_mode` | enum | Default permission mode saved from the `/settings` screen |

See [Credentials](/configuration/credentials/) for how keys are stored and which key goes where.

Older settings files with flat `api_key`, `api_base` and `default_model` fields are still read: Rusty turns them into a model entry named `default`, and the old key only goes to that entry.

## Model Registry

The `models` array defines the models you can switch between. Each entry has:

| Field | Type | Description |
|-------|------|-------------|
| `group` | string | Display grouping (e.g. "Xiaomi", "Anthropic") |
| `name` | string | Unique entry name, used by `active_model`, `api_keys` and `--preset` |
| `provider` | enum | Wire format. Leave it out for OpenAI-compatible endpoints (the default), or set `"anthropic"` for Anthropic's API. |
| `api_base` | string | API endpoint URL |
| `model` | string | Model ID sent to the API |
| `fast_model` | string | Cheaper model on the same endpoint for background work (compaction, suggestions, explore sub-agents) |
| `available_models` | string[] | Models to offer in the picker |
| `context_window` | number | Context window size in tokens |
| `thinking_budget` | number | Token budget for reasoning/thinking |
| `max_tokens` | number | Max output tokens (default 16384) |
| `temperature` | number | Sampling temperature |
| `extra_headers` | object | Additional HTTP headers. They are only sent to this entry's server. |

The `active_model` field selects which entry is used. The TUI `/settings` command provides an editor for the model registry, keys and the active model.

## Thinking Levels

The `thinking_level` field, or `--thinking-level` for one run, sets how much reasoning Rusty asks for. Each level corresponds to a token budget:

| Level | Token Budget | Use Case |
|-------|-------------|----------|
| `minimal` | 1024 | Simple queries, quick responses |
| `normal` | 4096 | Standard multi-step tasks |
| `deep` | 16384 | Complex reasoning, architecture decisions |
| `extended` | 32768 | The deepest level, for complex architectural work |

**Per-turn adjustment**: a thinking budget is only sent when the model has one configured (`thinking_budget` on the entry, or `--thinking-budget`). Rusty uses the full budget when the model is responding to your input, after a failed tool result, and in plan mode. When the latest messages are all successful tool results, it sends the minimal budget instead.

## CLI Flags

Most settings can be overridden for one run with CLI flags:

| Flag | Description |
|------|-------------|
| `-m`, `--model` | Override the model |
| `--fast-model` | Override the fast model used for background work |
| `--no-fast-model` | Use the main model for background work too |
| `--api-key` | API key (prefer `RUSTY_API_KEY` or the setup wizard) |
| `--api-base` | Override the API base URL |
| `--preset` | Use a named preset or entry (see [Presets](/configuration/presets/)) |
| `--permissions` | Set permission mode: `default`, `accept-edits`, `bypass`, `plan` |
| `--max-turns` | Maximum agent loop iterations |
| `--max-tokens` | Maximum tokens in the response |
| `--temperature` | Sampling temperature |
| `--thinking-budget` | Token budget for reasoning/thinking content |
| `--thinking-level` | Thinking level: `minimal`, `normal`, `deep`, `extended` |
| `--cwd` | Set the working directory |
| `-p`, `--prompt` | Run a single prompt without the TUI |
| `--headless` | Run in stdin REPL mode |
| `--resume` | Resume a saved session by ID |
| `--list-sessions` | List saved sessions |
| `-v`, `--verbose` | Enable verbose output |
| `--setup` | Run the setup wizard |
| `--keymap` | JSON keymap file for custom key bindings |

## Environment Variables

| Variable | Purpose |
|----------|---------|
| `RUSTY_API_KEY` | API key for whatever endpoint Rusty uses |
| `OPENAI_API_KEY` | API key, only sent to `https://api.openai.com` or `OPENAI_BASE_URL` |
| `OPENAI_BASE_URL` | Endpoint to use when no model entry is active |
| `RUST_LOG` | Logging level (`debug`, `info`, `warn`; default `warn`) |
| `RUSTY_LOG_DIR` | Where log files go (default: the platform cache directory) |

## Resolution Order

Rusty picks the endpoint in this order:

1. `--api-base`, if given.
2. The active model entry.
3. With no active entry: the `--preset` endpoint, then `OPENAI_BASE_URL`.

`--preset` replaces the active entry for that run. Other flags such as `--model`, `--max-tokens` or `--temperature` override the entry's values. There is no built-in default endpoint: if none is set, Rusty says so and stops.

---
title: Presets
description: Pre-configured provider presets for quick setup
---


## Available Presets

Rusty ships with presets for popular LLM providers. The setup wizard and `/settings` offer the same presets, including both the Global and China endpoints. On the command line, `--preset` takes a short name or an entry name:

| `--preset` | Entry | API Base | Model | Fast model |
|------------|-------|----------|-------|------------|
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

An empty first column means the entry name is the only name `--preset` accepts for it (for example `--preset openai` or `--preset xiaomi-global`).

The fast model is a cheaper model of the same provider, used for background work: compaction, suggestions and explore sub-agents. Main turns always use the main model.

## Usage

```bash
# Kimi, with the key from the environment
RUSTY_API_KEY=YOUR_KEY rusty --preset kimi

# The Global Kimi endpoint
RUSTY_API_KEY=YOUR_KEY rusty --preset kimi-global

# Local Ollama
rusty --preset ollama
```

If a preset points at a server you have no saved key for, Rusty stops before sending anything and asks for `--api-key` or `RUSTY_API_KEY`. A server on this machine (`localhost`, `127.0.0.1` or `::1`), such as Ollama, is the exception: Rusty sends the request with no key. Prefer `RUSTY_API_KEY` or the setup wizard over `--api-key`: a key on the command line ends up in your shell history and the process list.

## Custom Endpoints

For providers not listed as presets, set `--api-base` and `--model` directly:

```bash
RUSTY_API_KEY=YOUR_KEY rusty --api-base https://llm.example.com/v1 --model your-model
```

Any OpenAI-compatible API endpoint works, including local servers such as Ollama, vLLM and llama.cpp:

```bash
# On this machine: no key needed
rusty --api-base http://localhost:8000/v1 --model qwen3-coder

# Elsewhere on your network: set a key (any value, if the server doesn't check)
RUSTY_API_KEY=YOUR_KEY rusty --api-base http://local-llm:8000/v1 --model qwen3-coder
```

To keep a custom endpoint, add it as a model entry in the setup wizard (choose "Custom (OpenAI-compatible)") or in `/settings`.

## Presets vs Settings

`--preset` selects the provider for that run: its API base, model and fast model are used instead of your active model entry. You can still override individual fields with CLI flags:

```bash
# Xiaomi preset with a different model
rusty --preset xiaomi --model mimo-v2.6-flash

# Turn fast-model routing off
rusty --preset kimi --no-fast-model
```

## Configuring a Default Provider

To use a provider without flags every time, run `rusty --setup` (or open `/settings`) and pick it. This saves a model entry in `~/.rusty/settings.json` and makes it active:

```json
{
  "models": [
    {
      "group": "Kimi",
      "name": "kimi-global",
      "api_base": "https://api.kimi.ai/coding/v1",
      "model": "k3.1-pro",
      "fast_model": "k3.2-flash"
    }
  ],
  "active_model": "kimi-global"
}
```

Then run with just:

```bash
rusty
```

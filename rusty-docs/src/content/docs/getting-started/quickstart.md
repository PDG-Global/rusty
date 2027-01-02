---
title: Quickstart
description: Get Rusty running in under 5 minutes
---


## Prerequisites

- A Rust toolchain ([rustup](https://rustup.rs/) installs the version pinned in the repository's `rust-toolchain.toml`)
- An API key for a supported LLM provider

## Install

### From Source

```bash
git clone https://github.com/pdg-global/rusty.git
cd rusty
cargo build --release
```

The binary will be at `./target/release/rusty`.

### Via Cargo Install

From the repository root:

```bash
cargo install --path crates/cli
```

## First Run

When you run Rusty for the first time, the setup wizard launches automatically:

```bash
rusty
```

The wizard will:

1. **Select a provider** from Xiaomi MiMo, Kimi, DeepSeek, Zhipu GLM, MiniMax (each with Global and China endpoints), OpenAI, Anthropic, Ollama, or a custom OpenAI-compatible endpoint
2. **Choose credential storage**: the OS keyring (recommended, offered when one is available) or the settings file
3. **Enter your API key** (hidden input)
4. **Select a model** for the chosen provider
5. **Test connectivity** to verify the setup works

Configuration is saved to `~/.rusty/settings.json`. Run `rusty --setup` to go through the wizard again, or use `/settings` inside Rusty to add models and keys.

## Using a Preset

Skip the wizard by choosing a preset and passing the key in the environment:

```bash
RUSTY_API_KEY=YOUR_KEY rusty --preset kimi
```

Short preset names: `xiaomi`, `kimi`, `deepseek`, `zhipu`, `minimax`, `claude`. `--preset` also takes an entry name such as `kimi-global`, `openai`, `anthropic` or `ollama`. See [Presets](/configuration/presets/) for the full list.

:::caution
Prefer the setup wizard or `RUSTY_API_KEY` over `--api-key`. A key on the command line ends up in your shell history and is visible to other users in the process list.
:::

## Environment Variables

`RUSTY_API_KEY` goes to whatever endpoint Rusty is using. `OPENAI_API_KEY` is only sent to `https://api.openai.com` or the `OPENAI_BASE_URL` you exported, never to another provider:

```bash
export OPENAI_API_KEY=YOUR_OPENAI_KEY
rusty --preset openai
```

If both are set, `RUSTY_API_KEY` wins. See [Credentials](/configuration/credentials/) for the full order.

## Common Flags

| Flag | Description |
|------|-------------|
| `--model` | Override the model |
| `--fast-model` | Override the fast model used for background work |
| `--permissions` | Set permission mode: `default`, `accept-edits`, `bypass`, `plan` |
| `--thinking-level` | Thinking level: `minimal`, `normal`, `deep`, `extended` |
| `--cwd` | Set the working directory |
| `--prompt` | Run a single prompt without the TUI |
| `--resume` | Resume a saved session by ID |

See [CLI Flags](/reference/cli/) for every flag.

## Your First Conversation

Once running, just type your prompt and press Enter. Rusty will stream the response in real-time and offer to execute tools when needed.

Try asking:

- "What files are in this directory?"
- "Read the Cargo.toml and explain the dependencies"
- "Create a hello world script in Python"

Use `/help` to see available slash commands, or `/quit` to exit (session is saved automatically).

---
title: Credentials
description: API key management and credential storage
---


## Setting Up a Key

The easiest way to add a key is the setup wizard, which runs on first launch or with `rusty --setup`. You can also add and change keys for each model entry in the `/settings` screen.

For a single run, set `RUSTY_API_KEY` in the environment:

```bash
RUSTY_API_KEY=YOUR_KEY rusty --preset kimi
```

:::caution
Prefer the setup wizard or `RUSTY_API_KEY` over `--api-key`. A key passed on the command line ends up in your shell history and is visible to other users in the process list.
:::

## Where Requests and Keys Go

Rusty sends requests to one endpoint, chosen in this order:

1. `--api-base`, if given.
2. The active model entry (set up in the wizard or `/settings`).
3. With no active entry: the `--preset` endpoint, then `OPENAI_BASE_URL`.

There is no built-in default. If none of these is set, Rusty says so and stops.

The API key is chosen for that endpoint, in this order:

1.  **`--api-key`, then `RUSTY_API_KEY`**

    These are explicit and go to whatever endpoint Rusty is using. Empty values are ignored.

2.  **`OPENAI_API_KEY`**

    Used only if the endpoint is `https://api.openai.com` or the `OPENAI_BASE_URL` you exported. A shell-wide OpenAI key is never sent to another provider.

3.  **A key saved in Rusty**

    The active entry's key while requests still go to that entry's server, otherwise the key of a saved entry on the same server. A key is saved for one entry, whether it's in the settings file or the OS keyring, and never goes to another entry.

Keys and an entry's custom headers stay with the server they were saved for. "Same server" means the same scheme, host and port. If `--api-base` or `--preset` points somewhere no key is saved for, Rusty stops before sending anything and asks for `--api-key` or `RUSTY_API_KEY`. The exception is a server on this machine (`localhost`, `127.0.0.1` or `::1`), such as Ollama: with no key for it, Rusty sends the request with no key at all.

## Credential Store Options

Keys are saved per model entry. The `credential_store` field in `~/.rusty/settings.json` records where the wizard put its key.

### Keyring

Stores the key in the operating system's credential store:

- **macOS**: Keychain
- **Windows**: Credential Manager
- **Linux**: Secret Service (GNOME Keyring, KWallet)

The setup wizard offers the keyring when one is available and recommends it. The keyring holds a single key, and `keyring_entry` records which entry it belongs to. Rusty only sends it to that entry.

```json
{
  "credential_store": "keyring",
  "keyring_entry": "kimi-global"
}
```

### Settings File

This is the default when no keyring is in use (for example on headless Linux without a desktop session). Keys saved in `/settings`, or by the wizard when there's no keyring, go in the `api_keys` map, keyed by entry name:

```json
{
  "credential_store": "settings_file",
  "api_keys": {
    "kimi-global": "YOUR_KEY",
    "local": "YOUR_OTHER_KEY"
  }
}
```

:::caution
Keys in the settings file are stored in plain text. Rusty keeps `~/.rusty` readable only by your user (mode 0700) and writes `settings.json` with mode 0600 on Unix.
:::

### Older Settings Files

A flat `api_key` from an older settings file is moved to an entry named `default` when Rusty loads it, and it only goes to that entry.

## Switching Between Providers

Save one model entry per provider in the wizard or `/settings`, each with its own key, and switch the active entry in `/settings`. Each key stays with its own entry and server.

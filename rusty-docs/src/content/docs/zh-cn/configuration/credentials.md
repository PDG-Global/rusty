---
title: 凭据
description: API 密钥管理与凭据存储
---


## 设置密钥

添加密钥最简单的方式是设置向导，它会在首次启动时运行，也可以用 `rusty --setup` 再次运行。你还可以在 `/settings` 界面中为每个模型条目添加或修改密钥。

如果只用于单次运行，可以在环境变量中设置 `RUSTY_API_KEY`：

```bash
RUSTY_API_KEY=YOUR_KEY rusty --preset kimi
```

:::caution
建议使用设置向导或 `RUSTY_API_KEY`，而不是 `--api-key`。写在命令行上的密钥会留在 shell 历史中，并且其他用户可以在进程列表中看到。
:::

## 请求与密钥发往何处

Rusty 只把请求发送到一个端点，按以下顺序选择：

1. `--api-base`（如果提供）。
2. 当前激活的模型条目（在向导或 `/settings` 中设置）。
3. 没有激活条目时：`--preset` 的端点，其次是 `OPENAI_BASE_URL`。

没有内置的默认端点。如果以上都没有设置，Rusty 会提示并退出。

然后为该端点按以下顺序选择 API 密钥：

1.  **`--api-key`，其次是 `RUSTY_API_KEY`**

    这两者是显式指定的，会发送到 Rusty 当前使用的任何端点。空值会被忽略。

2.  **`OPENAI_API_KEY`**

    仅当端点是 `https://api.openai.com` 或你导出的 `OPENAI_BASE_URL` 时才会使用。shell 全局的 OpenAI 密钥绝不会发送给其他提供方。

3.  **Rusty 中保存的密钥**

    当请求仍发往激活条目的服务器时，使用该条目的密钥；否则使用同一服务器上已保存条目的密钥。无论保存在设置文件还是操作系统钥匙串中，一个密钥只属于一个条目，绝不会发给其他条目。

密钥和条目的自定义请求头只会发往保存它们时对应的服务器。「同一服务器」指协议、主机和端口都相同。如果 `--api-base` 或 `--preset` 指向一个没有保存密钥的地址，Rusty 会在发送任何内容之前停下，并要求提供 `--api-key` 或 `RUSTY_API_KEY`。本机上的服务器（`localhost`、`127.0.0.1` 或 `::1`，例如 Ollama）除外：没有为它保存密钥时，Rusty 会完全不带密钥发送请求。

## 凭据存储选项

密钥按模型条目保存。`~/.rusty/settings.json` 中的 `credential_store` 字段记录了设置向导把密钥存在哪里。

### 钥匙串

把密钥存储在操作系统的凭据存储中：

- **macOS**：钥匙串（Keychain）
- **Windows**：凭据管理器（Credential Manager）
- **Linux**：Secret Service（GNOME Keyring、KWallet）

当系统提供钥匙串时，设置向导会提供并推荐这一选项。钥匙串只保存一个密钥，`keyring_entry` 记录它属于哪个条目，Rusty 只会把它发送给该条目。

```json
{
  "credential_store": "keyring",
  "keyring_entry": "kimi-global"
}
```

### 设置文件

不使用钥匙串时（例如没有桌面会话的无头 Linux），这是默认方式。在 `/settings` 中保存的密钥，或者在没有钥匙串时由向导保存的密钥，会写入 `api_keys` 映射，以条目名为键：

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
设置文件中的密钥以明文存储。在 Unix 上，Rusty 会让 `~/.rusty` 只对你的用户可读（权限 0700），并以 0600 权限写入 `settings.json`。
:::

### 旧版设置文件

旧版设置文件中的扁平 `api_key` 在加载时会被移到名为 `default` 的条目下，并且只会发送给该条目。

## 在多个提供方之间切换

在向导或 `/settings` 中为每个提供方各保存一个模型条目，每个条目使用自己的密钥，然后在 `/settings` 中切换激活的条目。每个密钥都只跟随自己的条目和服务器。

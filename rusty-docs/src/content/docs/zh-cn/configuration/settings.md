---
title: 设置
description: Rusty 的配置文件与运行时设置
---


## 设置文件

Rusty 把持久化配置保存在 `~/.rusty/settings.json`。该文件由首次运行时的设置向导创建，之后由向导和 `/settings` 写入，因此很少需要手动编辑。在 Unix 上，Rusty 会让 `~/.rusty` 只对你的用户可读（权限 0700），并以 0600 权限写入 `settings.json`。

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

### 字段

| 字段 | 类型 | 说明 |
|-------|------|-------------|
| `models` | array | 模型注册表条目（见下方「模型注册表」） |
| `active_model` | string | 当前激活的模型条目名 |
| `api_keys` | object | 保存在设置文件中的密钥，以条目名为键（明文） |
| `credential_store` | enum | `"keyring"` 或 `"settings_file"`（默认）。设置向导存放密钥的位置。 |
| `keyring_entry` | string | 操作系统钥匙串中的密钥所属的条目。钥匙串只保存一个密钥，且只发送给该条目。 |
| `allowed_tools` | string[] | 永久允许的工具调用（见[权限](/zh-cn/configuration/permissions/)） |
| `thinking_level` | enum | `"minimal"`、`"normal"`、`"deep"` 或 `"extended"` |
| `permission_mode` | enum | 在 `/settings` 界面中保存的默认权限模式 |

密钥如何存储、哪个密钥发往哪里，见[凭据](/zh-cn/configuration/credentials/)。

带有扁平 `api_key`、`api_base` 和 `default_model` 字段的旧版设置文件仍可读取：Rusty 会把它们转换成名为 `default` 的模型条目，旧密钥只会发送给该条目。

## 模型注册表

`models` 数组定义了可切换的模型。每个条目包含：

| 字段 | 类型 | 说明 |
|-------|------|-------------|
| `group` | string | 显示分组（例如 "Xiaomi"、"Anthropic"） |
| `name` | string | 唯一的条目名，用于 `active_model`、`api_keys` 和 `--preset` |
| `provider` | enum | 传输格式。兼容 OpenAI 的端点可省略（默认），Anthropic 的 API 设为 `"anthropic"`。 |
| `api_base` | string | API 端点 URL |
| `model` | string | 发送给 API 的模型 ID |
| `fast_model` | string | 同一端点上更便宜的模型，用于后台工作（压缩、建议、explore 子代理） |
| `available_models` | string[] | 在选择器中提供的模型 |
| `context_window` | number | 上下文窗口大小（token） |
| `thinking_budget` | number | 推理/思考的 token 预算 |
| `max_tokens` | number | 最大输出 token 数（默认 16384） |
| `temperature` | number | 采样温度 |
| `extra_headers` | object | 额外的 HTTP 请求头。只会发送到该条目的服务器。 |

`active_model` 字段选择使用哪个条目。TUI 的 `/settings` 命令提供了模型注册表、密钥和激活模型的编辑器。

## 思考等级

`thinking_level` 字段（或单次运行的 `--thinking-level`）设置 Rusty 请求的推理量。每个等级对应一个 token 预算：

| 等级 | Token 预算 | 使用场景 |
|-------|-------------|----------|
| `minimal` | 1024 | 简单查询、快速响应 |
| `normal` | 4096 | 标准多步任务 |
| `deep` | 16384 | 复杂推理、架构决策 |
| `extended` | 32768 | 最深的等级，用于复杂的架构工作 |

**按轮调整**：只有当模型配置了思考预算（条目上的 `thinking_budget` 或 `--thinking-budget`）时才会发送预算。模型在回应你的输入、工具结果失败之后以及在 plan 模式下，Rusty 使用完整预算；当最新的消息全部是成功的工具结果时，改为发送最小预算。

## CLI 参数

大多数设置都可以用 CLI 参数在单次运行中覆盖：

| 参数 | 说明 |
|------|-------------|
| `-m`、`--model` | 覆盖模型 |
| `--fast-model` | 覆盖用于后台工作的快速模型 |
| `--no-fast-model` | 后台工作也使用主模型 |
| `--api-key` | API 密钥（建议使用 `RUSTY_API_KEY` 或设置向导） |
| `--api-base` | 覆盖 API base URL |
| `--preset` | 使用指定的预设或条目（见[预设](/zh-cn/configuration/presets/)） |
| `--permissions` | 设置权限模式：`default`、`accept-edits`、`bypass`、`plan` |
| `--max-turns` | 代理循环的最大迭代次数 |
| `--max-tokens` | 响应的最大 token 数 |
| `--temperature` | 采样温度 |
| `--thinking-budget` | 推理/思考内容的 token 预算 |
| `--thinking-level` | 思考等级：`minimal`、`normal`、`deep`、`extended` |
| `--cwd` | 设置工作目录 |
| `-p`、`--prompt` | 不启动 TUI，运行单个提示词 |
| `--headless` | 以标准输入 REPL 模式运行 |
| `--resume` | 按 ID 恢复已保存的会话 |
| `--list-sessions` | 列出已保存的会话 |
| `-v`、`--verbose` | 启用详细输出 |
| `--setup` | 运行设置向导 |
| `--keymap` | 自定义按键绑定的 JSON 键位文件 |

## 环境变量

| 变量 | 用途 |
|----------|---------|
| `RUSTY_API_KEY` | 发往 Rusty 当前所用端点的 API 密钥 |
| `OPENAI_API_KEY` | API 密钥，只发送到 `https://api.openai.com` 或 `OPENAI_BASE_URL` |
| `OPENAI_BASE_URL` | 没有激活模型条目时使用的端点 |
| `RUST_LOG` | 日志级别（`debug`、`info`、`warn`；默认 `warn`） |
| `RUSTY_LOG_DIR` | 日志文件目录（默认：平台缓存目录） |

## 解析顺序

Rusty 按以下顺序选择端点：

1. `--api-base`（如果提供）。
2. 当前激活的模型条目。
3. 没有激活条目时：`--preset` 的端点，其次是 `OPENAI_BASE_URL`。

`--preset` 会在本次运行中替代激活的条目。`--model`、`--max-tokens`、`--temperature` 等其他参数会覆盖条目中的值。没有内置的默认端点：如果都没有设置，Rusty 会提示并退出。

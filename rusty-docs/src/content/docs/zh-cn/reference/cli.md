---
title: CLI 参数
---


# CLI 参数

所有参数都可以传给 `rusty` 二进制文件。参数会在本次运行中覆盖设置文件和激活模型条目中的值。

```bash title="terminal"
rusty [OPTIONS]
```

## 通用

| 参数 | 说明 |
|------|-------------|
| `--setup` | 运行交互式设置向导 |
| `-v`、`--verbose` | 启用详细输出 |
| `--keymap <FILE>` | 自定义按键绑定的 JSON 键位文件 |
| `-h`、`--help` | 打印帮助 |
| `-V`、`--version` | 打印版本 |

## 模型与提供方

| 参数 | 说明 |
|------|-------------|
| `-m`、`--model <MODEL>` | 要使用的模型（例如 `k3.1-pro`、`gpt-6.2-sol`） |
| `--preset <PRESET>` | 提供方预设：`xiaomi`、`kimi`、`deepseek`、`zhipu`、`minimax`、`claude`，或条目名，例如 `kimi-global`、`openai`、`anthropic`、`ollama`（见[预设](/zh-cn/configuration/presets/)） |
| `--fast-model <MODEL>` | 用于后台工作的快速模型（压缩、建议、explore 子代理） |
| `--no-fast-model` | 后台工作也使用主模型 |
| `--api-key <KEY>` | API 密钥。建议使用 `RUSTY_API_KEY` 或设置向导：写在命令行上的密钥会留在 shell 历史和进程列表中。 |
| `--api-base <URL>` | API base URL |
| `--max-tokens <N>` | 每次响应的最大 token 数 |
| `--temperature <F>` | 采样温度 |
| `--thinking-budget <N>` | 推理 token 预算 |
| `--thinking-level <LEVEL>` | 思考等级：`minimal`、`normal`、`deep`、`extended` |

## 会话

| 参数 | 说明 |
|------|-------------|
| `--resume <ID>` | 按 ID 恢复已保存的会话 |
| `--list-sessions` | 列出已保存的会话后退出 |

## 运行模式

| 参数 | 说明 |
|------|-------------|
| `-p`、`--prompt <TEXT>` | 单次提示模式。打印响应后退出。 |
| `--headless` | 不带 TUI 的交互式 REPL（stdin/stdout） |

## 权限

| 参数 | 说明 |
|------|-------------|
| `--permissions <MODE>` | 权限模式：`default`、`accept-edits`、`bypass`、`plan` |

## 代理

| 参数 | 说明 |
|------|-------------|
| `--max-turns <N>` | 停止前的最大代理轮数 |
| `--cwd <DIR>` | 工作目录 |

## 环境变量

| 变量 | 说明 |
|----------|-------------|
| `RUSTY_API_KEY` | 发往 Rusty 当前所用端点的 API 密钥 |
| `OPENAI_API_KEY` | API 密钥，只发送到 `https://api.openai.com` 或 `OPENAI_BASE_URL` |
| `OPENAI_BASE_URL` | 没有激活模型条目时使用的端点 |
| `RUST_LOG` | 日志级别（`debug`、`info`、`warn`；默认 `warn`） |
| `RUSTY_LOG_DIR` | 日志文件目录（默认：平台缓存目录） |

:::tip
`--api-key` 和 `RUSTY_API_KEY` 会发送到 Rusty 当前使用的任何端点，因此只应与你信任的端点一起使用。使用 `--preset` 可以快速切换提供方，无需编辑配置。
:::

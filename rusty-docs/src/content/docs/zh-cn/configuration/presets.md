---
title: 预设
description: 用于快速配置的预置提供方预设
---


## 可用预设

Rusty 内置了常见 LLM 提供方的预设。设置向导和 `/settings` 提供相同的预设，包括国际（Global）和中国（China）两种端点。在命令行中，`--preset` 接受短名或条目名：

| `--preset` | 条目 | API Base | 模型 | 快速模型 |
|------------|------|----------|------|----------|
| `xiaomi`、`mimo` | `xiaomi-cn` | `https://token-plan-cn.xiaomimimo.com/v1` | `mimo-v2.6-pro` | `mimo-v2.6-flash` |
| | `xiaomi-global` | `https://token-plan-sgp.xiaomimimo.com/v1` | `mimo-v2.6-pro` | `mimo-v2.6-flash` |
| `kimi`、`moonshot` | `kimi-cn` | `https://api.kimi.com/coding/v1` | `k3.1-pro` | `k3.2-flash` |
| | `kimi-global` | `https://api.kimi.ai/coding/v1` | `k3.1-pro` | `k3.2-flash` |
| `deepseek` | `deepseek-global` | `https://api.deepseek.com` | `deepseek-v4-pro` | `deepseek-flash` |
| | `deepseek-cn` | `https://api.deepseek.com` | `deepseek-v4-pro` | `deepseek-flash` |
| `zhipu`、`glm` | `zhipu-global` | `https://api.z.ai/api/coding/paas/v4` | `glm-5.4` | `glm-5.3-flash` |
| | `zhipu-cn` | `https://open.bigmodel.cn/api/coding/paas/v4` | `glm-5.4` | `glm-5.3-flash` |
| `minimax` | `minimax-global` | `https://api.minimax.io/v1` | `MiniMax-M4` | `MiniMax-M3.1-Flash` |
| | `minimax-cn` | `https://api.minimax.cn/v1` | `MiniMax-M4` | `MiniMax-M3.1-Flash` |
| | `openai` | `https://api.openai.com/v1` | `gpt-6.2-sol` | `gpt-6-luna` |
| `claude` | `anthropic` | `https://api.anthropic.com/v1` | `claude-sonnet-5-6` | `claude-haiku-5-5` |
| | `ollama` | `http://localhost:11434/v1` | `qwen3-coder:30b` | 无 |

第一列为空表示 `--preset` 只接受该条目名（例如 `--preset openai` 或 `--preset xiaomi-global`）。

快速模型是同一提供方的更便宜的模型，用于后台工作：压缩、建议和 explore 子代理。主对话轮次始终使用主模型。

## 用法

```bash
# Kimi，密钥来自环境变量
RUSTY_API_KEY=YOUR_KEY rusty --preset kimi

# Kimi 国际端点
RUSTY_API_KEY=YOUR_KEY rusty --preset kimi-global

# 本地 Ollama
rusty --preset ollama
```

如果预设指向一个你没有保存密钥的服务器，Rusty 会在发送任何内容之前停下，并要求提供 `--api-key` 或 `RUSTY_API_KEY`。本机上的服务器（`localhost`、`127.0.0.1` 或 `::1`，例如 Ollama）除外：Rusty 会不带密钥发送请求。建议使用 `RUSTY_API_KEY` 或设置向导，而不是 `--api-key`：写在命令行上的密钥会留在 shell 历史和进程列表中。

## 自定义端点

对于未内置预设的提供方，直接设置 `--api-base` 与 `--model`：

```bash
RUSTY_API_KEY=YOUR_KEY rusty --api-base https://llm.example.com/v1 --model your-model
```

任何兼容 OpenAI 的 API 端点都可使用，包括 Ollama、vLLM、llama.cpp 等本地服务器：

```bash
# 本机：无需密钥
rusty --api-base http://localhost:8000/v1 --model qwen3-coder

# 局域网中的其他机器：需要设置密钥（如果服务器不校验，任意值即可）
RUSTY_API_KEY=YOUR_KEY rusty --api-base http://local-llm:8000/v1 --model qwen3-coder
```

要长期使用自定义端点，可在设置向导中（选择「Custom (OpenAI-compatible)」）或在 `/settings` 中把它添加为模型条目。

## 预设与设置

`--preset` 会为本次运行选定提供方：使用它的 API base、模型和快速模型，而不是当前激活的模型条目。你仍可用 CLI 参数覆盖单个字段：

```bash
# 使用 Xiaomi 预设，但换一个模型
rusty --preset xiaomi --model mimo-v2.6-flash

# 关闭快速模型路由
rusty --preset kimi --no-fast-model
```

## 配置默认提供方

如果不想每次都带参数，运行 `rusty --setup`（或打开 `/settings`）并选择提供方。这会在 `~/.rusty/settings.json` 中保存一个模型条目并将其激活：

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

之后只需运行：

```bash
rusty
```

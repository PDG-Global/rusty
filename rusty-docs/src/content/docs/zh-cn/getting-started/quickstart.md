---
title: 快速开始
description: 5 分钟内让 Rusty 跑起来
---


## 前置条件

- Rust 工具链（[rustup](https://rustup.rs/) 会安装仓库 `rust-toolchain.toml` 中固定的版本）
- 一个受支持的 LLM 提供方的 API 密钥

## 安装

### 从源码构建

```bash
git clone https://github.com/pdg-global/rusty.git
cd rusty
cargo build --release
```

二进制文件位于 `./target/release/rusty`。

### 通过 Cargo 安装

在仓库根目录下运行：

```bash
cargo install --path crates/cli
```

## 首次运行

首次运行 Rusty 时，设置向导会自动启动：

```bash
rusty
```

向导会引导你：

1. **选择提供方**——Xiaomi MiMo、Kimi、DeepSeek、智谱 GLM、MiniMax（均提供国际和中国端点）、OpenAI、Anthropic、Ollama，或自定义的兼容 OpenAI 的端点
2. **选择凭据存储方式**：操作系统钥匙串（推荐，可用时提供）或设置文件
3. **输入 API 密钥**（输入内容不显示）
4. **为所选提供方选择模型**
5. **测试连通性**，确认配置可用

配置会保存到 `~/.rusty/settings.json`。运行 `rusty --setup` 可重新走一遍向导，也可以在 Rusty 中用 `/settings` 添加模型和密钥。

## 使用预设

选择一个预设，并通过环境变量传入密钥，即可跳过向导：

```bash
RUSTY_API_KEY=YOUR_KEY rusty --preset kimi
```

预设短名：`xiaomi`、`kimi`、`deepseek`、`zhipu`、`minimax`、`claude`。`--preset` 也接受条目名，例如 `kimi-global`、`openai`、`anthropic` 或 `ollama`。完整列表见[预设](/zh-cn/configuration/presets/)。

:::caution
建议使用设置向导或 `RUSTY_API_KEY`，而不是 `--api-key`。写在命令行上的密钥会留在 shell 历史中，并且其他用户可以在进程列表中看到。
:::

## 环境变量

`RUSTY_API_KEY` 会发送到 Rusty 当前使用的端点。`OPENAI_API_KEY` 只会发送到 `https://api.openai.com` 或你导出的 `OPENAI_BASE_URL`，绝不会发给其他提供方：

```bash
export OPENAI_API_KEY=YOUR_OPENAI_KEY
rusty --preset openai
```

若两者都设置，以 `RUSTY_API_KEY` 为准。完整顺序见[凭据](/zh-cn/configuration/credentials/)。

## 常用参数

| 参数 | 说明 |
|------|-------------|
| `--model` | 覆盖模型 |
| `--fast-model` | 覆盖用于后台工作的快速模型 |
| `--permissions` | 设置权限模式：`default`、`accept-edits`、`bypass`、`plan` |
| `--thinking-level` | 思考级别：`minimal`、`normal`、`deep`、`extended` |
| `--cwd` | 设置工作目录 |
| `--prompt` | 不启动 TUI，运行单个提示词 |
| `--resume` | 按 ID 恢复已保存的会话 |

全部参数见 [CLI 参数](/zh-cn/reference/cli/)。

## 你的第一次对话

启动后，直接输入你的提示词并回车。Rusty 会实时流式返回响应，并在需要时请求执行工具。

不妨试着问：

- “这个目录里有哪些文件？”
- “读取 Cargo.toml 并解释其中的依赖”
- “用 Python 写一个 hello world 脚本”

输入 `/help` 查看可用的斜杠命令，或输入 `/quit` 退出（会话会自动保存）。

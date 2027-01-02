---
title: 子代理
description: 为复杂任务派生独立的子代理
---


## 概述

`agent` 工具会派生一个子代理，独立处理复杂的子任务。子代理在自己的上下文中运行，拥有独立的消息历史，非常适合委派调研、并行探索或多步工作。

## 参数

| 参数 | 类型 | 必填 | 说明 |
|-----------|------|----------|-------------|
| `task` | string | 是 | 交给子代理的任务描述 |
| `context` | string | 否 | 额外的上下文或约束 |
| `subagent_type` | string | 否 | `explore`（默认）或 `coder` |
| `description` | string | 否 | 在界面中显示的简短标签（3-5 个词） |
| `resume` | string | 否 | 要继续的先前子代理的 ID，而不是新建一个 |
| `run_in_background` | boolean | 否 | 启动子代理后不等待它完成。返回一个供 `task_output` 使用的任务 ID。 |

## 子代理类型

| 类型 | 工具 | 说明 |
|------|------|------|
| `explore` | `file_read`、`glob`、`grep`、`web_fetch` | 只读。配置了快速模型时使用快速模型运行。启动它按只读调用计算，因此无需批准，并且在 plan 模式下也允许。 |
| `coder` | `file_read`、`file_write`、`file_edit`、`apply_patch`、`bash`、`glob`、`grep`、`web_fetch`，以及 `question` 和 plan 模式工具 | 可以修改文件和运行命令。启动它按写入计算。 |

## 子代理如何工作

1. 父代理调用 `agent` 工具并给出任务描述。
2. 一个新的 `Agent` 实例在独立的 Tokio 任务中派生，拥有自己的消息历史。
3. 任何子代理都没有 `agent` 工具本身，以防止递归派生。
4. 子代理沿用父代理的权限模式，但 `default` 会变为 `accept-edits`。它们无人可询问，因此任何需要提示的调用都会被拒绝。例如在 accept-edits 模式下，coder 子代理可以编辑工作目录中的文件，但需要询问的 bash 命令会被拒绝。写入受保护文件总是被拒绝。
5. 子代理在 50 轮或 30 分钟后停止。
6. 子代理完成后，其最终响应会连同一个 ID 返回给父代理，之后可通过 `resume` 使用该 ID。Rusty 保留最近的 10 个子代理以供恢复。

## 后台子代理

设置 `run_in_background: true` 后，`agent` 工具会立即返回一个任务 ID，子代理继续工作。父代理之后可以使用：

| 工具 | 参数 | 说明 |
|------|------|------|
| `task_output` | `task_id` | 查看后台子代理的状态，完成后获取结果 |
| `task_stop` | `task_id` | 将正在运行的后台子代理标记为已停止 |

## 使用场景

**调研任务：** 委派一个需要多步调查的研究问题。

```json
{
  "task": "Find all usages of the `RustyError` enum across the codebase and categorize them by variant.",
  "context": "Focus on error handling patterns in the agent and tools crates."
}
```

**并行探索：** 派生多个子代理，同时探索代码库的不同部分。

```json
{
  "task": "Explain the streaming implementation in the provider crate.",
  "context": "Look at openai.rs and types.rs. Focus on SSE parsing and event accumulation.",
  "run_in_background": true
}
```

**实现工作：** 把一个独立的改动交给 coder 子代理。

```json
{
  "task": "Add unit tests for the glob tool's path handling.",
  "subagent_type": "coder",
  "description": "glob path tests"
}
```

## 约束

- 子代理不能再派生子代理（不支持递归嵌套）。
- 子代理从不显示权限提示：需要询问的调用会被拒绝。
- 子代理与父代理共享同一工作目录，以及相同的工作目录检查。
- 子代理的结果以单个文本响应返回；中间步骤对父代理不可见。

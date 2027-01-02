---
title: 任务管理
description: 用 todowrite 进行结构化任务跟踪
---


## 概述

`todowrite` 工具在对话中提供结构化的任务列表管理，让 LLM 能够规划、跟踪并汇报多步工作的进度。当前任务列表会显示在模型的系统提示词中，以及 TUI 的 Tasks 面板中。

任务属于会话，并按项目存储在 `~/.rusty/tasks/` 下，因此恢复的会话会保留其任务列表。

## 任务 ID

每个任务都有一个稳定的 ID：`T1`、`T2` 等，子任务在父任务下编号（`T1.1`、`T1.2`、`T1.1.1`）。添加或完成其他任务时，ID 不会改变。

## 操作

每次调用执行一个操作，或者用 `operations` 按顺序执行多个操作：

| 动作 | 字段 | 说明 |
|------|------|------|
| `create` | `summary`，可选 `parent_id` | 新增任务 |
| `list` | | 列出任务 |
| `start` | `id` | 将任务标记为 `in_progress`（也会重新打开已完成或已放弃的任务） |
| `block` | `id`，可选 `reason` | 将任务标记为 `blocked` |
| `unblock` | `id` | 将受阻任务重新标记为 `open` |
| `done` | `id`，可选 `summary` | 将任务标记为完成 |
| `abandon` | `id`，可选 `reason` | 放弃任务而不完成 |
| `rename` | `id`、`summary` | 修改任务摘要 |
| `reopen` | `id` | 重新打开已完成或已放弃的任务 |

这些字段可以放在 `operation` 对象中，也可以放在顶层。旧的 `{"todos": [...]}` 形式（带 `content`、`status` 和 `priority` 字段）仍被接受：它会替换整个列表，未包含在其中的任务会被放弃。

## 任务状态

| 状态 | 含义 |
|--------|---------|
| `open` | 尚未开始 |
| `in_progress` | 正在进行 |
| `blocked` | 正在等待某些条件 |
| `done` | 已成功完成 |
| `abandoned` | 未完成即放弃 |

## 工作流

多步任务的推荐工作流：

1.  **规划**——创建包含具体、可执行条目的任务列表。每个任务都应具体（例如「在 Z.rs 的 Y 结构体中添加 X 字段」），而非含糊（例如「改进错误处理」）。

2.  **执行**——按顺序处理任务。开始处理前先 start，完全完成后再标记为 done。

3.  **跟踪**——若执行中发现新工作，将其加入列表。若任务受阻，将其标记为 `blocked` 并注明原因。

4.  **验证**——所有任务完成后，对照最初的需求检查工作成果。

在 plan 模式中批准计划后，计划的顶层步骤会成为任务列表。

## 示例

一次调用中先创建所有任务：

```json
{
  "operations": [
    { "action": "create", "summary": "Add error variant for network timeouts in error.rs" },
    { "action": "create", "summary": "Update provider to map timeout errors" },
    { "action": "create", "summary": "Write tests for timeout handling" }
  ]
}
```

之后，在一次调用中完成一个任务并开始下一个：

```json
{
  "operations": [
    { "action": "done", "id": "T1" },
    { "action": "start", "id": "T2" }
  ]
}
```

## 最佳实践

- **保持列表简短。** 通常 3-7 个任务。把更大的工作拆分为多个阶段。
- **具体明确。** 每个任务应描述一个具体动作，而非一个目标。
- **批量更新。** 在任务状态变化时更新列表，而不是每次编辑后都更新。
- **添加新发现的工作。** 若在执行中发现新任务，将其加入。
- **完成后才标记 done。** 测试失败或工作只完成一部分时不要标记。

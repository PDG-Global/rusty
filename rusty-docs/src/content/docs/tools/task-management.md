---
title: Task Management
description: Structured task tracking with todowrite
---


## Overview

The `todowrite` tool provides structured task list management within a conversation. It allows the LLM to plan, track, and report progress on multi-step work. The current task list is shown to the model in its system prompt, and in the TUI's Tasks panel.

Tasks belong to the session and are stored per project under `~/.rusty/tasks/`, so a resumed session keeps its task list.

## Task IDs

Each task gets a stable ID: `T1`, `T2`, and so on, with sub-tasks numbered under their parent (`T1.1`, `T1.2`, `T1.1.1`). IDs don't change when other tasks are added or completed.

## Operations

Each call performs one operation, or several in order with `operations`:

| Action | Fields | Description |
|--------|--------|-------------|
| `create` | `summary`, optional `parent_id` | Add a new task |
| `list` | | List the tasks |
| `start` | `id` | Mark a task `in_progress` (also reopens a done or abandoned task) |
| `block` | `id`, optional `reason` | Mark a task `blocked` |
| `unblock` | `id` | Mark a blocked task `open` again |
| `done` | `id`, optional `summary` | Mark a task complete |
| `abandon` | `id`, optional `reason` | Drop a task without completing it |
| `rename` | `id`, `summary` | Change a task's summary |
| `reopen` | `id` | Reopen a done or abandoned task |

The fields can be passed inside an `operation` object or at the top level. An older form, `{"todos": [...]}` with `content`, `status` and `priority` fields, is still accepted: it replaces the whole list, and tasks left out of it are abandoned.

## Task Statuses

| Status | Meaning |
|--------|---------|
| `open` | Not yet started |
| `in_progress` | Currently being worked on |
| `blocked` | Waiting on something |
| `done` | Finished successfully |
| `abandoned` | Dropped without completing |

## Workflow

The recommended workflow for multi-step tasks:

1.  **Plan** -- Create a task list with concrete, actionable items. Each task should be specific (e.g. "Add X field to Y struct in Z.rs"), not vague (e.g. "Improve error handling").

2.  **Execute** -- Work through tasks in order. Start each task before working on it and mark it done when it's fully complete.

3.  **Track** -- If new work is discovered during execution, add it to the list. If a task is blocked, mark it `blocked` with a reason.

4.  **Verify** -- After all tasks are done, review the work against the original request.

When you approve a plan in plan mode, the plan's top-level steps become the task list.

## Example

Create tasks up front in one call:

```json
{
  "operations": [
    { "action": "create", "summary": "Add error variant for network timeouts in error.rs" },
    { "action": "create", "summary": "Update provider to map timeout errors" },
    { "action": "create", "summary": "Write tests for timeout handling" }
  ]
}
```

Later, finish one task and start the next together:

```json
{
  "operations": [
    { "action": "done", "id": "T1" },
    { "action": "start", "id": "T2" }
  ]
}
```

## Best Practices

- **Keep lists short.** 3-7 tasks is typical. Break larger work into phases.
- **Be specific.** Each task should describe a concrete action, not a goal.
- **Batch related changes.** Update the list when a task changes state, not after every edit.
- **Add discovered work.** If you find new tasks during execution, add them.
- **Only mark done when complete.** Not when tests are failing or the work is partial.

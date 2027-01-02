---
title: Sessions
description: Save, resume, and manage conversation sessions
---


## Overview

Rusty automatically saves conversation sessions under `~/.rusty/sessions/` as JSON files, in a separate folder for each project (working directory). Each session stores the full message history, model information, and timestamps.

## Session Storage

Sessions are stored at:

```
~/.rusty/sessions/
└── <project>-<hash>/
    ├── <session-id>.json
    ├── <session-id>.notes.md
    ├── <session-id>.checkpoint.md
    └── ...
```

The project folder name is the working directory's name plus a short hash of its full path, so different projects never see each other's sessions.

Each session file contains:

- **id**: Unique session identifier
- **name**: Optional name set with `/rename`
- **messages**: Full conversation history
- **model**: Model used for the conversation
- **created_at**: Session start timestamp
- **updated_at**: Last activity timestamp

### Sidecar Files

Sessions can have associated sidecar files:

| File | Purpose |
|------|---------|
| `<id>.notes.md` | Session-scoped scratchpad written by the `note` tool. Content is processed during checkpoint extraction and cleared after use. |
| `<id>.checkpoint.md` | Structured state extracted during Tier 2 compaction. Preserves key context when old messages are summarised. |

Sidecar files are deleted along with their session.

## Listing Sessions

View all saved sessions:

```bash
rusty --list-sessions
```

This lists the saved sessions for the current project.

## Resuming a Session

Resume a previous session by its ID:

```bash
rusty --resume <session-id>
```

In TUI mode, use the `/resume` slash command for an interactive picker that lets you browse and select from saved sessions. In stdin REPL mode, `/resume` lists the sessions and asks for a number.

## Session Management

### Auto-Save

Sessions are saved automatically:

- In TUI mode: when you exit (via `/quit`, `Ctrl+D`, or closing the terminal)
- In headless mode: after the response completes
- In stdin REPL mode: when you exit

### Session Naming

Sessions can be renamed using the `/rename` slash command in TUI or stdin REPL mode.

### Session Limits

When Rusty starts, it deletes sessions for the current project that haven't been updated in 30 days, and keeps at most the 50 most recent ones. Their sidecar files are deleted with them.

## Workflow Examples

### Long-Running Development

Start a session, work on a feature, exit when done:

```bash
rusty
# ... work on the feature ...
# /quit to exit and save
```

Resume the next day:

```bash
rusty --resume <session-id>
# or in TUI: /resume
```

### Scripting with Context

Use headless mode to build up context across multiple calls:

```bash
# First call
rusty --prompt "Analyse the crate structure"

# Resume for follow-up (session auto-saved from previous call)
rusty --resume <session-id> --prompt "Now suggest improvements"
```

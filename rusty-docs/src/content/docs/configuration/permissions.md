---
title: Permissions
description: Understanding Rusty's tiered permission system
---


## Permission Modes

Rusty uses a tiered permission system to decide which tool calls run on their own and which ask you first. There are four modes:

| Mode | Description |
|------|-------------|
| `default` | Read-only tools run freely. File writes and bash commands that change things ask first. |
| `accept-edits` | File writes inside the working directory run without asking. Bash commands that change things still ask. |
| `plan` | Read-only. Rusty investigates and proposes a plan, and nothing is written or run until you approve it. |
| `bypass` | No prompts except for protected files (below). Every other tool call runs as soon as the model makes it. |

Set the mode when you start Rusty:

```bash
rusty --permissions accept-edits
```

In the TUI, Shift+Tab cycles default, accept-edits and plan.

:::caution
Bypass mode also skips the bash tool's check for paths outside the working directory, so bash commands can touch any file your user can. The file tools still refuse paths outside the working directory. There is no OS-level sandbox yet, so only use bypass in a disposable environment such as a container or VM.
:::

## What the Permissions Protect

The permission modes and approval prompts are a check on what the model does, not a sandbox:

- The file tools (`file_read`, `file_write`, `file_edit`, `apply_patch`, `grep`, `glob`) refuse paths outside the working directory, in every mode.
- Bash commands run with your user's permissions. Outside bypass mode, Rusty asks before running a command that changes things, and refuses commands whose paths it can see lead outside the working directory.
- Writes to protected files always ask, in every mode.

### Protected Files

In every mode, including accept-edits and bypass, the file tools ask before writing a protected file, and no allowlist entry skips that prompt. With no one to ask (a `--prompt` run, or a sub-agent), those writes are refused.

A path is protected if any of its components (or run of components) matches one of these names:

- Credentials: `.ssh`, `.gnupg`, `id_rsa`, `id_ed25519`, `id_ecdsa`, `id_dsa`, `.netrc`, `.npmrc`, `.pypirc`, `.docker/config.json`, `.aws/credentials`, `.aws/config`, `.kube/config`
- Shell start-up and user config: `.bashrc`, `.bash_profile`, `.bash_login`, `.bash_logout`, `.zshrc`, `.zprofile`, `.zshenv`, `.profile`, `.gitconfig`
- Rusty's own settings: `.rusty`
- Files that run code in a repository: `.envrc`, `.git/config`, `.git/hooks`, `.vscode`, `.github/workflows`, `.mcp.json`

Matching is by whole path component, case-insensitive, never by substring. Symlinks are followed before the check, so a link inside the project that leads into `.git/hooks` is still protected.

Bash commands are not covered by this check.

## Permission Levels

Each tool has a permission level:

| Level | Description | Examples |
|-------|-------------|----------|
| `None` | No special permissions needed | `todowrite`, `note`, `memory`, `question`, `task_output`, `task_stop`, `enter_plan_mode`, `exit_plan_mode` |
| `ReadOnly` | Can read but not modify | `file_read`, `grep`, `glob`, `web_fetch` |
| `Write` | Can create or modify files | `file_write`, `file_edit`, `apply_patch`, `agent` |
| `Execute` | Can run system commands | `bash` (classified per command) |

A read-only bash command counts as `ReadOnly`, and so does an `agent` call that starts a new explore sub-agent.

## Bash Command Classification

The bash tool uses `classify_bash_command()` to decide whether a command is read-only. Anything it doesn't recognise is treated as a command that changes things.

### Read-Only Commands

These run without asking. Outside bypass mode, the check for paths outside the working directory still applies to them.

- `ls`, `cat`, `head`, `tail`, `wc`, `grep`, `rg`, `diff`, `stat`, `du`, `pwd`, `which`, `whoami`, `date`, `uname`
- `find` without `-exec`, `-ok`, `-delete`, `-fprint` or `-fls`; `sed` whose script only prints or edits the text stream (no `e`, `w`, `W`, `r` or `R` command or flag, no `-i` or `-f`); `sort` without `-o` or `--compress-program`; `tree` without `-o`; `uniq` without an output file
- `git status`, `git log`, `git diff`, `git show`, `git blame` and other git read commands, as long as they have no `--output`, `--upload-pack`, `--receive-pack` or `--exec` option (and, for `git grep`, no `-O`)
- `git branch` and `git tag` in their listing forms (`-a`, `-v`, `--list`, `--contains` and so on), and `git remote` bare, with `-v`, `show` or `get-url`
- `cargo metadata --no-deps`, `cargo version`, `cargo search`, `cargo locate-project`, `cargo verify-project`, `cargo fmt --check`
- `npm list`, `npm view`, a bare `npm version`, `npm config list` without `--json`, `pip list`, `pip show`, `docker ps`, `docker logs`
- Pipelines and chains (`|`, `&&`, `;`) where every command is read-only

### Commands That Ask

These need approval in `default` and `accept-edits` mode:

- `git commit`, `git push`, `git checkout`, and any git command with `-C`, `--git-dir` or `--work-tree`
- `git diff --output=…` and other git commands with `--output`, git commands with `--upload-pack`, `--receive-pack` or `--exec`, `git grep -O`, `git archive`, and creating, renaming or deleting branches, tags and remotes
- `rm`, `mv`, `cp`, `mkdir`, `touch`
- `cargo check`, `cargo clippy`, `cargo test`, `cargo doc`, `cargo build`, `cargo run`: compiling runs the project's build scripts and proc macros, which is project code
- `cargo tree` and `cargo metadata` (without `--no-deps`): they can call a rustc wrapper set in the project's cargo config
- `sed` scripts with `e`, `w`, `W`, `r` or `R`, `sed -i`, `sed -f`, and `sort --compress-program`
- `npx`, `npm install`, `npm test`, `npm version <x>`, `npm config get`/`set`, `npm config list --json`, `pip install`
- `curl`, `ssh`, `python`, `node`, and anything else not on the read-only list
- `env`, `printenv`, `eval`, `source`, `xargs`, `tee`
- Any command with a redirect (`>`), a heredoc, command substitution (`$(...)`, backticks), globs, variables or `..`

## Allowlists

### Permanent Allowlist

Choosing "Allow Always" at a prompt saves an entry to the `allowed_tools` array in `~/.rusty/settings.json`. You can also add entries by hand:

```json
{
  "allowed_tools": [
    "bash:cmd:git status",
    "bash:cmd:cargo check",
    "file_write"
  ]
}
```

Bash entries are `bash:cmd:` followed by the exact command. An entry matches only that exact command string, not commands that start with it. Entries for other tools are the bare tool name. Older entries such as `bash:git status` never match, so those commands prompt again.

Some bash commands are never saved and never match an entry: commands with `;`, `|`, `&`, redirects, globs, `~`, `..`, variables or command substitution, a leading `VAR=value`, or `bash -c`-style forms. For these, "Allow Always" works like "Allow Once".

Use `/permissions` to list the saved entries and `/permissions remove <entry>` to revoke one.

### Session Allowlist

When you choose "Allow Session" at a prompt, matching calls are allowed for the rest of the session. Session entries are not saved.

## Permission Decision Flow

When a tool is called, Rusty checks permissions in this order:

1.  **Plan mode** -- If Rusty is planning, allow only read-only tools, `None`-level tools and `exit_plan_mode`. Deny everything else, whatever mode the session was in before.
2.  **Protected files** -- A write to a protected file always goes to the prompt, in every mode, and no allowlist skips it. With no prompt available (for example a `--prompt` run), it's denied.
3.  **Bypass mode** -- If the mode is `bypass`, allow everything else.
4.  **Read-only or None level** -- Tools at the `ReadOnly` or `None` level are allowed.
5.  **Accept-edits + Write** -- If the mode is `accept-edits` and the tool level is `Write`, allow without prompting.
6.  **Permanent allowlist** -- Allow if the call matches an entry in `allowed_tools`.
7.  **Session allowlist** -- Allow if you allowed this call earlier in the session.
8.  **Prompt** -- Ask you. With no prompt available, deny.

### Prompt Options

When a prompt appears, you can choose:

| Option | Description |
|--------|-------------|
| Allow Once | Allow this single call |
| Allow Session | Allow for the rest of this session |
| Allow Always | Save to `allowed_tools` in settings |
| Deny | Block this call. You can add a note telling Rusty what to do instead. |

## Plan Mode

Plan mode lets Rusty investigate before it changes anything. Press Shift+Tab to cycle default, accept-edits and plan, or run `/plan` (optionally followed by a task). To start in plan mode, use `--permissions plan`.

1. **Investigate**: read-only tools, read-only shell commands and explore sub-agents are allowed. Everything else is denied, even in bypass mode.
2. **Propose**: Rusty calls `exit_plan_mode` with a numbered plan, which appears in the transcript.
3. **Approve**: reply 1 (approve and auto-accept edits), 2 (approve and ask before edits) or 3 / any text (keep planning with your feedback). A session that was in bypass mode before planning returns to bypass.
4. **Execute**: the plan's top-level steps become the task list and Rusty implements them in the same run.

With `--prompt` there is no one to ask, so the plan is printed and the run ends, still in plan mode.

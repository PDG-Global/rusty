---
title: Bash
description: Execute shell commands with automatic classification
---


## Overview

The `bash` tool executes shell commands in the working directory. It uses an automatic classifier to determine whether a command is read-only or requires write/execute permissions.

Commands run with your user's permissions. The classifier and approval prompts are a check on what the model does, not a sandbox.

## Parameters

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `command` | string | Yes | The shell command to execute |
| `timeout` | integer | No | Timeout in seconds (default: 120) |

## Command Classification

Rusty classifies bash commands to determine permission requirements automatically.

### Read-Only Commands

These commands run without asking:

**File inspection:** `ls`, `cat`, `head`, `tail`, `wc`, `grep`, `rg`, `file`, `stat`, `du`, `diff`, `tree` (without `-o`), `find` (without `-exec`, `-ok`, `-delete`, `-fprint` or `-fls`), `sed` (when its script only prints or edits the text stream: no `e`, `w`, `W`, `r` or `R`, no `-i` or `-f`), `sort` (without `-o` or `--compress-program`)

**Git read operations:** `git status`, `git log`, `git diff`, `git show` and `git blame` (without `--output`, `--upload-pack`, `--receive-pack`, `--exec`, or `grep -O`); `git branch` and `git tag` when listing; `git remote`, `git remote -v`, `git remote show` and `git remote get-url`

**Project info:** `cargo metadata --no-deps`, `cargo fmt --check`, `npm list`, `npm view`, `npm config list` (without `--json`), `pip list`, `pip show`

**System info:** `uname`, `whoami`, `pwd`, `which`, `date`

### Write/Execute Commands

These commands ask first in `default` and `accept-edits` mode:

**Git write operations:** `git commit`, `git push`, `git checkout`, `git merge`, `git rebase`, `git stash`

**File operations:** `rm`, `mv`, `cp`, `chmod`, `chown`, `mkdir`, `touch`

**Build, test and packages:** `cargo check`, `cargo clippy`, `cargo test`, `cargo tree`, `cargo metadata`, `cargo build`, `cargo run`, `npm test`, `npm install`, `npx`, `pip install`, `cargo install`. Commands that compile a project run its build scripts and macros, and `cargo tree` and `cargo metadata` can call a rustc wrapper set in the project's cargo config, so they ask like any other code.

**Writes through options:** `git diff --output`, `git archive`, creating or deleting branches, tags and remotes, `npm version <x>`, `npm config get`/`set`, `sed` scripts with `e`, `w` or `W`, `sort --compress-program`, and git's `--upload-pack`, `--receive-pack`, `--exec` and `grep -O`

**Execution:** `ssh`, `curl`, `wget`, `python`, `node`, `env`, `eval`, `source`, `xargs`

Anything not on the read-only list asks first.

### Piped Commands

When commands are piped or chained (`|`, `&&`, `||`, `;`), the classifier examines every part. If all parts are read-only, the command is classified as read-only. Redirects, heredocs, command substitution, globs, variables and `..` always make a command ask:

```bash
# Read-only: ls piped to grep
ls -la | grep ".rs"

# Asks: redirect to file
echo "hello" > output.txt
```

## Path Checks

Outside bypass mode, the bash tool validates paths before executing commands via `check_bash_paths()`:

- **Path token extraction**: Parses the command for path-like tokens (absolute paths, `..` components, `~` expansions, option values such as `--out=/path`).
- **Redirect target validation**: Validates every redirect target (`<`, `>`, `>>`, `2>`, `&>`) against the working directory.
- **Directory changes**: Follows `cd`, `pushd` and `popd` so later parts of the command are checked against the new directory.
- **Boundary enforcement**: Rejects commands where any path token or redirect target resolves outside the working directory.

```bash
# Allowed: relative path within project
cat src/main.rs

# Blocked: absolute path outside the working directory
cat /etc/passwd

# Blocked: redirect target outside the working directory
echo "data" > /tmp/output.txt
```

:::caution
The path check does not catch read paths built from shell variables or subshells, or what scripts run through interpreters (`bash -c`, `python -c`, ...) do. Bypass mode skips the check entirely, so bash commands can touch any file your user can. There is no OS-level sandbox yet.
:::

## Git

git commands run with `safe.bareRepository=explicit`, so git won't use a bare repository it finds by walking into a folder (one checked into a project, for example). To work inside a bare repository on purpose, name it with `git --git-dir=<path>`; that command asks before running.

## Examples

```json
{
  "command": "cargo check --workspace"
}
```

```json
{
  "command": "git diff --stat HEAD~5",
  "timeout": 30
}
```

```json
{
  "command": "python -m pytest tests/ -v",
  "timeout": 300
}
```

## Error Handling

- Commands that exit with a non-zero status return the stderr output along with the exit code.
- Commands exceeding the timeout are terminated and return a timeout error.
- The working directory is always the project root (or the directory specified with `--cwd`).

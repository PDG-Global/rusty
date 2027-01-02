# OS-Level Sandboxing for the Bash Tool — Design Spec

- Status: draft for review (not implemented)
- Owner: Harry (draft), Ben (bash-tool sanity check), Thomas (security review before implementation)
- Scope: `BashTool` only — `Command::new("bash")` in `crates/tools/src/bash.rs`

## Problem

`check_bash_paths` in `crates/tools/src/bash.rs` is static analysis over the
command string. It is a strong first layer, but it cannot see what the shell
does at run time: glob expansion (`cat s*` expanding to an outside symlink),
interpreter scripts (`bash -c`, `python -c`), `cd` tracking gaps, and words
with shell syntax that skip the bare-name check. The read-only/write
classifier already forces approval for risky syntax, so these cases degrade
to a prompt — but anything an operator approves then runs unsandboxed, and
the static check is skipped entirely in `BypassPermissions` mode. Only
kernel-level enforcement closes the post-approval escape class.

## Scope and non-goals

In scope:

- The `bash` tool: every `Command::new("bash")` invocation in
  `crates/tools/src/bash.rs`, in `Default` and `AcceptEdits` permission
  modes.

Out of scope (unchanged):

- The internal fixed-argv `git` invocations in `crates/core`
  (`memory.rs`, `context.rs`) — trusted, no model-supplied argv.
- File tools (`file_read`, `file_write`, `file_edit`, `glob`, `grep`),
  which already canonicalize through `resolve_path` in
  `crates/tools/src/lib.rs`. The OS sandbox complements them; it does not
  replace the Rust-level path validation.
- `BypassPermissions` mode, which intentionally opts out of both the
  static check and the sandbox. That opt-out must stay explicit and
  documented.

## Design

### Enforcement points

One enforcement point, applied in `BashTool::execute` after the existing
`check_bash_paths` call and before spawn:

1. Permission prompt (classifier valve, unchanged).
2. Static containment check `check_bash_paths` (unchanged).
3. **OS sandbox launch** (new).
4. Spawn, timeout, and process-group kill (unchanged mechanics).

The sandbox wraps the same `bash -c <command>` invocation with
`current_dir = ctx.working_dir`. Timeout/cancel still kill the process
group; on macOS the wrapper process must keep `process_group(0)` so the
kill reaches the whole tree.

### macOS — `sandbox-exec` with a generated SBPL profile

- Generate the profile at runtime from `ctx.working_dir` and environment
  cache directories (`$TMPDIR`, `$CARGO_HOME`, `$RUSTUP_HOME` when set).
  No static profile file: allowed roots are machine- and session-specific.
- Deny `file-write*` outside: the canonicalized working directory,
  `$TMPDIR`, and the cargo/rustup cache directories.
- Deny `file-read*` for sensitive roots (credential and key material:
  `~/.ssh`, `~/.gnupg`, cloud credential files, the Rusty credentials
  store). Reads of other system paths needed by toolchains stay allowed.
- Allow `process-exec*`, `process-fork`, and Mach/IPC needed by the shell
  and common tools. Network policy: see open questions.
- Failure to locate `sandbox-exec` or to generate the profile is a hard
  error (see fail-closed below).

### Linux — Landlock (unprivileged)

- Apply a Landlock ruleset from a `pre_exec` hook on the `tokio::process::Command`,
  so the restriction is in place before `execve` and no wrapper process is
  needed.
- Rules: working directory read+write; system roots (`/usr`, `/lib*`,
  `/bin`, `/etc`) read-only; `$TMPDIR`, `$CARGO_HOME`, `$RUSTUP_HOME`
  read+write; home directory read-only (config files, no writes).
- Requires kernel Landlock ABI >= 1 (Linux 5.13+). Probe the ABI at
  startup; if unavailable, fail closed (below).
- `bubblewrap` was considered for a stricter optional mode (mount
  namespace, hidden home) but needs user namespaces, which containers and
  hardened hosts may disable. Deferred to a later phase.

### Windows

Out of scope for this spec. Until a mechanism is chosen, non-Bypass modes
fail closed with a clear "sandbox unavailable on this platform" error
rather than executing unsandboxed.

## Fail-closed policy

Sandbox setup failure — missing `sandbox-exec`, unsupported Landlock ABI,
profile/ruleset generation error, or any sandbox API error — must return a
`Tool` error from `BashTool::execute` and **not** fall back to an
unsandboxed spawn. The error should name the mechanism and the platform so
the user can decide whether to switch to `BypassPermissions`. Silent
degradation is the exact failure mode this design exists to remove.

## Testing plan

Integration tests in `crates/tools` (unix-gated, run on the macOS and
Linux CI runners):

- Write outside the workspace denied, including via redirect, `cd`, and a
  symlink final component (dangling and live).
- Read of a sensitive file outside the workspace denied.
- Glob expansion to an outside symlink denied (`cat s*`).
- In-workspace work still succeeds: `cargo check`, writing a build
  artifact under the workspace, reading toolchains from system roots.
- Unit tests for profile/ruleset generation as pure functions over a
  given working directory and environment.

## Phasing

1. macOS `sandbox-exec` (primary development machines).
2. Linux Landlock.
3. Optional: `bubblewrap` strict mode; Windows mechanism evaluation.

## Open questions for review

1. **Network policy:** allow outbound by default (cargo/git need it) or
   deny-by-default with an opt-in setting?
2. **Home allowlist scope:** which home subdirectories beyond cargo/rustup
   caches need read or write access for common workflows?
3. Confirm `AcceptEdits` is sandboxed the same as `Default` (recommended:
   yes — sandboxing is orthogonal to edit approval).
4. Environment passthrough: should proxy variables (`http_proxy` etc.)
   be inherited inside the sandbox?

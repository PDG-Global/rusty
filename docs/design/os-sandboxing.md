# OS-Level Sandboxing for the Bash Tool — Design Spec

- Status: draft, revised after security review (changes requested on PR #25)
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

## Threat model

What the sandbox guarantees (in `Default` and `AcceptEdits` modes):

- File-system containment: reads only from an allowlist of roots, writes
  only to the workspace, `$TMPDIR`, and toolchain cache subdirectories.
  This includes writes through symlinks and `.git/` (see below).
- No access to harness secrets: API keys and tokens are never passed into
  the child environment, and credential paths under `$HOME` are not
  readable.
- No ambient authority: no SSH agent, no Docker socket, no Apple Events /
  LaunchServices, and no outbound network by default.
- No code persistence outside the workspace: toolchain homes are not
  writable except for cache subdirectories.

What it does not guarantee:

- Data egress when the operator opts in to outbound network: with network
  allowed, any file the sandbox permits reading (including workspace
  `.env` files) can be sent out. Network is therefore denied by default.
- Protection against kernel exploits, same-user malware outside the bash
  tool, or prompt injection itself. The sandbox contains what a command
  can *do*, not what the model is *asked* to do.
- Anything in `BypassPermissions` mode, which intentionally opts out of
  both the static check and the sandbox.

## Scope and non-goals

In scope:

- The `bash` tool: every `Command::new("bash")` invocation in
  `crates/tools/src/bash.rs`, in `Default` and `AcceptEdits` permission
  modes.

Out of scope (unchanged):

- The internal fixed-argv `git` invocations in `crates/core`
  (`memory.rs`, `context.rs`) — trusted, no model-supplied argv. They are
  hardened with safe-config flags as defense in depth (see "Harness git
  calls" below), but they are not sandboxed.
- File tools (`file_read`, `file_write`, `file_edit`, `glob`, `grep`),
  which already canonicalize through `resolve_path` in
  `crates/tools/src/lib.rs` (canonicalized `starts_with` check plus a
  `verify_not_escaping_symlink` pre-op guard). The OS sandbox complements
  them; it does not replace the Rust-level path validation.
- `BypassPermissions` mode, which intentionally opts out of both the
  static check and the sandbox. That opt-out must stay explicit and
  documented.

## Design

### Enforcement points

One enforcement point, applied in `BashTool::execute` after the existing
`check_bash_paths` call and before spawn:

1. Permission prompt (classifier valve, unchanged).
2. Static containment check `check_bash_paths` (unchanged).
3. **OS sandbox launch** (new): generate the profile/ruleset from
   `ctx.working_dir` and the environment allowlist, set the child
   environment from an explicit allowlist, and spawn under the sandbox.
4. Spawn, timeout, and process-group kill (unchanged mechanics).

The sandbox wraps the same `bash -c <command>` invocation with
`current_dir = ctx.working_dir`. Timeout/cancel still kill the process
group; on macOS the wrapper process must keep `process_group(0)` so the
kill reaches the whole tree.

### Reads: allowlist, not denylist

Both platforms deny `$HOME` reads by default and allow only named roots:

- The canonicalized working directory (read+write).
- System roots, read-only: `/usr`, `/lib*`, `/bin`, `/etc`, `/System`,
  `/Library` (macOS).
- `$TMPDIR` (read+write).
- `$CARGO_TARGET_DIR` (read+write) when set. Build hygiene keeps cargo
  target directories outside the workspace by design; this is build output,
  not on `PATH`, so it is a safe write root. (The `cargo --target-dir`
  command-line flag pointing outside the workspace stays blocked by the
  static layer — the environment variable is the sanctioned route; do not
  "fix" that asymmetry.)
- Toolchain homes, read-only (see "Toolchain homes").

Everything else under `$HOME` — `~/.ssh`, `~/.aws`, `~/.kube`,
`~/.config/gh`, `~/.docker/config.json`, `~/.netrc`, `~/.npmrc`, other
projects' `.env` files — is not readable. Landlock fits this naturally:
it only adds allow rules, so `$HOME` simply gets no rule. On macOS the
SBPL profile denies `file-read*` for `$HOME` first, then allows the named
subpaths (later rules override earlier ones).

### Toolchain homes: cache subdirectories only

Write access to `$CARGO_HOME` or `$RUSTUP_HOME` in full would hand the
sandbox a persistence primitive: `~/.cargo/bin` is on `PATH` and
`$CARGO_HOME/config.toml` is read by every future cargo invocation, and
`$RUSTUP_HOME` holds the toolchain binaries themselves. The cache
subdirectories are no safer: `$CARGO_HOME/registry` and
`$CARGO_HOME/git` hold extracted crate sources, and a changed `build.rs`
there runs on the next unsandboxed `cargo build` (cargo does not
re-verify extracted sources). So **both homes are read-only, caches
included**. With network denied by default the caches need no writes at
all. When network is opted in, redirect `CARGO_HOME` to a per-session,
sandbox-private directory under `$TMPDIR` that unsandboxed cargo never
uses, leaving the user's real home untouched.

### `.git/` and harness git calls

A sandboxed command writing `.git/config` (inside the workspace) could set
`core.fsmonitor` to a script, which the harness's unsandboxed
`git status --short` (`crates/core/src/context.rs:38`) would then execute
— and the safe-config flags alone do not close this, because a written
`.git/config` can also define a `filter.<x>.clean` driver, which
`git status` runs on modified files through `.gitattributes`. The fix
must therefore put the harness's git behind the same trust boundary:

1. Every harness git invocation in `crates/core` (`status --short`,
   `log --oneline -5`, `rev-parse --show-toplevel`) runs **inside the
   same sandbox**, read-only and with network denied. A poisoned
   `.git/config` may still trigger fsmonitor or filter drivers, but they
   execute inside the sandbox, where they gain nothing.
2. Defense in depth: those invocations also run with hardened
   safe-config flags: `-c core.fsmonitor= -c core.hooksPath=/dev/null
   -c protocol.ext.allow=never`. This protects against a pre-existing
   poisoned `.git/config` in a cloned repository, which the sandbox
   cannot prevent.
3. macOS additionally denies writes to `<working_dir>/.git/` in the SBPL
   profile (later rules override earlier ones there). Linux does **not**
   rely on a `.git/` carve-out: Landlock rights accumulate down the tree,
   so a read-only rule on `.git` cannot take away the write right granted
   on the workspace — there is no "most specific rule wins". Item 1 is
   what protects Linux.

The same principle applies to anything else the harness or the user's own
tools run later from workspace files: if it executes content from the
workspace without a trust boundary, it needs its own safe-config or
sandbox treatment, and that is a follow-up audit item.

### Sockets and IPC

- Deny by default. Unset `SSH_AUTH_SOCK` (and `GPG_TTY`/`GNUPGHOME`
  agent access) in the child environment; the SSH agent holds keys and
  `/var/run/docker.sock` is effectively root.
- macOS: deny `mach-lookup` except a minimal allowlist of system services
  needed by the shell and toolchains. No Apple Events, no LaunchServices
  — this blocks `osascript -e 'do shell script …'` and `open -a Terminal`
  from delegating execution outside the sandbox.
- Linux: Landlock does not govern `connect()` to pathname sockets, and
  seccomp-bpf cannot filter `connect()` by path (it cannot dereference
  the sockaddr pointer). Add a seccomp-bpf filter in the `pre_exec` hook
  denying `socket(AF_UNIX, …)` entirely. The bash tool has no legitimate
  need for unix sockets, and a `$TMPDIR` exception would include shared
  `/tmp` on most hosts. This is a companion filter, not a replacement
  for Landlock.
- Known limitation to verify empirically in phase 1: `sandbox-exec`
  historically does not restrict `AF_UNIX` connect by path. If the
  docker-socket test cannot be made to fail inside `sandbox-exec`, that
  is a documented phase-1 gap (mitigated by unsetting `SSH_AUTH_SOCK` and
  by the socket-file read denial) and a motivation for the stricter
  phase-3 mechanism.

### Environment: allowlist, never inherit

`bash.rs` currently inherits the full process environment (no
`env_clear`), and `Config::resolve_api_key` reads `OPENAI_API_KEY` /
`RUSTY_API_KEY` from it (`crates/core/src/config.rs:408`). The child
environment is built with `env_clear()` plus an explicit allowlist:

- Identity/locale: `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `TERM`,
  `LANG`, `LC_*`, `PWD`.
- Runtime: `TMPDIR`, `CARGO_HOME`, `RUSTUP_HOME`.
- Network proxies (only): `http_proxy`, `https_proxy`, `HTTP_PROXY`,
  `HTTPS_PROXY`, `no_proxy`, `NO_PROXY`.
- Toolchain configuration family: `CARGO_TARGET_DIR`, `CARGO_*`,
  `RUSTFLAGS`, `CC`/`CXX`/`AR`, `CFLAGS`/`CXXFLAGS`/`LDFLAGS`, `SDKROOT`,
  `MACOSX_DEPLOYMENT_TARGET`, `PKG_CONFIG_PATH`, `BINDGEN_*`. These are
  how toolchains are configured on real machines; dropping them breaks
  builds. They configure compilation, they do not grant file-system
  access beyond the rules above.

Everything else is dropped — in particular no `*API_KEY`, `*TOKEN`, or
`*SECRET` variables, and no `GIT_*` variables (which can redirect ssh or
config loading). **Secret-name deny patterns override every allowlisted
family**: a name matching `*API_KEY`, `*TOKEN`, or `*SECRET`
(case-insensitive) is dropped even when it falls inside an allowed family
— e.g. `CARGO_REGISTRY_TOKEN` and `CARGO_REGISTRIES_*_TOKEN` are dropped
despite `CARGO_*` being allowlisted. This decides the previous open
question on environment passthrough: allowlist, not inherit-and-scrub.

### Network

Denied by default. Cargo/git workflows that need the network opt in with
a setting (`sandbox.network: allow`), remembered per session/per project
so build sessions do not re-prompt. The setting must live **outside every
sandbox-writable root**: the user settings file (`~/.rusty/settings.json`,
`crates/core/src/config.rs:428`) qualifies, because `$HOME` reads and
writes are denied except for the named allowlist. It must never be a
file inside the workspace, or a sandboxed command could switch the
network on for the next session. With network allowed, the sandbox
guarantees file-system and IPC containment only, not data egress — see
the threat model.

### macOS — `sandbox-exec` with a generated SBPL profile

- Generate the profile at runtime from `ctx.working_dir` and the
  environment allowlist. No static profile file: allowed roots are
  machine- and session-specific.
- Apply the read allowlist, read-only toolchain homes, `.git/` write
  denial, mach-lookup restriction, and network denial described above.
- Note: `sandbox-exec` is deprecated by Apple and could disappear. Phase 1
  uses it because it is the only unprivileged per-process mechanism
  available today; its deprecation is tracked as a risk, and phase 3
  (a stricter mechanism such as a dedicated launcher) should be planned
  before Apple removes it.

### Linux — Landlock plus seccomp-bpf

- Apply a Landlock ruleset from a `pre_exec` hook on the
  `tokio::process::Command`, so the restriction is in place before
  `execve` and no wrapper process is needed.
- Require Landlock ABI >= 3, so `truncate` is covered (ABI 1 left it
  out).
- Rules: working directory read+write; system roots read-only; `$TMPDIR`
  read+write; `$CARGO_HOME`/`$RUSTUP_HOME` read-only (caches included);
  no rule for `$HOME` itself, and no `.git/` carve-out — Landlock rights
  accumulate down the tree, so the harness-git sandboxing (see above)
  is what contains `.git/config` poisoning on Linux.
- Companion seccomp-bpf filter for `AF_UNIX` `connect()` (see "Sockets
  and IPC"). Probe the Landlock ABI at startup; if < 3, fail closed.
- `bubblewrap` was considered for a stricter optional mode (mount
  namespace, hidden home) but needs user namespaces, which containers and
  hardened hosts may disable. Deferred to a later phase.

### Windows

Out of scope for this spec. Until a mechanism is chosen, non-Bypass modes
fail closed with a clear "sandbox unavailable on this platform" error
rather than executing unsandboxed.

### Fail-closed policy

Sandbox setup failure — missing `sandbox-exec`, Landlock ABI < 3,
profile/ruleset generation error, or any sandbox API error — must return a
`Tool` error from `BashTool::execute` and **not** fall back to an
unsandboxed spawn. The error should name the mechanism and the platform so
the user can decide whether to switch to `BypassPermissions`. Silent
degradation is the exact failure mode this design exists to remove.

## Testing plan

Integration tests in `crates/tools` (unix-gated, run on the macOS and
Linux CI runners), one set per must-address item:

1. **Harness git / `.git/`:** harness git calls run inside the sandbox
   (read-only, no network); a poisoned `core.fsmonitor` or
   `filter.<x>.clean` driver in a fixture repo executes only inside the
   sandbox (or not at all, with the safe-config flags); macOS denies
   sandboxed writes to `.git/config` (including via symlink).
2. **Toolchain homes:** writing `$CARGO_HOME/bin/…`,
   `$RUSTUP_HOME/toolchains/…`, or a `build.rs` under
   `$CARGO_HOME/registry/src/…` is denied (caches are read-only);
   with network opted in, downloads land in the sandbox-private
   `CARGO_HOME` under `$TMPDIR`, never in the user's real home.
3. **Read allowlist:** reading `~/.aws/credentials` or another project's
   `.env` is denied; reading a workspace file and a toolchain cache file
   succeeds; a `HOME`-relative read outside the allowlist is denied.
4. **Sockets and IPC:** `osascript -e 'do shell script …'` and
   `open -a Terminal` fail (macOS); any `socket(AF_UNIX, …)` creation
   fails (Linux, including under `$TMPDIR`); `ssh-add -l` fails because
   `SSH_AUTH_SOCK` is unset; a docker-socket connect fails (or is
   recorded as the documented phase-1 gap if `sandbox-exec` cannot
   enforce it).
5. **Environment:** `env` inside the sandbox shows no `*API_KEY`,
   `*TOKEN`, or `*SECRET` variables — including `CARGO_REGISTRY_TOKEN`
   and `CARGO_REGISTRIES_*_TOKEN` set in the harness environment — and
   only the allowlisted names.
6. **Network:** outbound `curl` fails by default and succeeds with
   `sandbox.network: allow`; a sandboxed command cannot change the
   setting (the settings file is outside every writable root).
7. Regression: `cargo check` succeeds with an out-of-workspace
   `$CARGO_TARGET_DIR`, and a build writing into the workspace succeeds;
   the existing `timeout_kills_background_children` test is re-run through
   the sandbox wrapper (macOS) to prove the process-group kill still
   reaches the whole tree.
8. Unit tests for profile/ruleset generation as pure functions over a
   given working directory and environment.

## Phasing

1. macOS `sandbox-exec`.
2. Linux Landlock + seccomp-bpf.
3. Optional: `bubblewrap` strict mode; Windows mechanism evaluation;
   audit of harness/user tools that execute workspace content.

## Resolved questions

1. **Network:** deny by default, opt-in setting. (Decided.)
2. **Home allowlist:** `$HOME` denied by default; only the named roots in
   "Reads: allowlist, not denylist". (Decided.)
3. **AcceptEdits:** sandboxed the same as `Default`. (Decided — sandboxing
   is orthogonal to edit approval.)
4. **Environment:** explicit allowlist via `env_clear()`. (Decided.)

// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

//! OS-level sandboxing for child processes (design: `docs/design/os-sandboxing.md`).
//!
//! The sandbox wraps the bash tool's `bash -c` spawn: [`build_plan`] computes
//! the allowed file-system roots and the child environment from the working
//! directory and the host environment, and a platform module enforces the
//! plan before `execve` (Landlock + seccomp-bpf on Linux, later Seatbelt on
//! macOS). Sandbox setup failure is fail-closed: the command does not run.
//!
//! Everything here is deny-by-allowlist: `read_roots`/`read_files` are the
//! only readable locations, `write_roots`/`read_write_files` the only
//! writable ones, and `child_env` is the entire child environment. Grants on
//! toolchain homes are subdirectory-granular on purpose: the credential
//! files those tools keep (`credentials.toml`, git's credential store) hold
//! the same tokens the environment filter strips.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
mod linux;

/// Whether the sandboxed child may open outbound network connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkPolicy {
    Denied,
    Allowed,
}

/// How much of `/proc` the child may read (Linux).
///
/// `SelfAndFiles` grants the fixed set of system-information files plus the
/// sandboxed shell's own pid tree; commands it spawns have their own pids
/// and see only the fixed list.
///
/// `WholeTree` grants read access to all of `/proc`, which is what common
/// tooling expects (every spawned command sees its own `/proc/self`).
/// Environment and memory of processes outside the sandbox's Landlock
/// domain are still unreachable (Landlock scopes ptrace-style access to the
/// domain); what remains visible is other processes' `cmdline` (argv).
/// Credentials kept out of process environments (keyring, settings file)
/// are unaffected either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcVisibility {
    SelfAndFiles,
    WholeTree,
}

/// What the sandbox allows and what the child environment contains.
#[derive(Debug, Clone)]
pub struct SandboxPlan {
    /// Canonical working directory; always read-write.
    pub working_dir: PathBuf,
    /// Read-write roots (working directory, temp dir, cargo target dir).
    pub write_roots: Vec<PathBuf>,
    /// Read-only roots (system roots, toolchain cache subdirectories).
    pub read_roots: Vec<PathBuf>,
    /// Roots granted directory listing only (no file reads).
    pub list_only_roots: Vec<PathBuf>,
    /// Individual files granted read access.
    pub read_files: Vec<PathBuf>,
    /// Individual files granted read-write access (the harmless character
    /// devices: `/dev/null`, `/dev/zero`, `/dev/full`).
    pub read_write_files: Vec<PathBuf>,
    /// Paths the parent resolved itself — git directories found by walking
    /// real directories, the fixed git config files. They are not
    /// environment-derived, so the under-`$HOME` allowlist (which exists to
    /// stop environment values from pointing grants into home) does not
    /// apply to them. Canonical on entry.
    pub trusted_paths: Vec<PathBuf>,
    pub proc_visibility: ProcVisibility,
    pub network: NetworkPolicy,
    /// The child environment: allowlisted names only, secrets dropped.
    pub child_env: Vec<(OsString, OsString)>,
}

/// System roots are a fixed read-only allowlist and are exempt from the
/// `$HOME` overlap check (a home directory located under `/usr` is a
/// pathological layout the check cannot reject without breaking all use).
const SYSTEM_ROOTS: &[&str] = &[
    "/usr", "/lib", "/lib32", "/lib64", "/bin", "/sbin", "/etc", "/sys", "/dev", "/proc",
];

/// Build the plan from a working directory and the host environment.
///
/// Pure: no file-system or process-environment access happens inside, so the
/// rule set is unit-testable on any platform. Path resolution and the
/// `$HOME` overlap checks happen in [`prepare_spawn`], in the parent, before
/// any child exists.
pub fn build_plan(
    working_dir: &Path,
    env: &[(OsString, OsString)],
    network: NetworkPolicy,
) -> SandboxPlan {
    let get = |key: &str| -> Option<OsString> {
        env.iter()
            .find(|(k, _)| k == OsStr::new(key))
            .map(|(_, v)| v.clone())
    };
    let get_path = |key: &str| -> Option<PathBuf> {
        get(key)
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
    };

    let home = get_path("HOME");
    let tmpdir = get_path("TMPDIR")
        .unwrap_or_else(|| PathBuf::from(if cfg!(windows) { "." } else { "/tmp" }));

    let mut write_roots = vec![working_dir.to_path_buf(), tmpdir];
    // Build hygiene keeps cargo target directories outside the workspace;
    // the environment variable is the sanctioned route (the command-line
    // flag pointing outside the workspace stays blocked statically).
    if let Some(target) = get_path("CARGO_TARGET_DIR") {
        if !write_roots.contains(&target) {
            write_roots.push(target);
        }
    }

    // System roots, read-only (execute included: commands run binaries from
    // them). /dev is list-only here; device nodes are granted per-file so
    // raw devices, other users' terminals and /dev/shm stay unreachable.
    let read_roots: Vec<PathBuf> = [
        "/usr", "/lib", "/lib32", "/lib64", "/bin", "/sbin", "/etc", "/sys",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    let list_only_roots = vec![PathBuf::from("/dev")];

    // Toolchain homes are granted subdirectory-granular and read-only: a
    // writable registry or toolchain directory is a persistence primitive
    // (extracted crate sources run build scripts on the next unsandboxed
    // build), and the homes' credential files hold the same tokens the
    // environment filter strips.
    let cargo_home = get_path("CARGO_HOME").or_else(|| home.as_ref().map(|h| h.join(".cargo")));
    let rustup_home = get_path("RUSTUP_HOME").or_else(|| home.as_ref().map(|h| h.join(".rustup")));
    let mut toolchain_roots: Vec<PathBuf> = Vec::new();
    let mut toolchain_files: Vec<PathBuf> = Vec::new();
    if let Some(ch) = &cargo_home {
        toolchain_roots.push(ch.join("registry"));
        toolchain_roots.push(ch.join("git"));
        toolchain_roots.push(ch.join("bin"));
        toolchain_files.push(ch.join("config.toml"));
    }
    if let Some(rh) = &rustup_home {
        toolchain_roots.push(rh.join("toolchains"));
        toolchain_files.push(rh.join("settings.toml"));
    }
    let read_roots: Vec<PathBuf> = read_roots.into_iter().chain(toolchain_roots).collect();

    // Fixed system-information files (the alternative to a whole-tree /proc
    // rule). /proc/self itself is granted at apply time on Linux.
    let mut read_files: Vec<PathBuf> = [
        "/proc/cpuinfo",
        "/proc/meminfo",
        "/proc/loadavg",
        "/proc/stat",
        "/proc/uptime",
        "/proc/version",
        "/proc/filesystems",
        "/proc/mounts",
        "/proc/diskstats",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    read_files.extend(toolchain_files);
    // The harmless character devices are granted per file: /dev is
    // list-only, so raw devices, other users' terminals and /dev/shm stay
    // unreachable while scripts that read randomness or discard output work.
    read_files.push(PathBuf::from("/dev/urandom"));
    read_files.push(PathBuf::from("/dev/random"));

    SandboxPlan {
        working_dir: working_dir.to_path_buf(),
        write_roots,
        read_roots,
        list_only_roots,
        read_files,
        read_write_files: vec![
            PathBuf::from("/dev/null"),
            PathBuf::from("/dev/zero"),
            PathBuf::from("/dev/full"),
        ],
        trusted_paths: Vec::new(),
        proc_visibility: ProcVisibility::WholeTree,
        network,
        child_env: filter_child_env(env),
    }
}

/// Build the child environment: an explicit allowlist, never an inherit.
///
/// Secret-shaped names (`*API_KEY*`, `*TOKEN*`, `*SECRET*`, case-insensitive)
/// are dropped even when they fall inside an allowed family, so
/// `CARGO_REGISTRY_TOKEN` never reaches the child.
pub fn filter_child_env(env: &[(OsString, OsString)]) -> Vec<(OsString, OsString)> {
    const EXACT: &[&str] = &[
        // identity / locale
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "TERM",
        "LANG",
        "PWD",
        // runtime
        "TMPDIR",
        "CARGO_HOME",
        "RUSTUP_HOME",
        // network proxies
        "http_proxy",
        "https_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "no_proxy",
        "NO_PROXY",
        // git identity: injected by the harness from `git config`, since
        // the config files themselves are not readable in the sandbox
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
        // toolchain configuration: how builds are configured on real
        // machines; these configure compilation, they grant no file access
        "RUSTFLAGS",
        "CC",
        "CXX",
        "AR",
        "CFLAGS",
        "CXXFLAGS",
        "LDFLAGS",
        "SDKROOT",
        "MACOSX_DEPLOYMENT_TARGET",
        "PKG_CONFIG_PATH",
    ];
    const PREFIXES: &[&str] = &["LC_", "CARGO_", "BINDGEN_"];

    env.iter()
        .filter(|(k, _)| {
            let name = k.to_string_lossy();
            if is_secret_name(&name) {
                return false;
            }
            EXACT.contains(&name.as_ref()) || PREFIXES.iter().any(|p| name.starts_with(p))
        })
        .cloned()
        .collect()
}

fn is_secret_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.contains("API_KEY") || upper.contains("TOKEN") || upper.contains("SECRET")
}

/// How the platform enforces (or will enforce) the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxStatus {
    /// Kernel-level enforcement is active for this spawn.
    Enforced,
    /// No mechanism on this platform yet: the child still runs with the
    /// environment allowlist and the static checks only. The caller must
    /// surface this to the user; it is never silent.
    PendingPlatform,
}

/// Whether kernel-level enforcement exists on this platform yet.
pub fn enforcement_available() -> bool {
    cfg!(target_os = "linux")
}

/// Directories a sandboxed command must never be placed in or granted,
/// even through a symlink: they hold credentials and agent state.
fn sensitive_home_dirs(home: &Path) -> [PathBuf; 3] {
    [home.join(".ssh"), home.join(".config"), home.join(".rusty")]
}

/// Normalise a path lexically — resolve `.` and `..` textually without
/// following symlinks — and map the platform's root-owned system aliases
/// (on macOS `/etc`, `/tmp` and `/var` are single-level symlinks into
/// `/private`). This is the path *as named*; [`std::fs::canonicalize`]
/// is where it *lands*. Comparing the two detects a name that resolves
/// through a symlink, which is how a swapped root or file redirects a
/// grant.
fn lexical_normalised(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    #[cfg(target_os = "macos")]
    for (alias, real) in [
        ("/etc", "/private/etc"),
        ("/tmp", "/private/tmp"),
        ("/var", "/private/var"),
    ] {
        if let Ok(rest) = out.strip_prefix(alias) {
            return PathBuf::from(real).join(rest);
        }
    }
    out
}

/// Every granted path in the plan, for validation sweeps.
fn all_paths(plan: &SandboxPlan) -> impl Iterator<Item = &PathBuf> {
    plan.write_roots
        .iter()
        .chain(plan.read_roots.iter())
        .chain(plan.list_only_roots.iter())
        .chain(plan.read_files.iter())
        .chain(plan.read_write_files.iter())
}

/// Canonicalise every root and `$HOME`, then validate overlaps. Runs in the
/// parent, before any child exists.
///
/// Canonicalisation happens first on purpose: a root like
/// `$CARGO_TARGET_DIR=<cwd>/target` can be swapped by an earlier command
/// for a symlink (`rm -rf target && ln -s $HOME target`), and validating
/// the lexical path would not see where the grant actually lands. The
/// canonical path is what gets validated and what the child later opens.
///
/// The rules, in order:
/// 1. A named path must land where its name says: a normalised-lexical vs
///    canonical mismatch means the path resolves through a symlink and is
///    refused (constants — system roots, `/proc`, `/dev` — and
///    parent-resolved paths are exempt: nothing attacker-shaped selects
///    them).
/// 2. Under `$HOME`, nothing is granted except the named toolchain paths
///    (and the parent-resolved ones): this is what stops an environment
///    value — or a swapped root — from pointing a grant at `~/.aws`,
///    `~/.gnupg` or anywhere else in home.
/// 3. `~/.ssh` and `~/.rusty` are refused unconditionally (even when an
///    environment value names them as a toolchain home), and `~/.config`
///    only for toolchain paths and named config files.
/// 4. A root nested inside a writable root is refused: the outer root is
///    writable, so an earlier command can swap the inner one for a symlink
///    and redirect its grant (and a read-only grant inside a writable area
///    is a grant the outer rule quietly makes writable). Checked against
///    every write root, so a nested pair is caught whichever order it
///    appears in. Nesting inside a read-only root is harmless and stays.
fn resolve_and_validate(mut plan: SandboxPlan) -> Result<SandboxPlan, String> {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());

    plan.working_dir = canon(&plan.working_dir);
    let home = plan
        .child_env
        .iter()
        .find(|(k, _)| k == OsStr::new("HOME"))
        .map(|(_, v)| canon(&PathBuf::from(v)))
        .or_else(|| dirs::home_dir().map(|h| canon(&h)));
    let wd = plan.working_dir.clone();

    // Rule 1: names must land where they say.
    for r in all_paths(&plan) {
        if *r == wd {
            continue;
        }
        if SYSTEM_ROOTS.iter().any(|s| r == Path::new(s)) {
            continue;
        }
        if r.starts_with("/proc") || r.starts_with("/dev") {
            continue;
        }
        if plan.trusted_paths.iter().any(|t| t == r) {
            continue;
        }
        // A missing path grants nothing (the rule skips it later); only an
        // existing one can resolve through a symlink.
        if let Ok(landed) = std::fs::canonicalize(r) {
            let named = if r.is_absolute() {
                lexical_normalised(r)
            } else {
                lexical_normalised(&wd.join(r))
            };
            if named != landed {
                return Err(format!(
                    "refusing sandbox root {}: it resolves through a symlink to {}; \
                     point the name at the directory you mean",
                    r.display(),
                    landed.display()
                ));
            }
        }
    }

    for roots in [
        &mut plan.write_roots,
        &mut plan.read_roots,
        &mut plan.list_only_roots,
    ] {
        for r in roots.iter_mut() {
            *r = canon(r);
        }
    }
    for files in [&mut plan.read_files, &mut plan.read_write_files] {
        for f in files.iter_mut() {
            *f = canon(f);
        }
    }

    let wd = &plan.working_dir;
    if wd == Path::new("/") {
        return Err("refusing to run with / as the working directory".into());
    }
    if let Some(h) = &home {
        if wd == h {
            return Err(format!(
                "refusing to run with the home directory ({}) as the working directory; \
                 use a project subdirectory",
                h.display()
            ));
        }
        if h.starts_with(wd) {
            return Err(format!(
                "refusing to run: the working directory {} contains the home directory",
                wd.display()
            ));
        }
        // Never place a command in credential/state directories.
        for d in sensitive_home_dirs(h) {
            if *wd == d || wd.starts_with(&d) {
                return Err(format!(
                    "refusing to run inside {}: use a project directory",
                    d.display()
                ));
            }
        }

        // The named toolchain paths: everything under home that may be
        // granted. Parent-resolved paths are not environment-derived and
        // are exempt from the allowlist.
        let toolchain_homes: Vec<PathBuf> = plan
            .child_env
            .iter()
            .filter(|(k, _)| k == OsStr::new("CARGO_HOME") || k == OsStr::new("RUSTUP_HOME"))
            .map(|(_, v)| canon(&PathBuf::from(v)))
            .chain([h.join(".cargo"), h.join(".rustup")])
            .collect();
        let under_toolchain = |r: &Path| toolchain_homes.iter().any(|t| r == t || r.starts_with(t));
        let trusted = |r: &Path| plan.trusted_paths.iter().any(|t| t == r);

        for r in all_paths(&plan) {
            if SYSTEM_ROOTS.iter().any(|s| r == Path::new(s)) {
                continue;
            }
            if r == h || h.starts_with(r) {
                return Err(format!(
                    "refusing sandbox root {}: it is the home directory or one of its \
                     ancestors",
                    r.display()
                ));
            }
            // Credential and agent state: never granted, even when an
            // environment value names them as a toolchain home.
            for d in [h.join(".ssh"), h.join(".rusty")] {
                if r == &d || r.starts_with(&d) {
                    return Err(format!(
                        "refusing sandbox root {}: it lands inside {}",
                        r.display(),
                        d.display()
                    ));
                }
            }
            let config = h.join(".config");
            if (*r == config || r.starts_with(&config)) && !under_toolchain(r) && !trusted(r) {
                return Err(format!(
                    "refusing sandbox root {}: inside {}, only toolchain and config \
                     paths are granted",
                    r.display(),
                    config.display()
                ));
            }
            // Under home: the named toolchain paths only (and the working
            // directory, which has its own rules above).
            if r.starts_with(h) && *r != plan.working_dir && !under_toolchain(r) && !trusted(r) {
                return Err(format!(
                    "refusing sandbox root {}: it points inside $HOME outside the \
                     toolchain directories; unset it or point it outside home",
                    r.display()
                ));
            }
        }
    }

    // Rule 4: any root nested inside a writable root is refused (the outer
    // root can swap it for a symlink between commands); nesting inside a
    // read-only root is harmless. Checked against every write root in
    // either list order. Exact duplicates dedupe instead.
    let mut seen: Vec<PathBuf> = Vec::new();
    for r in plan.write_roots.clone() {
        if !seen.contains(&r) {
            seen.push(r);
        }
    }
    plan.write_roots = seen;
    let mut uniq: Vec<PathBuf> = Vec::new();
    for r in plan
        .write_roots
        .iter()
        .chain(plan.read_roots.iter())
        .chain(plan.list_only_roots.iter())
    {
        if !uniq.contains(r) {
            uniq.push(r.clone());
        }
    }
    for w in &plan.write_roots {
        for r in &uniq {
            if r != w && r.starts_with(w) {
                return Err(format!(
                    "refusing sandbox root {}: it is nested inside the writable root {}; \
                     the outer root could swap it for a symlink. Point it outside the \
                     other root or unset it",
                    r.display(),
                    w.display()
                ));
            }
        }
    }

    Ok(plan)
}

/// Attach platform enforcement for `plan` to `cmd` (called before spawn) and
/// report what is active. Failure is fail-closed: the caller must not spawn.
#[cfg(unix)]
pub fn prepare_spawn(
    cmd: &mut std::process::Command,
    plan: SandboxPlan,
) -> Result<SandboxStatus, String> {
    let plan = resolve_and_validate(plan)?;
    #[cfg(target_os = "linux")]
    {
        linux::attach(cmd, plan)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (cmd, plan);
        Ok(SandboxStatus::PendingPlatform)
    }
}

#[cfg(not(unix))]
pub fn prepare_spawn(
    _cmd: &mut std::process::Command,
    plan: SandboxPlan,
) -> Result<SandboxStatus, String> {
    let _plan = resolve_and_validate(plan)?;
    Ok(SandboxStatus::PendingPlatform)
}

/// Walk up from `start` looking for `.git`. Returns the worktree top and
/// any git directories that live outside it — worktrees and submodules keep
/// their real git dir in another checkout, which is why `git status` from a
/// subdirectory, worktree or submodule silently saw nothing before. All
/// returned paths are canonical: they were found by walking real
/// directories.
fn resolve_git_dirs(start: &Path) -> Option<(PathBuf, Vec<PathBuf>)> {
    let mut cur = std::fs::canonicalize(start).ok()?;
    loop {
        let dot_git = cur.join(".git");
        if dot_git.is_dir() {
            return Some((cur, Vec::new()));
        }
        if dot_git.is_file() {
            let text = std::fs::read_to_string(&dot_git).ok()?;
            let target = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
            let resolve = |base: &Path, p: &str| -> Option<PathBuf> {
                let p = Path::new(p);
                let p = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    base.join(p)
                };
                Some(std::fs::canonicalize(p).ok()?)
            };
            let gitdir = resolve(&cur, target)?;
            let common = std::fs::read_to_string(gitdir.join("commondir"))
                .ok()
                .and_then(|c| resolve(&gitdir, c.trim()))
                .unwrap_or_else(|| gitdir.clone());
            // Collapse to the outer directory: it contains the other.
            let outside = if gitdir.starts_with(&common) {
                vec![common]
            } else if common.starts_with(&gitdir) {
                vec![gitdir]
            } else {
                vec![gitdir, common]
            };
            return Some((cur, outside));
        }
        cur = cur.parent()?.to_path_buf();
    }
}

/// A `git` invocation for harness use, sandboxed like the bash tool
/// (network off, environment allowlist, no `$HOME`) and hardened with
/// config flags as defense in depth (`core.fsmonitor=`,
/// `core.hooksPath=/dev/null`, `protocol.ext.allow=never`). A poisoned
/// repository configuration — a filter driver in `.gitattributes`, a
/// `log.showSignature` + `gpg.program` pair — executes inside the sandbox
/// where it gains nothing. For simple read-only queries only; the repo
/// directory is the sandbox workspace (found by walking up, so
/// subdirectories, worktrees and submodules see their git state), and with
/// `GIT_OPTIONAL_LOCKS=0` git never writes its index back.
fn harness_git_cmd(
    dir: &Path,
    tmp: &Path,
    extra_env: &[(&str, std::ffi::OsString)],
    extra_files: &[PathBuf],
) -> Result<tokio::process::Command, String> {
    let (top, git_dirs) = resolve_git_dirs(dir).unwrap_or_else(|| (dir.to_path_buf(), Vec::new()));
    let mut cmd = tokio::process::Command::new("git");
    cmd.args([
        "-c",
        "core.fsmonitor=",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "protocol.ext.allow=never",
    ]);
    cmd.current_dir(dir).env_clear().kill_on_drop(true);
    let mut env: Vec<(std::ffi::OsString, std::ffi::OsString)> = Vec::new();
    let put = |cmd: &mut tokio::process::Command,
               env: &mut Vec<(std::ffi::OsString, std::ffi::OsString)>,
               key: &str,
               val: std::ffi::OsString| {
        cmd.env(key, &val);
        env.push((std::ffi::OsString::from(key), val));
    };
    for key in ["PATH", "LANG", "LC_ALL"] {
        if let Some(v) = std::env::var_os(key) {
            put(&mut cmd, &mut env, key, v);
        }
    }
    // A private temp root: never the shared /tmp. No index writes either.
    put(
        &mut cmd,
        &mut env,
        "TMPDIR",
        tmp.to_path_buf().into_os_string(),
    );
    put(
        &mut cmd,
        &mut env,
        "GIT_OPTIONAL_LOCKS",
        std::ffi::OsString::from("0"),
    );
    for (key, val) in extra_env {
        put(&mut cmd, &mut env, key, val.clone());
    }
    // Same enforcement as the bash tool; on platforms without a mechanism
    // this still gets the clean environment and hardened flags.
    let mut plan = build_plan(&top, &env, NetworkPolicy::Denied);
    plan.read_roots
        .extend(git_dirs.iter().filter(|d| !d.starts_with(&top)).cloned());
    plan.trusted_paths.extend(git_dirs.iter().cloned());
    plan.read_files.extend(extra_files.iter().cloned());
    plan.trusted_paths.extend(extra_files.iter().cloned());
    prepare_spawn(cmd.as_std_mut(), plan)?;
    Ok(cmd)
}

/// Run a sandboxed harness git command and return its output, if the
/// sandbox could be set up and git ran at all. The call is bounded in time:
/// a repository config can point `include.path` at something that blocks
/// (a fifo), and context building must not hang on it.
pub async fn harness_git_output(dir: &Path, args: &[&str]) -> Option<std::process::Output> {
    let tmp = tempfile::Builder::new()
        .prefix("rusty-sb-")
        .tempdir()
        .ok()?;
    let mut cmd = harness_git_cmd(dir, tmp.path(), &[], &[]).ok()?;
    cmd.args(args);
    match tokio::time::timeout(std::time::Duration::from_secs(10), cmd.output()).await {
        Ok(r) => r.ok(),
        Err(_) => None,
    }
}

/// The git identity (user.name / user.email) for a directory, read through
/// sandboxed git. Used to pass `GIT_AUTHOR_*`/`GIT_COMMITTER_*` into
/// sandboxed children, whose config files are not readable. Unlike the
/// query calls this one sees `$HOME` and the fixed global config files —
/// that is where most users keep their identity — and it returns only the
/// two identity values, never other config content.
pub async fn git_identity(dir: &Path) -> Option<(String, String)> {
    let tmp = tempfile::Builder::new()
        .prefix("rusty-sb-")
        .tempdir()
        .ok()?;
    let home = dirs::home_dir()?;
    let extra_files = [
        home.join(".gitconfig"),
        home.join(".config").join("git").join("config"),
    ];
    let mut cmd = harness_git_cmd(
        dir,
        tmp.path(),
        &[("HOME", home.clone().into_os_string())],
        &extra_files,
    )
    .ok()?;
    cmd.args(["config", "--list"]);
    let output = match tokio::time::timeout(std::time::Duration::from_secs(10), cmd.output()).await
    {
        Ok(r) => r.ok()?,
        Err(_) => return None,
    };
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut name = None;
    let mut email = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("user.name=") {
            name = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("user.email=") {
            email = Some(v.to_string());
        }
    }
    match (name, email) {
        (Some(n), Some(e)) => Some((n, e)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(k, v)| (OsString::from(*k), OsString::from(*v)))
            .collect()
    }

    #[test]
    fn child_env_allowlist_exact_names() {
        let e = env(&[
            ("PATH", "/usr/bin"),
            ("HOME", "/home/u"),
            ("LANG", "C"),
            ("LC_ALL", "C"),
            ("LC_FOO", "x"),
            ("TMPDIR", "/tmp"),
            ("CARGO_HOME", "/home/u/.cargo"),
            ("CARGO_TARGET_DIR", "/t"),
            ("RUSTUP_HOME", "/home/u/.rustup"),
            ("SDKROOT", "/sdk"),
            ("http_proxy", "http://p:8080"),
            ("RUSTFLAGS", "-C x"),
            ("GIT_AUTHOR_NAME", "x"),
            ("GIT_COMMITTER_EMAIL", "x"),
        ]);
        let got = filter_child_env(&e);
        let names: Vec<String> = got
            .iter()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec![
                "PATH",
                "HOME",
                "LANG",
                "LC_ALL",
                "LC_FOO",
                "TMPDIR",
                "CARGO_HOME",
                "CARGO_TARGET_DIR",
                "RUSTUP_HOME",
                "SDKROOT",
                "http_proxy",
                "RUSTFLAGS",
                "GIT_AUTHOR_NAME",
                "GIT_COMMITTER_EMAIL",
            ]
        );
    }

    #[test]
    fn child_env_drops_everything_else() {
        let e = env(&[
            ("OPENAI_API_KEY", "sk-x"),
            ("MY_SECRET_THING", "x"),
            ("SOME_TOKEN", "x"),
            ("SSH_AUTH_SOCK", "/run/ssh.sock"),
            ("GIT_SSH_COMMAND", "ssh"),
            ("GIT_CONFIG_GLOBAL", "/evil"),
            ("GPG_TTY", "/dev/tty"),
            ("GNUPGHOME", "/home/u/.gnupg"),
            ("BASH_ENV", "/evil"),
            ("JAVA_HOME", "/jdk"),
            ("LD_PRELOAD", "/evil.so"),
            ("AWS_SHARED_CREDENTIALS_FILE", "/x"),
        ]);
        assert!(filter_child_env(&e).is_empty());
    }

    #[test]
    fn secret_names_override_allowed_families() {
        let e = env(&[
            ("CARGO_REGISTRY_TOKEN", "secret"),
            ("CARGO_REGISTRIES_X_TOKEN", "secret"),
            ("BINDGEN_SECRET", "secret"),
            ("cargo_token", "secret"),
            ("GIT_AUTHOR_NAME_SECRET", "secret"),
            ("CARGO_BUILD_JOBS", "4"),
        ]);
        let names: Vec<String> = filter_child_env(&e)
            .iter()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["CARGO_BUILD_JOBS"]);
    }

    #[test]
    fn plan_roots_from_env() {
        let e = env(&[
            ("HOME", "/home/u"),
            ("TMPDIR", "/tmp/t"),
            ("CARGO_HOME", "/ch"),
            ("RUSTUP_HOME", "/rh"),
            ("CARGO_TARGET_DIR", "/ct"),
        ]);
        let plan = build_plan(Path::new("/work/proj"), &e, NetworkPolicy::Denied);
        assert!(plan.write_roots.contains(&PathBuf::from("/work/proj")));
        assert!(plan.write_roots.contains(&PathBuf::from("/tmp/t")));
        assert!(plan.write_roots.contains(&PathBuf::from("/ct")));
        // Toolchain homes are granted granularly, never whole.
        assert!(!plan.read_roots.contains(&PathBuf::from("/ch")));
        assert!(plan.read_roots.contains(&PathBuf::from("/ch/registry")));
        assert!(plan.read_roots.contains(&PathBuf::from("/ch/git")));
        assert!(plan.read_roots.contains(&PathBuf::from("/ch/bin")));
        assert!(plan.read_files.contains(&PathBuf::from("/ch/config.toml")));
        assert!(!plan.read_roots.contains(&PathBuf::from("/rh")));
        assert!(plan.read_roots.contains(&PathBuf::from("/rh/toolchains")));
        // Credential files are never granted.
        assert!(!plan
            .read_files
            .contains(&PathBuf::from("/ch/credentials.toml")));
        // $HOME itself is not a root; nothing under it is granted.
        assert!(!plan.read_roots.contains(&PathBuf::from("/home/u")));
        assert!(!plan
            .read_roots
            .contains(&PathBuf::from("/home/u/.config/git")));
        assert!(!plan
            .read_files
            .contains(&PathBuf::from("/home/u/.gitconfig")));
        // /dev is list-only; /proc visibility is decided separately. The
        // harmless character devices are granted per file.
        assert!(plan.list_only_roots.contains(&PathBuf::from("/dev")));
        assert!(!plan.read_roots.contains(&PathBuf::from("/dev")));
        for n in ["/dev/null", "/dev/zero", "/dev/full"] {
            assert!(plan.read_write_files.contains(&PathBuf::from(n)), "{n}");
        }
        for n in ["/dev/urandom", "/dev/random"] {
            assert!(plan.read_files.contains(&PathBuf::from(n)), "{n}");
        }
        assert_eq!(plan.network, NetworkPolicy::Denied);
    }

    #[test]
    fn plan_default_toolchain_homes_and_tmpdir() {
        let e = env(&[("HOME", "/home/u")]);
        let plan = build_plan(Path::new("/work"), &e, NetworkPolicy::Allowed);
        assert!(plan
            .read_roots
            .contains(&PathBuf::from("/home/u/.cargo/registry")));
        assert!(plan
            .read_roots
            .contains(&PathBuf::from("/home/u/.rustup/toolchains")));
        assert!(plan.write_roots.contains(&PathBuf::from("/tmp")));
        assert_eq!(plan.network, NetworkPolicy::Allowed);
    }

    #[test]
    fn plan_no_home_still_works() {
        let e = env(&[]);
        let plan = build_plan(Path::new("/work"), &e, NetworkPolicy::Denied);
        assert!(plan.write_roots.contains(&PathBuf::from("/work")));
    }

    /// A fixture layout on real paths: canonicalisation is consistent for
    /// existing directories (no automounter surprises), so the checks can
    /// be exercised portably.
    struct Layout {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        work: PathBuf,
        env: Vec<(OsString, OsString)>,
    }

    fn layout() -> Layout {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let work = tmp.path().join("work");
        let tmpdir = tmp.path().join("t");
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&work).unwrap();
        std::fs::create_dir(&tmpdir).unwrap();
        // TMPDIR explicitly: a default /tmp root would be an ancestor of the
        // fixture home and the home-ancestor refusal would (correctly) trip.
        let env = env(&[
            ("HOME", home.to_str().unwrap()),
            ("TMPDIR", tmpdir.to_str().unwrap()),
        ]);
        Layout {
            _tmp: tmp,
            home,
            work,
            env,
        }
    }

    #[test]
    fn validate_rejects_home_and_ancestor_roots() {
        let l = layout();
        let plan = build_plan(&l.work, &l.env, NetworkPolicy::Denied);
        assert!(resolve_and_validate(plan).is_ok());
        // $HOME itself as a root
        let mut plan = build_plan(&l.work, &l.env, NetworkPolicy::Denied);
        plan.write_roots.push(l.home.clone());
        assert!(resolve_and_validate(plan).is_err());
        // an ancestor of $HOME as a root
        let mut plan = build_plan(&l.work, &l.env, NetworkPolicy::Denied);
        plan.read_roots.push(l.home.parent().unwrap().to_path_buf());
        assert!(resolve_and_validate(plan).is_err());
        // system roots are exempt even if they contain HOME
        let plan = build_plan(
            Path::new("/work"),
            &env(&[("HOME", "/usr/local/u")]),
            NetworkPolicy::Denied,
        );
        let resolved = resolve_and_validate(plan);
        assert!(resolved.is_ok(), "{:?}", resolved.err());
    }

    #[test]
    fn validate_rejects_home_working_dir() {
        let l = layout();
        let plan = build_plan(&l.home, &l.env, NetworkPolicy::Denied);
        assert!(resolve_and_validate(plan).is_err());
        let plan = build_plan(l.home.parent().unwrap(), &l.env, NetworkPolicy::Denied);
        assert!(resolve_and_validate(plan).is_err());
        let plan = build_plan(Path::new("/"), &env(&[]), NetworkPolicy::Denied);
        assert!(resolve_and_validate(plan).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn validate_rejects_symlinked_home() {
        // A home that is a symlink must not dodge the cwd == $HOME check.
        let l = layout();
        let home_link = l.home.parent().unwrap().join("home-link");
        std::os::unix::fs::symlink(&l.home, &home_link).unwrap();
        let env = env(&[("HOME", home_link.to_str().unwrap())]);
        let plan = build_plan(&l.home, &env, NetworkPolicy::Denied);
        assert!(resolve_and_validate(plan).is_err());
    }

    #[test]
    fn validate_rejects_sensitive_dirs() {
        // cwd inside ~/.ssh / ~/.config / ~/.rusty
        for d in [
            "/home/u/.ssh",
            "/home/u/.config/git",
            "/home/u/.rusty/sessions",
        ] {
            let plan = build_plan(
                Path::new(d),
                &env(&[("HOME", "/home/u")]),
                NetworkPolicy::Denied,
            );
            assert!(resolve_and_validate(plan).is_err(), "cwd {d}");
        }
        // a root landing inside them
        for d in [
            "/home/u/.ssh",
            "/home/u/.config/git",
            "/home/u/.rusty/memory",
        ] {
            let mut plan = build_plan(
                Path::new("/work"),
                &env(&[("HOME", "/home/u")]),
                NetworkPolicy::Denied,
            );
            plan.write_roots.push(PathBuf::from(d));
            assert!(resolve_and_validate(plan).is_err(), "root {d}");
        }
    }

    #[test]
    fn validate_rejects_nested_write_roots() {
        // an env-derived write root inside the working directory is a
        // symlink-swap channel and is refused
        let mut plan = build_plan(
            Path::new("/work"),
            &env(&[("HOME", "/home/u")]),
            NetworkPolicy::Denied,
        );
        plan.write_roots.push(PathBuf::from("/work/target"));
        assert!(resolve_and_validate(plan).is_err());
        // and one nested inside another write root
        let mut plan = build_plan(
            Path::new("/work"),
            &env(&[("HOME", "/home/u"), ("TMPDIR", "/tmp/t")]),
            NetworkPolicy::Denied,
        );
        plan.write_roots.push(PathBuf::from("/tmp/t/inner"));
        assert!(resolve_and_validate(plan).is_err());
    }

    #[test]
    fn validate_dedupes_equal_roots() {
        // TMPDIR == working dir adds nothing and is fine
        let plan = build_plan(
            Path::new("/work"),
            &env(&[("HOME", "/home/u"), ("TMPDIR", "/work")]),
            NetworkPolicy::Denied,
        );
        let resolved = resolve_and_validate(plan).expect("equal roots are fine");
        assert_eq!(
            resolved
                .write_roots
                .iter()
                .filter(|r| **r == PathBuf::from("/work"))
                .count(),
            1
        );
    }

    #[cfg(unix)]
    #[test]
    fn validate_canonicalises_before_checking() {
        // A root swapped for a symlink to $HOME must be rejected on its
        // canonical path, not its lexical one.
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let work = tmp.path().join("work");
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&work).unwrap();
        let link = work.join("target");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        let plan = build_plan(
            &work,
            &env(&[("HOME", home.to_str().unwrap())]),
            NetworkPolicy::Denied,
        );
        let mut plan = plan;
        plan.write_roots.push(link);
        assert!(resolve_and_validate(plan).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn validate_rejects_symlinked_roots_to_plain_dirs() {
        // The swap aimed at a plain, non-sensitive directory is refused the
        // same way: a name must land where it says, wherever that is.
        let l = layout();
        let other = l.home.parent().unwrap().join("other");
        std::fs::create_dir(&other).unwrap();
        let link = l.home.parent().unwrap().join("plain-link");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        let mut plan = build_plan(&l.work, &l.env, NetworkPolicy::Denied);
        plan.write_roots.push(link);
        assert!(resolve_and_validate(plan).is_err());
    }

    #[test]
    fn validate_home_allowlist_is_toolchain_only() {
        // Under $HOME only the named toolchain paths may be granted.
        let l = layout();
        let docs = l.home.join("documents");
        std::fs::create_dir(&docs).unwrap();
        let mut plan = build_plan(&l.work, &l.env, NetworkPolicy::Denied);
        plan.write_roots.push(docs.clone());
        assert!(resolve_and_validate(plan).is_err());
        // ...while an explicitly named toolchain home under $HOME works,
        // including one inside ~/.config (the XDG layout).
        for cargo in [
            l.home.join("cargo-home"),
            l.home.join(".config").join("cargo"),
        ] {
            std::fs::create_dir_all(cargo.join("registry")).unwrap();
            let env = env(&[
                ("HOME", l.home.to_str().unwrap()),
                (
                    "TMPDIR",
                    l.home.parent().unwrap().join("t").to_str().unwrap(),
                ),
                ("CARGO_HOME", cargo.to_str().unwrap()),
            ]);
            std::fs::create_dir_all(l.home.parent().unwrap().join("t")).unwrap();
            let plan = build_plan(&l.work, &env, NetworkPolicy::Denied);
            assert!(resolve_and_validate(plan).is_ok(), "{}", cargo.display());
        }
    }
}

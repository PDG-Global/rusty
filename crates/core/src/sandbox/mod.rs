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
    /// The fixed git configuration files the harness itself names (the
    /// user's global config and its include chain). They are not derived
    /// from any environment value or repository content: the names are
    /// chosen here, and only their canonical landings are granted, so a
    /// symlinked config (a dotfiles repository) still resolves to the file
    /// the user meant. Exempt from rule 1 (the name is not attacker-chosen)
    /// and from the under-`$HOME` allowlist, but never from the sensitive
    /// refusals (`~/.ssh`, `~/.rusty`, `$HOME` itself and its ancestors).
    /// Canonical on entry.
    pub named_config_files: Vec<PathBuf>,
    /// Git directories proven to belong to this working checkout: each one
    /// carries a back-link naming this top (`gitdir` file → `<top>/.git`, or
    /// `core.worktree` → `<top>`), and the proof file lives outside every
    /// writable root so it cannot have been forged. The back-link is the
    /// landing check for pointer-derived directories; the under-`$HOME`
    /// allowlist admits them by that proof in place of the toolchain list.
    /// Everything else in normal validation still applies: rule 1, the
    /// `~/.config` rule, the sensitive refusals and the nesting check.
    /// Canonical on entry.
    pub confirmed_git_dirs: Vec<PathBuf>,
    pub proc_visibility: ProcVisibility,
    pub network: NetworkPolicy,
    /// Deny `setsid`/`setpgid` in the syscall filter. Set when the
    /// approval tier is yolo: the harness reaps the command's process
    /// group after it returns, and a process that could leave the group
    /// (a new session, a move to another group) would outlive the reap
    /// and could write after the protected-set comparison. The caller
    /// sets this on the built plan (`build_plan` leaves it off).
    pub deny_session_escape: bool,
    /// The child environment: allowlisted names only, secrets dropped.
    pub child_env: Vec<(OsString, OsString)>,
}

/// System roots are a fixed read-only allowlist and are exempt from the
/// `$HOME` overlap check (a home directory located under `/usr` is a
/// pathological layout the check cannot reject without breaking all use).
const SYSTEM_ROOTS: &[&str] = &[
    "/usr", "/lib", "/lib32", "/lib64", "/bin", "/sbin", "/etc", "/sys", "/dev", "/proc",
];

/// The system roots as paths: what the startup guards check a
/// `RUSTY_HOME` against (a store inside one would be readable by every
/// sandboxed command).
pub fn system_roots() -> Vec<PathBuf> {
    SYSTEM_ROOTS.iter().map(PathBuf::from).collect()
}

/// The toolchain homes: `CARGO_HOME`/`RUSTUP_HOME` when set, else
/// `~/.cargo`/`~/.rustup` under `home`. Their credential files hold the
/// same tokens the environment filter strips, so the startup guards
/// refuse to put the credential store inside one. `get` reads a path from
/// the environment (empty means unset).
pub fn toolchain_homes(
    get: impl Fn(&str) -> Option<PathBuf>,
    home: Option<&Path>,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let cargo = get("CARGO_HOME").or_else(|| home.map(|h| h.join(".cargo")));
    let rustup = get("RUSTUP_HOME").or_else(|| home.map(|h| h.join(".rustup")));
    (cargo, rustup)
}

/// Whether a sandbox root overlaps a credential/agent-state directory:
/// it equals the directory, sits inside it, or contains it. `starts_with`
/// is component-wise, so `/foo` does not match `/foobar`.
pub(crate) fn overlaps_dir(root: &Path, dir: &Path) -> bool {
    root == dir || root.starts_with(dir) || dir.starts_with(root)
}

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
    let (cargo_home, rustup_home) = toolchain_homes(get_path, home.as_deref());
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
        named_config_files: Vec::new(),
        confirmed_git_dirs: Vec::new(),
        proc_visibility: ProcVisibility::WholeTree,
        network,
        deny_session_escape: false,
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
/// even through a symlink: they hold credentials and agent state. The
/// resolved settings directory comes from [`crate::config::config_dir`]:
/// a host-set `RUSTY_HOME` moves the credentials, and the refusal must
/// move with them.
fn sensitive_home_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![home.join(".ssh"), home.join(".config"), home.join(".rusty")];
    let config = crate::config::config_dir_from(|k| std::env::var_os(k));
    if !dirs.contains(&config) {
        dirs.push(config);
    }
    dirs
}

/// The first symlink along `named` that sits at or inside a write root,
/// if any. Walking the components matters: the swap that redirects a
/// grant (`rm -rf target && ln -s $HOME target`) plants the symlink in a
/// writable area, while the platform's own layout symlinks (`/home`,
/// `/var`, …) live outside every write root and are not the agent's to
/// have placed. A path that does not exist yet has no hops to inspect;
/// the rule open still refuses symlinked components when the rule is
/// built.
/// The first symlink along `named` that a sandboxed command could have
/// planted, if any. Two tests, and together they hold whether the sandbox
/// runs as root or not:
///
/// - **Ownership:** only root-owned hops are followed. A link owned by
///   the sandbox's user — or by any other non-root user (a pre-planted
///   `/tmp/x` symlink named as `CARGO_TARGET_DIR`, say) — is refused:
///   anything not root-owned could have been planted to redirect a grant.
///   Root owns the platform's layout (`/home` → `/var/home` on ostree,
///   `/var` → `/private/var` on macOS, `/proc/mounts` → `self/mounts`),
///   and following those is what keeps root and containers working.
/// - **Location:** a hop at or inside a write root is refused whoever
///   owns it. Write access is confined to those roots by Landlock even for
///   root, so a link there is in the agent's own area and suspect.
///
/// Everything followed is still policed where it lands: the sensitive
/// refusals and the under-`$HOME` allowlist run on the canonical landing.
/// Ownership is synthetic on drvfs, 9p and squashed NFS; the rule-open
/// `RESOLVE_NO_SYMLINKS` check is the backstop there. A path that does
/// not exist yet has no hops to inspect; the rule open still refuses
/// symlinked components when the rule is built.
fn agent_symlink_hop(named: &Path, write_roots: &[PathBuf]) -> Option<PathBuf> {
    // Write roots are canonicalised later in `resolve_and_validate`, and
    // `named` has already been normalised through the platform aliases,
    // so compare against both the raw and the canonical form.
    let canon_roots: Vec<PathBuf> = write_roots
        .iter()
        .map(|w| std::fs::canonicalize(w).unwrap_or_else(|_| w.clone()))
        .collect();
    let mut prefix = PathBuf::new();
    for component in named.components() {
        prefix.push(component);
        let meta = match std::fs::symlink_metadata(&prefix) {
            Ok(m) => m,
            Err(_) => continue, // not there yet: nothing to have redirected
        };
        if !meta.file_type().is_symlink() {
            continue;
        }
        if !hop_owned_by_root(&meta) {
            return Some(prefix);
        }
        let inside = write_roots
            .iter()
            .zip(canon_roots.iter())
            .any(|(raw, canon)| {
                prefix == *raw
                    || prefix.starts_with(raw)
                    || prefix == *canon
                    || prefix.starts_with(canon)
            });
        if inside {
            return Some(prefix);
        }
    }
    None
}

/// Is this hop root-owned? Root owns the platform's layout aliases; the
/// sandbox's user owns anything it could have planted. On filesystems
/// with synthetic ownership (drvfs, 9p, squashed NFS) this judgement is
/// weak — the rule-open `RESOLVE_NO_SYMLINKS` check is the backstop.
#[cfg(unix)]
fn hop_owned_by_root(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    meta.uid() == 0
}

#[cfg(not(unix))]
fn hop_owned_by_root(_meta: &std::fs::Metadata) -> bool {
    false // no ownership story to lean on: treat every symlink as planted
}

/// Is `p` a symlink sitting where the agent could have put it? The agent
/// writes only inside the plan's write roots, so a symlink anywhere else
/// is system layout (`/home` → `/var/home` on ostree, `/var` →
/// `/private/var` on macOS) or the user's own — both outside this
/// sandbox's threat model. The check is on the symlink's *location*, not
/// its target: the location is what decides who could have placed it.
/// Normalise a path lexically — resolve `.` and `..` textually without
/// following symlinks — and map the platform's root-owned system aliases
/// (on macOS `/etc`, `/tmp` and `/var` are single-level symlinks into
/// `/private`). This is the path *as named*; [`std::fs::canonicalize`]
/// computes where it *lands*. Comparing the two detects a name that resolves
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

/// The fixed git configuration files the harness names itself (the user's
/// global config), plus the include chain those files name. Includes are
/// followed only from files that land outside every writable root: a config
/// file the agent could have written is not the user speaking, and its
/// `include.path` must not name grants. `includeIf` conditions are
/// honoured where cheap: a `gitdir:` pattern that cannot match this
/// checkout (evaluated against `repo_paths` — the top and its git dir, the
/// paths git itself matches against) is skipped; anything undecided —
/// globs, other condition kinds — is followed, because an under-grant
/// means git meets EACCES on a file it really reads and the identity read
/// fails whole. Bounded: at most [`INCLUDE_LIMIT`] granted files, each a
/// small regular file (a fifo here would stall the read, a huge one would
/// eat memory).
fn config_include_chain(
    roots: &[PathBuf],
    deny: &[PathBuf],
    repo_paths: &[PathBuf],
) -> Vec<PathBuf> {
    const INCLUDE_LIMIT: usize = 16;
    // The chain's files arrive canonical; the deny list may not be.
    let deny: Vec<PathBuf> = deny
        .iter()
        .map(|w| std::fs::canonicalize(w).unwrap_or_else(|_| w.clone()))
        .collect();
    let home = dirs::home_dir();
    let mut out: Vec<PathBuf> = Vec::new();
    let mut queue: Vec<PathBuf> = roots.to_vec();
    while let Some(file) = queue.pop() {
        if out.len() >= INCLUDE_LIMIT {
            break;
        }
        // Canonical first: the deny list is canonical and a name that
        // reaches a writable spot through an alias must still be refused.
        let file = std::fs::canonicalize(&file).unwrap_or(file);
        // Only the user's own configuration names grants. A file inside a
        // writable spot could have been rewritten by a command, so its
        // includes are followed for nothing — and nothing is read from it.
        if deny.iter().any(|w| file.starts_with(w)) {
            continue;
        }
        // Small regular files only: a fifo here would stall the read.
        let text = match read_small_file(&file) {
            Some(t) => t,
            None => continue,
        };
        for (condition, target) in config_include_targets(&text) {
            if out.len() >= INCLUDE_LIMIT {
                break;
            }
            if let Some(cond) = condition {
                if !includeif_may_match(&cond, repo_paths) {
                    continue;
                }
            }
            let target = expand_home(target, home.as_deref());
            let resolved = if target.is_absolute() {
                target
            } else {
                file.parent().unwrap_or(Path::new("/")).join(target)
            };
            if let Ok(c) = std::fs::canonicalize(&resolved) {
                if !roots.contains(&c)
                    && !out.contains(&c)
                    && !deny.iter().any(|w| c.starts_with(w))
                {
                    out.push(c.clone());
                    queue.push(c);
                }
            }
            // a missing include is skipped by git too
        }
    }
    out
}

/// May this `includeIf` condition apply to this checkout? Only `gitdir:`
/// patterns are evaluated, against the repository paths git itself
/// matches (the top and its git dir). Anything that cannot be decided
/// here — globs, other condition kinds — returns `true`: git evaluates the
/// condition itself and reads the target when it matches, so a wrong
/// "no" costs the whole identity read (EACCES on a file git opens), while
/// a wrong "yes" grants one more user-named file.
fn includeif_may_match(condition: &str, repo_paths: &[PathBuf]) -> bool {
    let Some((pattern, ci)) = condition
        .strip_prefix("gitdir:")
        .map(|p| (p, false))
        .or_else(|| condition.strip_prefix("gitdir/i:").map(|p| (p, true)))
    else {
        return true; // onbranch:, hasconfig:, ... — not decided here
    };
    if pattern.contains(['*', '?', '[']) {
        return true; // glob: git's wildmatch decides, not here
    }
    // A pattern git rewrites — anything not rooted at `/` or `~/` becomes
    // `**/<pattern>`, and `./` is relative to the config file's directory
    // — is not comparable against absolute repo paths here. Decide only
    // rooted patterns; the rest are undecidable and followed.
    if !pattern.starts_with('/') && !pattern.starts_with("~/") {
        return true;
    }
    if pattern.starts_with("~/") && dirs::home_dir().is_none() {
        return true; // home unknown: cannot root the pattern
    }
    let pattern = expand_home(pattern.to_string(), dirs::home_dir().as_deref());
    // A trailing `/` is the "everything below" form.
    let base = pattern.to_string_lossy().trim_end_matches('/').to_string();
    let base_cmp = if ci { base.to_lowercase() } else { base };
    repo_paths.iter().any(|p| {
        let s = p.to_string_lossy();
        let s = if ci { s.to_lowercase() } else { s.to_string() };
        s == base_cmp || s.starts_with(&(base_cmp.clone() + "/"))
    })
}

/// The `path` values of `include` / `includeIf` sections in a git config
/// file, each with its `includeIf` condition (if any). Anything else is
/// ignored; an unrecognised include simply does not get granted (git then
/// fails closed on it, losing nothing sensitive).
fn config_include_targets(text: &str) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    let mut condition: Option<Option<String>> = None; // Some(None) = plain [include]
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            condition = if line.starts_with("[includeIf") {
                let rest = line.strip_prefix("[includeIf").unwrap_or("").trim_start();
                let cond = rest
                    .strip_prefix('"')
                    .and_then(|r| r.split_once('"').map(|(c, _)| c))
                    .unwrap_or("");
                Some(Some(cond.to_string()))
            } else if line.starts_with("[include]") {
                Some(None)
            } else {
                // Some other section: its keys are not includes.
                None
            };
            continue;
        }
        if let Some(cond) = &condition {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == "path" {
                    let v = value.trim();
                    let v = v
                        .strip_prefix('"')
                        .and_then(|v| v.strip_suffix('"'))
                        .unwrap_or(v);
                    out.push((cond.clone(), v.to_string()));
                }
            }
        }
    }
    out
}

fn expand_home(p: String, home: Option<&Path>) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(h) = home {
            return h.join(rest);
        }
    }
    PathBuf::from(p)
}

/// Where a path lands, existing or not. [`std::fs::canonicalize`] needs
/// every component to exist; a path with a missing tail (a target
/// directory not yet created) must still be validated where it *would*
/// land, or a symlinked prefix — `link -> ~/.aws` with `link/new` — would
/// sail past the under-`$HOME` checks on its lexical name and be opened
/// through the link later. So: canonicalise the deepest existing ancestor
/// and append the missing tail unchanged, normalised (a `..` in the tail
/// after a missing component resolves textually — the name claims no
/// more than that, and anything else fails ENOENT anyway).
pub(crate) fn canon_deep(p: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(p) {
        return c;
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = p.to_path_buf();
    loop {
        let (parent, name) = match (cur.parent(), cur.file_name()) {
            (Some(p), Some(n)) => (p.to_path_buf(), n.to_os_string()),
            _ => return lexical_normalised(p), // nothing exists anywhere along it
        };
        tail.push(name);
        cur = parent;
        if let Ok(c) = std::fs::canonicalize(&cur) {
            let mut out = c;
            for component in tail.iter().rev() {
                out.push(component);
            }
            return lexical_normalised(&out);
        }
    }
}

/// Canonicalise every root and `$HOME`, then validate overlaps. Runs in the
/// parent, before any child exists.
///
/// Canonicalisation happens first on purpose: a root like
/// `$CARGO_TARGET_DIR=<cwd>/target` can be swapped by an earlier command
/// for a symlink (`rm -rf target && ln -s $HOME target`), and validating
/// the lexical path would not see where the grant actually lands. The
/// canonical path is what gets validated and what the child later opens.
/// [`canon_deep`] is used so a path with a missing tail is still checked
/// where it would land.
///
/// The rules, in order:
/// 1. A name must land where its name says — checked against who could
///    have made it lie: a symlink hop at or inside a writable root is
///    refused, because an earlier command could have planted it to
///    redirect the grant. System layout symlinks (`/home` → `/var/home`,
///    `/var` → `/private/var`) sit outside every write root and are
///    followed. See [`agent_symlink_hop`].
/// 2. Under `$HOME`, nothing is granted except the named toolchain paths
///    and the two named classes (config files, back-link-confirmed git
///    directories): this is what stops an environment value — or a swapped
///    root — from pointing a grant at `~/.aws`, `~/.gnupg` or anywhere else
///    in home. Runs on the canonical landing, so a symlinked prefix cannot
///    hide a home path behind its name.
/// 3. `~/.ssh` and `~/.rusty` are refused unconditionally (even when an
///    environment value names them as a toolchain home), and `~/.config`
///    only for toolchain paths and named config files.
/// 4. A root nested inside a writable root is refused: the outer root is
///    writable, so an earlier command can swap the inner one for a symlink
///    and redirect its grant (and a read-only grant inside a writable area
///    is a grant the outer rule quietly makes writable). Checked against
///    every write root, so a nested pair is caught whichever order it
///    appears in. Nesting inside a read-only root is harmless and stays.
fn resolve_and_validate(plan: SandboxPlan) -> Result<SandboxPlan, String> {
    let config_dir = crate::config::config_dir_from(|k| std::env::var_os(k));
    let config_explicit = std::env::var_os("RUSTY_HOME").is_some_and(|v| !v.is_empty());
    resolve_and_validate_inner(plan, &config_dir, config_explicit)
}

/// The validator with the credential store passed in explicitly (the
/// wrapper reads it from the environment; tests name their own so the
/// process environment never races them).
fn resolve_and_validate_inner(
    mut plan: SandboxPlan,
    config_dir: &Path,
    config_explicit: bool,
) -> Result<SandboxPlan, String> {
    let canon = |p: &Path| canon_deep(p);
    // The store is compared against canonicalised roots (on some systems
    // /etc canonicalises to a private prefix), so canonicalise it too.
    let config_dir = canon(config_dir);

    plan.working_dir = canon(&plan.working_dir);
    let home = plan
        .child_env
        .iter()
        .find(|(k, _)| k == OsStr::new("HOME"))
        .map(|(_, v)| canon(&PathBuf::from(v)))
        .or_else(|| dirs::home_dir().map(|h| canon(&h)));
    let wd = plan.working_dir.clone();

    // Rule 1: a name must land where it says — but only the agent can be
    // the one lying. A symlink hop is refused unless it is root-owned
    // (system layout: `/home` → `/var/home` on ostree, `/var` →
    // `/private/var` on macOS, `/proc/mounts` → `self/mounts`) and outside
    // every write root. Anything else — the sandbox's own user or another
    // non-root user's link — could have been planted to redirect a grant,
    // wherever it sits; and a link inside a write root is suspect even
    // when root owns it, because that is the one place a root-run agent
    // can write. What still lands wrong is caught where it matters: the
    // sensitive refusals and the under-`$HOME` allowlist below run on the
    // canonical landing, not on the name.
    for r in all_paths(&plan) {
        if *r == wd {
            continue;
        }
        if SYSTEM_ROOTS.iter().any(|s| r == Path::new(s)) {
            continue;
        }
        if r == Path::new("/proc") || r == Path::new("/dev") {
            continue;
        }
        if plan.named_config_files.iter().any(|t| t == r) {
            // Fixed names chosen here; a symlinked `~/.gitconfig` (a
            // dotfiles repository) is followed on purpose, and the
            // landing is what gets checked below.
            continue;
        }
        let named = if r.is_absolute() {
            lexical_normalised(r)
        } else {
            lexical_normalised(&wd.join(r))
        };
        if let Some(hop) = agent_symlink_hop(&named, &plan.write_roots) {
            return Err(format!(
                "refusing sandbox root {}: the symlink {} is one a sandboxed command \
                 could have planted, so it could redirect this grant; \
                 point the name at the directory you mean",
                r.display(),
                hop.display()
            ));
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
    plan.named_config_files = plan.named_config_files.iter().map(|f| canon(f)).collect();
    plan.confirmed_git_dirs = plan.confirmed_git_dirs.iter().map(|d| canon(d)).collect();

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
        // granted by environment value. The two named classes below are
        // not environment-derived: the config files are fixed names
        // chosen here, and the git directories are proven to belong to
        // this checkout by their back-link. Both still take every other
        // rule — only the allowlist's name check is satisfied.
        let toolchain_homes: Vec<PathBuf> = plan
            .child_env
            .iter()
            .filter(|(k, _)| k == OsStr::new("CARGO_HOME") || k == OsStr::new("RUSTUP_HOME"))
            .map(|(_, v)| canon(&PathBuf::from(v)))
            .chain([h.join(".cargo"), h.join(".rustup")])
            .collect();
        let under_toolchain = |r: &Path| toolchain_homes.iter().any(|t| r == t || r.starts_with(t));
        let named_class = |r: &Path| {
            plan.named_config_files.iter().any(|t| t == r)
                || plan.confirmed_git_dirs.iter().any(|t| t == r)
        };

        for r in all_paths(&plan) {
            // A host-set credential store is never granted, in any root
            // class and in both containment directions: a root that
            // contains it would make the API key readable by every
            // sandboxed command. (The startup guard already refuses such
            // a layout; this is the belt.) The home-derived defaults stay
            // under the system-root exemption below — a home directory
            // located under `/usr` is a pathological layout that must not
            // break all use.
            if config_explicit && overlaps_dir(r, &config_dir) {
                return Err(format!(
                    "refusing sandbox root {}: it overlaps the credential store {}",
                    r.display(),
                    config_dir.display()
                ));
            }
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
            // Credential and agent state under home: never granted, even
            // when an environment value names them as a toolchain home.
            // Both containment directions, and the resolved settings
            // directory alongside the fixed names.
            for d in [h.join(".ssh"), h.join(".rusty"), config_dir.clone()] {
                if overlaps_dir(r, &d) {
                    return Err(format!(
                        "refusing sandbox root {}: it overlaps the credential directory {}",
                        r.display(),
                        d.display()
                    ));
                }
            }
            let config = h.join(".config");
            if (*r == config || r.starts_with(&config)) && !under_toolchain(r) && !named_class(r) {
                return Err(format!(
                    "refusing sandbox root {}: inside {}, only toolchain and config \
                     paths are granted",
                    r.display(),
                    config.display()
                ));
            }
            // Under home: the named toolchain paths and the named classes
            // only (plus the working directory, which has its own rules
            // above).
            if r.starts_with(h) && *r != plan.working_dir && !under_toolchain(r) && !named_class(r)
            {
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

/// Parse a gitfile's `gitdir: ` payload exactly as git does
/// (`read_gitfile_raw`): the content must start with the literal
/// `gitdir: ` prefix (colon, one space), trailing newlines are removed
/// and *nothing else is* — a leading space makes the path relative and
/// trailing spaces are part of it, exactly as git sees it. Any other
/// shape is a parse failure, so the grant can never name a directory the
/// command would not have used.
fn parse_gitfile(contents: &str) -> Option<&str> {
    let rest = contents.strip_prefix("gitdir: ")?;
    let mut path = rest;
    while path.ends_with('\n') || path.ends_with('\r') {
        path = &path[..path.len() - 1];
    }
    if path.is_empty() {
        return None;
    }
    Some(path)
}

/// Parse a `commondir` file the way git does (`get_common_dir_noenv`):
/// trailing newlines are removed, nothing else; a relative path resolves
/// against the git directory holding the file.
fn parse_commondir(contents: &str) -> Option<&str> {
    let mut path = contents;
    while path.ends_with('\n') || path.ends_with('\r') {
        path = &path[..path.len() - 1];
    }
    if path.is_empty() {
        return None;
    }
    Some(path)
}

/// Read a small text file the git trust gate depends on: it must be a
/// regular file (a fifo here would stall the read forever and a device
/// node would never end) of at most 1 MB (git's own gitfile cap). This
/// runs before any write-root test, so an agent-made path can reach it:
/// nothing about the file is taken on faith.
///
/// The file is judged *after* it is open, on the fd itself: a path can
/// be swapped between a check and a later open (the agent can run a
/// racing renamer next to the harness), so `stat`-then-`open` would
/// decide on one file and read another. On unix the open refuses a
/// symlink at the last component (`O_NOFOLLOW`) and cannot block on a
/// fifo (`O_NONBLOCK`); `O_CLOEXEC` keeps the fd out of any sandboxed
/// child. `fstat` then confirms the opened file is a regular file of at
/// most the cap, and the read goes through that same fd.
fn read_small_file(path: &Path) -> Option<String> {
    use std::io::Read;
    const MAX: u64 = 1024 * 1024;
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .ok()?
    };
    #[cfg(not(unix))]
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    if meta.len() > MAX {
        return None;
    }
    let mut text = String::new();
    file.take(MAX + 1).read_to_string(&mut text).ok()?;
    if text.len() as u64 > MAX {
        return None; // grew past the cap under the read
    }
    Some(text)
}

/// Read one back-link file (`gitdir`): a plain path, relative to the
/// directory holding it.
fn read_backlink_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let file = dir.join(name);
    let text = read_small_file(&file)?;
    let path = parse_commondir(&text)?;
    // A trailing newline is the only whitespace git writes; anything
    // else is not a path we should trust.
    if path.starts_with(' ') || path.ends_with(' ') || path.contains('\t') {
        return None;
    }
    let mut out = dir.to_path_buf();
    if std::path::Path::new(path).is_absolute() {
        out = PathBuf::from(path);
    } else {
        out.push(path);
    }
    std::fs::canonicalize(out).ok()
}

/// `core.worktree` from a git directory's config, resolved against that
/// directory. Minimal section-aware scan: only a `worktree` key of the
/// `[core]` section counts, and anything ambiguous is not confirmation.
fn core_worktree(git_dir: &Path) -> Option<PathBuf> {
    let text = read_small_file(&git_dir.join("config"))?;
    let mut in_core = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_core = line == "[core]";
            continue;
        }
        if !in_core {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if key.trim() == "worktree" {
                let value = value.trim();
                let value = value
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .unwrap_or(value);
                let p = std::path::Path::new(value);
                let p = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    git_dir.join(p)
                };
                return std::fs::canonicalize(p).ok();
            }
        }
    }
    None
}

/// Does directory `d` carry a back-link naming this checkout's top?
/// Three forms, all written by git itself:
/// - linked worktree: `<d>/gitdir` names `<top>/.git`;
/// - submodule / separate git dir: `<d>/config` has `core.worktree` = top;
/// - the common dir of a linked worktree: some
///   `<d>/worktrees/<name>/gitdir` names `<top>/.git`.
///
/// The comparison target is the **literal** `<top>/.git` of the canonical
/// top — never a re-canonicalised form, which would follow a symlinked
/// `.git` and let another checkout's real back-link vouch for us.
fn back_link_confirms(d: &Path, top: &Path) -> bool {
    let top_git = top.join(".git");
    if let Some(target) = read_backlink_file(d, "gitdir") {
        if target == top_git {
            return true;
        }
    }
    if let Some(worktree) = core_worktree(d) {
        if worktree == top {
            return true;
        }
    }
    if let Ok(entries) = std::fs::read_dir(d.join("worktrees")) {
        for entry in entries.flatten() {
            if let Some(target) = read_backlink_file(&entry.path(), "gitdir") {
                if target == top_git {
                    return true;
                }
            }
        }
    }
    false
}

/// Walk up from `start` looking for `.git`. Returns the worktree top, the
/// git directory GIT_DIR pins to, and the out-of-tree directories that
/// belong to *this* checkout and to nothing else — the state `git
/// status`/`git log` need to see their way out of a subdirectory, linked
/// worktree or submodule.
///
/// A `.git` *file* is a pointer, and the agent can write it. A pointer
/// target is only ever granted when it proves the relationship: it must
/// lie outside every writable root (so nothing in it is agent-written)
/// and carry a back-link naming this top (`back_link_confirms`). Without
/// both, no grant happens and no `GIT_DIR` is returned — the harness
/// pins git to an empty directory instead and the call fails closed.
/// That is what kills the `.git`-points-at-`~/.aws` breakout, the
/// pointer-at-a-foreign-repo log leak, and the bare-repo-in-a-subdirectory
/// config execution: git is pinned to exactly this resolution and never
/// runs its own discovery (which would also check each directory itself
/// for bare-repo shape — something this walk deliberately does not do,
/// because the pinning makes the two agree by construction).
///
/// A symlinked `.git` is refused outright: following one would let another
/// checkout's real back-link vouch for a pointer we cannot trust, and the
/// back-link comparison target is this top's *literal* `.git` for the
/// same reason.
///
/// `deny` is everything the agent can write across commands — the
/// workspace, the private temp roots, the host's `TMPDIR` and
/// `CARGO_TARGET_DIR`. A pointer target inside any of them is rejected
/// *before a single byte is read from it*: those files are agent-made,
/// and reading them first is how a `mkfifo` in one hangs the harness and
/// an oversized one eats memory. What is read is then capped and required
/// to be a regular file (`read_small_file`). All returned paths are
/// canonical.
fn resolve_git_dirs(start: &Path, deny: &[PathBuf]) -> Option<(PathBuf, PathBuf, Vec<PathBuf>)> {
    let deny: Vec<PathBuf> = deny
        .iter()
        .map(|w| std::fs::canonicalize(w).unwrap_or_else(|_| w.clone()))
        .collect();
    let mut cur = std::fs::canonicalize(start).ok()?;
    loop {
        let dot_git = cur.join(".git");
        let is_symlink = std::fs::symlink_metadata(&dot_git)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        if is_symlink {
            // Refused: git would follow it, and its owner's back-links
            // vouch for that owner's checkout, not ours.
            return None;
        }
        if dot_git.is_dir() {
            // In-tree repository: the git dir is under the top, so it is
            // covered by whatever grant the top gets.
            return Some((cur.clone(), dot_git, Vec::new()));
        }
        if dot_git.is_file() {
            let text = read_small_file(&dot_git)?;
            let target = parse_gitfile(&text)?;
            let resolved = {
                let p = Path::new(target);
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    cur.join(p)
                }
            };
            let gitdir = std::fs::canonicalize(resolved).ok()?;
            // Trust gate, before any read: a target the agent can write
            // proves nothing — its back-link is just more agent text.
            if deny.iter().any(|w| gitdir.starts_with(w)) {
                return Some((cur.clone(), PathBuf::new(), Vec::new()));
            }
            let mut outside = Vec::new();
            let mut pinned = PathBuf::new();
            if back_link_confirms(&gitdir, &cur) {
                pinned = gitdir.clone();
                outside.push(gitdir.clone());
                if let Some(text) = read_small_file(&gitdir.join("commondir")) {
                    if let Some(rel) = parse_commondir(&text) {
                        let p = Path::new(rel);
                        let common = if p.is_absolute() {
                            p.to_path_buf()
                        } else {
                            gitdir.join(p)
                        };
                        if let Ok(common) = std::fs::canonicalize(common) {
                            if common != gitdir
                                && !deny.iter().any(|w| common.starts_with(w))
                                && back_link_confirms(&common, &cur)
                            {
                                outside.push(common);
                            }
                        }
                    }
                }
            }
            // Collapse to the outer directory where one contains the
            // other: a single grant, no nested rules.
            if outside.len() == 2 && outside[0].starts_with(&outside[1]) {
                outside.remove(0);
            } else if outside.len() == 2 && outside[1].starts_with(&outside[0]) {
                outside.remove(1);
            }
            return Some((cur, pinned, outside));
        }
        cur = cur.parent()?.to_path_buf();
    }
}

/// A `git` invocation for harness use, sandboxed like the bash tool
/// (network off, environment allowlist, no `$HOME`) and hardened so git
/// discovers nothing on its own: `GIT_DIR`/`GIT_WORK_TREE` pin it to what
/// `resolve_git_dirs` resolved — the same repo the trust gate vouched for,
/// not whatever a hostile directory would have had git pick up — and
/// `safe.bareRepository=explicit` plus `GIT_CEILING_DIRECTORIES` refuse
/// discovery even if the pinning were lost. The remaining config flags
/// (`core.fsmonitor=`, `core.hooksPath=/dev/null`,
/// `protocol.ext.allow=never`) close the exec routes a poisoned
/// repository configuration would take: a filter driver in
/// `.gitattributes`, a `log.showSignature` + `gpg.program` pair. What is
/// left executes inside the sandbox where it gains nothing.
///
/// The plan grants the *agent's own* working directory as the only write
/// root — never the repo top, which in a monorepo is wider than the
/// workspace. The top and the proven git directories are read-only, which
/// is all `GIT_OPTIONAL_LOCKS=0` read-only queries need. If nothing was
/// resolved (no repo, or an unproven pointer), `GIT_DIR` pins to an empty
/// directory under the private temp root: `git config --list` still sees
/// the global config (identity works outside a repo) while `log`/`status`
/// fail cleanly with "not a git repository" instead of finding an
/// agent-built one.
fn harness_git_cmd(
    dir: &Path,
    tmp: &Path,
    extra_env: &[(&str, std::ffi::OsString)],
    extra_files: &[PathBuf],
) -> Result<tokio::process::Command, String> {
    // Everything the agent can write across commands: the workspace, the
    // private temp root, and the host's persistent writable spots. A git
    // directory inside any of them proves nothing and is never trusted.
    let mut deny: Vec<PathBuf> = vec![dir.to_path_buf(), tmp.to_path_buf()];
    for key in ["TMPDIR", "CARGO_TARGET_DIR"] {
        if let Some(v) = std::env::var_os(key) {
            deny.push(PathBuf::from(v));
        }
    }
    let (top, git_dir, git_dirs) = resolve_git_dirs(dir, &deny)
        .unwrap_or_else(|| (dir.to_path_buf(), PathBuf::new(), Vec::new()));
    let mut cmd = tokio::process::Command::new("git");
    cmd.args([
        "-c",
        "core.fsmonitor=",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "protocol.ext.allow=never",
        "-c",
        "safe.bareRepository=explicit",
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
    // Pin git to the resolved repository. An empty directory under the
    // private temp root stands for "no repository": config reads still
    // work, repo queries fail closed.
    let empty_git_dir = if git_dir.as_os_str().is_empty() {
        let d = tmp.join("no-repo");
        std::fs::create_dir_all(&d).map_err(|e| format!("cannot create the empty git dir: {e}"))?;
        d
    } else {
        git_dir.clone()
    };
    put(
        &mut cmd,
        &mut env,
        "GIT_DIR",
        empty_git_dir.clone().into_os_string(),
    );
    put(
        &mut cmd,
        &mut env,
        "GIT_WORK_TREE",
        top.clone().into_os_string(),
    );
    // Belt and braces on top of the pinning: discovery, if it ever ran,
    // must stop at the top and may not treat any directory as a bare
    // repository.
    put(
        &mut cmd,
        &mut env,
        "GIT_CEILING_DIRECTORIES",
        top.clone().into_os_string(),
    );
    for (key, val) in extra_env {
        put(&mut cmd, &mut env, key, val.clone());
    }
    // Same enforcement as the bash tool; on platforms without a mechanism
    // this still gets the clean environment and hardened flags. The
    // working directory is the agent's own — never the repo top, which in
    // a monorepo is wider than the workspace and would become a write
    // root. The top is read-only, which is all the pinned queries need.
    let mut plan = build_plan(dir, &env, NetworkPolicy::Denied);
    if top != dir {
        plan.read_roots.push(top.clone());
    }
    // The top is admitted alongside the git dirs: the walk up from the
    // working directory found its `.git`, and nothing above the workspace
    // is agent-writable, so that walk is the proof. Without this the
    // under-`$HOME` allowlist would refuse a monorepo top at `~/…`.
    plan.confirmed_git_dirs.push(top.clone());
    // Pointer-derived directories earn their grant two ways: the
    // back-link inside them names this top (so they are this checkout's
    // git state and no other), and they lie outside every writable root
    // (checked in `resolve_git_dirs`, before their files were read, so
    // nothing agent-written is ever trusted as proof). Everything else
    // about them is normal: `resolve_and_validate` runs rule 1, the
    // sensitive refusals, the `~/.config` rule and the nesting check on
    // them — and the under-`$HOME` allowlist admits them by the back-link
    // proof, in `confirmed_git_dirs`.
    for d in &git_dirs {
        if !d.starts_with(&top) {
            plan.read_roots.push(d.clone());
        }
        plan.confirmed_git_dirs.push(d.clone());
    }
    // The fixed config files: named here, canonical on entry (a symlinked
    // `~/.gitconfig` in a dotfiles repository resolves to the file the
    // user meant), plus the include chain those files name.
    let mut config_files: Vec<PathBuf> = Vec::new();
    for f in extra_files {
        if let Ok(c) = std::fs::canonicalize(f) {
            config_files.push(c);
        }
    }
    config_files.extend(config_include_chain(
        &config_files,
        &deny,
        &[top.clone(), empty_git_dir.clone()],
    ));
    plan.read_files.extend(config_files.iter().cloned());
    plan.named_config_files.extend(config_files.iter().cloned());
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

/// The cached map behind the [`git_identity`] session cache. Entries carry
/// the time they were made; the cache is short-lived so a config edit is
/// picked up and — the point — one timeout does not disable identity for
/// the whole session.
type GitIdentityCache =
    std::collections::HashMap<PathBuf, (std::time::Instant, Option<(String, String)>)>;

/// How long a [`git_identity`] answer is reused. Long enough to keep a
/// blocking include from costing the timeout on every command, short
/// enough that a transient failure stops mattering quickly.
const GIT_IDENTITY_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// Session cache for [`git_identity`]. The lookup runs a sandboxed
/// `git config --list` whose include chain can block (a fifo include burns
/// the full timeout), and the bash tool asks once per command for a value
/// that changes only when the user edits their config. Keyed by canonical
/// directory: repository-local config can set the identity per checkout.
/// Failed lookups are cached for the same TTL — without that, a single
/// timeout would disable identity for the rest of the session.
static GIT_IDENTITY_CACHE: std::sync::LazyLock<std::sync::Mutex<GitIdentityCache>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// The git identity (user.name / user.email) for a directory, read through
/// sandboxed git. Used to pass `GIT_AUTHOR_*`/`GIT_COMMITTER_*` into
/// sandboxed children, whose config files are not readable. Unlike the
/// query calls this one sees `$HOME` and the fixed global config files —
/// that is where most users keep their identity — and it returns only the
/// two identity values, never other config content.
pub async fn git_identity(dir: &Path) -> Option<(String, String)> {
    let key = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if let Ok(cache) = GIT_IDENTITY_CACHE.lock() {
        if let Some((at, hit)) = cache.get(&key) {
            if at.elapsed() < GIT_IDENTITY_TTL {
                return hit.clone();
            }
        }
    }
    let value = git_identity_uncached(dir).await;
    if let Ok(mut cache) = GIT_IDENTITY_CACHE.lock() {
        cache.insert(key, (std::time::Instant::now(), value.clone()));
    }
    value
}

async fn git_identity_uncached(dir: &Path) -> Option<(String, String)> {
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
    fn validate_refuses_a_root_overlapping_an_explicit_credential_store() {
        // A host-set store inside a system root: the belt runs before the
        // system-root exemption, so a read root cannot carry the API key.
        let plan = build_plan(
            Path::new("/work"),
            &env(&[("HOME", "/usr/local/u")]),
            NetworkPolicy::Denied,
        );
        let resolved = resolve_and_validate_inner(plan, Path::new("/etc/rusty"), true);
        // The message pins the belt itself: without it, the extended
        // credential loop can still refuse the same layout on systems
        // where /etc canonicalises past the literal system-root exemption.
        let err = resolved.err().unwrap_or_default();
        assert!(
            err.contains("overlaps the credential store"),
            "belt must fire first: {err}"
        );
        // The same store shape as a default (not host-set) keeps the
        // documented exemption for a home under a system root.
        let plan = build_plan(
            Path::new("/work"),
            &env(&[("HOME", "/usr/local/u")]),
            NetworkPolicy::Denied,
        );
        assert!(resolve_and_validate_inner(plan, Path::new("/usr/local/u/.rusty"), false).is_ok());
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

    // ── harness git trust gate ────────────────────────────────────────
    //
    // The walk-up reads the workspace's `.git` file, which a sandboxed
    // command can write. A pointer-derived directory earns its grant only
    // with a back-link naming this top; anything else must produce no
    // grant at all (the git call then fails closed).

    #[test]
    fn parse_gitfile_matches_git_exactly() {
        // git's read_gitfile_raw: literal `gitdir: ` (colon, ONE space),
        // trailing newlines removed and nothing else.
        assert_eq!(parse_gitfile("gitdir: /a/b\n"), Some("/a/b"));
        assert_eq!(parse_gitfile("gitdir: /a/b\r\n"), Some("/a/b"));
        assert_eq!(parse_gitfile("gitdir: /a/b"), Some("/a/b"));
        // trailing spaces are part of the path (a relative one, resolved
        // against the containing directory) — never trimmed
        assert_eq!(parse_gitfile("gitdir: /a/b \n"), Some("/a/b "));
        // a leading space makes the path relative: git treats it as a
        // directory name, and so must the grant
        assert_eq!(parse_gitfile("gitdir:  /a/b\n"), Some(" /a/b"));
        // wrong shapes are parse failures: no grant, fail closed
        assert_eq!(parse_gitfile("gitdir:/a/b\n"), None); // no space
        assert_eq!(parse_gitfile("gitdir:\t/a/b\n"), None); // tab
        assert_eq!(parse_gitfile("Gitdir: /a/b\n"), None); // case
        assert_eq!(parse_gitfile("gitdir: \n"), None); // empty
        assert_eq!(parse_gitfile("gitdir: "), None); // empty
    }

    #[test]
    fn parse_commondir_strips_newlines_only() {
        assert_eq!(parse_commondir("../..\n"), Some("../.."));
        assert_eq!(parse_commondir("../..\r\n"), Some("../.."));
        assert_eq!(parse_commondir("/a/b"), Some("/a/b"));
        assert_eq!(parse_commondir("\n"), None);
    }

    #[test]
    fn back_link_confirms_each_git_form() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("top");
        std::fs::create_dir(&top).unwrap();
        std::fs::create_dir(top.join(".git")).unwrap();
        // comparisons inside back_link_confirms are canonical; hand it a
        // canonical top (macOS /var -> /private/var would otherwise skew)
        let top = std::fs::canonicalize(&top).unwrap();
        let top_git = std::fs::canonicalize(top.join(".git")).unwrap();

        // 1. linked worktree: <d>/gitdir names <top>/.git
        let d = tmp.path().join("wt");
        std::fs::create_dir(&d).unwrap();
        assert!(!back_link_confirms(&d, &top), "no back-link: not confirmed");
        std::fs::write(d.join("gitdir"), format!("{}\n", top_git.display())).unwrap();
        assert!(back_link_confirms(&d, &top));

        // 2. submodule / separate git dir: <d>/config has core.worktree
        let d2 = tmp.path().join("sub");
        std::fs::create_dir(&d2).unwrap();
        std::fs::write(d2.join("config"), "[core]\n\tworktree = ../top\n").unwrap();
        assert!(back_link_confirms(&d2, &top));
        // ...pointing elsewhere is not confirmation
        std::fs::write(d2.join("config"), "[core]\n\tworktree = ../other\n").unwrap();
        assert!(!back_link_confirms(&d2, &top));

        // 3. common dir of a linked worktree: <d>/worktrees/<n>/gitdir
        let d3 = tmp.path().join("common");
        std::fs::create_dir_all(d3.join("worktrees").join("wt1")).unwrap();
        assert!(!back_link_confirms(&d3, &top));
        std::fs::write(
            d3.join("worktrees").join("wt1").join("gitdir"),
            format!("{}\n", top_git.display()),
        )
        .unwrap();
        assert!(back_link_confirms(&d3, &top));

        // a back-link naming a different top is not confirmation
        let other_git = tmp.path().join("other").join(".git");
        std::fs::create_dir_all(&other_git).unwrap();
        let d4 = tmp.path().join("forged");
        std::fs::create_dir(&d4).unwrap();
        std::fs::write(d4.join("gitdir"), format!("{}\n", other_git.display())).unwrap();
        assert!(!back_link_confirms(&d4, &top));
    }

    #[test]
    fn resolve_git_dirs_grants_nothing_without_back_link() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        std::fs::create_dir(&work).unwrap();
        // the breakout shape: .git is a file the agent wrote, pointing at
        // a directory it chose (like ~/.aws)
        let victim = tmp.path().join("victim");
        std::fs::create_dir(&victim).unwrap();
        std::fs::write(work.join(".git"), format!("gitdir: {}\n", victim.display())).unwrap();
        let (top, pinned, outside) = resolve_git_dirs(&work, &[]).unwrap();
        assert_eq!(top, std::fs::canonicalize(&work).unwrap());
        assert!(
            outside.is_empty() && pinned.as_os_str().is_empty(),
            "pointer target without back-link must not be granted: {:?}",
            outside
        );
        // and the parse mismatch case: git runs a repo built inside the
        // workspace (space-prefixed gitdir is relative), so the grant must
        // name nothing out-of-tree either
        let inner = work.join("inner");
        std::fs::create_dir(&inner).unwrap();
        std::fs::write(work.join(".git"), "gitdir:  /nope\n").unwrap();
        // An unresolvable pointer returns None — the harness then grants
        // nothing and the git call fails closed, which is just as good.
        if let Some((_, pinned, outside)) = resolve_git_dirs(&work, &[]) {
            assert!(
                outside.is_empty() && pinned.as_os_str().is_empty(),
                "{:?}",
                outside
            );
        }
    }

    #[test]
    fn resolve_git_dirs_never_trusts_targets_inside_writable_roots() {
        // A forged back-link inside a writable root proves nothing: the
        // agent wrote both ends. The deny set must be checked before the
        // target's files are read at all — this is the read-ordering fix.
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let fake = work.join("fake-git");
        std::fs::create_dir(&fake).unwrap();
        // forged: a complete, correctly-shaped back-link pair, both ends
        // inside the writable root
        std::fs::write(work.join(".git"), format!("gitdir: {}\n", fake.display())).unwrap();
        std::fs::write(
            fake.join("gitdir"),
            format!("{}\n", work.join(".git").display()),
        )
        .unwrap();
        let (top, pinned, outside) = resolve_git_dirs(&work, &[work.clone()]).unwrap();
        assert_eq!(top, std::fs::canonicalize(&work).unwrap());
        assert!(
            outside.is_empty() && pinned.as_os_str().is_empty(),
            "a back-link inside a writable root must not be trusted: {:?}",
            outside
        );
    }

    #[test]
    fn resolve_git_dirs_refuses_symlinked_git() {
        // `ln -s ~/otherwt/.git ws/.git` must not borrow another
        // checkout's back-links: the comparison target is this top's
        // literal .git, and the symlink itself is refused outright.
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let other = tmp.path().join("otherwt");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join(".git"), "gitdir: /nowhere\n").unwrap();
        std::os::unix::fs::symlink(other.join(".git"), work.join(".git")).unwrap();
        assert!(resolve_git_dirs(&work, &[]).is_none());
    }

    #[test]
    fn resolve_git_dirs_grants_confirmed_worktree_and_common() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        std::fs::create_dir(&work).unwrap();
        // a real linked-worktree layout: work/.git -> <main>/.git/worktrees/w1,
        // with the gitdir back-link and a common dir alongside
        let main = tmp.path().join("main");
        let wt = main.join(".git").join("worktrees").join("w1");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir(main.join(".git").join("worktrees").join("w2")).unwrap();
        std::fs::write(work.join(".git"), format!("gitdir: {}\n", wt.display())).unwrap();
        let work_git = work.join(".git");
        std::fs::write(wt.join("gitdir"), format!("{}\n", work_git.display())).unwrap();
        std::fs::write(wt.join("commondir"), "../..\n").unwrap();
        // a second worktree's back-link confirms the common dir belongs to
        // this checkout's family (form 3)
        std::fs::write(
            main.join(".git")
                .join("worktrees")
                .join("w2")
                .join("gitdir"),
            format!("{}\n", work_git.display()),
        )
        .unwrap();
        let (top, pinned, outside) = resolve_git_dirs(&work, &[]).unwrap();
        assert_eq!(top, std::fs::canonicalize(&work).unwrap());
        let common = std::fs::canonicalize(main.join(".git")).unwrap();
        assert_eq!(pinned, std::fs::canonicalize(wt).unwrap());
        assert!(
            outside.contains(&common),
            "common dir of the confirmed worktree must be granted: {:?}",
            outside
        );
    }

    #[test]
    fn config_includeif_gitdir_conditions_are_honoured() {
        // `includeIf "gitdir:…"` is followed only when the condition can
        // match the checkout; a clearly unrelated one names nothing. An
        // undecidable condition (glob, other kind) is followed — an
        // under-grant would make git fail on a file it really reads.
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let repo = home.join("proj");
        std::fs::create_dir(&repo).unwrap();
        let global = home.join(".gitconfig");
        let mine = home.join("mine.conf");
        let theirs = home.join("theirs.conf");
        let globbed = home.join("globbed.conf");
        let branchy = home.join("branchy.conf");
        let relative = home.join("relative.conf");
        std::fs::write(&mine, "[user]\n\tname = me\n").unwrap();
        std::fs::write(&theirs, "[user]\n\tname = them\n").unwrap();
        std::fs::write(&globbed, "[user]\n\tname = glob\n").unwrap();
        std::fs::write(&branchy, "[user]\n\tname = branch\n").unwrap();
        std::fs::write(&relative, "[user]\n\tname = rel\n").unwrap();
        std::fs::write(
            &global,
            format!(
                "[includeIf \"gitdir:{}\"]\n\tpath = {}\n\
                 [includeIf \"gitdir:/opt/nowhere/\"]\n\tpath = {}\n\
                 [includeIf \"gitdir:{}/**\"]\n\tpath = {}\n\
                 [includeIf \"onbranch:main\"]\n\tpath = {}\n\
                 [includeIf \"gitdir:proj/\"]\n\tpath = {}\n",
                repo.display(),
                mine.display(),
                theirs.display(),
                home.display(),
                globbed.display(),
                branchy.display(),
                relative.display(),
            ),
        )
        .unwrap();
        let chain = config_include_chain(&[global], &[], &[repo.join(".git"), repo.clone()]);
        let has = |p: &PathBuf| chain.contains(&std::fs::canonicalize(p).unwrap());
        assert!(
            has(&mine),
            "matching gitdir condition must be followed: {:?}",
            chain
        );
        assert!(
            !has(&theirs),
            "unrelated gitdir condition must not: {:?}",
            chain
        );
        assert!(has(&globbed), "glob is undecidable: {:?}", chain);
        assert!(
            has(&branchy),
            "non-gitdir condition is undecidable: {:?}",
            chain
        );
        assert!(
            has(&relative),
            "relative gitdir pattern is undecidable (git reads it as **/proj/): {:?}",
            chain
        );
    }

    #[test]
    fn config_includes_follow_named_files_only() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let global = home.join(".gitconfig");
        // The real-world name from the review case (a user's included
        // gitconfig fragment); the suffix is a filename, not a host.
        let local = home.join(".gitconfig.local"); // hygiene-allow
        std::fs::write(
            &global,
            format!("[include]\n\tpath = {}\n", local.display()),
        )
        .unwrap();
        std::fs::write(&local, "[user]\n\tname = me\n").unwrap();
        let chain = config_include_chain(std::slice::from_ref(&global), &[], &[]);
        assert!(
            chain.contains(&std::fs::canonicalize(&local).unwrap()),
            "an include from the named config must be granted: {:?}",
            chain
        );
        // an include from inside a write root names nothing: a command
        // could have written that config
        let work = tmp.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let evil = work.join("config");
        std::fs::write(&evil, format!("[include]\n\tpath = {}\n", local.display())).unwrap();
        let chain = config_include_chain(&[evil], std::slice::from_ref(&work), &[]);
        assert!(chain.is_empty(), "{:?}", chain);
        // the chain is bounded and does not loop
        let a = home.join("a");
        let b = home.join("b");
        std::fs::write(&a, format!("[include]\n\tpath = {}\n", b.display())).unwrap();
        std::fs::write(&b, format!("[include]\n\tpath = {}\n", a.display())).unwrap();
        let chain = config_include_chain(&[a], &[], &[]);
        assert!(chain.len() <= 16, "{:?}", chain);
    }

    #[test]
    fn sandbox_roots_overlapping_the_credential_dir_are_spotted_both_ways() {
        // equals, root inside dir, dir inside root — all refusals; a
        // sibling is not (and /foo never matches /foobar).
        assert!(overlaps_dir(Path::new("/a/b"), Path::new("/a/b")));
        assert!(overlaps_dir(Path::new("/a/b/c"), Path::new("/a/b")));
        assert!(overlaps_dir(Path::new("/a"), Path::new("/a/b")));
        assert!(!overlaps_dir(Path::new("/a/bb"), Path::new("/a/b")));
        assert!(!overlaps_dir(Path::new("/a/b"), Path::new("/a/bb")));
    }

    #[cfg(unix)]
    #[test]
    fn read_small_file_judges_the_opened_file_not_the_path() {
        // The gate's reads must not follow a symlink, must not block on a
        // fifo (a racing renamer can swap the name between a check and
        // the open), and must read through the fd they judged.
        let tmp = tempfile::tempdir().unwrap();
        let regular = tmp.path().join("reg");
        std::fs::write(&regular, "hello").unwrap();
        assert_eq!(read_small_file(&regular).as_deref(), Some("hello"));

        // a symlink to a regular file is refused at the open
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&regular, &link).unwrap();
        assert_eq!(read_small_file(&link), None);

        // a fifo does not block: O_NONBLOCK opens it, fstat refuses it
        let fifo = tmp.path().join("fifo");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
        assert_eq!(rc, 0);
        let start = std::time::Instant::now();
        assert_eq!(read_small_file(&fifo), None);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "fifo read must not block"
        );

        // the 1 MB cap holds on the fd, not on a prior stat
        let big = tmp.path().join("big");
        std::fs::write(&big, vec![b'x'; 1024 * 1024 + 1]).unwrap();
        assert_eq!(read_small_file(&big), None);
    }

    #[test]
    fn symlink_hop_refused_for_user_owned_links() {
        // The rule refuses a hop unless root owns it (system layout) and
        // it sits outside every write root. A link this test creates is
        // owned by the effective user, so its expectation depends on who
        // the runner is: a non-root runner's links are refused wherever
        // they sit; a root runner's are root-owned and followed outside
        // write roots — but still refused inside one, which is the case
        // that matters either way (Landlock confines even root to the
        // write roots, so a root-planted link lives there).
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let other = tmp.path().join("other");
        std::fs::create_dir(&work).unwrap();
        std::fs::create_dir(&other).unwrap();
        // the swap: a link inside the workspace pointing out — refused
        // whatever the runner's uid
        let link = work.join("target");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        let hop = agent_symlink_hop(&link.join("deep").join("file"), std::slice::from_ref(&work));
        assert_eq!(hop.as_deref(), Some(link.as_path()));
        // a link outside every write root: refused for a normal runner
        // (it could be the user's own planting), followed for root (root
        // owns the platform's own layout links, e.g. /var on macOS, and
        // every other fixture path traverses those)
        let out_link = tmp.path().join("elsewhere");
        std::os::unix::fs::symlink(&other, &out_link).unwrap();
        let hop = agent_symlink_hop(&out_link.join("deep"), std::slice::from_ref(&work));
        // SAFETY: geteuid takes no arguments and cannot fail.
        let running_as_root = unsafe { libc::geteuid() == 0 };
        if running_as_root {
            assert_eq!(hop, None, "root-owned hop outside write roots is followed");
        } else {
            assert_eq!(hop.as_deref(), Some(out_link.as_path()));
        }
        // no symlink hop anywhere: followed
        assert_eq!(
            agent_symlink_hop(&work.join("deep").join("file"), std::slice::from_ref(&work)),
            None
        );
    }
}

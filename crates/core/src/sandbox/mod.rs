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
    /// Individual files granted read-write access (`/dev/null`).
    pub read_write_files: Vec<PathBuf>,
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

    SandboxPlan {
        working_dir: working_dir.to_path_buf(),
        write_roots,
        read_roots,
        list_only_roots,
        read_files,
        read_write_files: vec![PathBuf::from("/dev/null")],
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

/// Validate the plan's root overlap with `$HOME` and the working directory
/// choice. A root that *is* `$HOME` or one of its ancestors would grant the
/// home directory wholesale and defeats the allowlist, so that is refused
/// outright. Runs in the parent, before any child exists.
fn validate_plan(plan: &SandboxPlan) -> Result<(), String> {
    let home = plan
        .child_env
        .iter()
        .find(|(k, _)| k == OsStr::new("HOME"))
        .map(|(_, v)| PathBuf::from(v));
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
        let roots = plan
            .write_roots
            .iter()
            .chain(plan.read_roots.iter())
            .chain(plan.list_only_roots.iter())
            .chain(plan.read_files.iter())
            .chain(plan.read_write_files.iter());
        for r in roots {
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
        }
    }
    Ok(())
}

/// Attach platform enforcement for `plan` to `cmd` (called before spawn) and
/// report what is active. Failure is fail-closed: the caller must not spawn.
#[cfg(unix)]
pub fn prepare_spawn(
    cmd: &mut std::process::Command,
    plan: SandboxPlan,
) -> Result<SandboxStatus, String> {
    validate_plan(&plan)?;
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
    _plan: SandboxPlan,
) -> Result<SandboxStatus, String> {
    validate_plan(&_plan)?;
    Ok(SandboxStatus::PendingPlatform)
}

/// A `git` invocation for harness use: hardened against a poisoned
/// repository configuration (a sandboxed command can write `.git/config`,
/// where `core.fsmonitor` or a filter driver would otherwise execute outside
/// the sandbox) and run with a clean environment. For simple read-only
/// queries only; identity-sensitive commands get `GIT_AUTHOR_*` /
/// `GIT_COMMITTER_*` passed explicitly instead of reading user config.
#[cfg(unix)]
pub fn harness_git(dir: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args([
        "-c",
        "core.fsmonitor=",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "protocol.ext.allow=never",
    ]);
    cmd.current_dir(dir).env_clear();
    for key in ["PATH", "HOME", "LANG", "LC_ALL"] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    cmd
}

/// The git identity (user.name / user.email) for a directory, read through
/// hardened git. Used to pass `GIT_AUTHOR_*`/`GIT_COMMITTER_*` into
/// sandboxed children, whose config files are not readable.
#[cfg(unix)]
pub async fn git_identity(dir: &Path) -> Option<(String, String)> {
    let output = harness_git(dir)
        .args(["config", "--list"])
        .output()
        .await
        .ok()?;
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
        // /dev is list-only; /proc visibility is decided separately.
        assert!(plan.list_only_roots.contains(&PathBuf::from("/dev")));
        assert!(!plan.read_roots.contains(&PathBuf::from("/dev")));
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

    #[test]
    fn validate_rejects_home_and_ancestor_roots() {
        let mut plan = build_plan(
            Path::new("/work"),
            &env(&[("HOME", "/home/u")]),
            NetworkPolicy::Denied,
        );
        assert!(validate_plan(&plan).is_ok());
        // $HOME itself as a root
        plan.write_roots.push(PathBuf::from("/home/u"));
        assert!(validate_plan(&plan).is_err());
        // an ancestor of $HOME as a root
        let mut plan = build_plan(
            Path::new("/work"),
            &env(&[("HOME", "/home/u")]),
            NetworkPolicy::Denied,
        );
        plan.read_roots.push(PathBuf::from("/home"));
        assert!(validate_plan(&plan).is_err());
        // system roots are exempt even if they contain HOME
        let mut plan = build_plan(
            Path::new("/work"),
            &env(&[("HOME", "/usr/local/u")]),
            NetworkPolicy::Denied,
        );
        assert!(validate_plan(&plan).is_ok());
    }

    #[test]
    fn validate_rejects_home_working_dir() {
        let mut plan = build_plan(
            Path::new("/home/u"),
            &env(&[("HOME", "/home/u")]),
            NetworkPolicy::Denied,
        );
        assert!(validate_plan(&plan).is_err());
        plan = build_plan(
            Path::new("/home"),
            &env(&[("HOME", "/home/u")]),
            NetworkPolicy::Denied,
        );
        assert!(validate_plan(&plan).is_err());
        plan = build_plan(Path::new("/"), &env(&[]), NetworkPolicy::Denied);
        assert!(validate_plan(&plan).is_err());
    }
}

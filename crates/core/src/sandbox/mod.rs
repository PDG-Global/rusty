// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

//! OS-level sandboxing for child processes (design: `docs/design/os-sandboxing.md`).
//!
//! The sandbox wraps the bash tool's `bash -c` spawn: a pure [`build_plan`]
//! computes the allowed file-system roots and the child environment from the
//! working directory and the host environment, and a platform module enforces
//! the plan before `execve` (Landlock + seccomp-bpf on Linux, later Seatbelt
//! on macOS). Sandbox setup failure is fail-closed: the command does not run.
//!
//! Everything here is deny-by-allowlist: `read_roots`/`read_files` are the
//! only readable locations, `write_roots`/`read_write_files` the only
//! writable ones, and `child_env` is the entire child environment.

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
/// sandboxed shell's own pid tree (`/proc/<pid>`); it protects other
/// processes' entries (notably `/proc/<pid>/environ`, where a same-user
/// harness process keeps environment-configured credentials). Commands the
/// shell spawns have their own pids and are covered only by the fixed file
/// list, so tooling that reads its own `/proc/self` degrades.
///
/// `WholeTree` grants read access to all of `/proc`, which is what common
/// tooling expects (every spawned command sees its own `/proc/self`), but
/// also lets a command read same-user processes' environ/maps. Prefer
/// storing credentials in the keyring rather than environment variables.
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
    /// Read-only roots (system roots, toolchain homes).
    pub read_roots: Vec<PathBuf>,
    /// Individual files granted read access.
    pub read_files: Vec<PathBuf>,
    /// Individual files granted read-write access (`/dev/null`).
    pub read_write_files: Vec<PathBuf>,
    pub proc_visibility: ProcVisibility,
    pub network: NetworkPolicy,
    /// The child environment: allowlisted names only, secrets dropped.
    pub child_env: Vec<(OsString, OsString)>,
}

/// Build the plan from a working directory and the host environment.
///
/// Pure: no file-system or process-environment access happens inside, so the
/// rule set is unit-testable on any platform.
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
    // them). `/dev` is listed for directory reads only; device nodes are
    // granted per-file below so raw devices stay unreachable.
    let mut read_roots: Vec<PathBuf> = [
        "/usr", "/lib", "/lib32", "/lib64", "/bin", "/sbin", "/etc", "/sys", "/dev",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();

    // Toolchain homes, read-only, caches included: a writable registry or
    // toolchain directory is a persistence primitive (extracted crate
    // sources run build scripts on the next unsandboxed build).
    let cargo_home = get_path("CARGO_HOME").or_else(|| home.as_ref().map(|h| h.join(".cargo")));
    let rustup_home = get_path("RUSTUP_HOME").or_else(|| home.as_ref().map(|h| h.join(".rustup")));
    read_roots.extend(cargo_home);
    read_roots.extend(rustup_home);

    // Git's user configuration is tool configuration, not a credential
    // store; without it every `git commit` fails to find its identity. Kept
    // read-only and minimal: everything else under $HOME is denied.
    if let Some(h) = &home {
        read_roots.push(h.join(".config").join("git"));
    }

    // Fixed system-information files (the alternative to a whole-tree
    // /proc rule). /proc/self itself is granted at apply time on Linux.
    let read_files: Vec<PathBuf> = [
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
    let mut read_files = read_files;
    if let Some(h) = &home {
        read_files.push(h.join(".gitconfig"));
    }

    SandboxPlan {
        working_dir: working_dir.to_path_buf(),
        write_roots,
        read_roots,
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

/// Attach platform enforcement for `plan` to `cmd` (called before spawn) and
/// report what is active. Failure is fail-closed: the caller must not spawn.
#[cfg(unix)]
pub fn prepare_spawn(
    cmd: &mut std::process::Command,
    plan: SandboxPlan,
) -> Result<SandboxStatus, String> {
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
    Ok(SandboxStatus::PendingPlatform)
}

/// Best-effort: hide this process's environment from other same-user
/// processes reading `/proc/self/environ`. Only meaningful on Linux; a
/// no-op (or failure) elsewhere. Called before spawning sandboxed children
/// so a command cannot harvest the harness's own environment.
pub fn protect_process_environ() {
    #[cfg(target_os = "linux")]
    linux::protect_process_environ();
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
        assert!(!plan.write_roots.contains(&PathBuf::from("/ch")));
        assert!(plan.read_roots.contains(&PathBuf::from("/ch")));
        assert!(plan.read_roots.contains(&PathBuf::from("/rh")));
        // $HOME itself is not a root; only the named subpaths are.
        assert!(!plan.read_roots.contains(&PathBuf::from("/home/u")));
        assert!(plan
            .read_roots
            .contains(&PathBuf::from("/home/u/.config/git")));
        assert!(plan
            .read_files
            .contains(&PathBuf::from("/home/u/.gitconfig")));
        assert_eq!(plan.network, NetworkPolicy::Denied);
    }

    #[test]
    fn plan_default_toolchain_homes_and_tmpdir() {
        let e = env(&[("HOME", "/home/u")]);
        let plan = build_plan(Path::new("/work"), &e, NetworkPolicy::Allowed);
        assert!(plan.read_roots.contains(&PathBuf::from("/home/u/.cargo")));
        assert!(plan.read_roots.contains(&PathBuf::from("/home/u/.rustup")));
        assert!(plan.write_roots.contains(&PathBuf::from("/tmp")));
        assert_eq!(plan.network, NetworkPolicy::Allowed);
    }

    #[test]
    fn plan_no_home_still_works() {
        let e = env(&[]);
        let plan = build_plan(Path::new("/work"), &e, NetworkPolicy::Denied);
        assert!(plan.write_roots.contains(&PathBuf::from("/work")));
        assert!(!plan.read_files.iter().any(|p| p.ends_with(".gitconfig")));
    }
}

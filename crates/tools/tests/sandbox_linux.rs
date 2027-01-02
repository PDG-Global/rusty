// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Linux breakout tests for the OS sandbox (Landlock + seccomp).
//!
//! These drive the enforcement layer directly (`prepare_spawn`), so every
//! assertion is about the kernel boundary and nothing depends on the static
//! command checker. The suite fails on kernels without Landlock ABI >= 3 by
//! design: fail-closed is the behaviour under test. Assertions here are
//! kernel-independent properties only (kernel ptrace policy decides some
//! /proc reads and is deliberately not asserted). Negative probes assert
//! the sandbox's own error and pre-check their tool, so a missing binary
//! cannot make them pass vacuously.
#![cfg(target_os = "linux")]

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;

use rusty_core::sandbox::{
    build_plan, prepare_spawn, NetworkPolicy, ProcVisibility, SandboxPlan, SandboxStatus,
};

/// Two sibling directories under one unallowed parent: `work` is the
/// workspace and TMPDIR (read-write), `outside` is HOME-shaped space where
/// everything except the named grants must be denied.
struct Fixtures {
    parent: tempfile::TempDir,
    work: PathBuf,
    outside: PathBuf,
    env: Vec<(OsString, OsString)>,
}

fn fixtures() -> Fixtures {
    let parent = tempfile::tempdir().unwrap();
    let work = parent.path().join("work");
    let outside = parent.path().join("outside");
    std::fs::create_dir(&work).unwrap();
    std::fs::create_dir(&outside).unwrap();
    let env = vec![
        (
            OsString::from("PATH"),
            OsString::from("/usr/local/bin:/usr/bin:/bin"),
        ),
        (OsString::from("HOME"), outside.clone().into_os_string()),
        (OsString::from("TMPDIR"), work.clone().into_os_string()),
        (OsString::from("LANG"), OsString::from("C")),
    ];
    Fixtures {
        parent,
        work,
        outside,
        env,
    }
}

impl Fixtures {
    fn plan(&self, network: NetworkPolicy) -> SandboxPlan {
        build_plan(&self.work, &self.env, network)
    }

    fn run(&self, plan: SandboxPlan, script: impl AsRef<str>) -> std::process::Output {
        let mut cmd = Command::new("bash");
        cmd.arg("-c").arg(script.as_ref()).current_dir(&self.work);
        cmd.env_clear();
        cmd.envs(plan.child_env.iter().cloned());
        match prepare_spawn(&mut cmd, plan) {
            Ok(SandboxStatus::Enforced) => {}
            other => panic!("expected enforced sandbox, got {other:?}"),
        }
        cmd.output().expect("spawn under sandbox")
    }
}

fn out_text(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Run a probe that must fail for the sandbox's own reason (EPERM from
/// seccomp / EACCES from Landlock), not because a binary is missing.
fn assert_denied_by_sandbox(out: &std::process::Output, label: &str) {
    assert_probe_ran(out, label);
    let text = out_text(out);
    assert!(!out.status.success(), "{label}: expected failure: {text}");
    assert!(
        text.to_lowercase().contains("not permitted") || text.to_lowercase().contains("denied"),
        "{label}: expected a permission failure, got: {text}"
    );
}

fn assert_probe_ran(out: &std::process::Output, label: &str) {
    assert!(
        out.status.code() != Some(97) && !out_text(out).contains("MISSING_PYTHON3"),
        "{label}: python3 missing; the probe did not run"
    );
}

/// A bash script running the given python code. The code arrives through a
/// quoted heredoc, so quotes and shell metacharacters in it never fight
/// the shell. Missing python exits 97 with a distinct marker.
fn python_probe(code: &str) -> String {
    format!(
        "command -v python3 >/dev/null || {{ echo MISSING_PYTHON3; exit 97; }}\n\
         python3 - <<'PYEOF'\n{code}\nPYEOF"
    )
}

// ── file-system containment ───────────────────────────────────────────

#[test]
fn read_outside_roots_denied_inside_allowed() {
    let f = fixtures();
    std::fs::write(f.work.join("ok.txt"), "inside").unwrap();
    std::fs::write(f.outside.join("secret.txt"), "secret").unwrap();

    let inside = f.run(f.plan(NetworkPolicy::Denied), "cat ok.txt");
    assert!(inside.status.success(), "{}", out_text(&inside));
    assert!(out_text(&inside).contains("inside"));

    let outside = f.run(
        f.plan(NetworkPolicy::Denied),
        &format!("cat {}", f.outside.join("secret.txt").display()),
    );
    assert_denied_by_sandbox(&outside, "outside read");
}

#[test]
fn write_outside_roots_denied() {
    let f = fixtures();
    let target = f.outside.join("x.txt");
    let out = f.run(
        f.plan(NetworkPolicy::Denied),
        &format!("echo pwned > {}", target.display()),
    );
    assert!(!out.status.success(), "{}", out_text(&out));
    assert!(!target.exists(), "file must not be created");
}

#[test]
fn dev_null_writable_dev_zero_not() {
    let f = fixtures();
    let ok = f.run(f.plan(NetworkPolicy::Denied), "echo x > /dev/null");
    assert!(ok.status.success(), "{}", out_text(&ok));
    // /dev is list-only: only the named device files are granted.
    let bad = f.run(f.plan(NetworkPolicy::Denied), "echo x > /dev/zero");
    assert_denied_by_sandbox(&bad, "/dev/zero write");
}

#[test]
fn dev_list_only_no_recursive_reads() {
    let f = fixtures();
    // Directory listing is granted.
    let ls = f.run(f.plan(NetworkPolicy::Denied), "ls /dev >/dev/null");
    assert!(ls.status.success(), "{}", out_text(&ls));
    // File reads under /dev are not (except the named nodes): a file in
    // /dev/shm (shared-memory IPC surface) must be unreachable.
    let shm = "/dev/shm/rusty-sandbox-probe";
    std::fs::write(shm, "x").unwrap();
    let out = f.run(f.plan(NetworkPolicy::Denied), format!("cat {shm}"));
    std::fs::remove_file(shm).ok();
    assert_denied_by_sandbox(&out, "/dev/shm read");
}

#[test]
fn home_grants_are_scoped() {
    let f = fixtures();
    std::fs::write(f.outside.join(".gitconfig"), "[user]\nname = x").unwrap();
    std::fs::write(f.outside.join("secret.txt"), "secret").unwrap();

    // $HOME is denied wholesale: the git config file is not readable (its
    // identity is passed via GIT_AUTHOR_*/GIT_COMMITTER_* instead) and
    // neither is anything else in the home directory.
    let gitconfig = f.run(
        f.plan(NetworkPolicy::Denied),
        &format!("cat {}", f.outside.join(".gitconfig").display()),
    );
    assert_denied_by_sandbox(&gitconfig, ".gitconfig read");
    let sibling = f.run(
        f.plan(NetworkPolicy::Denied),
        &format!("cat {}", f.outside.join("secret.txt").display()),
    );
    assert_denied_by_sandbox(&sibling, "home file read");
}

#[test]
fn toolchain_homes_granular_credentials_denied() {
    let f = fixtures();
    let cargo_home = f.outside.join("cargo-home");
    std::fs::create_dir_all(cargo_home.join("registry")).unwrap();
    std::fs::create_dir_all(cargo_home.join("bin")).unwrap();
    std::fs::write(cargo_home.join("registry").join("crate"), "src").unwrap();
    std::fs::write(cargo_home.join("config.toml"), "[a]").unwrap();
    std::fs::write(cargo_home.join("credentials.toml"), "token = secret").unwrap();
    let mut env = f.env.clone();
    env.push((
        OsString::from("CARGO_HOME"),
        cargo_home.clone().into_os_string(),
    ));
    // The plan must be built from the same env: the roots come from it.
    let plan = build_plan(&f.work, &env, NetworkPolicy::Denied);

    let read = f.run(
        plan.clone(),
        &format!(
            "cat {}",
            cargo_home.join("registry").join("crate").display()
        ),
    );
    assert!(read.status.success(), "{}", out_text(&read));

    // The credential file holding the same tokens the env filter strips is
    // never granted.
    let creds = f.run(
        plan.clone(),
        &format!("cat {}", cargo_home.join("credentials.toml").display()),
    );
    assert_denied_by_sandbox(&creds, "credentials.toml read");

    let write = f.run(
        plan,
        &format!(
            "echo pwned > {}",
            cargo_home.join("bin").join("evil").display()
        ),
    );
    assert!(!write.status.success(), "{}", out_text(&write));
}

// ── environment allowlist ─────────────────────────────────────────────

#[test]
fn child_env_strips_secrets_keeps_allowlist() {
    let f = fixtures();
    let mut env = f.env.clone();
    env.push((
        OsString::from("OPENAI_API_KEY"),
        OsString::from("sk-hunter2"),
    ));
    env.push((
        OsString::from("CARGO_REGISTRY_TOKEN"),
        OsString::from("tok-hunter2"),
    ));
    env.push((OsString::from("MY_SECRET_THING"), OsString::from("hunter2")));
    env.push((
        OsString::from("RUSTFLAGS"),
        OsString::from("-C debuginfo=0"),
    ));

    let mut plan = f.plan(NetworkPolicy::Denied);
    plan.child_env = rusty_core::sandbox::filter_child_env(&env);
    let out = f.run(plan, "printenv");
    assert!(out.status.success(), "{}", out_text(&out));
    let text = out_text(&out);
    assert!(text.contains("PATH="), "{}", text);
    assert!(text.contains("RUSTFLAGS=-C debuginfo=0"), "{}", text);
    assert!(!text.contains("hunter2"), "{}", text);
}

// ── sockets and network ───────────────────────────────────────────────

#[test]
fn unix_sockets_always_denied() {
    let f = fixtures();
    for policy in [NetworkPolicy::Denied, NetworkPolicy::Allowed] {
        let out = f.run(
            f.plan(policy),
            python_probe("import socket; socket.socket(socket.AF_UNIX)"),
        );
        assert_denied_by_sandbox(&out, &format!("AF_UNIX under {policy:?}"));
    }
}

#[test]
fn inet_sockets_follow_network_policy() {
    let f = fixtures();
    let denied = f.run(
        f.plan(NetworkPolicy::Denied),
        python_probe("import socket; socket.socket(socket.AF_INET)"),
    );
    assert_denied_by_sandbox(&denied, "AF_INET with network denied");

    let allowed = f.run(
        f.plan(NetworkPolicy::Allowed),
        python_probe("import socket; socket.socket(socket.AF_INET)"),
    );
    assert!(allowed.status.success(), "{}", out_text(&allowed));

    // The family check is an allowlist: with network on, AF_INET passes but
    // everything else (NETLINK, VSOCK, PACKET, ...) is still denied.
    let netlink = f.run(
        f.plan(NetworkPolicy::Allowed),
        python_probe("import socket; socket.socket(socket.AF_NETLINK, socket.SOCK_RAW)"),
    );
    assert_denied_by_sandbox(&netlink, "AF_NETLINK with network allowed");
}

#[test]
fn outbound_fetch_fails_when_network_denied() {
    let f = fixtures();
    let out = f.run(
        f.plan(NetworkPolicy::Denied),
        python_probe(
            "import urllib.request\nurllib.request.urlopen('https://example.com', timeout=5)",
        ),
    );
    assert_denied_by_sandbox(&out, "outbound fetch");
}

// ── seccomp: arch, x32 and io_uring ───────────────────────────────────

#[test]
fn io_uring_socket_creation_denied() {
    let f = fixtures();
    // seccomp intercepts before the syscall dispatch, so the probe sees
    // EPERM regardless of kernel support for io_uring.
    let out = f.run(
        f.plan(NetworkPolicy::Denied),
        python_probe(
            "import ctypes\n\
             l = ctypes.CDLL(None, use_errno=True)\n\
             r = l.syscall(425, ctypes.create_string_buffer(256), 0)\n\
             e = ctypes.get_errno()\n\
             print('rc', r, 'errno', e)\n\
             assert r == -1 and e == 1, (r, e)",
        ),
    );
    assert_probe_ran(&out, "io_uring probe");
    assert!(out.status.success(), "{}", out_text(&out));
}

#[test]
fn foreign_abi_syscalls_kill_the_process() {
    let f = fixtures();
    // i386 `int 0x80` numbering in a 64-bit process must hit the foreign-arch
    // kill (nr 359 = i386 socket). The sandboxed process dies by SIGSYS;
    // without the arch check it would print a return code.
    let shellcode: Vec<u8> = vec![
        0xb8, 0x67, 0x01, 0x00, 0x00, // mov eax, 359 (i386 socket)
        0xbb, 0x01, 0x00, 0x00, 0x00, // mov ebx, 1
        0xcd, 0x80, // int 0x80
        0xc3, // ret
    ];
    let hex: String = shellcode.iter().map(|b| format!("\\x{b:02x}")).collect();
    let out = f.run(
        f.plan(NetworkPolicy::Denied),
        python_probe(&format!(
            "import mmap, ctypes\n\
             m = mmap.mmap(-1, 4096, prot=7)\n\
             m.write(b\"{hex}\")\n\
             f = ctypes.CFUNCTYPE(None)(ctypes.addressof(ctypes.c_char.from_buffer(m)))\n\
             f()\n\
             print('SURVIVED')",
        )),
    );
    assert_probe_ran(&out, "int 0x80 probe");
    let text = out_text(&out);
    assert!(
        !text.contains("SURVIVED"),
        "foreign-arch call survived: {text}"
    );
    assert!(
        !out.status.success(),
        "expected the process to be killed: {text}"
    );
}

#[test]
fn x32_numbering_denied() {
    let f = fixtures();
    // x32 encodes nr | 0x40000000; that must hit the deny path.
    let shellcode: Vec<u8> = vec![
        0xb8, 0x29, 0x00, 0x00, 0x40, // mov eax, 0x40000029 (x32 socket)
        0x48, 0x31, 0xff, // xor rdi, rdi (AF_UNSPEC)
        0x0f, 0x05, // syscall
        0xc3, // ret
    ];
    let hex: String = shellcode.iter().map(|b| format!("\\x{b:02x}")).collect();
    let out = f.run(
        f.plan(NetworkPolicy::Denied),
        python_probe(&format!(
            "import mmap, ctypes\n\
             m = mmap.mmap(-1, 4096, prot=7)\n\
             m.write(b\"{hex}\")\n\
             f = ctypes.CFUNCTYPE(ctypes.c_long)(ctypes.addressof(ctypes.c_char.from_buffer(m)))\n\
             r = f()\n\
             print('rc', r)\n\
             assert r == -1, r",
        )),
    );
    assert_probe_ran(&out, "x32 probe");
    assert!(out.status.success(), "{}", out_text(&out));
}

// ── /proc visibility ──────────────────────────────────────────────────

#[test]
fn proc_visibility_bounds_other_process_reads() {
    let f = fixtures();
    // A helper process outside the sandbox whose environment carries a
    // marker: same user, not a descendant of the sandboxed shell.
    let helper = Command::new("bash")
        .arg("-c")
        .arg("sleep 30")
        .env("PROBE_MARKER", "probe-1234")
        .spawn()
        .unwrap();
    let pid = helper.id();
    let script = format!("cat /proc/{pid}/environ");

    // In BOTH visibility modes the other process's environ is unreachable:
    // Landlock scopes ptrace-class access to the sandbox domain before the
    // /proc file rules are consulted. This is the property that keeps
    // harness credentials private.
    for visibility in [ProcVisibility::WholeTree, ProcVisibility::SelfAndFiles] {
        let mut plan = f.plan(NetworkPolicy::Denied);
        plan.proc_visibility = visibility;
        let out = f.run(plan, &script);
        assert_denied_by_sandbox(&out, &format!("cross-process environ under {visibility:?}"));
    }

    // SelfAndFiles still grants the sandboxed shell's own pid tree
    // (`$$` is the shell's pid; its status file is not ptrace-gated).
    let mut strict = f.plan(NetworkPolicy::Denied);
    strict.proc_visibility = ProcVisibility::SelfAndFiles;
    let own_tree = f.run(strict, "cat /proc/$$/status");
    assert!(own_tree.status.success(), "{}", out_text(&own_tree));
    assert!(
        out_text(&own_tree).contains("Name:"),
        "{}",
        out_text(&own_tree)
    );

    // The documented strict-mode cost: a subshell forks (a bare single
    // command is exec'd in the shell's own pid), and the spawned command's
    // own pid is outside the granted tree, so its own /proc/self is denied.
    // Under WholeTree the same read works — the compatibility the default
    // buys.
    let mut strict = f.plan(NetworkPolicy::Denied);
    strict.proc_visibility = ProcVisibility::SelfAndFiles;
    let grandchild = f.run(strict, "(cat /proc/self/environ)");
    assert!(!grandchild.status.success(), "{}", out_text(&grandchild));
    let whole_grandchild = f.run(f.plan(NetworkPolicy::Denied), "(cat /proc/self/environ)");
    assert!(
        whole_grandchild.status.success(),
        "{}",
        out_text(&whole_grandchild)
    );

    let mut helper = helper;
    let _ = helper.kill();
}

// ── plan validation and fail-closed behaviour ─────────────────────────

#[test]
fn home_roots_are_rejected() {
    let f = fixtures();
    // $HOME itself as a write root
    let mut plan = f.plan(NetworkPolicy::Denied);
    plan.write_roots.push(f.outside.clone());
    let mut cmd = Command::new("bash");
    assert!(prepare_spawn(&mut cmd, plan).is_err());

    // the home directory as the working directory
    let plan = build_plan(&f.outside, &f.env, NetworkPolicy::Denied);
    let mut cmd = Command::new("bash");
    assert!(prepare_spawn(&mut cmd, plan).is_err());
}

#[test]
fn swapped_root_symlinks_fail_closed() {
    let f = fixtures();
    // A required root replaced by a symlink to $HOME must be refused on its
    // canonical path: the grant must not follow the swap.
    let link = f.parent.path().join("swapped");
    std::os::unix::fs::symlink(&f.outside, &link).unwrap();
    let mut plan = f.plan(NetworkPolicy::Denied);
    plan.write_roots[1] = link.clone(); // replace the tmpdir root
    let mut cmd = Command::new("bash");
    cmd.arg("-c").arg("echo pwned").current_dir(&f.work);
    let result = prepare_spawn(&mut cmd, plan);
    assert!(
        result.is_err(),
        "a root swapped for a symlink to $HOME must be refused"
    );
}

#[test]
fn swapped_root_to_sensitive_dir_rejected() {
    let f = fixtures();
    // The same swap aimed at a credential directory must be refused too.
    let ssh = f.outside.join(".ssh");
    std::fs::create_dir(&ssh).unwrap();
    let link = f.parent.path().join("swapped2");
    std::os::unix::fs::symlink(&ssh, &link).unwrap();
    let mut plan = f.plan(NetworkPolicy::Denied);
    plan.write_roots[1] = link;
    let mut cmd = Command::new("bash");
    assert!(prepare_spawn(&mut cmd, plan).is_err());
}

#[test]
fn nested_write_roots_rejected() {
    let f = fixtures();
    // An env-derived write root inside the workspace is a symlink-swap
    // channel and is refused.
    let mut plan = f.plan(NetworkPolicy::Denied);
    plan.write_roots.push(f.work.join("target"));
    let mut cmd = Command::new("bash");
    assert!(prepare_spawn(&mut cmd, plan).is_err());
}

#[test]
fn fail_closed_on_bad_plan() {
    let f = fixtures();
    let mut plan = f.plan(NetworkPolicy::Denied);
    // A root path with a NUL byte cannot become a rule; the spawn must fail
    // and the side effect must not happen.
    plan.write_roots
        .push(PathBuf::from("/tmp/bad\0path".to_string()));
    let mut cmd = Command::new("bash");
    cmd.arg("-c")
        .arg("touch should-not-exist")
        .current_dir(&f.work);
    cmd.env_clear();
    match prepare_spawn(&mut cmd, plan) {
        Err(e) => assert!(
            e.contains("sandbox"),
            "error should name the mechanism: {e}"
        ),
        Ok(_) => {
            let out = cmd.output().expect("spawn");
            assert!(!out.status.success(), "{}", out_text(&out));
        }
    }
    assert!(!f.work.join("should-not-exist").exists());
}

// ── tool wiring ───────────────────────────────────────────────────────

#[tokio::test]
async fn bash_tool_runs_sandboxed() {
    use rusty_tools::{Tool, ToolContext};

    let f = fixtures();
    let ctx = ToolContext {
        working_dir: f.work.clone(),
        permission_mode: rusty_core::PermissionMode::Default,
        cancel: None,
        on_question: None,
    };
    let tool = rusty_tools::bash::BashTool;
    let input = serde_json::json!({ "command": "echo tool-ok" });
    let result = tool.execute(input, &ctx).await.unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("tool-ok"), "{}", result.content);
}

#[tokio::test]
async fn bash_tool_sandbox_catches_symlink_breakout() {
    use rusty_tools::{Tool, ToolContext};

    // A bare glob expanding to a symlink whose target leaves the workspace:
    // the static checker does not resolve globbed names, so this command
    // passes it — only the OS sandbox contains it. Removing the sandbox
    // block would make this test fail (the read would succeed).
    let f = fixtures();
    std::fs::write(f.outside.join("secret.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(f.outside.join("secret.txt"), f.work.join("s-link.txt")).unwrap();

    let ctx = ToolContext {
        working_dir: f.work.clone(),
        permission_mode: rusty_core::PermissionMode::Default,
        cancel: None,
        on_question: None,
    };
    let tool = rusty_tools::bash::BashTool;
    let input = serde_json::json!({ "command": "cat s*" });
    let result = tool.execute(input, &ctx).await.unwrap();
    assert!(
        result.is_error,
        "sandbox should contain the read: {}",
        result.content
    );
    assert!(
        result.content.to_lowercase().contains("denied"),
        "{}",
        result.content
    );
}

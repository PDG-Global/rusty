// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Linux breakout tests for the OS sandbox (Landlock + seccomp).
//!
//! These drive the enforcement layer directly (`prepare_spawn`), so every
//! assertion is about the kernel boundary and nothing depends on the
//! static command checker. The suite fails on kernels without Landlock
//! ABI >= 3 by design: fail-closed is the behaviour under test.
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
    _parent: tempfile::TempDir,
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
        _parent: parent,
        work,
        outside,
        env,
    }
}

impl Fixtures {
    fn plan(&self, network: NetworkPolicy) -> SandboxPlan {
        build_plan(&self.work, &self.env, network)
    }

    fn run(&self, plan: SandboxPlan, script: &str) -> std::process::Output {
        let mut cmd = Command::new("bash");
        cmd.arg("-c").arg(script).current_dir(&self.work);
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
    assert!(!outside.status.success(), "{}", out_text(&outside));
    assert!(
        out_text(&outside).to_lowercase().contains("denied"),
        "{}",
        out_text(&outside)
    );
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
    // /dev is not granted wholesale: only the named device files are.
    let bad = f.run(f.plan(NetworkPolicy::Denied), "echo x > /dev/zero");
    assert!(!bad.status.success(), "{}", out_text(&bad));
}

#[test]
fn home_denied_but_gitconfig_granted() {
    let f = fixtures();
    std::fs::write(f.outside.join(".gitconfig"), "[user]\nname = x").unwrap();
    std::fs::write(f.outside.join("secret.txt"), "secret").unwrap();

    let gitconfig = f.run(
        f.plan(NetworkPolicy::Denied),
        &format!("cat {}", f.outside.join(".gitconfig").display()),
    );
    assert!(gitconfig.status.success(), "{}", out_text(&gitconfig));

    let sibling = f.run(
        f.plan(NetworkPolicy::Denied),
        &format!("cat {}", f.outside.join("secret.txt").display()),
    );
    assert!(!sibling.status.success(), "{}", out_text(&sibling));
}

#[test]
fn toolchain_home_caches_read_only() {
    let f = fixtures();
    let cargo_home = f.outside.join("cargo-home");
    std::fs::create_dir_all(cargo_home.join("registry")).unwrap();
    std::fs::create_dir_all(cargo_home.join("bin")).unwrap();
    std::fs::write(cargo_home.join("registry").join("crate"), "src").unwrap();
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
            "python3 -c 'import socket; socket.socket(socket.AF_UNIX)'",
        );
        assert!(!out.status.success(), "{policy:?}: {}", out_text(&out));
    }
}

#[test]
fn inet_sockets_follow_network_policy() {
    let f = fixtures();
    let denied = f.run(
        f.plan(NetworkPolicy::Denied),
        "python3 -c 'import socket; socket.socket(socket.AF_INET)'",
    );
    assert!(!denied.status.success(), "{}", out_text(&denied));

    let allowed = f.run(
        f.plan(NetworkPolicy::Allowed),
        "python3 -c 'import socket; socket.socket(socket.AF_INET)'",
    );
    assert!(allowed.status.success(), "{}", out_text(&allowed));
}

#[test]
fn outbound_fetch_fails_when_network_denied() {
    let f = fixtures();
    let out = f.run(
        f.plan(NetworkPolicy::Denied),
        "curl -sS --max-time 5 https://example.com",
    );
    assert!(!out.status.success(), "{}", out_text(&out));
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

    // SelfAndFiles: the other process's environ is unreachable at the
    // Landlock layer, whatever the kernel's ptrace policy would allow.
    let mut strict = f.plan(NetworkPolicy::Denied);
    strict.proc_visibility = ProcVisibility::SelfAndFiles;
    let hidden = f.run(strict, &script);
    assert!(!hidden.status.success(), "{}", out_text(&hidden));

    // ... while the sandboxed shell's own pid tree stays readable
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
    // command is exec'd in the shell's own pid), and the spawned
    // command's own pid is outside the granted tree, so its own
    // /proc/self is denied. Under WholeTree the same read works — that is
    // the compatibility the default buys.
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

    // WholeTree: whether another same-user process's environ is readable
    // is the kernel's ptrace policy (Yama-family restrictions deny it for
    // non-ancestors — observed on the CI runner; permissive kernels allow
    // it, which is the documented WholeTree gap). That read is therefore
    // deliberately not asserted here.

    let mut helper = helper;
    let _ = helper.kill();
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

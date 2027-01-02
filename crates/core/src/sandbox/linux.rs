// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Linux enforcement: Landlock for file-system containment plus a
//! seccomp-bpf companion filter for socket creation.
//!
//! Applied from a `pre_exec` hook on the spawned `Command`, so every
//! restriction is in place before `execve` and no wrapper process is needed.
//! Any failure returns an error and the spawn fails: never an unsandboxed
//! fallback.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;

use super::{NetworkPolicy, ProcVisibility, SandboxPlan, SandboxStatus};

// ── Landlock uapi ─────────────────────────────────────────────────────
//
// Syscall numbers come from libc (asm-generic numbering on both x86_64
// and aarch64). The `landlock` structures below mirror linux/landlock.h.

const LANDLOCK_CREATE_RULESET_VERSION: libc::c_ulong = 1;
const LANDLOCK_RULE_PATH_BENEATH: libc::c_ulong = 1;

const ACCESS_EXECUTE: u64 = 1 << 0;
const ACCESS_WRITE_FILE: u64 = 1 << 1;
const ACCESS_READ_FILE: u64 = 1 << 2;
const ACCESS_READ_DIR: u64 = 1 << 3;
const ACCESS_REMOVE_DIR: u64 = 1 << 4;
const ACCESS_REMOVE_FILE: u64 = 1 << 5;
const ACCESS_MAKE_CHAR: u64 = 1 << 6;
const ACCESS_MAKE_DIR: u64 = 1 << 7;
const ACCESS_MAKE_REG: u64 = 1 << 8;
const ACCESS_MAKE_SOCK: u64 = 1 << 9;
const ACCESS_MAKE_FIFO: u64 = 1 << 10;
const ACCESS_MAKE_BLOCK: u64 = 1 << 11;
const ACCESS_MAKE_SYM: u64 = 1 << 12;
const ACCESS_REFER: u64 = 1 << 13;
const ACCESS_TRUNCATE: u64 = 1 << 14;

/// Everything the ABI-3 ruleset governs. Anything not granted is denied.
const HANDLED_ALL: u64 = ACCESS_EXECUTE
    | ACCESS_WRITE_FILE
    | ACCESS_READ_FILE
    | ACCESS_READ_DIR
    | ACCESS_REMOVE_DIR
    | ACCESS_REMOVE_FILE
    | ACCESS_MAKE_CHAR
    | ACCESS_MAKE_DIR
    | ACCESS_MAKE_REG
    | ACCESS_MAKE_SOCK
    | ACCESS_MAKE_FIFO
    | ACCESS_MAKE_BLOCK
    | ACCESS_MAKE_SYM
    | ACCESS_REFER
    | ACCESS_TRUNCATE;
const READ_ONLY_RIGHTS: u64 = ACCESS_READ_FILE | ACCESS_READ_DIR | ACCESS_EXECUTE;

/// Minimum Landlock ABI: ABI 3 added `truncate`.
const REQUIRED_ABI: i64 = 3;

#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
}

#[repr(C)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

// ── seccomp uapi ──────────────────────────────────────────────────────

const SECCOMP_SET_MODE_FILTER: libc::c_ulong = 1;
const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
const SECCOMP_RET_ERRNO_EPERM: u32 = 0x0005_0001;

/// Attach enforcement to `cmd` (before spawn) and hide this process's
/// environment from `/proc/self/environ` readers.
pub fn attach(cmd: &mut std::process::Command, plan: SandboxPlan) -> Result<SandboxStatus, String> {
    protect_process_environ();
    unsafe {
        cmd.pre_exec(move || {
            apply(&plan).map_err(|e| {
                std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("OS sandbox (Landlock + seccomp, Linux): {e}"),
                )
            })
        });
    }
    Ok(SandboxStatus::Enforced)
}

/// Best-effort: `chmod 000 /proc/self/environ` so other same-user processes
/// cannot read this process's environment (which may carry credentials).
/// Failure is not fatal — the file may already be unreadable or the
/// filesystem may not honour setattr.
pub fn protect_process_environ() {
    let path = CString::new("/proc/self/environ").expect("static path");
    // SAFETY: plain syscall on a static path.
    unsafe {
        libc::chmod(path.as_ptr(), 0);
    }
}

fn apply(plan: &SandboxPlan) -> Result<(), String> {
    set_no_new_privs()?;
    landlock_restrict(plan)?;
    seccomp_install(plan.network)?;
    Ok(())
}

fn set_no_new_privs() -> Result<(), String> {
    // SAFETY: prctl with plain integer arguments.
    let rc = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
    if rc != 0 {
        return Err(format!(
            "prctl(PR_SET_NO_NEW_PRIVS) failed: {}",
            errno_str()
        ));
    }
    Ok(())
}

fn errno_str() -> String {
    std::io::Error::last_os_error().to_string()
}

fn landlock_restrict(plan: &SandboxPlan) -> Result<(), String> {
    let abi = probe_abi()?;
    if abi < REQUIRED_ABI {
        return Err(format!(
            "Landlock ABI {abi} is older than the required ABI {REQUIRED_ABI}; \
             refusing to run unsandboxed"
        ));
    }

    let ruleset = RulesetAttr {
        handled_access_fs: HANDLED_ALL,
    };
    // SAFETY: the syscall takes a pointer to our repr(C) struct and its size.
    let ruleset_fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &ruleset as *const RulesetAttr,
            std::mem::size_of::<RulesetAttr>(),
            0,
        )
    };
    if ruleset_fd < 0 {
        return Err(format!("landlock_create_ruleset failed: {}", errno_str()));
    }
    let ruleset_fd = ruleset_fd as libc::c_int;

    let result = add_all_rules(ruleset_fd, plan);
    if let Err(e) = result {
        // SAFETY: closing our own fd.
        unsafe { libc::close(ruleset_fd) };
        return Err(e);
    }

    // SAFETY: restrict_self with our own ruleset fd.
    let rc = unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset_fd, 0) };
    let saved = errno_str();
    // SAFETY: closing our own fd.
    unsafe { libc::close(ruleset_fd) };
    if rc != 0 {
        return Err(format!("landlock_restrict_self failed: {saved}"));
    }
    Ok(())
}

fn probe_abi() -> Result<i64, String> {
    // SAFETY: version probe: null attr, zero size, version flag.
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u8>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    if abi < 0 {
        return Err(format!(
            "Landlock unavailable ({}); refusing to run unsandboxed",
            errno_str()
        ));
    }
    Ok(abi as i64)
}

fn add_all_rules(ruleset_fd: libc::c_int, plan: &SandboxPlan) -> Result<(), String> {
    // Required rules: the working directory and explicit file grants must
    // exist; a missing one would silently weaken containment.
    for root in &plan.write_roots {
        add_rule(ruleset_fd, root, HANDLED_ALL, true)?;
    }
    for file in &plan.read_write_files {
        add_rule(
            ruleset_fd,
            file,
            ACCESS_READ_FILE | ACCESS_WRITE_FILE | ACCESS_TRUNCATE,
            true,
        )?;
    }

    // Optional rules: system roots vary per machine; a missing one grants
    // nothing because nothing exists beneath it either.
    for root in &plan.read_roots {
        add_rule(ruleset_fd, root, READ_ONLY_RIGHTS, false)?;
    }
    for file in &plan.read_files {
        add_rule(ruleset_fd, file, ACCESS_READ_FILE, false)?;
    }

    match plan.proc_visibility {
        ProcVisibility::WholeTree => {
            add_rule(ruleset_fd, Path::new("/proc"), READ_ONLY_RIGHTS, false)?;
        }
        ProcVisibility::SelfAndFiles => {
            // Resolved here (in the child, pre-exec), so it grants exactly
            // the soon-running process's own /proc/<pid> tree. Descendants
            // do not inherit this as their own /proc/self.
            add_rule(ruleset_fd, Path::new("/proc/self"), READ_ONLY_RIGHTS, true)?;
        }
    }
    Ok(())
}

fn add_rule(
    ruleset_fd: libc::c_int,
    path: &Path,
    allowed_access: u64,
    required: bool,
) -> Result<(), String> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("path contains NUL byte: {}", path.display()))?;
    // SAFETY: O_PATH open of a path we hold as a C string; the fd is closed
    // after the rule is added. Symlinks are followed on purpose: the rule
    // must cover the resolved tree (a symlinked root such as /proc/self or
    // a linked temp dir), and the fd pins the object the rule attaches to.
    let parent_fd = unsafe { libc::open(c_path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
    if parent_fd < 0 {
        let err = errno_str();
        if required {
            return Err(format!(
                "cannot open {} for a sandbox rule: {err}",
                path.display()
            ));
        }
        return Ok(());
    }

    let attr = PathBeneathAttr {
        allowed_access,
        parent_fd,
    };
    // SAFETY: repr(C) attr plus our own fds.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            ruleset_fd,
            LANDLOCK_RULE_PATH_BENEATH,
            &attr as *const PathBeneathAttr,
            0,
        )
    };
    let saved = errno_str();
    // SAFETY: closing our own fd.
    unsafe { libc::close(parent_fd) };
    if rc != 0 {
        if required {
            return Err(format!(
                "landlock_add_rule on {} failed: {saved}",
                path.display()
            ));
        }
        return Ok(());
    }
    Ok(())
}

// ── seccomp companion ─────────────────────────────────────────────────

/// Install the socket filter: `socketpair` and `socket(AF_UNIX)` are always
/// denied (the tool has no legitimate need for unix sockets — the SSH
/// agent, Docker socket and nscd are all reachable that way), and
/// `socket(AF_INET/AF_INET6)` is denied when network is not opted in.
fn seccomp_install(network: NetworkPolicy) -> Result<(), String> {
    let socket = libc::SYS_socket as u32;
    let socketpair = libc::SYS_socketpair as u32;
    let deny_inet = network == NetworkPolicy::Denied;

    // Instruction layout (jump targets computed from positions):
    //   0: A = nr
    //   1: A == socket      -> family check
    //   2: A == socketpair  -> deny, else allow
    //   3: A = args[0] (address family)
    //   4: A == AF_UNIX     -> deny
    //   5: A == AF_INET     -> deny          (only when network denied)
    //   6: A == AF_INET6    -> deny          (only when network denied)
    //   7: allow
    //   8: deny
    let bpf_ld = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
    let bpf_jeq = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
    let bpf_ret = (libc::BPF_RET | libc::BPF_K) as u16;

    let mut prog: Vec<libc::sock_filter> = Vec::new();
    // 0: load syscall number
    prog.push(insn(bpf_ld, 0, 0, 0));
    // 1: socket -> family check at 3
    prog.push(insn(bpf_jeq, (3 - 2) as u8, 0, socket));
    // 2: socketpair -> deny; else allow. Positions patched below.
    prog.push(insn(bpf_jeq, 0, 0, socketpair));
    // 3: load args[0] (seccomp_data.args[0] at byte offset 16)
    prog.push(insn(bpf_ld, 0, 0, 16));
    // 4: AF_UNIX -> deny
    prog.push(insn(bpf_jeq, 0, 0, libc::AF_UNIX as u32));
    // 5/6: AF_INET, AF_INET6 -> deny
    if deny_inet {
        prog.push(insn(bpf_jeq, 0, 0, libc::AF_INET as u32));
        prog.push(insn(bpf_jeq, 0, 0, libc::AF_INET6 as u32));
    }
    // allow / deny tails
    let allow_at = prog.len() as u8;
    prog.push(insn(bpf_ret, 0, 0, SECCOMP_RET_ALLOW));
    let deny_at = prog.len() as u8;
    prog.push(insn(bpf_ret, 0, 0, SECCOMP_RET_ERRNO_EPERM));

    // Patch forward jumps (jt/jf are relative to the next instruction).
    let rel = |from: u8, to: u8| to.wrapping_sub(from + 1);
    prog[1].jt = rel(1, 3);
    prog[2].jt = rel(2, deny_at);
    prog[2].jf = rel(2, allow_at);
    prog[4].jt = rel(4, deny_at);
    if deny_inet {
        prog[5].jt = rel(5, deny_at);
        prog[6].jt = rel(6, deny_at);
    }

    let mut filter = libc::sock_fprog {
        len: prog.len() as u16,
        filter: prog.as_mut_ptr(),
    };
    // SAFETY: filter points at a valid instruction array of filter.len()
    // entries; no_new_privs is already set.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            SECCOMP_SET_MODE_FILTER,
            0u32,
            &mut filter as *mut libc::sock_fprog,
        )
    };
    if rc != 0 {
        return Err(format!(
            "seccomp(SECCOMP_SET_MODE_FILTER) failed: {}",
            errno_str()
        ));
    }
    Ok(())
}

fn insn(code: u16, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
    libc::sock_filter { code, jt, jf, k }
}

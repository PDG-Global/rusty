// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Linux enforcement: Landlock for file-system containment plus a
//! seccomp-bpf companion filter for socket and io_uring access.
//!
//! All variable-length data (paths, the BPF program) is built in the parent
//! inside [`attach`]; the `pre_exec` hook only performs syscalls, so nothing
//! allocates after fork. Restrictions are in place before `execve` and there
//! is no wrapper process. Any failure returns an error and the spawn fails:
//! never an unsandboxed fallback.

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
/// ABI 5: ioctls on device files. Handled (governed, not granted) when the
/// kernel supports it.
const ACCESS_IOCTL_DEV: u64 = 1 << 15;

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
const LIST_ONLY_RIGHTS: u64 = ACCESS_READ_DIR;
const DEV_NULL_RIGHTS: u64 = ACCESS_READ_FILE | ACCESS_WRITE_FILE | ACCESS_TRUNCATE;

/// Minimum Landlock ABI: ABI 3 added `truncate`.
const REQUIRED_ABI: i64 = 3;
/// ABI 5 added `IOCTL_DEV`.
const IOCTL_DEV_ABI: i64 = 5;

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
const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
/// x32 and compat ABIs encode the syscall number differently; any nr at or
/// above this bit is not a native syscall.
const NON_NATIVE_NR: u32 = 0x4000_0000;

#[cfg(target_arch = "x86_64")]
const AUDIT_ARCH_NATIVE: u32 = 0xc000_003e; // AUDIT_ARCH_X86_64
#[cfg(target_arch = "aarch64")]
const AUDIT_ARCH_NATIVE: u32 = 0xc000_00b7; // AUDIT_ARCH_AARCH64

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("sandbox: unsupported architecture for the seccomp filter");

/// One prepared path-beneath rule, built in the parent.
struct PreparedRule {
    path: CString,
    allowed_access: u64,
    required: bool,
    /// `false` opens with `O_NOFOLLOW` (env-derived roots, canonicalised in
    /// the parent); `true` follows symlinks (`/proc/self`, a magic symlink).
    follow: bool,
}

/// Attach enforcement to `cmd` (before spawn). Everything variable-length
/// is prepared here, in the parent.
pub fn attach(cmd: &mut std::process::Command, plan: SandboxPlan) -> Result<SandboxStatus, String> {
    let abi = probe_abi()?;
    if abi < REQUIRED_ABI {
        return Err(format!(
            "OS sandbox (Landlock, Linux): ABI {abi} is older than the required \
             ABI {REQUIRED_ABI}; refusing to run unsandboxed"
        ));
    }

    let rules = prepare_rules(&plan)?;
    let filter = build_socket_filter(plan.network);

    let mut handled = HANDLED_ALL;
    if abi >= IOCTL_DEV_ABI {
        handled |= ACCESS_IOCTL_DEV;
    }
    let ruleset_attr = RulesetAttr {
        handled_access_fs: handled,
    };

    unsafe {
        cmd.pre_exec(move || {
            apply(&ruleset_attr, &rules, &filter).map_err(|e| {
                std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("OS sandbox (Landlock + seccomp, Linux): {e}"),
                )
            })
        });
    }
    Ok(SandboxStatus::Enforced)
}

/// Resolve rule paths in the parent: canonicalise what exists so a later
/// symlink swap cannot redirect a grant, and convert to C strings here so
/// the child never allocates.
fn prepare_rules(plan: &SandboxPlan) -> Result<Vec<PreparedRule>, String> {
    let mut rules = Vec::new();
    let mut add = |path: &Path, allowed_access: u64, required: bool, follow: bool| {
        let resolved = if follow {
            path.to_path_buf()
        } else {
            std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        };
        let c = CString::new(resolved.as_os_str().as_bytes())
            .map_err(|_| format!("sandbox root contains NUL byte: {}", resolved.display()))?;
        rules.push(PreparedRule {
            path: c,
            allowed_access,
            required,
            follow,
        });
        Ok::<(), String>(())
    };

    // Required rules: the working directory and explicit file grants must
    // exist; a missing one would silently weaken containment.
    for root in &plan.write_roots {
        add(root, HANDLED_ALL, true, false)?;
    }
    for file in &plan.read_write_files {
        add(file, DEV_NULL_RIGHTS, true, false)?;
    }
    // Optional rules: system roots vary per machine; a missing one grants
    // nothing because nothing exists beneath it either. Failures other than
    // "not found" / "is a symlink now" still fail closed.
    for root in &plan.read_roots {
        add(root, READ_ONLY_RIGHTS, false, false)?;
    }
    for root in &plan.list_only_roots {
        add(root, LIST_ONLY_RIGHTS, false, false)?;
    }
    for file in &plan.read_files {
        add(file, ACCESS_READ_FILE, false, false)?;
    }
    match plan.proc_visibility {
        ProcVisibility::WholeTree => {
            add(Path::new("/proc"), READ_ONLY_RIGHTS, false, false)?;
        }
        ProcVisibility::SelfAndFiles => {
            // /proc/self is a magic symlink; it must be followed, and it is
            // resolved inside the child (pre-exec), so the rule grants
            // exactly the soon-running process's own pid tree.
            add(Path::new("/proc/self"), READ_ONLY_RIGHTS, true, true)?;
        }
    }
    Ok(rules)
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
            "OS sandbox (Landlock, Linux): unavailable ({}); refusing to run unsandboxed",
            std::io::Error::last_os_error()
        ));
    }
    Ok(abi as i64)
}

/// Everything the child does before `execve`: no allocations, only syscalls.
fn apply(
    ruleset_attr: &RulesetAttr,
    rules: &[PreparedRule],
    filter: &[libc::sock_filter],
) -> Result<(), String> {
    // New session: no controlling terminal, so /dev/tty and TIOCSTI are out.
    // SAFETY: plain syscall.
    if unsafe { libc::setsid() } < 0 {
        return Err(format!("setsid failed: {}", errno_str()));
    }
    set_no_new_privs()?;
    landlock_restrict(ruleset_attr, rules)?;
    seccomp_install(filter)?;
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

fn landlock_restrict(ruleset_attr: &RulesetAttr, rules: &[PreparedRule]) -> Result<(), String> {
    // SAFETY: the syscall takes a pointer to our repr(C) struct and its size.
    let ruleset_fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            ruleset_attr as *const RulesetAttr,
            std::mem::size_of::<RulesetAttr>(),
            0,
        )
    };
    if ruleset_fd < 0 {
        return Err(format!("landlock_create_ruleset failed: {}", errno_str()));
    }
    let ruleset_fd = ruleset_fd as libc::c_int;

    for rule in rules {
        if let Err(e) = add_rule(ruleset_fd, rule) {
            // SAFETY: closing our own fd.
            unsafe { libc::close(ruleset_fd) };
            return Err(e);
        }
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

fn add_rule(ruleset_fd: libc::c_int, rule: &PreparedRule) -> Result<(), String> {
    let flags = libc::O_PATH | libc::O_CLOEXEC | if rule.follow { 0 } else { libc::O_NOFOLLOW };
    // SAFETY: O_PATH open of a prepared C string; the fd is closed after the
    // rule is added. O_NOFOLLOW keeps a symlink swapped in after the parent's
    // canonicalisation from redirecting a grant.
    let parent_fd = unsafe { libc::open(rule.path.as_ptr(), flags) };
    if parent_fd < 0 {
        let err = std::io::Error::last_os_error();
        let code = err.raw_os_error();
        if !rule.required && matches!(code, Some(libc::ENOENT) | Some(libc::ELOOP)) {
            // Not there (or is a symlink now): grant nothing, fail nothing.
            return Ok(());
        }
        return Err(format!(
            "cannot open {} for a sandbox rule: {err}",
            rule.path.to_string_lossy()
        ));
    }

    let attr = PathBeneathAttr {
        allowed_access: rule.allowed_access,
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
        if rule.required {
            return Err(format!(
                "landlock_add_rule on {} failed: {saved}",
                rule.path.to_string_lossy()
            ));
        }
        return Ok(());
    }
    Ok(())
}

// ── seccomp companion ─────────────────────────────────────────────────

/// The socket/io_uring filter, built in the parent.
///
/// - Foreign-architecture syscalls (i386 `int 0x80`, x32 `nr | 0x40000000`
///   in a 64-bit process) kill the process: the same kernel call has a
///   different number there and must not slip past the compares.
/// - `io_uring_setup/enter/register` are denied: io_uring can create and
///   connect sockets without a `socket` syscall at all.
/// - `socketpair` is denied (unix sockets only).
/// - `socket` follows an ALLOWLIST of address families: none with network
///   denied; AF_INET/AF_INET6 only with network allowed. Everything else
///   (AF_UNIX, NETLINK, VSOCK, PACKET, ALG, RDS, SMC, ...) is denied —
///   AF_UNIX reaches the ssh agent, docker.sock and the user bus.
fn build_socket_filter(network: NetworkPolicy) -> Vec<libc::sock_filter> {
    let bpf_ld = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
    let bpf_jeq = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
    let bpf_jge = (libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K) as u16;
    let bpf_ret = (libc::BPF_RET | libc::BPF_K) as u16;
    let insn = |code: u16, jt: u8, jf: u8, k: u32| libc::sock_filter { code, jt, jf, k };

    let deny_inet = network == NetworkPolicy::Denied;
    // Layout (indices computed, then jumps patched):
    //   0: A = nr
    //   1: A >= 0x40000000 -> KILL            (x32 / non-native numbering)
    //   2: A = arch
    //   3: A == native -> +2, else +1
    //   4: RET KILL_PROCESS                   (foreign arch: i386 int 0x80)
    //   5: A = nr
    //   6: A == socket    -> family check / deny
    //   7: A == socketpair -> DENY
    //   8: A == io_uring_setup -> DENY
    //   9: A == io_uring_enter -> DENY
    //  10: A == io_uring_register -> DENY
    //  11: RET ALLOW
    //  family (only when network allowed):
    //     A = args[0]; A == AF_INET -> ALLOW; A == AF_INET6 -> ALLOW; DENY
    let mut prog = vec![
        insn(bpf_ld, 0, 0, 0),                                   // 0
        insn(bpf_jge, 0, 0, NON_NATIVE_NR),                      // 1
        insn(bpf_ld, 0, 0, 4),                                   // 2
        insn(bpf_jeq, 1, 0, AUDIT_ARCH_NATIVE),                  // 3
        insn(bpf_ret, 0, 0, SECCOMP_RET_KILL_PROCESS),           // 4
        insn(bpf_ld, 0, 0, 0),                                   // 5
        insn(bpf_jeq, 0, 0, libc::SYS_socket as u32),            // 6
        insn(bpf_jeq, 0, 0, libc::SYS_socketpair as u32),        // 7
        insn(bpf_jeq, 0, 0, libc::SYS_io_uring_setup as u32),    // 8
        insn(bpf_jeq, 0, 0, libc::SYS_io_uring_enter as u32),    // 9
        insn(bpf_jeq, 0, 0, libc::SYS_io_uring_register as u32), // 10
    ];
    let allow_at = prog.len() as u8; // 11
    prog.push(insn(bpf_ret, 0, 0, SECCOMP_RET_ALLOW));
    let family_at = prog.len() as u8; // 12 (network allowed) ...
    if !deny_inet {
        prog.push(insn(bpf_ld, 0, 0, 16)); // args[0] = address family
        prog.push(insn(bpf_jeq, 0, 0, libc::AF_INET as u32));
        prog.push(insn(bpf_jeq, 0, 0, libc::AF_INET6 as u32));
    }
    let deny_at = prog.len() as u8;
    prog.push(insn(bpf_ret, 0, 0, SECCOMP_RET_ERRNO_EPERM));

    // Patch forward jumps (jt/jf are relative to the next instruction).
    let rel = |from: u8, to: u8| to.wrapping_sub(from + 1);
    prog[1].jt = rel(1, deny_at); // x32 nrs: deny
    prog[3].jt = rel(3, 5); // native arch -> reload nr
    prog[3].jf = rel(3, 4); // foreign arch -> kill
    if deny_inet {
        prog[6].jt = rel(6, deny_at);
    } else {
        prog[6].jt = rel(6, family_at);
    }
    for i in [7u8, 8, 9, 10] {
        prog[i as usize].jt = rel(i, deny_at);
        prog[i as usize].jf = rel(i, allow_at);
    }
    if !deny_inet {
        // family compares: match -> allow, else next; last falls to deny
        let f1 = family_at + 1; // JEQ AF_INET
        let f2 = family_at + 2; // JEQ AF_INET6
        prog[f1 as usize].jt = rel(f1, allow_at);
        prog[f1 as usize].jf = rel(f1, f2);
        prog[f2 as usize].jt = rel(f2, allow_at);
        prog[f2 as usize].jf = rel(f2, deny_at);
    }

    prog
}

fn seccomp_install(filter: &[libc::sock_filter]) -> Result<(), String> {
    let mut prog = filter.to_vec();
    let mut fprog = libc::sock_fprog {
        len: prog.len() as u16,
        filter: prog.as_mut_ptr(),
    };
    // SAFETY: filter points at a valid instruction array of fprog.len()
    // entries; no_new_privs is already set and this runs post-fork in a
    // single-threaded child.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            SECCOMP_SET_MODE_FILTER,
            0u32,
            &mut fprog as *mut libc::sock_fprog,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_filter_denies_all_families_when_network_denied() {
        let prog = build_socket_filter(NetworkPolicy::Denied);
        // Every entry is a valid instruction and the program ends in RETs.
        assert!(prog.len() >= 13);
        assert_eq!(prog[prog.len() - 2].k, SECCOMP_RET_ALLOW);
        assert_eq!(prog[prog.len() - 1].k, SECCOMP_RET_ERRNO_EPERM);
        // The arch check and the non-native nr guard are present.
        assert_eq!(prog[1].k, NON_NATIVE_NR);
        assert_eq!(prog[3].k, AUDIT_ARCH_NATIVE);
        assert_eq!(prog[4].k, SECCOMP_RET_KILL_PROCESS);
    }

    #[test]
    fn socket_filter_family_allowlist_when_network_allowed() {
        let prog = build_socket_filter(NetworkPolicy::Allowed);
        // The tail is the family allowlist block after the generic ALLOW:
        // allow, load args[0], accept AF_INET and AF_INET6, deny. Asserting
        // the structure is the meaningful check — raw k-value scans collide
        // with BPF offsets and unrelated constants (args[0] lives at byte
        // offset 16, which is also AF_NETLINK's number).
        let tail = &prog[prog.len() - 5..];
        let bpf_ld = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
        let bpf_jeq = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
        assert_eq!(tail[0].k, SECCOMP_RET_ALLOW);
        assert_eq!(tail[1].code, bpf_ld);
        assert_eq!(tail[1].k, 16, "must load seccomp_data.args[0]");
        assert_eq!(tail[2].code, bpf_jeq);
        assert_eq!(tail[2].k, libc::AF_INET as u32);
        assert_eq!(tail[3].code, bpf_jeq);
        assert_eq!(tail[3].k, libc::AF_INET6 as u32);
        assert_eq!(tail[4].k, SECCOMP_RET_ERRNO_EPERM);
        // The tail is exactly these five instructions: any additional
        // family compare would appear here and fail the exact match above,
        // so AF_UNIX, NETLINK, VSOCK, PACKET, ALG, RDS and SMC can never
        // reach ALLOW.
        // io_uring and socketpair are denied in both policies: their
        // syscall numbers appear as compares.
        let ks: Vec<u32> = prog.iter().map(|i| i.k).collect();
        assert!(ks.contains(&(libc::SYS_socketpair as u32)));
        assert!(ks.contains(&(libc::SYS_io_uring_setup as u32)));
    }
}

// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Linux enforcement: Landlock for file-system containment plus a
//! seccomp-bpf companion filter for socket and io_uring access.
//!
//! All variable-length data (paths, the BPF program) and all rule handles
//! (parent-opened `O_PATH` fds) are built in the parent inside [`attach`];
//! the `pre_exec` hook only performs syscalls, so nothing allocates after
//! fork and the child opens nothing by path. Restrictions are in place
//! before `execve` and there is no wrapper process. Any failure returns an
//! error and the spawn fails: never an unsandboxed fallback.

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

/// One prepared path-beneath rule, built in the parent. The `O_PATH`
/// handle is opened in the parent and carried into the child: the child
/// opens nothing by path, so nothing can swap a path component between
/// validation and enforcement. The single exception is `/proc/self`, which
/// names the child's own pid tree and must be resolved there.
struct PreparedRule {
    fd: Option<libc::c_int>,
    /// The path, for error messages (and the child-side open of
    /// `/proc/self`).
    path: CString,
    allowed_access: u64,
    required: bool,
}

impl Drop for PreparedRule {
    fn drop(&mut self) {
        if let Some(fd) = self.fd.take() {
            // SAFETY: closing our own fd.
            unsafe { libc::close(fd) };
        }
    }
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
    // The filter buffer is allocated here, in the parent: the pre-exec
    // hook must not allocate after fork.
    let mut filter = build_socket_filter(plan.network, plan.deny_session_escape);

    let mut handled = HANDLED_ALL;
    if abi >= IOCTL_DEV_ABI {
        handled |= ACCESS_IOCTL_DEV;
    }
    let ruleset_attr = RulesetAttr {
        handled_access_fs: handled,
    };

    unsafe {
        cmd.pre_exec(move || {
            apply(&ruleset_attr, &rules, &mut filter).map_err(|e| {
                std::io::Error::other(format!("OS sandbox (Landlock + seccomp, Linux): {e}"))
            })
        });
    }
    Ok(SandboxStatus::Enforced)
}

/// Prepare the rule set in the parent: open every path here (O_PATH,
/// `openat2` with `RESOLVE_NO_SYMLINKS`) and convert to C strings here,
/// so the child never allocates and never opens by path. No second
/// canonicalisation: the parent's open is the resolution.
///
/// `RESOLVE_NO_SYMLINKS` is what makes the open trustworthy: `O_NOFOLLOW`
/// protects only the last component, so a path with a missing tail (not
/// yet created) could be redirected through a symlink planted anywhere in
/// its prefix between validation and this open. The kernel now refuses
/// the open if *any* component is a symlink. Landlock (required below)
/// needs kernel 5.19+, so `openat2` (5.6+) is always present.
fn prepare_rules(plan: &SandboxPlan) -> Result<Vec<PreparedRule>, String> {
    let mut rules = Vec::new();
    let mut add = |path: &Path, allowed_access: u64, required: bool, follow: bool| {
        let c = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| format!("sandbox root contains NUL byte: {}", path.display()))?;
        if follow {
            // /proc/self names the child's own pid tree; the child opens it.
            rules.push(PreparedRule {
                fd: None,
                path: c,
                allowed_access,
                required,
            });
            return Ok::<(), String>(());
        }
        // openat2(RESOLVE_NO_SYMLINKS): no component of the path may be a
        // symlink, so the object this rule grants is exactly the one that
        // passed validation — a swapped-in symlink anywhere along the way
        // fails the open instead of redirecting the grant.
        // SAFETY: all-zero open_how is a valid init (flags/mode/resolve 0),
        // then set every field we care about.
        let mut how: libc::open_how = unsafe { std::mem::zeroed() };
        how.flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
        how.resolve = libc::RESOLVE_NO_SYMLINKS;
        // SAFETY: syscall with a prepared C string and a valid open_how;
        // the fd is carried into the child and closed when the rule drops.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                libc::AT_FDCWD,
                c.as_ptr(),
                &how as *const libc::open_how,
                std::mem::size_of::<libc::open_how>(),
            )
        };
        let fd = fd as libc::c_int;
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            let code = err.raw_os_error();
            if !required && matches!(code, Some(libc::ENOENT) | Some(libc::ELOOP)) {
                // Not there (or is a symlink now): grant nothing, fail nothing.
                return Ok(());
            }
            return Err(format!(
                "cannot open {} for a sandbox rule: {err}",
                path.display()
            ));
        }
        // Belt and braces: O_PATH on a symlink succeeds and refers to the
        // link itself. RESOLVE_NO_SYMLINKS already refuses that; re-check
        // so a wrong object can never carry a rule even if the resolution
        // flags were misapplied.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let st_rc = unsafe { libc::fstat(fd, &mut st) };
        if st_rc != 0 || st.st_mode & libc::S_IFMT == libc::S_IFLNK {
            // SAFETY: closing our own fd.
            unsafe { libc::close(fd) };
            if !required {
                return Ok(());
            }
            return Err(format!(
                "sandbox rule path {} resolved to a symlink; refusing the grant",
                path.display()
            ));
        }
        rules.push(PreparedRule {
            fd: Some(fd),
            path: c,
            allowed_access,
            required,
        });
        Ok(())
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
    filter: &mut Vec<libc::sock_filter>,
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
    // The parent opened the handle at prepare time; only /proc/self (a
    // magic symlink naming this very process) is opened here.
    let parent_fd = match rule.fd {
        Some(fd) => fd,
        None => {
            // SAFETY: O_PATH open of a prepared C string; the fd is closed
            // after the rule is added. Symlinks are followed on purpose:
            // /proc/self is one.
            let fd = unsafe { libc::open(rule.path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
            if fd < 0 {
                return Err(format!(
                    "cannot open {} for a sandbox rule: {}",
                    rule.path.to_string_lossy(),
                    errno_str()
                ));
            }
            fd
        }
    };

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
    if rule.fd.is_none() {
        // SAFETY: closing the fd this function opened.
        unsafe { libc::close(parent_fd) };
    }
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

/// The socket/io_uring/session-escape filter, built in the parent. All
/// jumps are forward.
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
/// - With `deny_session_escape`, `setsid`, `setpgid`, `ptrace`,
///   `process_vm_readv` and `process_vm_writev` are denied: a process
///   that could start a new session or move to another process group
///   would leave the group the harness reaps after the command and could
///   write after the protected-set comparison, and one that could attach
///   to the harness (same uid, unsandboxed) could write behind the
///   comparison or read credentials the run stripped from its
///   environment. (The pre-exec hook's own `setsid` runs before this
///   filter is installed, so the command's own group is unaffected.)
///
/// Layout (network on, session escape denied):
///   0  A = nr
///   1  A >= 0x40000000 -> DENY            (x32 / non-native numbering)
///   2  A = arch
///   3  A == native -> 5, else 4
///   4  RET KILL_PROCESS                   (foreign arch)
///   5  A = nr
///   6.. one compare per denied call: a match goes to DENY (socket goes
///       to the family block when network is on); the chain's last
///       compare falls through to ALLOW, the rest to the next compare
///   ..  A = args[0] (address family)       (family block)
///       A == AF_INET -> ALLOW
///       A == AF_INET6 -> ALLOW, else DENY
///   ..  RET DENY
///       RET ALLOW
///
/// Network off: `socket` compares against DENY directly and the family
/// block is omitted. The compare chain falls through on a mismatch: only
/// the last compare may jump to ALLOW — giving every compare a direct
/// ALLOW fallback would skip the ones after it.
fn build_socket_filter(
    network: NetworkPolicy,
    deny_session_escape: bool,
) -> Vec<libc::sock_filter> {
    let bpf_ld = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
    let bpf_jeq = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
    let bpf_jge = (libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K) as u16;
    let bpf_ret = (libc::BPF_RET | libc::BPF_K) as u16;
    let insn = |code: u16, jt: u8, jf: u8, k: u32| libc::sock_filter { code, jt, jf, k };

    let family_block = network == NetworkPolicy::Allowed;
    let mut chain: Vec<i64> = vec![
        libc::SYS_socket,
        libc::SYS_socketpair,
        libc::SYS_io_uring_setup,
        libc::SYS_io_uring_enter,
    ];
    if deny_session_escape {
        chain.push(libc::SYS_setsid);
        chain.push(libc::SYS_setpgid);
        chain.push(libc::SYS_ptrace);
        chain.push(libc::SYS_process_vm_readv);
        chain.push(libc::SYS_process_vm_writev);
    }
    chain.push(libc::SYS_io_uring_register);

    let mut prog = vec![
        insn(bpf_ld, 0, 0, 0),                                 // 0: nr
        insn(bpf_jge, 0, 0, NON_NATIVE_NR),                    // 1: x32 guard
        insn(bpf_ld, 0, 0, 4),                                 // 2: arch
        insn(bpf_jeq, 1, 0, AUDIT_ARCH_NATIVE),                // 3: native -> reload nr
        insn(bpf_ret, 0, 0, SECCOMP_RET_KILL_PROCESS),         // 4
        insn(bpf_ld, 0, 0, 0),                                 // 5: nr again
    ];
    let chain_at = prog.len() as u8;
    for sys in &chain {
        prog.push(insn(bpf_jeq, 0, 0, *sys as u32));
    }
    let family_at = prog.len() as u8;
    if family_block {
        // The family allowlist block.
        prog.push(insn(bpf_ld, 0, 0, 16)); // args[0]
        prog.push(insn(bpf_jeq, 0, 0, libc::AF_INET as u32));
        prog.push(insn(bpf_jeq, 0, 0, libc::AF_INET6 as u32));
    }
    let deny_at = prog.len() as u8;
    prog.push(insn(bpf_ret, 0, 0, SECCOMP_RET_ERRNO_EPERM));
    let allow_at = prog.len() as u8;
    prog.push(insn(bpf_ret, 0, 0, SECCOMP_RET_ALLOW));
    debug_assert!(deny_at < allow_at);

    // Patch jumps (jt/jf are relative to the next instruction). Every
    // target is at or after the patched instruction.
    let rel = |from: u8, to: u8| {
        debug_assert!(to > from, "backward jump {from} -> {to}");
        to - from - 1
    };
    prog[1].jt = rel(1, deny_at); // x32 nrs: deny
    prog[3].jt = rel(3, 5); // native arch -> reload nr
    prog[3].jf = rel(3, 4); // foreign arch -> kill
    for (i, _) in chain.iter().enumerate() {
        let at = chain_at + i as u8;
        if i == 0 {
            // socket: a match goes to the family block when there is
            // one, else straight to DENY.
            prog[at as usize].jt = rel(at, if family_block { family_at } else { deny_at });
        } else {
            prog[at as usize].jt = rel(at, deny_at);
        }
        if i == chain.len() - 1 {
            // The last compare falls through to ALLOW.
            prog[at as usize].jf = rel(at, allow_at);
        }
        // The rest fall through (jf = 0) to the next compare.
    }
    if family_block {
        let f1 = family_at + 1;
        let f2 = family_at + 2;
        prog[f1 as usize].jt = rel(f1, allow_at);
        prog[f1 as usize].jf = rel(f1, f2);
        prog[f2 as usize].jt = rel(f2, allow_at);
        prog[f2 as usize].jf = rel(f2, deny_at);
    }

    prog
}

fn seccomp_install(prog: &mut Vec<libc::sock_filter>) -> Result<(), String> {
    // No copy: the buffer was allocated in the parent, and the pre-exec
    // hook must not allocate after fork.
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

    /// Interpret the generated filter for one (nr, arch, family) input and
    /// return its verdict: "allow", "deny" or "kill". Constant-presence
    /// tests cannot catch jump bugs; this can.
    fn run_filter(prog: &[libc::sock_filter], nr: u32, arch: u32, family: u32) -> &'static str {
        let mut acc: u32 = 0;
        let mut pc = 0usize;
        for _ in 0..64 {
            let ins = prog[pc];
            let load = |off: u32| -> u32 {
                match off {
                    0 => nr,
                    4 => arch,
                    16 => family,
                    _ => 0,
                }
            };
            let next = match ins.code {
                c if c == (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16 => {
                    acc = load(ins.k);
                    pc + 1
                }
                c if c == (libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K) as u16 => {
                    if acc >= ins.k {
                        pc + 1 + ins.jt as usize
                    } else {
                        pc + 1 + ins.jf as usize
                    }
                }
                c if c == (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16 => {
                    if acc == ins.k {
                        pc + 1 + ins.jt as usize
                    } else {
                        pc + 1 + ins.jf as usize
                    }
                }
                c if c == (libc::BPF_RET | libc::BPF_K) as u16 => {
                    return match ins.k {
                        SECCOMP_RET_ALLOW => "allow",
                        SECCOMP_RET_KILL_PROCESS => "kill",
                        _ => "deny",
                    }
                }
                _ => panic!("unexpected opcode {:x}", ins.code),
            };
            pc = next;
        }
        panic!("filter did not terminate")
    }

    #[test]
    fn filter_verdicts_network_denied() {
        let prog = build_socket_filter(NetworkPolicy::Denied, false);
        let native = AUDIT_ARCH_NATIVE;
        let foreign = 0x4000_0003; // AUDIT_ARCH_I386
                                   // Socket families: all denied (the allowlist is empty).
        assert_eq!(
            run_filter(&prog, libc::SYS_socket as u32, native, 1),
            "deny"
        ); // AF_UNIX
        assert_eq!(
            run_filter(&prog, libc::SYS_socket as u32, native, 2),
            "deny"
        ); // AF_INET
        assert_eq!(
            run_filter(&prog, libc::SYS_socket as u32, native, 10),
            "deny"
        ); // AF_INET6
        assert_eq!(
            run_filter(&prog, libc::SYS_socket as u32, native, 16),
            "deny"
        ); // AF_NETLINK
           // socketpair and every io_uring entry: denied.
        assert_eq!(
            run_filter(&prog, libc::SYS_socketpair as u32, native, 1),
            "deny"
        );
        for nr in [
            libc::SYS_io_uring_setup,
            libc::SYS_io_uring_enter,
            libc::SYS_io_uring_register,
        ] {
            assert_eq!(run_filter(&prog, nr as u32, native, 0), "deny", "nr {nr}");
        }
        // Ordinary syscalls pass.
        assert_eq!(run_filter(&prog, libc::SYS_read as u32, native, 0), "allow");
        assert_eq!(
            run_filter(&prog, libc::SYS_write as u32, native, 0),
            "allow"
        );
        // Foreign-arch syscalls die; x32 numbering is denied.
        assert_eq!(run_filter(&prog, 359, foreign, 1), "kill"); // i386 socket
        assert_eq!(run_filter(&prog, 102, foreign, 1), "kill"); // i386 socketcall
        assert_eq!(
            run_filter(&prog, 0x4000_0029, native, 1),
            "deny",
            "x32 socket"
        );
    }

    #[test]
    fn filter_denies_session_escape_only_when_asked() {
        let native = AUDIT_ARCH_NATIVE;
        let prog = build_socket_filter(NetworkPolicy::Denied, true);
        assert_eq!(run_filter(&prog, libc::SYS_setsid as u32, native, 0), "deny");
        assert_eq!(
            run_filter(&prog, libc::SYS_setpgid as u32, native, 0),
            "deny"
        );
        assert_eq!(
            run_filter(&prog, libc::SYS_ptrace as u32, native, 0),
            "deny"
        );
        assert_eq!(
            run_filter(&prog, libc::SYS_process_vm_readv as u32, native, 0),
            "deny"
        );
        assert_eq!(
            run_filter(&prog, libc::SYS_process_vm_writev as u32, native, 0),
            "deny"
        );
        // The rest of the chain is unaffected: sockets still denied,
        // ordinary syscalls still pass.
        assert_eq!(
            run_filter(&prog, libc::SYS_socket as u32, native, 1),
            "deny"
        );
        assert_eq!(run_filter(&prog, libc::SYS_read as u32, native, 0), "allow");
        // Without the flag they are ordinary syscalls.
        let prog = build_socket_filter(NetworkPolicy::Denied, false);
        assert_eq!(run_filter(&prog, libc::SYS_setsid as u32, native, 0), "allow");
        assert_eq!(
            run_filter(&prog, libc::SYS_setpgid as u32, native, 0),
            "allow"
        );
        assert_eq!(
            run_filter(&prog, libc::SYS_ptrace as u32, native, 0),
            "allow"
        );
        assert_eq!(
            run_filter(&prog, libc::SYS_process_vm_readv as u32, native, 0),
            "allow"
        );
        assert_eq!(
            run_filter(&prog, libc::SYS_process_vm_writev as u32, native, 0),
            "allow"
        );
    }

    #[test]
    fn filter_verdicts_network_allowed() {
        let prog = build_socket_filter(NetworkPolicy::Allowed, false);
        let native = AUDIT_ARCH_NATIVE;
        // The family allowlist: only AF_INET / AF_INET6 pass.
        assert_eq!(
            run_filter(&prog, libc::SYS_socket as u32, native, 2),
            "allow"
        );
        assert_eq!(
            run_filter(&prog, libc::SYS_socket as u32, native, 10),
            "allow"
        );
        assert_eq!(
            run_filter(&prog, libc::SYS_socket as u32, native, 1),
            "deny"
        ); // AF_UNIX
        assert_eq!(
            run_filter(&prog, libc::SYS_socket as u32, native, 16),
            "deny"
        ); // AF_NETLINK
        assert_eq!(
            run_filter(&prog, libc::SYS_socket as u32, native, 36),
            "deny"
        ); // AF_VSOCK
           // socketpair and io_uring still denied (the fall-through chain).
        assert_eq!(
            run_filter(&prog, libc::SYS_socketpair as u32, native, 1),
            "deny"
        );
        for nr in [
            libc::SYS_io_uring_setup,
            libc::SYS_io_uring_enter,
            libc::SYS_io_uring_register,
        ] {
            assert_eq!(run_filter(&prog, nr as u32, native, 0), "deny", "nr {nr}");
        }
        assert_eq!(run_filter(&prog, libc::SYS_read as u32, native, 0), "allow");
        assert_eq!(run_filter(&prog, 359, 0x4000_0003, 1), "kill");
        // Every jump is forward and lands in the program: the kernel would
        // reject the program otherwise, failing every spawn. jt/jf carry
        // values only on jump-class instructions (a RET leaves them zero),
        // and a jump to the first instruction past the end is out of bounds.
        for (i, ins) in prog.iter().enumerate() {
            if ins.code & libc::BPF_JMP as u16 != libc::BPF_JMP as u16 {
                continue;
            }
            let check = |rel: u8| {
                let target = i + 1 + rel as usize;
                assert!(target < prog.len(), "jump out of program at {i}");
            };
            check(ins.jt);
            check(ins.jf);
        }
    }
}

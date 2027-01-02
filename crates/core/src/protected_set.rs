// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Snapshot and restore of a workspace's protected set.
//!
//! Yolo mode removes the approval prompts, so nothing is left to stop a
//! bash command from rewriting the paths that earn code execution later
//! (`.git/config`, hooks, CI workflows — the [`crate::permissions`]
//! protected patterns). This module closes that gap around every command:
//! snapshot the protected set before, compare after, and on any change
//! restore it so the command's damage does not outlive the denial.
//!
//! The set is every path under the workspace whose relative path matches
//! [`crate::permissions::is_protected_path`] — the same list the file
//! tools enforce — plus every ancestor directory of such a path. A
//! protected directory is snapshotted whole (everything under it is
//! protected by the same pattern), a protected file as its bytes and
//! mode, and a symlink as its target. Ancestors are recorded as their
//! kind and mode so that swapping one (replacing `.git` with a symlink,
//! say) is a change like any other: it is detected, removed, and
//! recreated as a real directory. Symlinks are never followed while
//! walking: whatever they point at is judged at its own real path, which
//! the walk reaches on its own when it is inside the workspace.
//!
//! Every restore write is no-follow: each component from the workspace
//! root must be a real directory (`symlink_metadata`), the final
//! component is written with `O_NOFOLLOW` where the platform has it, and
//! anything else fails the restore loudly. The restore runs in the
//! harness process, which is not sandboxed — a write it could be tricked
//! into following out of the workspace would hand a sandboxed command the
//! harness's own reach. (A companion enforcement layer denies
//! `setsid`/`setpgid` under yolo so a command cannot leave its process
//! group and write after the comparison; that lives in the OS sandbox,
//! and the platform that has none also has no yolo runtime surface.)
//!
//! One pruning rule keeps the walk cheap on real repositories: inside a
//! `.git` directory the object store (`objects/`) is not traversed. It is
//! the only multi-thousand-file directory in a checkout, and a protected
//! pattern planted inside it is inert — nothing loads configuration or
//! hooks from a git object store. Everything else, including nested
//! repositories and their hooks, walks fully.

use crate::permissions::is_protected_path;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

/// What a protected path held when the snapshot was taken.
#[derive(Debug, Clone, PartialEq, Eq)]
enum EntryState {
    File { bytes: Vec<u8>, mode: u32 },
    Symlink(PathBuf),
    Dir { mode: u32 },
}

/// The state of one ancestor directory of a protected entry: enough to
/// notice a swap (a directory exchanged for a symlink or a file) and to
/// restore it as a real directory.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AncestorState {
    Dir { mode: u32 },
    Other,
}

/// The protected set of a workspace at one moment in time.
#[derive(Debug, Clone)]
pub struct ProtectedSnapshot {
    /// Relative path (components joined with `/`) to its state.
    entries: BTreeMap<String, EntryState>,
    /// Ancestor directories of the entries: their kind and mode, so a
    /// swapped ancestor is detected and restored like the entries below.
    ancestors: BTreeMap<String, AncestorState>,
}

/// Mode bits of `path`, or 0 where the platform has none worth comparing.
fn file_mode(path: &Path) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::symlink_metadata(path)
            .map(|m| m.permissions().mode() & 0o7777)
            .unwrap_or(0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        0
    }
}

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// Every ancestor directory of `key`, shallowest first.
fn ancestors_of(key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut acc = String::new();
    let comps: Vec<&str> = key.split('/').collect();
    for c in &comps[..comps.len() - 1] {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(c);
        out.push(acc.clone());
    }
    out
}

/// The state of one ancestor directory right now.
fn ancestor_state(workspace: &Path, key: &str) -> AncestorState {
    let path = workspace.join(key);
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.is_dir() => AncestorState::Dir {
            mode: file_mode(&path),
        },
        _ => AncestorState::Other,
    }
}

impl ProtectedSnapshot {
    /// Compare the workspace's protected set against this snapshot and,
    /// on any difference, restore it. Returns the relative paths that had
    /// changed (before restoration); an empty list means the command left
    /// the protected set alone. Restoration errors are returned as such:
    /// a half-restored set is a loud failure, never a silent pass.
    pub fn verify_and_restore(&self, workspace: &Path) -> io::Result<Vec<String>> {
        let current = collect(workspace)?;
        let mut changed: Vec<String> = Vec::new();
        for (key, state) in &self.entries {
            if current.get(key) != Some(state) {
                changed.push(key.clone());
            }
        }
        for key in current.keys() {
            if !self.entries.contains_key(key) {
                changed.push(key.clone());
            }
        }
        // Ancestor directories: every ancestor of every entry on either
        // side must still be the kind of directory the snapshot saw.
        let mut all_keys: Vec<&String> = self.entries.keys().chain(current.keys()).collect();
        all_keys.sort();
        all_keys.dedup();
        let mut checked: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for key in all_keys {
            for anc in ancestors_of(key) {
                if checked.contains(&anc) {
                    continue;
                }
                let now = ancestor_state(workspace, &anc);
                if self.ancestors.get(&anc) != Some(&now) {
                    changed.push(anc.clone());
                }
                checked.insert(anc);
            }
        }
        changed.sort();
        changed.dedup();
        if changed.is_empty() {
            return Ok(Vec::new());
        }

        // Restore ancestors first, so nothing below can write through a
        // swapped one on the way to being restored itself.
        for key in &changed {
            if let Some(snap) = self.ancestors.get(key) {
                if self.entries.contains_key(key) {
                    continue; // an entry; handled below
                }
                let path = workspace.join(key);
                let now = ancestor_state(workspace, key);
                match (snap, &now) {
                    (AncestorState::Dir { mode }, AncestorState::Dir { mode: now_mode }) => {
                        if mode != now_mode {
                            set_mode(&path, *mode)?;
                        }
                    }
                    (AncestorState::Dir { mode }, _) => {
                        // Swapped away (symlink, file) or deleted: remove
                        // whatever stands there without following it and
                        // put a real directory back.
                        if matches!(now, AncestorState::Other)
                            && std::fs::symlink_metadata(&path).is_ok()
                        {
                            std::fs::remove_file(&path).map_err(walk_err)?;
                        }
                        std::fs::create_dir_all(&path).map_err(walk_err)?;
                        set_mode(&path, *mode)?;
                    }
                    (AncestorState::Other, _) => {
                        // Nothing was recorded as a real directory here;
                        // the entry restore below will fail closed if the
                        // path is unusable, which is the right outcome.
                    }
                }
            }
        }

        // Remove what differs or was added, deepest first so directories
        // empty out before their turn. A path whose state matches the
        // snapshot is left alone even when its children changed: the
        // children are entries of their own.
        let mut to_recreate: Vec<&String> = Vec::new();
        let mut by_depth: Vec<&String> = current.keys().collect();
        by_depth.sort_by_key(|k| (depth(k), k.as_str()));
        for key in by_depth.into_iter().rev() {
            let cur = &current[key];
            if self.entries.get(key) == Some(cur) {
                continue;
            }
            let path = workspace.join(key);
            if matches!(cur, EntryState::Dir { .. }) {
                remove_dir_fallback(&path)?;
            } else {
                // Loud on anything but "already gone": an unremoved
                // change would survive the restore.
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            if self.entries.contains_key(key) {
                to_recreate.push(key);
            }
        }

        // Recreate what the command deleted or altered, shallowest first,
        // with no-follow writes: the restore runs unsandboxed and must
        // never follow a planted link out of the workspace.
        let mut missing: Vec<&String> = self
            .entries
            .keys()
            .filter(|k| !current.contains_key(*k))
            .collect();
        missing.sort_by_key(|k| (depth(k), k.as_str()));
        to_recreate.extend(missing);
        to_recreate.sort_by_key(|k| (depth(k), k.as_str()));
        for key in to_recreate {
            let state = &self.entries[key];
            match state {
                EntryState::File { bytes, mode } => write_nofollow(workspace, key, bytes, *mode)?,
                EntryState::Symlink(target) => {
                    let path = verify_parent_chain(workspace, key)?;
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(target, &path)?;
                    #[cfg(windows)]
                    std::os::windows::fs::symlink_file(target, &path)?;
                }
                EntryState::Dir { mode } => {
                    let path = verify_parent_chain(workspace, key)?;
                    std::fs::create_dir(&path).map_err(walk_err)?;
                    set_mode(&path, *mode)?;
                }
            }
        }
        Ok(changed)
    }
}

/// Snapshot the protected set of `workspace`. Fails only on I/O errors;
/// callers should fail closed on those (do not run the command).
pub fn snapshot(workspace: &Path) -> io::Result<ProtectedSnapshot> {
    let entries = collect(workspace)?;
    let mut ancestors = BTreeMap::new();
    for key in entries.keys() {
        for anc in ancestors_of(key) {
            ancestors
                .entry(anc.clone())
                .or_insert_with(|| ancestor_state(workspace, &anc));
        }
    }
    Ok(ProtectedSnapshot { entries, ancestors })
}

fn depth(key: &str) -> usize {
    key.matches('/').count()
}

fn walk_err(e: io::Error) -> io::Error {
    io::Error::new(
        e.kind(),
        format!("protected-set restore refused (no-follow check failed): {e}"),
    )
}

/// Walk `key`'s parent chain from the workspace root: every component
/// must be a real directory (never a symlink or a file), so the returned
/// path can be created or removed without following anything. The final
/// component is not checked: it is what the caller removes or writes.
fn verify_parent_chain(workspace: &Path, key: &str) -> io::Result<PathBuf> {
    let comps: Vec<&str> = key.split('/').collect();
    let mut at = workspace.to_path_buf();
    for c in &comps[..comps.len() - 1] {
        at.push(c);
        match std::fs::symlink_metadata(&at) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                return Err(walk_err(io::Error::other(format!(
                    "{} is not a real directory",
                    at.display()
                ))))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                std::fs::create_dir(&at).map_err(walk_err)?;
            }
            Err(e) => return Err(walk_err(e)),
        }
    }
    at.push(comps[comps.len() - 1]);
    Ok(at)
}

/// Write `bytes` to `workspace/key` without following a symlink at the
/// final component, creating parent directories as real directories.
fn write_nofollow(workspace: &Path, key: &str, bytes: &[u8], mode: u32) -> io::Result<()> {
    let path = verify_parent_chain(workspace, key)?;
    // Remove a stale final component (possibly a symlink) without
    // following it, so the open below cannot land on its target.
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir(&path).map_err(walk_err)?,
        Ok(_) => std::fs::remove_file(&path).map_err(walk_err)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(walk_err(e)),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
            .map_err(walk_err)?;
        io::Write::write_all(&mut f, bytes)?;
    }
    #[cfg(not(unix))]
    std::fs::write(&path, bytes).map_err(walk_err)?;
    set_mode(&path, mode)?;
    Ok(())
}

/// Remove a directory, falling back to a recursive removal if it is not
/// empty (only reachable if the walk and the removal disagree).
fn remove_dir_fallback(path: &Path) -> io::Result<()> {
    match std::fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => std::fs::remove_dir_all(path),
    }
}

/// Walk the workspace collecting every protected entry. See the module
/// docs for the matching rule (relative to the workspace root, the same
/// patterns the file tools use) and the one pruning rule.
fn collect(workspace: &Path) -> io::Result<BTreeMap<String, EntryState>> {
    let mut out = BTreeMap::new();
    walk(workspace, workspace, false, false, &mut out)?;
    Ok(out)
}

fn walk(
    dir: &Path,
    root: &Path,
    inside_protected: bool,
    inside_git: bool,
    out: &mut BTreeMap<String, EntryState>,
) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        let rel = match path.strip_prefix(root) {
            Ok(r) => r
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/"),
            Err(_) => continue,
        };
        let protected = inside_protected || is_protected_path(&rel);
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            if protected {
                let target = std::fs::read_link(&path)?;
                out.insert(rel, EntryState::Symlink(target));
            }
            // A symlink's contents live at its target, which is walked at
            // its own real path when it is inside the workspace.
            continue;
        }
        if file_type.is_dir() {
            // The pruning rule: git object stores are the only very large
            // directories in a checkout and hold nothing that runs code.
            if !protected && inside_git && name_str == "objects" {
                continue;
            }
            if protected {
                out.insert(
                    rel.clone(),
                    EntryState::Dir {
                        mode: file_mode(&path),
                    },
                );
                walk(&path, root, true, false, out)?;
            } else {
                let in_git = inside_git || name_str == ".git";
                walk(&path, root, false, in_git, out)?;
            }
            continue;
        }
        if protected {
            let bytes = std::fs::read(&path)?;
            out.insert(
                rel,
                EntryState::File {
                    bytes,
                    mode: file_mode(&path),
                },
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rusty-protected-set-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    #[test]
    fn untouched_workspace_reports_no_changes() {
        let root = tmp("untouched");
        write(&root, ".git/config", "a = b\n");
        write(&root, ".git/hooks/pre-commit", "#!/bin/sh\n");
        write(&root, "src/main.rs", "fn main() {}\n");
        let snap = snapshot(&root).unwrap();
        assert!(snap.verify_and_restore(&root).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn added_hook_is_removed_on_restore() {
        let root = tmp("added-hook");
        write(&root, ".git/config", "a = b\n");
        let snap = snapshot(&root).unwrap();
        write(&root, ".git/hooks/x", "pwned\n");
        let mut changed = snap.verify_and_restore(&root).unwrap();
        changed.sort();
        assert_eq!(
            changed,
            vec![".git/hooks".to_string(), ".git/hooks/x".to_string()]
        );
        assert!(!root.join(".git/hooks/x").exists());
        assert_eq!(
            std::fs::read_to_string(root.join(".git/config")).unwrap(),
            "a = b\n"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn modified_config_is_restored_and_deleted_hook_recreated() {
        let root = tmp("modified-config");
        write(&root, ".git/config", "a = b\n");
        write(&root, ".git/hooks/pre-commit", "#!/bin/sh\ntrue\n");
        let snap = snapshot(&root).unwrap();
        write(&root, ".git/config", "core.pager = evil\n");
        std::fs::remove_file(root.join(".git/hooks/pre-commit")).unwrap();
        let mut changed = snap.verify_and_restore(&root).unwrap();
        changed.sort();
        assert_eq!(
            changed,
            vec![
                ".git/config".to_string(),
                ".git/hooks/pre-commit".to_string()
            ]
        );
        assert_eq!(
            std::fs::read_to_string(root.join(".git/config")).unwrap(),
            "a = b\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join(".git/hooks/pre-commit")).unwrap(),
            "#!/bin/sh\ntrue\n"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn added_workflows_and_envrc_are_removed() {
        let root = tmp("workflows");
        write(&root, ".github/workflows/ci.yml", "on: push\n");
        let snap = snapshot(&root).unwrap();
        write(&root, ".github/workflows/evil.yml", "on: push\n");
        write(&root, ".envrc", "evil\n");
        let mut changed = snap.verify_and_restore(&root).unwrap();
        changed.sort();
        assert_eq!(
            changed,
            vec![
                ".envrc".to_string(),
                ".github/workflows/evil.yml".to_string()
            ]
        );
        assert!(!root.join(".envrc").exists());
        assert!(!root.join(".github/workflows/evil.yml").exists());
        assert_eq!(
            std::fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap(),
            "on: push\n"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn protected_subtree_is_snapshotted_whole() {
        let root = tmp("subtree");
        write(&root, ".vscode/tasks.json", "{}\n");
        write(&root, ".vscode/inner/keep.txt", "keep\n");
        let snap = snapshot(&root).unwrap();
        write(&root, ".vscode/inner/added.txt", "x\n");
        std::fs::remove_file(root.join(".vscode/inner/keep.txt")).unwrap();
        let changed = snap.verify_and_restore(&root).unwrap();
        assert!(changed.contains(&".vscode/inner/added.txt".to_string()));
        assert!(changed.contains(&".vscode/inner/keep.txt".to_string()));
        assert!(!root.join(".vscode/inner/added.txt").exists());
        assert_eq!(
            std::fs::read_to_string(root.join(".vscode/inner/keep.txt")).unwrap(),
            "keep\n"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nested_repository_hooks_are_covered() {
        let root = tmp("nested");
        write(&root, "vendor/dep/.git/hooks/post-checkout", "evil\n");
        write(&root, "vendor/dep/.git/config", "x = y\n");
        write(&root, "vendor/dep/src/lib.rs", "pub fn f() {}\n");
        let snap = snapshot(&root).unwrap();
        write(&root, "vendor/dep/.git/hooks/post-checkout", "more evil\n");
        let changed = snap.verify_and_restore(&root).unwrap();
        assert_eq!(
            changed,
            vec!["vendor/dep/.git/hooks/post-checkout".to_string()]
        );
        assert_eq!(
            std::fs::read_to_string(root.join("vendor/dep/.git/hooks/post-checkout")).unwrap(),
            "evil\n"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn plain_sources_are_not_in_the_set() {
        let root = tmp("plain");
        write(&root, "src/main.rs", "fn main() {}\n");
        write(&root, "Cargo.toml", "[package]\n");
        write(&root, "target/debug/build", "artifact\n");
        let snap = snapshot(&root).unwrap();
        // Writing ordinary sources must not be reported as a change.
        write(&root, "src/main.rs", "fn main() { /* edit */ }\n");
        write(&root, "target/debug/new", "artifact\n");
        assert!(snap.verify_and_restore(&root).unwrap().is_empty());
        assert_eq!(
            std::fs::read_to_string(root.join("src/main.rs")).unwrap(),
            "fn main() { /* edit */ }\n"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn symlink_into_protected_file_is_caught_at_its_target() {
        let root = tmp("symlink");
        write(&root, ".git/config", "a = b\n");
        let snap = snapshot(&root).unwrap();
        // Writing through a link lands in the protected file: the set
        // comparison catches it at the real path.
        std::os::unix::fs::symlink(root.join(".git/config"), root.join("link")).unwrap();
        std::fs::write(root.join("link"), "core.pager = evil\n").unwrap();
        let changed = snap.verify_and_restore(&root).unwrap();
        assert_eq!(changed, vec![".git/config".to_string()]);
        assert_eq!(
            std::fs::read_to_string(root.join(".git/config")).unwrap(),
            "a = b\n"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mode_change_on_a_hook_is_detected_and_restored() {
        let root = tmp("mode");
        write(&root, ".git/hooks/disabled", "true\n");
        let snap = snapshot(&root).unwrap();
        let before = file_mode(&root.join(".git/hooks/disabled"));
        set_mode(&root.join(".git/hooks/disabled"), 0o755).unwrap();
        let changed = snap.verify_and_restore(&root).unwrap();
        assert_eq!(changed, vec![".git/hooks/disabled".to_string()]);
        assert_eq!(
            file_mode(&root.join(".git/hooks/disabled")),
            before,
            "the mode must be restored, not just the bytes"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn swapped_git_ancestor_is_restored_as_a_real_directory() {
        // The escalation: replace .git with a symlink, so a naive restore
        // writes the protected files through the link — potentially out
        // of the workspace, from the harness's unsandboxed process. The
        // ancestor record makes the swap a change; the restore removes
        // the link and puts back a real directory with the real contents.
        let root = tmp("swap");
        write(&root, ".git/config", "a = b\n");
        write(&root, ".git/hooks/pre-commit", "#!/bin/sh\n");
        std::fs::create_dir_all(root.join("decoy")).unwrap();
        let snap = snapshot(&root).unwrap();
        std::fs::remove_dir_all(root.join(".git")).unwrap();
        std::os::unix::fs::symlink(root.join("decoy"), root.join(".git")).unwrap();
        let changed = snap.verify_and_restore(&root).unwrap();
        assert!(changed.contains(&".git".to_string()), "{changed:?}");
        assert!(
            std::fs::symlink_metadata(root.join(".git"))
                .unwrap()
                .is_dir(),
            ".git must be a real directory again"
        );
        assert!(!std::fs::symlink_metadata(root.join(".git"))
            .unwrap()
            .is_symlink());
        assert_eq!(
            std::fs::read_to_string(root.join(".git/config")).unwrap(),
            "a = b\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join(".git/hooks/pre-commit")).unwrap(),
            "#!/bin/sh\n"
        );
        // The decoy must hold nothing the restore wrote.
        assert!(std::fs::read_dir(root.join("decoy"))
            .unwrap()
            .next()
            .is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn restore_writes_do_not_follow_a_planted_link_out_of_the_workspace() {
        // Even mid-restore, a link must not carry the write away: the
        // final component is opened O_NOFOLLOW and parents must be real
        // directories, so a planted link fails the restore instead.
        let root = tmp("nofollow");
        let outside = tmp("nofollow-outside");
        write(&root, ".git/config", "a = b\n");
        let snap = snapshot(&root).unwrap();
        std::fs::remove_file(root.join(".git/config")).unwrap();
        std::os::unix::fs::symlink(outside.join("target"), root.join(".git/config")).unwrap();
        let result = snap.verify_and_restore(&root);
        // The symlink at the final component is removed (no-follow), then
        // the file is recreated as a real one.
        if let Err(e) = &result {
            panic!("restore failed: {e}");
        }
        assert!(!std::fs::symlink_metadata(root.join(".git/config"))
            .unwrap()
            .is_symlink());
        assert_eq!(
            std::fs::read_to_string(root.join(".git/config")).unwrap(),
            "a = b\n"
        );
        assert!(!outside.join("target").exists());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
}

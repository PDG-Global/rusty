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
//! tools enforce. A protected directory is snapshotted whole (everything
//! under it is protected by the same pattern), a protected file as its
//! bytes, and a protected symlink as its target. Symlinks are never
//! followed while walking: whatever they point at is judged at its own
//! real path, which the walk reaches on its own when it is inside the
//! workspace.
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
    File(Vec<u8>),
    Symlink(PathBuf),
    Dir,
}

/// The protected set of a workspace at one moment in time.
#[derive(Debug, Clone)]
pub struct ProtectedSnapshot {
    /// Relative path (components joined with `/`) to its state.
    entries: BTreeMap<String, EntryState>,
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
        if changed.is_empty() {
            return Ok(Vec::new());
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
            if matches!(cur, EntryState::Dir) {
                remove_dir_fallback(&path)?;
            } else {
                let _ = std::fs::remove_file(&path);
            }
            if self.entries.contains_key(key) {
                to_recreate.push(key);
            }
        }

        // Recreate what the command deleted or altered, shallowest first.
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
            let path = workspace.join(key);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            match state {
                EntryState::File(bytes) => std::fs::write(&path, bytes)?,
                EntryState::Symlink(target) => {
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(target, &path)?;
                    #[cfg(windows)]
                    std::os::windows::fs::symlink_file(target, &path)?;
                }
                EntryState::Dir => std::fs::create_dir_all(&path)?,
            }
        }
        Ok(changed)
    }
}

/// Snapshot the protected set of `workspace`. Fails only on I/O errors;
/// callers should fail closed on those (do not run the command).
pub fn snapshot(workspace: &Path) -> io::Result<ProtectedSnapshot> {
    Ok(ProtectedSnapshot {
        entries: collect(workspace)?,
    })
}

fn depth(key: &str) -> usize {
    key.matches('/').count()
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
                out.insert(rel.clone(), EntryState::Dir);
                walk(&path, root, true, false, out)?;
            } else {
                let in_git = inside_git || name_str == ".git";
                walk(&path, root, false, in_git, out)?;
            }
            continue;
        }
        if protected {
            let bytes = std::fs::read(&path)?;
            out.insert(rel, EntryState::File(bytes));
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
        let changed = snap.verify_and_restore(&root).unwrap();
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
}

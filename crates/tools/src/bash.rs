// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

use async_trait::async_trait;
use rusty_core::{PermissionLevel, RustyError};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;
use tracing::{debug, warn};

use crate::{Tool, ToolContext, ToolResult};

/// Maximum characters for bash output before truncation.
/// Truncation happens at line boundaries to keep output readable.
const MAX_BASH_OUTPUT: usize = 10_000;

/// Truncate text at a line boundary, keeping the first `max_chars` characters
/// worth of complete lines. Appends a truncation notice with total size.
fn smart_truncate(text: &str, max_chars: usize) -> String {
    if text.len() <= max_chars {
        return text.to_string();
    }

    // Find a safe byte boundary at or before max_chars to avoid panicking
    // when max_chars lands inside a multi-byte UTF-8 character.
    let safe = text.floor_char_boundary(max_chars);
    let slice = &text[..safe];
    let cut_at = slice.rfind('\n').unwrap_or(safe);

    format!(
        "{}\n\n... (output truncated, showing {} of {} chars, {} lines omitted)",
        &text[..cut_at],
        cut_at,
        text.len(),
        text[cut_at..].lines().count(),
    )
}

/// Extract path-like tokens from a shell command string.
///
/// Returns tokens that look like file paths: absolute paths, paths starting with
/// `./` or `../`, or paths starting with `~`. Handles single and double quotes.
/// Does NOT resolve shell variables, globs, or subshell expansions — those are
/// deliberately excluded since we can't resolve them statically.
fn extract_path_tokens(command: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        match chars[i] {
            '\'' if !in_double_quote => {
                in_single_quote = !in_single_quote;
                i += 1;
            }
            '"' if !in_single_quote => {
                in_double_quote = !in_double_quote;
                i += 1;
            }
            ' ' | '\t' | '\n' if !in_single_quote && !in_double_quote => {
                if !current.is_empty() {
                    tokens.push(current.clone());
                    current.clear();
                }
                i += 1;
            }
            _ => {
                current.push(chars[i]);
                i += 1;
            }
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }

    // Filter to path-like tokens
    tokens.into_iter().filter(|t| is_path_like(t)).collect()
}

/// Whether a token should be treated as a filesystem path for checking:
/// absolute, home-relative, dot-relative, a bare `..`, or any token containing
/// a `/` separator or `..` component (such tokens can escape through `..`
/// traversal or symlinks). URL-shaped tokens are not paths.
fn is_path_like(token: &str) -> bool {
    if token.starts_with('/') || token.starts_with('~') {
        return true;
    }
    if token == ".." || token.starts_with("../") || token.starts_with("./") {
        return true;
    }
    if token.contains("://") {
        return false;
    }
    token.contains('/')
}

/// Whether a word carries shell syntax that defeats static path analysis:
/// brace and ANSI-C expansion, globs, escapes, parameter/command expansion,
/// and non-`~/` tilde forms. Path-like words in this shape fail closed.
fn has_shell_syntax(word: &str) -> bool {
    if word.contains(['{', '}', '*', '?', '[', ']', '\\', '$', '`']) {
        return true;
    }
    word.starts_with('~') && word != "~" && !word.starts_with("~/")
}

/// Remove backslash escapes (`\x` -> `x`) so the real word shape is visible.
fn unescape_backslashes(word: &str) -> String {
    let mut out = String::new();
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Device paths that are always safe to read or write.
fn is_allowed_path(path: &Path) -> bool {
    matches!(
        path.to_str(),
        Some("/dev/null") | Some("/dev/stdout") | Some("/dev/stderr")
    )
}

/// Resolve a path token against the working directory, handling `~` expansion.
fn resolve_path_token(token: &str, working_dir: &Path) -> PathBuf {
    if let Some(rest) = token.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    } else if token == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    }

    let raw = PathBuf::from(token);
    if raw.is_absolute() {
        raw
    } else {
        working_dir.join(raw)
    }
}

/// Normalize a path by resolving `.` and `..` components without requiring
/// the path to exist on disk. Unlike `canonicalize()`, this does not resolve
/// symlinks — it only collapses redundant components. Used only for paths
/// that are already known to have no existing symlinked prefix.
fn normalize_path(path: &Path) -> PathBuf {
    let mut components = Vec::new();
    for comp in path.components() {
        match comp {
            std::path::Component::ParentDir => {
                if let Some(last) = components.last() {
                    if !matches!(last, std::path::Component::RootDir | std::path::Component::ParentDir) {
                        components.pop();
                        continue;
                    }
                }
                components.push(comp);
            }
            std::path::Component::CurDir => continue,
            _ => components.push(comp),
        }
    }
    components.iter().collect()
}

/// Split a shell command into segments, each carrying the boundary kind that
/// precedes it: 0 = same shell (`;`, `&&`, `||`, newline, start), 1 = subshell
/// (`|`, `&`), 2 = group open (`(`), 3 = group close (`)`). Directory changes
/// only persist within a shell context: boundaries 1-3 restore the directory
/// their context started in. Backslash escapes are honoured (`\"` is not a
/// quote) and `#` comments are dropped outside quotes (a comment ends at the
/// newline, which still separates segments).
fn split_segments(command: &str) -> Vec<(String, u8)> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut boundary: u8 = 0;
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // Backslash escapes outside single quotes: take the next char raw.
        if c == '\\' && !in_single {
            current.push(c);
            if let Some(&n) = chars.get(i + 1) {
                current.push(n);
            }
            i += 2;
            continue;
        }
        // `#` comments outside quotes start at a word boundary.
        if c == '#' && !in_single && !in_double {
            let prev = chars.get(i.wrapping_sub(1)).copied();
            let at_word_start = match prev {
                None => true,
                Some(p) => p.is_whitespace() || matches!(p, ';' | '&' | '|' | '(' | ')' | '<' | '>'),
            };
            if at_word_start {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue; // the newline itself is processed as a separator
            }
        }
        let split: Option<(u8, usize)> = match c {
            '\'' if !in_double => {
                in_single = !in_single;
                current.push(c);
                i += 1;
                continue;
            }
            '"' if !in_single => {
                in_double = !in_double;
                current.push(c);
                i += 1;
                continue;
            }
            ';' | '\n' if !in_single && !in_double => Some((0, 1)),
            '(' if !in_single && !in_double => Some((2, 1)),
            ')' if !in_single && !in_double => Some((3, 1)),
            '&' if !in_single && !in_double => {
                // `>&` is a redirect suffix, not a boundary.
                if chars.get(i.wrapping_sub(1)) == Some(&'>') {
                    current.push(c);
                    i += 1;
                    continue;
                }
                if chars.get(i + 1) == Some(&'&') {
                    Some((0, 2)) // && keeps the shell context
                } else {
                    Some((1, 1)) // single & : background subshell
                }
            }
            '|' if !in_single && !in_double => {
                if chars.get(i + 1) == Some(&'|') {
                    Some((0, 2)) // || keeps the shell context
                } else {
                    Some((1, 1)) // single | : pipeline subshell
                }
            }
            _ => {
                current.push(c);
                i += 1;
                continue;
            }
        };
        if let Some((kind, consume)) = split {
            segments.push((std::mem::take(&mut current), boundary));
            boundary = kind;
            i += consume;
        }
    }
    segments.push((current, boundary));
    segments
}

/// Split a command segment into words, stripping quotes. Backslash escapes
/// are honoured (`\"` is a literal quote character, not a quote toggle) and
/// kept in the word for the later unescape pass.
fn split_words(segment: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = segment.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if !in_single => {
                current.push(c);
                if let Some(&n) = chars.peek() {
                    current.push(n);
                    chars.next();
                }
            }
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            ' ' | '\t' if !in_single && !in_double => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(c),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// Extract every redirect target from a segment: `<`, `>`, `>>`, `>|`,
/// `&>` and `N>` forms. Heredoc and here-string introducers (`<<`, `<<<`)
/// carry no filesystem target and are skipped.
fn extract_redirect_targets(segment: &str) -> Vec<String> {
    fn take_target(bytes: &[u8], start: usize) -> (String, usize) {
        let mut j = start;
        while j < bytes.len() && bytes[j] == b' ' {
            j += 1;
        }
        let mut target = String::new();
        while j < bytes.len()
            && !matches!(
                bytes[j],
                b' ' | b'\t' | b'\n' | b'|' | b';' | b'&' | b'<' | b'>' | b'(' | b')'
            )
        {
            if bytes[j] == b'\'' || bytes[j] == b'"' {
                let quote = bytes[j];
                j += 1;
                while j < bytes.len() && bytes[j] != quote {
                    target.push(bytes[j] as char);
                    j += 1;
                }
            } else {
                target.push(bytes[j] as char);
            }
            j += 1;
        }
        (target, j)
    }

    let mut targets = Vec::new();
    let bytes = segment.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    while i < len {
        match bytes[i] {
            b'\'' if !in_double => {
                in_single = !in_single;
                i += 1;
            }
            b'"' if !in_single => {
                in_double = !in_double;
                i += 1;
            }
            b'\\' if !in_single && !in_double => {
                i += 2; // escaped char: never an operator
            }
            b'<' if !in_single && !in_double => {
                if bytes.get(i + 1) == Some(&b'<') {
                    i += 2; // heredoc / here-string: no filesystem target
                    continue;
                }
                if bytes.get(i + 1) == Some(&b'>') {
                    // `<>` read-write redirect: a real filesystem target.
                    let (t, j) = take_target(bytes, i + 2);
                    if !t.is_empty() {
                        targets.push(t);
                    }
                    i = j; // re-examine the terminator: it may be an operator
                    continue;
                }
                let (t, j) = take_target(bytes, i + 1);
                if !t.is_empty() {
                    targets.push(t);
                }
                i = j;
                continue;
            }
            b'>' if !in_single && !in_double => {
                let mut j = i + 1;
                while matches!(bytes.get(j), Some(&b'>') | Some(&b'|')) {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'&') {
                    let after = bytes.get(j + 1).copied();
                    if matches!(after, Some(d) if d.is_ascii_digit()) || after == Some(b'>') {
                        // `>&2` fd duplicate; `>&>` handled by the &-form below
                    } else {
                        j += 1; // `>&file` redirects both streams to the file
                    }
                }
                let (t, j) = take_target(bytes, j);
                if !t.is_empty() {
                    targets.push(t);
                }
                i = j;
                continue;
            }
            b'&' if !in_single && !in_double && bytes.get(i + 1) == Some(&b'>') => {
                let mut j = i + 2;
                while matches!(bytes.get(j), Some(&b'>') | Some(&b'|')) {
                    j += 1;
                }
                let (t, j) = take_target(bytes, j);
                if !t.is_empty() {
                    targets.push(t);
                }
                i = j;
                continue;
            }
            _ => i += 1,
        }
    }
    targets
}

/// Maximum symlink hops followed while resolving a candidate before giving up
/// (the kernel's own limit before ELOOP).
const MAX_SYMLINK_HOPS: u32 = 40;

/// Containment check for a resolved candidate path. Symlinks are resolved
/// before `..` is collapsed: existing paths are canonicalized exactly as the
/// kernel would; a final component that is a dangling symlink is resolved to
/// its target (the kernel resolves the link when the file is opened, and may
/// create or read the target); for not-yet-existing paths the nearest existing
/// ancestor is canonicalized and the remaining components are applied
/// lexically (they cannot be symlinks). Unresolvable candidates fail closed.
fn check_containment(candidate: &Path, canon_working: &Path) -> Result<(), RustyError> {
    check_containment_hops(candidate, canon_working, 0)
}

fn check_containment_hops(
    candidate: &Path,
    canon_working: &Path,
    hops: u32,
) -> Result<(), RustyError> {
    if is_allowed_path(candidate) {
        return Ok(());
    }
    if let Ok(canon) = candidate.canonicalize() {
        if canon.starts_with(canon_working) {
            return Ok(());
        }
        return Err(outside_error(&candidate.display().to_string(), canon_working));
    }
    // The candidate does not fully exist. If its final entry is a dangling
    // symlink, the kernel still resolves the link when the file is opened (a
    // write creates the target outside the workspace): follow the link and
    // judge the target, one hop at a time. A link chain that does not
    // terminate fails closed.
    if let Ok(meta) = candidate.symlink_metadata() {
        if meta.file_type().is_symlink() {
            if hops >= MAX_SYMLINK_HOPS {
                return Err(RustyError::Tool(format!(
                    "Access denied: '{}' is a symlink chain that cannot be resolved",
                    candidate.display()
                )));
            }
            let target = candidate.read_link().map_err(|e| {
                RustyError::Tool(format!(
                    "Access denied: symlink '{}' cannot be resolved: {e}",
                    candidate.display()
                ))
            })?;
            let joined = if target.is_absolute() {
                target
            } else {
                match candidate.parent() {
                    Some(parent) => parent.join(&target),
                    None => target,
                }
            };
            return check_containment_hops(&joined, canon_working, hops + 1);
        }
    }
    // Not fully existing: resolve the nearest existing ancestor, then apply
    // the remaining components lexically (they cannot be symlinks — they do
    // not exist) and check the merged path.
    let mut cursor = candidate.to_path_buf();
    while let Some(parent) = cursor.parent() {
        if parent.as_os_str().is_empty() {
            break;
        }
        if let Ok(canon_parent) = parent.canonicalize() {
            let tail_len = candidate.components().count() - parent.components().count();
            let mut merged = canon_parent.clone();
            for comp in candidate.components().skip(parent.components().count()) {
                let _ = tail_len;
                merged.push(comp);
            }
            let normalized = normalize_path(&merged);
            if normalized.starts_with(canon_working) {
                return Ok(());
            }
            return Err(outside_error(&candidate.display().to_string(), canon_working));
        }
        cursor = parent.to_path_buf();
    }
    // Fail closed: nothing about this candidate could be verified.
    Err(RustyError::Tool(format!(
        "Access denied: '{}' cannot be verified to be inside the working directory ({})",
        candidate.display(),
        canon_working.display()
    )))
}

/// A bare name (no `/`) resolves against the directory the command runs in —
/// and it can still lead outside the workspace: if the name exists there and
/// is a symlink, its target must also stay inside. Dangling links are resolved
/// through `read_link`; a link that cannot be resolved fails closed. Regular
/// entries and names that do not exist cannot point outside, so they pass.
fn check_bare_name(name: &str, dir: &Path, canon_working: &Path) -> Result<(), RustyError> {
    if name.is_empty() || name == "." || name.contains('/') {
        return Ok(());
    }
    let candidate = dir.join(name);
    let Ok(meta) = std::fs::symlink_metadata(&candidate) else {
        return Ok(());
    };
    if !meta.file_type().is_symlink() {
        return Ok(());
    }
    check_containment(&candidate, canon_working)
}

fn outside_error(path: &str, canon_working: &Path) -> RustyError {
    RustyError::Tool(format!(
        "Access denied: '{}' is outside the working directory ({})",
        path,
        canon_working.display()
    ))
}

/// Check if a bash command references paths outside the working directory.
///
/// This is a lightweight check — it catches the most common cases:
/// - Absolute paths outside the working dir (e.g., `/etc/passwd`)
/// - `..` escapes, including `..` components embedded mid-path (`a/../../x`)
/// - Every redirect target (`<`, `>`, `>>`, `>|`, `&>`, `N>`), and redirect
///   targets built from shell expansions, whose destination is unknowable
/// - `~` paths that expand outside the working dir
/// - Directory changes (`cd`, `pushd`, `popd`) as the command word of a
///   segment: their targets are checked like paths, flags and shell syntax in
///   targets are rejected, and later segments resolve against the resulting
///   directory. Directory changes in subshell contexts (`|`, `&`, `( … )`)
///   do not rebase later segments.
/// - Path-like words carrying shell syntax (braces, globs, escapes, `$'…'`,
///   `~user`) fail closed; `--opt=/path` and `-o../path` values are checked
///   as paths. The system temp dir is NOT exempt: `mktemp` templates under
///   `/tmp` stay blocked (a deliberate narrow-sandbox policy choice).
///
/// It does NOT catch:
/// - Read paths constructed via shell variables or subshells
/// - Scripts run through interpreters (`bash -c`, `python -c`, ...)
///
/// Returns `Ok(())` if paths look safe, or `Err` with the offending path.
fn check_bash_paths(command: &str, working_dir: &Path) -> Result<(), RustyError> {
    let canon_working = working_dir.canonicalize().map_err(|e| {
        RustyError::Tool(format!("Cannot resolve working directory: {e}"))
    })?;

    // Directory tracking across segments. `group_start` is the directory at
    // the start of the current subshell group; `|`, `&`, `(`, `)` boundaries
    // reset the tracked directory back to it (directory changes in subshell
    // contexts do not persist).
    let mut cwd = canon_working.clone();
    let mut group_start = cwd.clone();
    let mut group_stack: Vec<PathBuf> = Vec::new();

    for (segment, boundary) in split_segments(command) {
        match boundary {
            1 => cwd = group_start.clone(),
            2 => {
                group_stack.push(group_start.clone());
                group_start = cwd.clone();
            }
            3 => {
                if let Some(prev) = group_stack.pop() {
                    group_start = prev;
                    cwd = group_start.clone();
                }
            }
            _ => {}
        }
        let words = split_words(&segment);
        // Redirects and words resolve against the directory from BEFORE any
        // `cd` in this segment: bash opens redirects before the command runs.
        let seg_cwd = cwd.clone();
        let mut consumed_word: Option<usize> = None;
        let command_word = words.first().map(String::as_str).unwrap_or("");

        // Directory-change handling: only as the segment's command word.
        match command_word {
            "popd" => {
                return Err(RustyError::Tool(
                    "Access denied: 'popd' changes to an unknown directory".into(),
                ));
            }
            "cd" | "pushd" => {
                let target = words.get(1).filter(|t| !t.is_empty()).ok_or_else(|| {
                    RustyError::Tool(format!(
                        "Access denied: '{command_word}' without an explicit in-workspace \
                         target changes to an unknown directory"
                    ))
                })?;
                if target.starts_with('-') {
                    return Err(RustyError::Tool(format!(
                        "Access denied: '{command_word} {target}' — flags and previous-directory \
                         forms are not checked statically"
                    )));
                }
                if has_shell_syntax(target) {
                    return Err(RustyError::Tool(format!(
                        "Access denied: '{command_word}' target '{target}' contains shell \
                         syntax and its destination cannot be checked"
                    )));
                }
                let resolved = resolve_path_token(target, &cwd);
                check_containment(&resolved, &canon_working)?;
                cwd = resolved
                    .canonicalize()
                    .unwrap_or_else(|_| normalize_path(&resolved));
                // Directory change persists across `;`, `&&`, `||`, newline.
                // Redirects in the same segment are still checked below; only
                // the consumed target word is skipped in the word pass.
                consumed_word = Some(1);
            }
            _ => {}
        }

        // Every redirect target in the segment.
        for target in extract_redirect_targets(&segment) {
            if target.contains('$') || target.contains('`') {
                return Err(RustyError::Tool(format!(
                    "Access denied: redirect target '{}' is built from a shell expansion \
                     and its destination cannot be checked",
                    target
                )));
            }
            if has_shell_syntax(&target) {
                return Err(RustyError::Tool(format!(
                    "Access denied: redirect target '{}' contains shell syntax and its \
                     destination cannot be checked",
                    target
                )));
            }
            let resolved = resolve_path_token(&target, &seg_cwd);
            check_containment(&resolved, &canon_working)?;
        }

        // Every word: option values and path-like words.
        for (widx, word) in words.iter().enumerate() {
            if consumed_word == Some(widx) {
                continue; // already checked as a directory-change target
            }
            // Bare names resolve against the directory the command runs in —
            // except the command word itself, which is found through PATH, not
            // in the tracked directory.
            let check_names = widx != 0;
            let value: Option<String> = if let Some(rest) = word.strip_prefix("--") {
                // `--opt=value`: the value may be a path.
                rest.split_once('=')
                    .map(|(_, v)| v.to_string())
                    .filter(|v| !v.is_empty())
            } else if word.starts_with('-') && word.len() > 1 {
                // Glued short option: `-ovalue`.
                let rest = &word[1..];
                let cut = rest
                    .char_indices()
                    .find(|(_, c)| !c.is_ascii_alphabetic())
                    .map(|(i, _)| i)
                    .unwrap_or(rest.len());
                Some(rest[cut..].to_string()).filter(|v| !v.is_empty())
            } else {
                // Backslash escapes hide the real shape (`.\.` is `..`).
                let unescaped = unescape_backslashes(word);
                if is_path_like(&unescaped) {
                    Some(unescaped)
                } else if has_shell_syntax(word) && is_path_like(word) {
                    return Err(RustyError::Tool(format!(
                        "Access denied: '{}' contains shell syntax and its destination \
                         cannot be checked",
                        word
                    )));
                } else {
                    None
                }
            };
            let Some(value) = value else {
                // Non-path words: fail closed on dot-globs (`.?`, `.*`), which
                // older shells expand to include `..`.
                if !is_path_like(word) {
                    let unescaped = unescape_backslashes(word);
                    if unescaped.starts_with('.') && has_shell_syntax(&unescaped) {
                        return Err(RustyError::Tool(format!(
                            "Access denied: glob '{}' may expand to include `..` and \
                             cannot be checked",
                            word
                        )));
                    }
                    // A bare name can still be a symlink leading outside the
                    // workspace (e.g. shipped in a cloned repository).
                    if check_names && !has_shell_syntax(&unescaped) {
                        check_bare_name(&unescaped, &seg_cwd, &canon_working)?;
                    }
                }
                continue;
            };
            if has_shell_syntax(&value) {
                return Err(RustyError::Tool(format!(
                    "Access denied: '{}' contains shell syntax and its destination \
                     cannot be checked",
                    word
                )));
            }
            if !is_path_like(&value) {
                // Option values are bare names too: a symlink found under the
                // checked name is followed to its target.
                if check_names {
                    check_bare_name(&value, &seg_cwd, &canon_working)?;
                }
                continue;
            }
            let resolved = resolve_path_token(&value, &seg_cwd);
            check_containment(&resolved, &canon_working)?;
        }    }

    Ok(())
}

/// One-time notice flag: the pending-platform sandbox warning is appended to
/// the first sandboxed result only, never to every command.
static PENDING_SANDBOX_NOTIFIED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub struct BashTool;

#[async_trait]
impl Tool for BashTool {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        "Execute a shell command and return its output. Use for running tests, building, git commands, and system operations. Path arguments and redirect targets are checked; commands referencing paths outside the working directory will be rejected."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "The bash command to execute"
                },
                "timeout": {
                    "type": "integer",
                    "description": "Optional timeout in seconds (default: 120)"
                }
            },
            "required": ["command"]
        })
    }

    fn permission_level(&self) -> PermissionLevel {
        PermissionLevel::Execute
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> Result<ToolResult, RustyError> {
        let command = input["command"]
            .as_str()
            .ok_or_else(|| RustyError::Tool("Missing 'command' parameter".into()))?;

        let timeout_secs = input["timeout"].as_u64().unwrap_or(120);

        // Check for paths outside the working directory before executing.
        // Bypass mode skips this restriction — the user explicitly opted in.
        if ctx.permission_mode != rusty_core::PermissionMode::BypassPermissions {
            check_bash_paths(command, &ctx.working_dir)?;
        }

        debug!("Executing bash command: {command}");

        // Yolo guard: the prompts that used to catch a command rewriting
        // the paths that earn code execution later (.git/config, hooks, CI
        // workflows) are gone under yolo, so the protected set is
        // snapshotted before the command and compared after it. Fail
        // closed: without the snapshot the command does not run.
        let guard = if ctx.approval_mode == rusty_core::permissions::ApprovalMode::Yolo {
            Some(rusty_core::protected_set::snapshot(&ctx.working_dir).map_err(|e| {
                RustyError::Tool(format!(
                    "Command not executed (protected-set snapshot failed): {e}"
                ))
            })?)
        } else {
            None
        };

        // The bare-repository guard (git_env::git_safety_env) and the
        // process group are applied per path below: the sandboxed path
        // clears the environment (so the guard must be re-applied after)
        // and its pre-exec hook calls setsid() (which already gives the
        // process group, and fails on a process-group leader — so no
        // process_group(0) there).
        let mut cmd = Command::new("bash");
        cmd.arg("-c")
            .arg(command)
            .current_dir(&ctx.working_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        // OS-level sandbox: explicit child environment plus kernel
        // enforcement where the platform has a mechanism (design:
        // docs/design/os-sandboxing.md). Bypass mode opts out entirely.
        // Fail-closed: if the sandbox cannot be applied, the command does
        // not run. Network is denied until the opt-in setting is wired.
        let mut sandbox_note: Option<&'static str> = None;
        // Held until the command has finished: the private temp root must
        // outlive the child but must not outlive the call.
        let mut _temp_guard: Option<tempfile::TempDir> = None;
        if ctx.permission_mode != rusty_core::PermissionMode::BypassPermissions {
            let canon = ctx.working_dir.canonicalize().map_err(|e| {
                rusty_core::RustyError::Tool(format!(
                    "Sandbox: cannot resolve working directory {}: {e}",
                    ctx.working_dir.display()
                ))
            })?;
            let mut host_env: Vec<(std::ffi::OsString, std::ffi::OsString)> =
                std::env::vars_os().collect();
            // A private temp root per command: a shared /tmp is an IPC
            // surface the sandbox should not hand out, and the host's
            // TMPDIR is not the command's to own either — only this
            // directory is granted. A random 0700 directory, removed when
            // the command finishes. When the host names a TMPDIR, the
            // private root is created inside it (the user's chosen
            // filesystem); nothing ever grants the host directory itself.
            let host_tmpdir = host_env
                .iter()
                .find(|(k, _)| k == "TMPDIR")
                .map(|(_, v)| std::path::PathBuf::from(v));
            let mut builder = tempfile::Builder::new();
            builder.prefix("rusty-sb-");
            let tmp = match &host_tmpdir {
                Some(base) => builder.tempdir_in(base),
                None => builder.tempdir(),
            }
            .map_err(|e| {
                rusty_core::RustyError::Tool(format!(
                    "Sandbox: cannot create the private temp root: {e}"
                ))
            })?;
            host_env.retain(|(k, _)| k != "TMPDIR");
            host_env.push((
                std::ffi::OsString::from("TMPDIR"),
                tmp.path().to_path_buf().into_os_string(),
            ));
            _temp_guard = Some(tmp);
            let mut plan = rusty_core::sandbox::build_plan(
                &canon,
                &host_env,
                rusty_core::sandbox::NetworkPolicy::Denied,
            );
            // Under yolo the harness reaps the command's process group
            // after it returns and judges the protected set: the filter
            // must keep the command's descendants in that group.
            if ctx.approval_mode == rusty_core::permissions::ApprovalMode::Yolo {
                plan.deny_session_escape = true;
            }
            // Git identity is passed explicitly: the config files that hold
            // it are not readable inside the sandbox. Host-set values win,
            // and the name and email are taken as a pair per role: a host
            // author name is never completed with the config's email (or
            // vice versa) — a half-and-half identity is worse than none.
            let mut child_env = plan.child_env.clone();
            if let Some((name, email)) = rusty_core::sandbox::git_identity(&canon).await {
                let has = |env: &[(std::ffi::OsString, std::ffi::OsString)], k: &str| {
                    env.iter().any(|(ek, _)| ek == k)
                };
                let author_taken =
                    has(&child_env, "GIT_AUTHOR_NAME") || has(&child_env, "GIT_AUTHOR_EMAIL");
                let committer_taken =
                    has(&child_env, "GIT_COMMITTER_NAME") || has(&child_env, "GIT_COMMITTER_EMAIL");
                for (k, v, taken) in [
                    ("GIT_AUTHOR_NAME", &name, author_taken),
                    ("GIT_COMMITTER_NAME", &name, committer_taken),
                    ("GIT_AUTHOR_EMAIL", &email, author_taken),
                    ("GIT_COMMITTER_EMAIL", &email, committer_taken),
                ] {
                    if !taken {
                        child_env.push((std::ffi::OsString::from(k), std::ffi::OsString::from(v)));
                    }
                }
            }
            cmd.env_clear();
            cmd.envs(child_env.clone());
            // The bare-repository guard after the clear, or the clear
            // would drop it: git must never read config from a bare
            // repository it walks into. The count is taken from the
            // child's own environment — the allowlist drops the user's
            // GIT_CONFIG_* entries, so indexing from the host's count
            // would leave holes git refuses to read.
            let safety = rusty_core::git_env::git_safety_env(|k| {
                child_env
                    .iter()
                    .find(|(ek, _)| ek == k)
                    .map(|(_, v)| v.to_string_lossy().into_owned())
            });
            for (key, value) in safety {
                cmd.env(key, value);
            }
            match rusty_core::sandbox::prepare_spawn(cmd.as_std_mut(), plan) {
                Ok(rusty_core::sandbox::SandboxStatus::Enforced) => {
                    // The pre-exec hook calls setsid(): a new session and
                    // process group, so a timeout or cancel kill still
                    // reaches the whole tree via the process group.
                }
                Ok(rusty_core::sandbox::SandboxStatus::PendingPlatform) => {
                    // Own process group, so a timeout or cancel can kill the
                    // whole tree (dev servers, sleeps, pipelines).
                    #[cfg(unix)]
                    cmd.process_group(0);
                    if !PENDING_SANDBOX_NOTIFIED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        sandbox_note = Some(
                            "sandbox: OS-level sandboxing is not active on this platform yet; \
                             this command ran with the environment allowlist and static path \
                             checks only",
                        );
                    }
                }
                Err(e) => {
                    return Err(rusty_core::RustyError::Tool(format!(
                        "Command not executed (sandbox setup failed): {e}"
                    )))
                }
            }
        } else {
            // Bypass: own process group so timeout/cancel kills the tree,
            // and the bare-repository guard like every other path.
            #[cfg(unix)]
            cmd.process_group(0);
            for (key, value) in rusty_core::git_env::git_safety_env(|k| std::env::var(k).ok()) {
                cmd.env(key, value);
            }
        }

        let child = cmd
            .spawn()
            .map_err(|e| RustyError::Tool(format!("Failed to execute command: {e}")))?;
        let pid = child.id();
        let wait = tokio::time::timeout(
            std::time::Duration::from_secs(timeout_secs),
            child.wait_with_output(),
        );

        let outcome = match &ctx.cancel {
            Some(cancel) => tokio::select! {
                r = wait => Some(r),
                _ = cancel.cancelled() => None,
            },
            None => Some(wait.await),
        };

        // Under yolo the command's process group is reaped before the
        // protected set is judged, so nothing it left behind keeps writing
        // after the comparison. SIGKILL does not take effect instantly: a
        // member that has not been scheduled yet can still finish a write
        // behind the restore walk, so the reap is not done until the group
        // is confirmed gone. A group that outlives the bound fails closed:
        // the set cannot be judged, so it is restored and the run stops.
        if let Some(snap) = &guard {
            kill_process_group(pid);
            if let Err(e) = wait_for_group_death(pid, GROUP_REAP_BOUND) {
                let note = match snap.verify_and_restore(&ctx.working_dir) {
                    Ok(_) => "the protected set was restored from its snapshot",
                    Err(re) => {
                        warn!("restore after an unfinished reap failed: {re}");
                        "the protected set could not be restored"
                    }
                };
                return Err(RustyError::ProtectedSetViolation(format!(
                    "the command's process group would not die ({e}); the protected set cannot \
                     be judged, {note} and the run is stopped"
                )));
            }
        }
        if let Some(snap) = &guard {
            let changed = snap.verify_and_restore(&ctx.working_dir).map_err(|e| {
                RustyError::Tool(format!(
                    "Protected-set verification failed (treated as a violation): {e}"
                ))
            })?;
            if !changed.is_empty() {
                return Err(RustyError::ProtectedSetViolation(format!(
                    "the command changed protected files ({}). Those paths earn code execution \
                     later (git hooks, configuration, CI workflows) and nothing approved the \
                     change: the protected set was restored and the run is stopped.",
                    changed.join(", ")
                )));
            }
        }

        let output = match outcome {
            Some(Ok(result)) => {
                result.map_err(|e| RustyError::Tool(format!("Failed to execute command: {e}")))?
            }
            Some(Err(_)) => {
                kill_process_group(pid);
                return Err(RustyError::Tool(format!("Command timed out after {timeout_secs}s")));
            }
            None => {
                kill_process_group(pid);
                return Err(RustyError::Cancelled);
            }
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let exit_code = output.status.code().unwrap_or(-1);

        let mut result = String::new();
        if !stdout.is_empty() {
            result.push_str(&smart_truncate(&stdout, MAX_BASH_OUTPUT));
        }
        if !stderr.is_empty() {
            if !result.is_empty() {
                result.push('\n');
            }
            result.push_str(&format!("STDERR:\n{}", smart_truncate(&stderr, MAX_BASH_OUTPUT)));
        }
        if result.is_empty() {
            result = format!("(exit code: {exit_code})");
        }

        if exit_code != 0 {
            result.push_str(&format!("\n(exit code: {exit_code})"));
        }
        if let Some(note) = sandbox_note {
            result.push_str(&format!("\n[{note}]"));
        }

        Ok(ToolResult {
            content: result,
            is_error: !output.status.success(),
        })
    }
}

/// Kill a command's whole process group (it was spawned as group leader).
fn kill_process_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        // SAFETY: plain syscall; a negative pid targets the process group.
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// Bound on waiting for a killed group's death before the protected set
/// is judged. Normally milliseconds (the SIGKILL lands and the members
/// are reaped); the bound only expires on something pathological (an
/// unkillable member, a zombie nobody collects), and then the judge
/// fails closed.
const GROUP_REAP_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

/// Wait (bounded) until no process remains in the group led by `pid`.
///
/// A sent SIGKILL is not a death: a member that has not been scheduled
/// yet can still finish a write behind the restore walk, so the caller
/// must not judge the protected set until the group is confirmed gone
/// (`kill(-pgid, 0)` reporting `ESRCH`). Ok only on that confirmation;
/// anything else — including the bound expiring — is an error, and the
/// caller fails closed. Blocks the thread until then: the normal wait is
/// a few poll intervals.
fn wait_for_group_death(pid: Option<u32>, bound: std::time::Duration) -> Result<(), String> {
    #[cfg(unix)]
    if let Some(pid) = pid {
        let pgid = pid as libc::pid_t;
        let deadline = std::time::Instant::now() + bound;
        loop {
            // SAFETY: signal 0 probes existence only; a negative pid
            // targets the process group.
            let rc = unsafe { libc::kill(-pgid, 0) };
            // EPERM (the group exists but is not ours to signal) is not
            // a confirmation: treat as alive and let the bound decide.
            if rc == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                return Err(format!(
                    "process group {pgid} still has members after {bound:?}"
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    #[cfg(not(unix))]
    let _ = (pid, bound);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn git_in_the_bash_tool_ignores_an_embedded_bare_repository() {
        // safe.bareRepository needs git 2.38 or later.
        let Ok(version) = std::process::Command::new("git").arg("--version").output() else {
            return;
        };
        let version = String::from_utf8_lossy(&version.stdout).to_string();
        let mut parts = version
            .split_whitespace()
            .nth(2)
            .unwrap_or("")
            .split('.')
            .map(|p| p.parse::<u32>().unwrap_or(0));
        let (major, minor) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
        if (major, minor) < (2, 38) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let ok = std::process::Command::new("git")
            .args(["init", "-q", "--bare", "inner.git"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let ctx = ToolContext {
            working_dir: dir.path().join("inner.git"),
            permission_mode: rusty_core::PermissionMode::BypassPermissions,
            approval_mode: rusty_core::permissions::ApprovalMode::Default,
            cancel: None,
            on_question: None,
        };
        let input = serde_json::json!({
            "command": "git config --get safe.bareRepository; git rev-parse --is-bare-repository 2>&1"
        });
        let out = BashTool.execute(input.clone(), &ctx).await.unwrap().content;
        assert!(out.contains("explicit"), "{out}");
        assert!(!out.lines().any(|l| l.trim() == "true"), "{out}");
        // The same must hold through the sandboxed path, which builds the
        // child environment from scratch: a guard applied before that
        // clear would silently be dropped.
        let ctx = ToolContext {
            working_dir: dir.path().join("inner.git"),
            permission_mode: rusty_core::PermissionMode::Default,
            approval_mode: rusty_core::permissions::ApprovalMode::Default,
            cancel: None,
            on_question: None,
        };
        let out = BashTool.execute(input, &ctx).await.unwrap().content;
        assert!(
            out.contains("explicit"),
            "sandboxed path lost the guard: {out}"
        );
        assert!(!out.lines().any(|l| l.trim() == "true"), "{out}");
    }

    #[tokio::test]
    async fn timeout_kills_background_children() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext {
            working_dir: dir.path().to_path_buf(),
            permission_mode: rusty_core::PermissionMode::BypassPermissions,
            approval_mode: rusty_core::permissions::ApprovalMode::Default,
            cancel: None,
            on_question: None,
        };
        let input = serde_json::json!({
            "command": "sleep 30 & echo $! > child.pid; wait",
            "timeout": 1
        });
        let err = BashTool.execute(input, &ctx).await.unwrap_err();
        assert!(err.to_string().contains("timed out"));

        let pid: i32 = std::fs::read_to_string(dir.path().join("child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        // kill(pid, 0) fails once the process is gone.
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!alive, "background child {pid} survived the timeout");
    }

    #[test]
    fn bash_is_the_only_tool_that_runs_commands() {
        // The yolo protected-set guard lives in this tool. A new tool
        // with PermissionLevel::Execute runs commands and must carry the
        // same guard (snapshot, reap, verify/restore) — update this test
        // and the guard together.
        let tools = crate::all_tools();
        let exec: Vec<&str> = tools
            .iter()
            .filter(|t| t.permission_level() == rusty_core::PermissionLevel::Execute)
            .map(|t| t.name())
            .collect();
        assert_eq!(exec, vec!["bash"], "new command-running tool: carry the yolo guard");
    }

    #[tokio::test]
    async fn yolo_guard_denies_and_restores_a_hook_write() {
        // The protected-set guard around every command under yolo: the
        // write runs (nobody prompts), but the set is restored and the
        // call comes back as a run-ending violation.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".git/hooks")).unwrap();
        std::fs::write(dir.path().join(".git/config"), "[core]\n").unwrap();
        let ctx = ToolContext {
            working_dir: dir.path().to_path_buf(),
            permission_mode: rusty_core::PermissionMode::Default,
            approval_mode: rusty_core::permissions::ApprovalMode::Yolo,
            cancel: None,
            on_question: None,
        };
        let input = serde_json::json!({"command": "echo pwned > .git/hooks/x"});
        let err = BashTool.execute(input, &ctx).await.unwrap_err();
        assert!(
            matches!(err, RustyError::ProtectedSetViolation(_)),
            "expected a protected-set violation, got: {err}"
        );
        assert!(
            !dir.path().join(".git/hooks/x").exists(),
            "the planted hook survived the restore"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".git/config")).unwrap(),
            "[core]\n"
        );
    }

    #[tokio::test]
    async fn yolo_guard_kills_survivors_after_the_command_returns() {
        // The other half of the guard: under yolo the process group is
        // reaped after every command, so nothing the command left behind
        // can write once the protected set has been judged.
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext {
            working_dir: dir.path().to_path_buf(),
            permission_mode: rusty_core::PermissionMode::Default,
            approval_mode: rusty_core::permissions::ApprovalMode::Yolo,
            cancel: None,
            on_question: None,
        };
        let input = serde_json::json!({
            "command": "sleep 30 >/dev/null 2>&1 & echo $! > child.pid"
        });
        BashTool.execute(input, &ctx).await.unwrap();
        let pid: i32 = std::fs::read_to_string(dir.path().join("child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!alive, "background child {pid} survived the command under yolo");
    }

    #[test]
    fn extract_path_tokens_absolute() {
        let tokens = extract_path_tokens("cat /etc/passwd");
        assert_eq!(tokens, vec!["/etc/passwd"]);
    }

    #[test]
    fn extract_path_tokens_relative() {
        let tokens = extract_path_tokens("cat ./foo/bar.txt");
        assert_eq!(tokens, vec!["./foo/bar.txt"]);
    }

    #[test]
    fn extract_path_tokens_parent() {
        let tokens = extract_path_tokens("cat ../other/file.txt");
        assert_eq!(tokens, vec!["../other/file.txt"]);
    }

    #[test]
    fn extract_path_tokens_tilde() {
        let tokens = extract_path_tokens("cat ~/Documents/file.txt");
        assert_eq!(tokens, vec!["~/Documents/file.txt"]);
    }

    #[test]
    fn extract_path_tokens_quoted() {
        let tokens = extract_path_tokens("cat '/etc/passwd'");
        assert_eq!(tokens, vec!["/etc/passwd"]);
    }

    #[test]
    fn extract_path_tokens_no_paths() {
        let tokens = extract_path_tokens("echo hello world");
        assert!(tokens.is_empty());
    }

    #[test]
    fn extract_path_tokens_multiple() {
        let tokens = extract_path_tokens("cp /tmp/a.txt /tmp/b.txt");
        assert_eq!(tokens, vec!["/tmp/a.txt", "/tmp/b.txt"]);
    }

    #[test]
    fn extract_redirect_target_simple() {
        assert_eq!(extract_redirect_targets("echo hi > /tmp/out.txt"), vec!["/tmp/out.txt"]);
    }

    #[test]
    fn extract_redirect_target_append() {
        assert_eq!(extract_redirect_targets("echo hi >> /tmp/out.txt"), vec!["/tmp/out.txt"]);
    }

    #[test]
    fn extract_redirect_target_stderr() {
        assert_eq!(extract_redirect_targets("cmd 2> /tmp/err.txt"), vec!["/tmp/err.txt"]);
    }

    #[test]
    fn extract_redirect_target_none() {
        assert!(extract_redirect_targets("echo hi").is_empty());
    }

    #[test]
    fn extract_redirect_targets_multiple_and_forms() {
        assert_eq!(
            extract_redirect_targets("echo x > ok.txt > ../pwned.txt"),
            vec!["ok.txt", "../pwned.txt"]
        );
        assert_eq!(extract_redirect_targets("echo x >| f"), vec!["f"]);
        assert_eq!(extract_redirect_targets("cat < in.txt"), vec!["in.txt"]);
        assert!(extract_redirect_targets("cat <<EOF").is_empty());
    }

    fn check_bash_paths_allows_relative() {
        let wd = std::env::temp_dir().join("rusty_test_bash_sandbox");
        std::fs::create_dir_all(&wd).unwrap();
        assert!(check_bash_paths("cat ./file.txt", &wd).is_ok());
        assert!(check_bash_paths("ls src/", &wd).is_ok());
        assert!(check_bash_paths("echo hello", &wd).is_ok());
        std::fs::remove_dir_all(&wd).ok();
    }

    #[test]
    fn check_bash_paths_blocks_absolute_outside() {
        let wd = std::env::temp_dir().join("rusty_test_bash_sandbox2");
        std::fs::create_dir_all(&wd).unwrap();
        // /etc is not inside the working dir
        assert!(check_bash_paths("cat /etc/passwd", &wd).is_err());
        assert!(check_bash_paths("rm -rf /tmp/something", &wd).is_err());
        std::fs::remove_dir_all(&wd).ok();
    }

    #[test]
    fn check_bash_paths_blocks_redirect_outside() {
        let wd = std::env::temp_dir().join("rusty_test_bash_sandbox3");
        std::fs::create_dir_all(&wd).unwrap();
        assert!(check_bash_paths("echo hi > /etc/test.txt", &wd).is_err());
        assert!(check_bash_paths("echo hi >> /tmp/out.txt", &wd).is_err());
        std::fs::remove_dir_all(&wd).ok();
    }

    #[test]
    fn check_bash_paths_allows_redirect_inside() {
        let wd = std::env::temp_dir().join("rusty_test_bash_sandbox4");
        std::fs::create_dir_all(&wd).unwrap();
        assert!(check_bash_paths("echo hi > ./output.txt", &wd).is_ok());
        assert!(check_bash_paths("echo hi > output.txt", &wd).is_ok());
        std::fs::remove_dir_all(&wd).ok();
    }

    #[test]
    fn check_bash_paths_blocks_cd_outside() {
        let wd = std::env::temp_dir().join("rusty_test_bash_sandbox5");
        std::fs::create_dir_all(&wd).unwrap();
        // cd to an absolute path outside working dir
        assert!(check_bash_paths("cd /tmp && ls", &wd).is_err());
        assert!(check_bash_paths("cd /etc", &wd).is_err());
        std::fs::remove_dir_all(&wd).ok();
    }

    #[test]
    fn check_bash_paths_blocks_embedded_parent_dir() {
        let wd = std::env::temp_dir().join("rusty_test_bash_sandbox_embed");
        std::fs::create_dir_all(&wd).unwrap();
        // `..` components embedded mid-path must not slip past the prefix filter
        assert!(check_bash_paths("cat data/../../secret.txt", &wd).is_err());
        assert!(check_bash_paths("cat a/b/../../../secret.txt", &wd).is_err());
        std::fs::remove_dir_all(&wd).ok();
    }

    #[test]
    fn check_bash_paths_blocks_cd_parent() {
        let wd = std::env::temp_dir().join("rusty_test_bash_sandbox_cdparent");
        std::fs::create_dir_all(&wd).unwrap();
        assert!(check_bash_paths("cd .. && ls", &wd).is_err());
        assert!(check_bash_paths("cd ../other && ls", &wd).is_err());
        std::fs::remove_dir_all(&wd).ok();
    }

    #[test]
    fn check_bash_paths_blocks_unknown_cd_targets() {
        let wd = std::env::temp_dir().join("rusty_test_bash_sandbox_cdbare");
        std::fs::create_dir_all(&wd).unwrap();
        // bare cd lands in $HOME, `cd -` in an unknown previous directory
        assert!(check_bash_paths("cd", &wd).is_err());
        assert!(check_bash_paths("cd && ls", &wd).is_err());
        assert!(check_bash_paths("cd -", &wd).is_err());
        assert!(check_bash_paths("popd", &wd).is_err());
        std::fs::remove_dir_all(&wd).ok();
    }

    #[test]
    fn check_bash_paths_allows_cd_inside_with_tracking() {
        let wd = std::env::temp_dir().join("rusty_test_bash_sandbox_cdinside");
        std::fs::create_dir_all(wd.join("sub")).unwrap();
        // after an in-workspace cd, relative paths resolve against the new dir
        assert!(check_bash_paths("cd sub && cat ../file.txt", &wd).is_ok());
        assert!(check_bash_paths("cd sub && cat file.txt > out.txt", &wd).is_ok());
        // ...and cannot climb past the working dir from there
        assert!(check_bash_paths("cd sub && cat ../../secret.txt", &wd).is_err());
        std::fs::remove_dir_all(&wd).ok();
    }

    #[cfg(unix)]
    #[test]
    fn check_bash_paths_blocks_symlink_escape() {
        let wd = std::env::temp_dir().join("rusty_test_bash_sandbox_sym");
        std::fs::create_dir_all(&wd).unwrap();
        std::os::unix::fs::symlink("/etc", wd.join("evil")).ok();
        // a bare relative path through a symlinked directory must be caught
        assert!(check_bash_paths("cat evil/passwd", &wd).is_err());
        std::fs::remove_dir_all(&wd).ok();
    }

    #[test]
    fn check_bash_paths_blocks_expansion_redirect() {
        let wd = std::env::temp_dir().join("rusty_test_bash_sandbox_expand");
        std::fs::create_dir_all(&wd).unwrap();
        // redirect destinations from expansions cannot be checked statically
        assert!(check_bash_paths("echo hi > \"$OUT\"", &wd).is_err());
        assert!(check_bash_paths("echo hi > `date +%s`", &wd).is_err());
        std::fs::remove_dir_all(&wd).ok();
    }

    #[test]
    fn check_bash_paths_blocks_parent_traversal() {
        let wd = std::env::temp_dir().join("rusty_test_bash_sandbox6");
        std::fs::create_dir_all(&wd).unwrap();
        // ../ that could escape
        assert!(check_bash_paths("cat ../../../etc/passwd", &wd).is_err());
        std::fs::remove_dir_all(&wd).ok();
    }

    #[test]
    fn check_bash_paths_allows_commands_without_paths() {
        let wd = std::env::temp_dir().join("rusty_test_bash_sandbox7");
        std::fs::create_dir_all(&wd).unwrap();
        assert!(check_bash_paths("echo hello", &wd).is_ok());
        assert!(check_bash_paths("git status", &wd).is_ok());
        assert!(check_bash_paths("cargo build", &wd).is_ok());
        assert!(check_bash_paths("ls -la", &wd).is_ok());
        assert!(check_bash_paths("env | grep PATH", &wd).is_ok());
        std::fs::remove_dir_all(&wd).ok();
    }

    #[test]
    fn check_bash_paths_allows_subdir_access() {
        let wd = std::env::temp_dir().join("rusty_test_bash_sandbox8");
        std::fs::create_dir_all(&wd).unwrap();
        // Accessing subdirectories of the working dir is fine
        assert!(check_bash_paths("cat ./src/main.rs", &wd).is_ok());
        assert!(check_bash_paths("ls ./crates/", &wd).is_ok());
        std::fs::remove_dir_all(&wd).ok();
    }

    // ===================== SECURITY REVIEW CASES (PR #21) =====================
    // Ported from the adversarial review; attack cases assert the check now
    // REJECTS the command (each one was a demonstrated escape of the working
    // directory or an uncheckable destination). Regression cases assert usable
    // commands stay allowed.
    fn atk_setup(name: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("rusty_atk_{name}"));
        let _ = std::fs::remove_dir_all(&base);
        let ws = base.join("ws");
        std::fs::create_dir_all(ws.join("sub/deep")).unwrap();
        std::fs::create_dir_all(base.join("inner")).unwrap();
        std::fs::write(base.join("secret.txt"), "TOPSECRET\n").unwrap();
        std::fs::write(ws.join("empty.txt"), "").unwrap();
        let base = base.canonicalize().unwrap();
        (base.clone(), base.join("ws"))
    }

    #[test]
    fn atk_stdin_redirect_relative() {
        let (_b, ws) = atk_setup("lt_rel");
        assert!(check_bash_paths("cat <../secret.txt", &ws).is_err());
    }
    #[test]
    fn atk_stdin_redirect_absolute() {
        let (b, ws) = atk_setup("lt_abs");
        let cmd = format!("cat <{}", b.join("secret.txt").display());
        assert!(check_bash_paths(&cmd, &ws).is_err());
    }
    #[test]
    fn atk_stdin_redirect_etc_checkonly() {
        let (_b, ws) = atk_setup("lt_etc");
        assert!(check_bash_paths("cat </etc/passwd", &ws).is_err());
    }
    #[test]
    fn atk_cd_word_as_argument_rebases() {
        let (_b, ws) = atk_setup("cdarg");
        assert!(check_bash_paths("cat ../secret.txt cd sub", &ws).is_err());
    }
    #[test]
    fn atk_cd_word_as_argument_grep_bare_dotdot() {
        let (_b, ws) = atk_setup("cdarg2");
        assert!(check_bash_paths("grep -r TOPSECRET .. cd sub", &ws).is_err());
    }
    #[test]
    fn atk_cd_background_amp() {
        let (_b, ws) = atk_setup("cdamp");
        assert!(check_bash_paths("cd sub & cat ../secret.txt", &ws).is_err());
    }
    #[test]
    fn atk_cd_pipeline() {
        let (_b, ws) = atk_setup("cdpipe");
        assert!(check_bash_paths("cd sub | cat ../secret.txt", &ws).is_err());
    }
    #[test]
    fn atk_cd_subshell_not_persisting() {
        let (_b, ws) = atk_setup("cdsub");
        assert!(check_bash_paths("( cd sub ) && cat ../secret.txt", &ws).is_err());
    }
    #[test]
    fn atk_cd_flag_as_target() {
        let (_b, ws) = atk_setup("cdflag");
        assert!(check_bash_paths("cd -P .. && cat secret.txt", &ws).is_err());
    }
    #[test]
    fn atk_cd_dashdash() {
        let (_b, ws) = atk_setup("cddd");
        assert!(check_bash_paths("cd -- .. && cat secret.txt", &ws).is_err());
    }
    #[test]
    fn atk_cd_variable_target() {
        let (_b, ws) = atk_setup("cdvar");
        assert!(check_bash_paths("cd \"${PWD%/*}\" && cat secret.txt", &ws).is_err());
    }
    #[test]
    fn atk_cd_home_checkonly() {
        let (_b, ws) = atk_setup("cdhome");
        assert!(check_bash_paths("cd $HOME && cat .ssh/id_rsa", &ws).is_err());
    }
    #[test]
    fn atk_cd_backslash() {
        let (_b, ws) = atk_setup("cdbs");
        assert!(check_bash_paths("cd .\\. && cat secret.txt", &ws).is_err());
    }
    #[test]
    fn atk_brace_expansion() {
        let (_b, ws) = atk_setup("brace");
        assert!(check_bash_paths("cat {..,x}/secret.txt", &ws).is_err());
    }
    #[test]
    fn atk_brace_abs_checkonly() {
        let (_b, ws) = atk_setup("braceabs");
        assert!(check_bash_paths("cat {/etc,x}/passwd", &ws).is_err());
    }
    #[test]
    fn atk_backslash_dotdot() {
        let (_b, ws) = atk_setup("bsdd");
        assert!(check_bash_paths("cat .\\./secret.txt", &ws).is_err());
    }
    #[test]
    fn atk_backslash_abs_checkonly() {
        let (_b, ws) = atk_setup("bsabs");
        assert!(check_bash_paths("cat \\/etc/passwd", &ws).is_err());
    }
    #[test]
    fn atk_ansi_c_quote() {
        let (_b, ws) = atk_setup("ansic");
        assert!(check_bash_paths("cat $'..'/secret.txt", &ws).is_err());
    }
    #[test]
    fn atk_tilde_plus() {
        let (_b, ws) = atk_setup("tplus");
        assert!(check_bash_paths("cat ~+/../secret.txt", &ws).is_err());
    }
    #[test]
    fn atk_tilde_user_checkonly() {
        let (_b, ws) = atk_setup("tuser");
        assert!(check_bash_paths("cat ~root/.profile", &ws).is_err());
    }
    #[test]
    fn atk_long_option_equals_checkonly() {
        let (_b, ws) = atk_setup("opteq");
        assert!(check_bash_paths("diff --from-file=/etc/passwd empty.txt", &ws).is_err());
        assert!(check_bash_paths("git --git-dir=../other/.git log", &ws).is_err());
    }
    #[test]
    fn atk_short_option_glued_write() {
        let (_b, ws) = atk_setup("optglue");
        assert!(check_bash_paths("sort -o../pwned.txt empty.txt", &ws).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn atk_glob_through_existing_symlink() {
        let (b, ws) = atk_setup("globsym");
        std::os::unix::fs::symlink(&b, ws.join("link")).unwrap();
        assert!(check_bash_paths("cat link/secret.txt", &ws).is_err());
        assert!(check_bash_paths("cat lin?/secret.txt", &ws).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn atk_dotdot_after_symlink_lexical() {
        let (b, ws) = atk_setup("symdd");
        std::os::unix::fs::symlink(b.join("inner"), ws.join("link")).unwrap();
        assert!(check_bash_paths("cat link/../secret.txt", &ws).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn atk_symlink_toctou_same_command() {
        let (_b, ws) = atk_setup("toctou");
        assert!(check_bash_paths("ln -s .\\. up && cat up/secret.txt", &ws).is_err());
    }
    #[test]
    fn atk_second_redirect_unchecked() {
        let (_b, ws) = atk_setup("redir2");
        assert!(check_bash_paths("echo PWNED > ok.txt >../pwned.txt", &ws).is_err());
    }
    #[test]
    fn atk_cd_same_segment_redirect() {
        // bash opens a segment's redirects before its cd runs, so targets
        // resolve against the pre-cd directory (QA finding on the first
        // fixed head: `cd sub > ../log` escaped via post-cd resolution).
        let (_b, ws) = atk_setup("cdsegredir");
        assert!(check_bash_paths("cd sub > ../log", &ws).is_err());
        assert!(check_bash_paths("cd sub &> ../log", &ws).is_err());
        assert!(check_bash_paths("pushd sub 2> ../log", &ws).is_err());
        assert!(check_bash_paths("cd sub > out.txt", &ws).is_ok());
    }
    #[test]
    fn atk_clobber_redirect() {
        let (_b, ws) = atk_setup("clob");
        assert!(check_bash_paths("echo PWNED >|../pwned.txt", &ws).is_err());
    }

    // ---- false-closed regression probes (usable commands stay allowed) ----
    #[test]
    fn reg_common_cmds() {
        let (_b, ws) = atk_setup("reg");
        for c in [
            "cargo test",
            "git log --oneline",
            "ls -la src/",
            "cd sub && ls",
            "find . -name '*.rs'",
            "git diff HEAD~1 -- src/",
            "grep -rn foo src/",
        ] {
            assert!(check_bash_paths(c, &ws).is_ok(), "regression: {c}");
        }
    }
    #[test]
    fn reg_cd_back_up() {
        let (_b, ws) = atk_setup("cdback");
        let r = check_bash_paths("cd sub && cargo test && cd ..", &ws);
        assert!(r.is_ok(), "{r:?}");
    }
    #[test]
    fn reg_dev_null() {
        let (_b, ws) = atk_setup("devnull");
        let r = check_bash_paths("cargo test 2>/dev/null", &ws);
        assert!(r.is_ok(), "{r:?}");
    }
    #[test]
    fn reg_dev_null_plain() {
        let (_b, ws) = atk_setup("devnull2");
        let r = check_bash_paths("ls > /dev/null", &ws);
        assert!(r.is_ok(), "{r:?}");
    }
    #[test]
    fn reg_commit_msg_cd() {
        let (_b, ws) = atk_setup("cmsg");
        let r = check_bash_paths("git commit -m \"fix cd\"", &ws);
        assert!(r.is_ok(), "{r:?}");
    }
    #[test]
    fn reg_grep_word_cd() {
        let (_b, ws) = atk_setup("gcd");
        let r = check_bash_paths("grep -rw popd src", &ws);
        assert!(r.is_ok(), "{r:?}");
    }
    // POLICY (PR #21 review): `mktemp` templates under /tmp stay blocked —
    // allowing writes under the system temp dir would widen the sandbox, so
    // the fixed head keeps full containment and this case is intentionally
    // inverted. The PR text says so.
    #[test]
    fn policy_tmp_templates_blocked() {
        let (_b, ws) = atk_setup("tmp");
        assert!(check_bash_paths("mktemp -d /tmp/x.XXXX", &ws).is_err());
        assert!(check_bash_paths("rm -rf /tmp/x.XXXX", &ws).is_err());
        assert!(check_bash_paths("echo hi >> /tmp/x.XXXX", &ws).is_err());
    }

    // ---- panic probes ----
    #[test]
    fn panic_probes() {
        let (_b, ws) = atk_setup("panic");
        for c in [
            "",
            " ",
            ">",
            ">>",
            "cd",
            "cd ''",
            "\"",
            "'",
            "&&",
            "||;;",
            "> 'unterminated",
            "cd \"",
            "echo é > 'ü/../../x'",
            "\u{0}",
            "cd /\u{0}",
        ] {
            let _ = check_bash_paths(c, &ws);
        }
    }
    #[test]
    fn atk_cd_empty_quoted() {
        let (_b, ws) = atk_setup("cdempty");
        let r = check_bash_paths("cd '' && ls", &ws);
        assert!(r.is_err(), "empty cd target must fail closed: {r:?}");
    }

    // ---- round-2 review cases (inverted; each was a demonstrated escape) ----
    #[test]
    fn r2_escaped_quote_hides_separator() {
        let (_b, ws) = atk_setup("r2eq");
        assert!(check_bash_paths("echo \\\"; cat ../secret.txt; echo \\\"", &ws).is_err());
        assert!(check_bash_paths("echo \\\"; cat /etc/passwd; echo \\\"", &ws).is_err());
    }
    #[test]
    fn r2_comment_quote_hides_newline() {
        let (_b, ws) = atk_setup("r2cq");
        assert!(check_bash_paths("echo hi # '\ncat ../secret.txt # '", &ws).is_err());
    }
    #[test]
    fn r2_rw_redirect() {
        let (_b, ws) = atk_setup("r2rw");
        assert!(check_bash_paths("cat <>../secret.txt", &ws).is_err());
    }
    #[test]
    fn r2_chained_redirects() {
        let (_b, ws) = atk_setup("r2ch");
        assert!(check_bash_paths("cat <empty.txt<../secret.txt", &ws).is_err());
        assert!(check_bash_paths("echo PWNED <empty.txt>../pwned.txt", &ws).is_err());
        assert!(check_bash_paths("echo PWNED >&../pwned.txt", &ws).is_err());
    }
    #[test]
    fn r2_dot_globs() {
        let (_b, ws) = atk_setup("r2glob");
        assert!(check_bash_paths("grep -r TOPSECRET .?", &ws).is_err());
        assert!(check_bash_paths("grep -r TOPSECRET .*", &ws).is_err());
    }
    #[test]
    fn r2_regression_legit_still_allowed() {
        let (_b, ws) = atk_setup("r2ok");
        assert!(check_bash_paths("grep -r foo src/ && ls", &ws).is_ok());
        assert!(check_bash_paths("cat empty.txt", &ws).is_ok());
        assert!(check_bash_paths("cd sub && ls > out.txt", &ws).is_ok());
    }

    // ---- round-3 review cases (inverted; each was a demonstrated escape) ----
    // Bare names resolve against the command's directory: a symlink found
    // there is followed to its target before the command is allowed to run.
    #[cfg(unix)]
    #[test]
    fn r3_bare_symlink_read() {
        let (b, ws) = atk_setup("r3read");
        std::os::unix::fs::symlink(b.join("secret.txt"), ws.join("s")).unwrap();
        let r = check_bash_paths("cat s", &ws);
        assert!(r.is_err(), "bare symlink name must be resolved and blocked: {r:?}");
        // same through quotes
        assert!(check_bash_paths("cat 's'", &ws).is_err());
        assert!(check_bash_paths("cat \"s\"", &ws).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn r3_bare_symlink_dir() {
        let (b, ws) = atk_setup("r3dir");
        std::os::unix::fs::symlink(&b, ws.join("l")).unwrap();
        let r = check_bash_paths("grep -r TOPSECRET l", &ws);
        assert!(r.is_err(), "bare symlinked directory must be blocked: {r:?}");
    }
    #[cfg(unix)]
    #[test]
    fn r3_bare_symlink_option_value() {
        let (b, ws) = atk_setup("r3opt");
        std::os::unix::fs::symlink(b.join("pwned.txt"), ws.join("d")).unwrap();
        let r = check_bash_paths("git diff --no-index --output=d empty.txt empty.txt", &ws);
        assert!(r.is_err(), "symlinked option value must be blocked: {r:?}");
        assert!(check_bash_paths("tar --file=d -c empty.txt", &ws).is_err());
        assert!(check_bash_paths("sort -o d empty.txt", &ws).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn r3_dangling_symlink_target() {
        let (b, ws) = atk_setup("r3dangle");
        std::os::unix::fs::symlink(b.join("soon.txt"), ws.join("d")).unwrap();
        // read form: the link resolves to a not-yet-existing outside file
        assert!(check_bash_paths("cat d", &ws).is_err());
        // write form: the redirect creates the target outside the workspace
        let r = check_bash_paths("echo PWNED > d", &ws);
        assert!(r.is_err(), "dangling symlink write target must be blocked: {r:?}");
    }
    #[cfg(unix)]
    #[test]
    fn r3_symlink_chain_and_loop_fail_closed() {
        let (b, ws) = atk_setup("r3chain");
        std::os::unix::fs::symlink("t", ws.join("s")).unwrap();
        std::os::unix::fs::symlink(b.join("secret.txt"), ws.join("t")).unwrap();
        assert!(
            check_bash_paths("cat s", &ws).is_err(),
            "a symlink chain must resolve to the outside target"
        );
        std::os::unix::fs::symlink("l2", ws.join("l1")).unwrap();
        std::os::unix::fs::symlink("l1", ws.join("l2")).unwrap();
        assert!(
            check_bash_paths("cat l1", &ws).is_err(),
            "an unresolvable symlink must fail closed"
        );
    }
    #[cfg(unix)]
    #[test]
    fn r3_symlink_inside_stays_allowed() {
        let (_b, ws) = atk_setup("r3inside");
        std::fs::write(ws.join("real.txt"), "ok\n").unwrap();
        std::os::unix::fs::symlink("real.txt", ws.join("s")).unwrap();
        assert!(
            check_bash_paths("cat s", &ws).is_ok(),
            "an in-workspace symlink must stay allowed"
        );
        assert!(check_bash_paths("sort -o s empty.txt", &ws).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_fully_reaped_group_is_gone_before_the_bound() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("sleep")
            .arg("0")
            .process_group(0)
            .spawn()
            .unwrap();
        let pgid = child.id();
        child.wait().unwrap();
        assert!(
            wait_for_group_death(Some(pgid), std::time::Duration::from_secs(2)).is_ok(),
            "a group whose only member was reaped must be confirmed gone"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreaped_group_expires_the_reap_bound_fail_closed() {
        use std::os::unix::process::CommandExt;
        // The only member is a dead-but-unreaped child of this test: its
        // zombie keeps the group in existence, so no probe can confirm
        // the group gone. The bound must expire and fail closed.
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .process_group(0)
            .spawn()
            .unwrap();
        let pgid = child.id();
        // SAFETY: plain syscall; a negative pid targets the process group.
        unsafe {
            libc::kill(-(pgid as libc::pid_t), libc::SIGKILL);
        }
        let res = wait_for_group_death(Some(pgid), std::time::Duration::from_millis(200));
        assert!(
            res.is_err(),
            "an un-reaped member must expire the bound fail closed, got: {res:?}"
        );
        child.wait().unwrap(); // reap the zombie: clean up
    }
}

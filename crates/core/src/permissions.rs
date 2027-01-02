// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    Default,
    AcceptEdits,
    BypassPermissions,
    Plan,
}

/// Returns a short behavioral guidance string for the given permission mode.
/// This is injected into the system prompt to tell the model how to behave
/// regarding approvals and autonomy.
pub fn permission_mode_prompt(mode: PermissionMode) -> Option<&'static str> {
    match mode {
        PermissionMode::Default => Some(
            "## Permission Mode\n\n\
            You are in default permission mode. Write and execute tools require user approval. \
            Proceed with read-only work while waiting for approval.",
        ),
        PermissionMode::AcceptEdits => Some(
            "## Permission Mode\n\n\
            You are in accept-edits mode. File writes and edits are auto-approved. \
            Execute commands still require user approval. Proceed with file changes directly.",
        ),
        PermissionMode::BypassPermissions => Some(
            "## Permission Mode\n\n\
            You are in bypass-permissions mode. All tools are auto-approved. \
            Work autonomously. Do not pause for approvals or ask clarifying questions. \
            Make reasonable decisions and continue working.",
        ),
        PermissionMode::Plan => Some(
            "## Permission Mode\n\n\
            You are in plan mode. Write and execute tools are disabled. \
            Investigate with read-only tools, then call exit_plan_mode with your plan \
            to ask the user for approval.",
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionLevel {
    None,
    ReadOnly,
    Write,
    Execute,
}

#[derive(Debug, Clone)]
pub struct PermissionRequest {
    pub id: u64,
    pub tool_name: String,
    pub description: String,
    pub raw_input: String,
    pub is_read_only: bool,
    pub required_level: PermissionLevel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    AllowOnce,
    AllowSession,
    AllowAlways,
    Deny(String),
}

/// Longest "what to do instead" instruction accepted with a denial, from the
/// terminal prompt or a host.
pub const FEEDBACK_MAX_CHARS: usize = 2000;

/// Starts the denial reason when the user says no and says what to do instead.
const FEEDBACK_DENIAL_PREFIX: &str = "the user said no and told you what to do instead: ";

/// The denial sent to the model when the user says no and gives what to do
/// instead. Control characters and line breaks become spaces and the text is
/// capped at `FEEDBACK_MAX_CHARS`; an empty instruction is a plain no.
pub fn feedback_denial(text: &str) -> PermissionDecision {
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(FEEDBACK_MAX_CHARS)
        .collect();
    let clean = clean.trim();
    if clean.is_empty() {
        PermissionDecision::Deny("User denied".into())
    } else {
        PermissionDecision::Deny(format!("{FEEDBACK_DENIAL_PREFIX}{clean}"))
    }
}

/// The tool result the model gets for a denial with this reason.
pub fn denial_tool_result(reason: &str) -> String {
    if reason.is_empty() {
        "Permission denied".to_string()
    } else {
        format!("Permission denied: {reason}")
    }
}

/// Files and directories whose writes are always put to the user, in every
/// permission mode (accept-edits and bypass included), and denied when no one
/// can be asked. Besides credentials and shell start-up files, this covers
/// files a tool or editor runs code from when you work in a repository.
///
/// A pattern with a `/` matches consecutive path components; one without
/// matches a single component. Matching is by whole component, never by
/// substring.
pub const PROTECTED_PATH_PATTERNS: &[&str] = &[
    ".gitconfig",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".profile",
    ".ssh",
    ".gnupg",
    ".mcp.json",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
    ".npmrc",
    ".pypirc",
    ".netrc",
    ".docker/config.json",
    ".aws/credentials",
    ".aws/config",
    ".kube/config",
    ".rusty",
    ".envrc",
    ".git/config",
    ".git/hooks",
    ".vscode",
    ".github/workflows",
];

/// Path components of `path`, lower-cased, with `.` and empty components
/// dropped and `..` applied, so `a/./.git//hooks` and `x/../.git/hooks` read
/// as `.git/hooks`. Both `/` and `\` separate components.
fn path_components(path: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in path.to_lowercase().split(['/', '\\']) {
        match c {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            c => out.push(c.to_string()),
        }
    }
    out
}

/// Whether a write to `path` touches a protected file or directory.
/// How the interactive approval tier answers, independent of
/// [`PermissionMode`] (which decides *what* needs approval):
///
/// - `Default`: the prompt tier runs as designed — a terminal prompt, or
///   a request to the host in stream-json mode.
/// - `Yolo`: the prompt tier is skipped — ordinary requests are allowed
///   as if answered "once". Everything above the prompt tier is
///   unchanged: plan mode, protected-path refusals, rule denies and the
///   OS sandbox all still apply. Yolo is not [`PermissionMode::BypassPermissions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ApprovalMode {
    #[default]
    Default,
    Yolo,
}

pub fn is_protected_path(path: &str) -> bool {
    let components = path_components(path);
    PROTECTED_PATH_PATTERNS.iter().any(|pat| {
        let pat: Vec<&str> = pat.split('/').collect();
        components.windows(pat.len()).any(|w| w.iter().zip(&pat).all(|(c, p)| c == p))
    })
}

pub fn check_auto_permission(mode: PermissionMode, level: PermissionLevel) -> PermissionDecision {
    match mode {
        PermissionMode::BypassPermissions => PermissionDecision::AllowOnce,
        PermissionMode::AcceptEdits => {
            if level == PermissionLevel::Write {
                PermissionDecision::AllowOnce
            } else if level == PermissionLevel::ReadOnly || level == PermissionLevel::None {
                PermissionDecision::AllowOnce
            } else {
                // Execute still requires approval in AcceptEdits mode
                PermissionDecision::Deny(
                    "Execute requires approval in AcceptEdits mode".to_string(),
                )
            }
        }
        PermissionMode::Plan => {
            if level == PermissionLevel::ReadOnly || level == PermissionLevel::None {
                PermissionDecision::AllowOnce
            } else {
                PermissionDecision::Deny(
                    "Plan mode is read-only. Investigate, then call exit_plan_mode with your plan."
                        .to_string(),
                )
            }
        }
        PermissionMode::Default => {
            if level == PermissionLevel::ReadOnly || level == PermissionLevel::None {
                PermissionDecision::AllowOnce
            } else {
                PermissionDecision::Deny("Requires user approval".to_string())
            }
        }
    }
}

// --- Bash command classification ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BashClassification {
    ReadOnly,
    Write,
    Execute,
}

/// Returns true if the command contains shell metacharacters that could enable
/// command substitution (backticks, $()), process substitution (<(), >()), or
/// other dangerous constructs.
fn contains_command_substitution(cmd: &str) -> bool {
    cmd.contains('`') || cmd.contains("$(") || cmd.contains("<(") || cmd.contains(">(")
}

/// Returns true if the command contains a heredoc (<< or <<-) redirect.
/// Heredocs allow writing arbitrary content and should be classified as write.
fn contains_heredoc(cmd: &str) -> bool {
    let bytes = cmd.as_bytes();
    let len = bytes.len();
    let mut in_single_quote = false;
    let mut in_double_quote = false;

    for i in 0..len {
        match bytes[i] {
            b'\'' if !in_double_quote => in_single_quote = !in_single_quote,
            b'"' if !in_single_quote => in_double_quote = !in_double_quote,
            b'<' if !in_single_quote && !in_double_quote => {
                if i + 1 < len && bytes[i + 1] == b'<' {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Classify whether a bash command is read-only or write/execute.
pub fn classify_bash_command(command: &str) -> BashClassification {
    let trimmed = command.trim();

    // Shell redirects: >file, >>file, 2>file, 2>>file, etc.
    // Use a simple state machine to detect redirects while avoiding false
    // positives from `>` inside strings or arguments like `->`.
    if contains_redirect(trimmed) {
        return BashClassification::Write;
    }

    // Heredocs (<<, <<-) allow writing arbitrary content
    if contains_heredoc(trimmed) {
        return BashClassification::Write;
    }

    // Command substitution (backticks, $()) and process substitution (<(), >())
    // can execute arbitrary commands
    if contains_command_substitution(trimmed) {
        return BashClassification::Write;
    }

    // Shell syntax that defeats static path analysis (globs, escapes,
    // comments, parameter expansion, `..` traversal) is never read-only:
    // these commands prompt instead of auto-running.
    if contains_risky_syntax(trimmed) {
        return BashClassification::Write;
    }

    // Split on shell operators: &&, ||, |, ;
    let parts = split_shell_operators(trimmed);

    let mut result = BashClassification::ReadOnly;

    for part in &parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match classify_single_command(part) {
            BashClassification::Execute => return BashClassification::Execute,
            BashClassification::Write => result = BashClassification::Write,
            _ => {}
        }
    }

    result
}

/// Detect shell syntax that defeats static path analysis: glob characters,
/// backslash escapes, comments, parameter/command expansion and `..`
/// traversal. Commands carrying these are not read-only (they prompt).
fn contains_risky_syntax(cmd: &str) -> bool {
    let bytes = cmd.as_bytes();
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    for i in 0..bytes.len() {
        match bytes[i] {
            b'\\' => return true,
            b'\'' if !in_double_quote => in_single_quote = !in_single_quote,
            b'"' if !in_single_quote => in_double_quote = !in_double_quote,
            b'*' | b'?' | b'[' | b'#' | b'$' | b'`' if !in_single_quote => return true,
            b'.' if !in_single_quote && bytes.get(i + 1) == Some(&b'.') => return true,
            _ => {}
        }
    }
    false
}

/// Detect shell redirect operators (> file, >>file, 2>file, etc.)
/// without false positives from `>` in arguments or quoted strings.
fn contains_redirect(cmd: &str) -> bool {
    let bytes = cmd.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut in_single_quote = false;
    let mut in_double_quote = false;

    while i < len {
        match bytes[i] {
            b'\'' if !in_double_quote => in_single_quote = !in_single_quote,
            b'"' if !in_single_quote => in_double_quote = !in_double_quote,
            b'>' if !in_single_quote && !in_double_quote => {
                // Check if this `>` looks like a redirect:
                // - preceded by whitespace, start-of-string, or a digit (fd), or & (2>&1)
                // - not preceded by another > that we already counted (handles >>)
                let prev_ok = if i == 0 {
                    true
                } else {
                    matches!(
                        bytes[i - 1],
                        b' ' | b'\t' | b'\n' | b'0'
                            ..=b'9' | b'&' | b'>' | b'|' | b';' | b'(' | b'{' | b'<'
                    )
                };
                if prev_ok {
                    return true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn split_shell_operators(cmd: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = cmd.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        if i + 1 < chars.len() {
            let pair = format!("{}{}", chars[i], chars[i + 1]);
            if pair == "&&" || pair == "||" {
                parts.push(current.clone());
                current.clear();
                i += 2;
                continue;
            }
        }
        if chars[i] == '|' || chars[i] == ';' || chars[i] == '\n' || chars[i] == '&' {
            parts.push(current.clone());
            current.clear();
            i += 1;
            continue;
        }
        current.push(chars[i]);
        i += 1;
    }
    if !current.trim().is_empty() {
        parts.push(current);
    }

    parts
}

fn classify_single_command(cmd: &str) -> BashClassification {
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    if parts.is_empty() {
        return BashClassification::ReadOnly;
    }

    let bin = parts[0];

    // Commands that are always safe (read-only)
    match bin {
        "ls" | "cat" | "grep" | "rg" | "wc" | "head" | "tail" | "echo" | "pwd" | "which"
        | "whoami" | "date" | "uname" | "file" | "stat" | "du" | "df" | "less" | "more"
        | "type" | "help" | "man" | "info" | "true" | "false" | "test" | "[" | "diff" | "comm"
        | "cut" | "tr" | "basename" | "dirname" | "realpath" | "readlink" | "hostname" | "id"
        | "groups" | "tty" | "stty" | "clear" | "history" | "strings" | "hexdump" | "od"
        | "xxd" | "md5sum" | "sha256sum" => {
            return BashClassification::ReadOnly;
        }
        // sed: read-only only when every script is one we can read and it
        // has no command that writes a file or runs one
        "sed" => return classify_sed(&parts[1..]),
        // awk: read-only in typical usage; detect write patterns
        "awk" | "gawk" | "mawk" => {
            let full = parts[1..].join(" ");
            if full.contains('>')
                || full.contains("`")
                || full.contains("$(")
                || full.contains("system(")
                || full.contains("getline")
            {
                return BashClassification::Write;
            }
            return BashClassification::ReadOnly;
        }
        // xargs: always write — it executes whatever command is piped into it
        "xargs" => {
            return BashClassification::Write;
        }
        // tee: always write — its purpose is to write to files
        "tee" => {
            return BashClassification::Write;
        }
        // eval/source/.: always execute — they run arbitrary code from arguments/files
        // env/printenv: always execute — they expose all environment variables including secrets
        "eval" | "source" | "." | "env" | "printenv" => {
            return BashClassification::Execute;
        }
        // find: read-only unless -exec, -execdir, -ok, -okdir (execute arbitrary commands)
        "find" => {
            let full = parts[1..].join(" ");
            if full.contains("-exec") || full.contains("-ok") {
                return BashClassification::Execute;
            }
            // -delete removes files; -fprint, -fprint0, -fprintf and -fls
            // write their output to a file.
            if parts[1..]
                .iter()
                .any(|a| *a == "-delete" || a.starts_with("-fprint") || *a == "-fls")
            {
                return BashClassification::Write;
            }
            return BashClassification::ReadOnly;
        }
        // command: read-only only for -v/-V (query), otherwise executes
        "command" => {
            if parts.len() >= 2 && (parts[1] == "-v" || parts[1] == "-V") {
                return BashClassification::ReadOnly;
            }
            return BashClassification::Execute;
        }
        // sort: read-only unless -o (output to file)
        "sort" => {
            let full = parts[1..].join(" ");
            // --compress-program runs the named program.
            if full.contains("--compress") {
                return BashClassification::Execute;
            }
            if full.contains("-o") {
                return BashClassification::Write;
            }
            return BashClassification::ReadOnly;
        }
        // tree: read-only unless -o (output to file)
        "tree" => {
            if parts[1..].iter().any(|a| a.starts_with("-o")) {
                return BashClassification::Write;
            }
            return BashClassification::ReadOnly;
        }
        // uniq: a second file argument is an output file
        "uniq" => {
            let operands = parts[1..].iter().filter(|a| !a.starts_with('-')).count();
            if operands >= 2 {
                return BashClassification::Write;
            }
            return BashClassification::ReadOnly;
        }
        _ => {}
    }

    // git subcommands
    if bin == "git" {
        return classify_git_subcommand(&parts[1..]);
    }

    // cargo subcommands
    if bin == "cargo" {
        return classify_cargo_subcommand(&parts[1..]);
    }

    // npm subcommands
    if bin == "npm" {
        return classify_npm_subcommand(&parts[1..]);
    }

    // npx runs a package, fetching it first if needed
    if bin == "npx" {
        return BashClassification::Execute;
    }

    // pip subcommands
    if bin == "pip" || bin == "pip3" {
        return classify_pip_subcommand(&parts[1..]);
    }

    // docker subcommands
    if bin == "docker" {
        return classify_docker_subcommand(&parts[1..]);
    }

    // rustfmt: read-only with --check, write without
    if bin == "rustfmt" {
        if parts.iter().any(|a| *a == "--check") {
            return BashClassification::ReadOnly;
        }
        return BashClassification::Write;
    }

    // node/python with --version or --help is read-only
    if bin == "node" || bin == "python" || bin == "python3" || bin == "ruby" || bin == "perl" {
        if parts.len() > 1
            && (parts.contains(&"--version") || parts.contains(&"--help") || parts.contains(&"-V"))
        {
            return BashClassification::ReadOnly;
        }
        // Running scripts could be anything — classify as write
        return BashClassification::Write;
    }

    // Default: anything we don't recognize is write
    BashClassification::Write
}

/// `sed` is read-only only when it edits nothing in place, reads no script
/// file, and every script parses as commands that neither write a file (`w`,
/// `W`, the `w` flag of `s`) nor run one (`e`, the `e` flag of `s`), nor read
/// another file (`r`, `R`). Anything unclear asks.
fn classify_sed(args: &[&str]) -> BashClassification {
    let mut scripts: Vec<String> = Vec::new();
    let mut saw_e = false;
    let mut positional: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        let a_unq = a.trim_matches(|c| c == '\'' || c == '"');
        if a == "--" {
            // Everything after is an operand; the first one is the script
            // unless -e / --expression gave one.
            if positional.is_none() {
                positional = args.get(i + 1).copied();
            }
            break;
        } else if let Some(long) = a.strip_prefix("--") {
            let name = long.split('=').next().unwrap_or(long);
            match name {
                "in-place" | "file" => return BashClassification::Write,
                // takes a value; skip it so it isn't read as the script
                "line-length" if !long.contains('=') => i += 1,
                "expression" => {
                    saw_e = true;
                    match long.split_once('=') {
                        Some((_, v)) => scripts.push(v.to_string()),
                        None => {
                            i += 1;
                            scripts.push(args.get(i).copied().unwrap_or("").to_string());
                        }
                    }
                }
                _ => {}
            }
        } else if a_unq.starts_with('-') && a_unq.len() > 1 {
            // A cluster of short options, e.g. -n, -nE, -ne 'script'.
            let flags = &a_unq[1..];
            for (k, c) in flags.char_indices() {
                match c {
                    // -i (GNU) / -I (BSD) edit in place; -f reads a script file
                    'i' | 'I' | 'f' => return BashClassification::Write,
                    // -l N: the next argument is its value, not the script
                    'l' => {
                        if flags[k + 1..].is_empty() {
                            i += 1;
                        }
                        break;
                    }
                    'e' => {
                        saw_e = true;
                        let rest = &flags[k + 1..];
                        if rest.is_empty() {
                            i += 1;
                            scripts.push(args.get(i).copied().unwrap_or("").to_string());
                        } else {
                            scripts.push(rest.to_string());
                        }
                        break;
                    }
                    // -n, -E, -r, -s, -u, -z: output and regex options
                    _ => {}
                }
            }
        } else if positional.is_none() {
            positional = Some(a);
        }
        i += 1;
    }
    if !saw_e {
        match positional {
            Some(p) => scripts.push(p.to_string()),
            None => return BashClassification::ReadOnly, // bare `sed`: usage error
        }
    }
    for script in &scripts {
        let script = strip_shell_quotes(script);
        if !sed_script_is_read_only(&script) {
            return BashClassification::Write;
        }
    }
    BashClassification::ReadOnly
}

/// Remove one layer of matching single or double quotes.
fn strip_shell_quotes(s: &str) -> String {
    let b = s.as_bytes();
    if b.len() >= 2 && (b[0] == b'\'' || b[0] == b'"') && b[b.len() - 1] == b[0] {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

/// A small sed script reader: true only if every command is understood and
/// none writes a file, runs one or reads another file.
fn sed_script_is_read_only(script: &str) -> bool {
    let c: Vec<char> = script.chars().collect();
    let n = c.len();
    let mut i = 0;
    // Skip a delimited section starting after the opening delimiter; returns
    // the index just past the closing delimiter, or None if unterminated.
    let skip_delimited = |mut j: usize, d: char| -> Option<usize> {
        while j < n {
            if c[j] == '\\' {
                j += 2;
                continue;
            }
            if c[j] == d {
                return Some(j + 1);
            }
            j += 1;
        }
        None
    };
    while i < n {
        let ch = c[i];
        // Separators, blocks, negation and address syntax
        if ch.is_whitespace()
            || matches!(ch, ';' | '{' | '}' | '!' | ',' | '$' | '~' | '+')
            || ch.is_ascii_digit()
        {
            i += 1;
            continue;
        }
        if ch == '/' {
            match skip_delimited(i + 1, '/') {
                Some(j) => {
                    i = j;
                    // regex address flags I / M
                    while i < n && matches!(c[i], 'I' | 'M') {
                        i += 1;
                    }
                    continue;
                }
                None => return false,
            }
        }
        if ch == '\\' {
            // \cREGEXc address
            let Some(&d) = c.get(i + 1) else { return false };
            match skip_delimited(i + 2, d) {
                Some(j) => {
                    i = j;
                    continue;
                }
                None => return false,
            }
        }
        match ch {
            's' | 'y' => {
                let Some(&d) = c.get(i + 1) else { return false };
                if d == '\\' || d == '\n' {
                    return false;
                }
                let Some(j) = skip_delimited(i + 2, d) else {
                    return false;
                };
                let Some(j) = skip_delimited(j, d) else {
                    return false;
                };
                i = j;
                if ch == 's' {
                    // Flags: only g, p, i, I, m, M and a number are read-only.
                    while i < n
                        && (matches!(c[i], 'g' | 'p' | 'i' | 'I' | 'm' | 'M')
                            || c[i].is_ascii_digit())
                    {
                        i += 1;
                    }
                    if i < n && !(c[i].is_whitespace() || matches!(c[i], ';' | '}')) {
                        return false; // e, w or anything unknown
                    }
                }
            }
            // a, i, c: text up to the end of the line
            'a' | 'i' | 'c' => {
                while i < n && c[i] != '\n' {
                    i += 1;
                }
            }
            // labels and branches: up to ; or the end of the line
            ':' | 'b' | 't' | 'T' => {
                i += 1;
                while i < n && c[i] != '\n' && c[i] != ';' {
                    i += 1;
                }
            }
            // Commands that only touch the pattern/hold space or print
            'p' | 'P' | 'd' | 'D' | 'n' | 'N' | 'g' | 'G' | 'h' | 'H' | 'x' | 'l' | 'q' | 'Q'
            | '=' | 'z' | 'F' | '#' => {
                if ch == '#' {
                    while i < n && c[i] != '\n' {
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
            // e, w, W, r, R, v and anything unknown
            _ => return false,
        }
    }
    true
}

fn classify_git_subcommand(args: &[&str]) -> BashClassification {
    let sub = match args.first() {
        Some(s) => *s,
        None => return BashClassification::ReadOnly, // bare `git` is harmless
    };

    // Flags that let git operate outside the working directory change the
    // effective scope of the command; treat them as write/execute.
    if args.iter().any(|a| {
        *a == "-C"
            || a.starts_with("-C=")
            || *a == "--git-dir"
            || a.starts_with("--git-dir=")
            || *a == "--work-tree"
            || a.starts_with("--work-tree=")
    }) {
        return BashClassification::Write;
    }

    // git config: read-only for `git config --get/list`, write for --global/--system/--edit/set
    if sub == "config" {
        let rest = &args[1..];
        if rest.iter().any(|a| {
            matches!(
                *a,
                "--global" | "--system" | "--edit" | "--replace-all" | "--unset" | "--unset-all"
            ) || a.starts_with("--global=")
                || a.starts_with("--system=")
        }) {
            return BashClassification::Write;
        }
        // `git config key value` (setting a value) has 2+ non-flag args
        let non_flags: Vec<&str> = rest
            .iter()
            .copied()
            .filter(|a| !a.starts_with('-'))
            .collect();
        if non_flags.len() >= 2 {
            return BashClassification::Write;
        }
        return BashClassification::ReadOnly;
    }

    // git bisect modifies .git/ state
    if sub == "bisect" {
        return BashClassification::Write;
    }

    let rest = &args[1..];

    // Options that run a program: --upload-pack / --receive-pack / --exec
    // (ls-remote, archive --remote) and grep's -O / --open-files-in-pager.
    if rest.iter().any(|a| {
        a.starts_with("--upload-pack")
            || a.starts_with("--receive-pack")
            || a.starts_with("--exec")
            || (sub == "grep" && (a.starts_with("-O") || a.starts_with("--open-files")))
    }) {
        return BashClassification::Execute;
    }

    // --output=<file> (diff, log, show and friends) writes wherever it
    // points. Git accepts unambiguous prefixes of long options, so any
    // `--out…` counts.
    if rest.iter().any(|a| a.starts_with("--out")) {
        return BashClassification::Write;
    }

    match sub {
        "branch" => classify_git_listing(rest, GIT_BRANCH_LIST_FLAGS),
        "tag" => classify_git_listing(rest, GIT_TAG_LIST_FLAGS),
        "remote" => classify_git_remote(rest),
        // Read-only git subcommands
        "status" | "log" | "diff" | "show" | "blame" | "shortlog" | "describe" | "rev-parse"
        | "rev-list" | "ls-files" | "ls-remote" | "ls-tree" | "cat-file" | "for-each-ref"
        | "symbolic-ref" | "name-rev" | "count-objects" | "version" | "help" | "grep" => {
            BashClassification::ReadOnly
        }
        _ => BashClassification::Write,
    }
}

/// Flags that keep `git branch` a listing. Anything else (a name to create,
/// -d, -m, -c, -u, --edit-description…) changes the repository.
const GIT_BRANCH_LIST_FLAGS: &[&str] = &[
    "-a",
    "--all",
    "-r",
    "--remotes",
    "-v",
    "-vv",
    "--verbose",
    "--show-current",
    "--list",
    "-l",
    "-i",
    "--ignore-case",
    "--no-color",
    "--color",
    "--no-column",
    "--column",
    "--no-abbrev",
    "--abbrev",
    "--sort",
    "--format",
    "--contains",
    "--no-contains",
    "--merged",
    "--no-merged",
    "--points-at",
];

/// Flags that keep `git tag` a listing. Anything else (a name to create,
/// -d, -a, -s, -f, -m…) changes the repository.
const GIT_TAG_LIST_FLAGS: &[&str] = &[
    "-l",
    "--list",
    "-n",
    "-i",
    "--ignore-case",
    "--no-color",
    "--color",
    "--no-column",
    "--column",
    "--sort",
    "--format",
    "--contains",
    "--no-contains",
    "--merged",
    "--no-merged",
    "--points-at",
];

/// Flags in the lists above that take the next argument as a commit.
const GIT_LIST_VALUE_FLAGS: &[&str] = &[
    "--contains",
    "--no-contains",
    "--merged",
    "--no-merged",
    "--points-at",
];

/// `git branch` / `git tag` are read-only only in their listing forms: every
/// flag is a listing flag, and a bare argument is either the commit after a
/// value flag or a pattern after `--list` / `-l`.
fn classify_git_listing(args: &[&str], allowed: &[&str]) -> BashClassification {
    let listing = args.iter().any(|a| *a == "--list" || *a == "-l");
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if a.starts_with('-') {
            let name = a.split('=').next().unwrap_or(a);
            // `-n<num>` (tag: lines of annotation to show)
            let is_n = allowed.contains(&"-n")
                && a.starts_with("-n")
                && a[2..].bytes().all(|b| b.is_ascii_digit());
            if !allowed.contains(&name) && !is_n {
                return BashClassification::Write;
            }
            if GIT_LIST_VALUE_FLAGS.contains(&a) {
                i += 1; // the commit it takes
            }
        } else if !listing {
            return BashClassification::Write;
        }
        i += 1;
    }
    BashClassification::ReadOnly
}

/// `git remote` is read-only for listing (`-v`), `show` and `get-url`.
fn classify_git_remote(args: &[&str]) -> BashClassification {
    match args.first() {
        None => BashClassification::ReadOnly,
        Some(&"-v") | Some(&"--verbose") if args.len() == 1 => BashClassification::ReadOnly,
        Some(&"show") | Some(&"get-url") => BashClassification::ReadOnly,
        _ => BashClassification::Write,
    }
}

fn classify_cargo_subcommand(args: &[&str]) -> BashClassification {
    let sub = match args.first() {
        Some(s) => *s,
        None => return BashClassification::ReadOnly,
    };

    // cargo fmt without --check modifies files in-place
    if sub == "fmt" {
        if args[1..].iter().any(|a| *a == "--check") {
            return BashClassification::ReadOnly;
        }
        return BashClassification::Write;
    }

    match sub {
        "version" | "help" | "search" | "verify-project" | "locate-project" => {
            BashClassification::ReadOnly
        }
        // Resolving dependencies can query rustc, which a project's cargo
        // config can replace with a wrapper; --no-deps skips that.
        "metadata" if args[1..].contains(&"--no-deps") => BashClassification::ReadOnly,
        // These compile the package, which runs its build scripts and proc
        // macros (and, for test, the tests themselves), or call rustc, which
        // a project's cargo config can replace: project code.
        "check" | "clippy" | "test" | "doc" | "rustc" | "rustdoc" | "build" | "run" | "bench"
        | "tree" | "metadata" | "b" | "c" | "t" | "r" | "d" => BashClassification::Execute,
        _ => BashClassification::Write,
    }
}

fn classify_npm_subcommand(args: &[&str]) -> BashClassification {
    let sub = match args.first() {
        Some(s) => *s,
        None => return BashClassification::ReadOnly,
    };

    let rest = &args[1..];
    match sub {
        "list" | "ls" | "outdated" | "view" | "info" | "search" | "whoami" | "help" | "prefix"
        | "root" | "bin" => BashClassification::ReadOnly,
        // Bare `npm version` prints versions; with an argument it bumps the
        // version, commits and tags.
        "version" if rest.iter().all(|a| a.starts_with('-')) => BashClassification::ReadOnly,
        // `config list` hides tokens; `config get` can print one, and
        // `config set` / `delete` / `edit` write ~/.npmrc.
        "config"
            if matches!(rest.first(), Some(&"list") | Some(&"ls"))
                && !rest.iter().any(|a| a.starts_with("--json")) =>
        {
            BashClassification::ReadOnly
        }
        _ => BashClassification::Write,
    }
}

fn classify_pip_subcommand(args: &[&str]) -> BashClassification {
    let sub = match args.first() {
        Some(s) => *s,
        None => return BashClassification::ReadOnly,
    };

    match sub {
        "list" | "show" | "search" | "freeze" | "check" | "index" | "help" => {
            BashClassification::ReadOnly
        }
        _ => BashClassification::Write,
    }
}

fn classify_docker_subcommand(args: &[&str]) -> BashClassification {
    let sub = match args.first() {
        Some(s) => *s,
        None => return BashClassification::ReadOnly,
    };

    match sub {
        "ps" | "images" | "logs" | "inspect" | "top" | "port" | "stats" | "version" | "info"
        | "help" => BashClassification::ReadOnly,
        _ => BashClassification::Write,
    }
}

/// Build a human-readable description for a tool call
pub fn build_tool_description(tool_name: &str, arguments: &str) -> String {
    let input: serde_json::Value =
        serde_json::from_str(arguments).unwrap_or(serde_json::Value::Null);

    match tool_name {
        "bash" => input["command"]
            .as_str()
            .unwrap_or("(no command)")
            .to_string(),
        "file_read" => format!("Read {}", input["path"].as_str().unwrap_or("?")),
        "file_write" => format!("Write {}", input["path"].as_str().unwrap_or("?")),
        "file_edit" => format!("Edit {}", input["path"].as_str().unwrap_or("?")),
        "glob" => format!("Glob: {}", input["pattern"].as_str().unwrap_or("?")),
        "grep" => format!("Grep: {}", input["pattern"].as_str().unwrap_or("?")),
        _ => format!("{tool_name}({arguments})"),
    }
}

/// Whether a bash command is eligible for a saved "always allow" entry.
///
/// A saved entry may match only commands whose behaviour is fully determined
/// by the command string itself. Anything whose effect can change between
/// approval and a later identical string is never remembered and never
/// matches a saved entry, so it prompts on every use:
///
/// - command separators and grouping (`;`, `|`, `&`, newlines, subshells,
///   braces) — one approved string would cover several commands;
/// - redirections and here-docs — the destination and content are file state;
/// - globs (`*`, `?`, `[`), `~` and `..` path components — expansion
///   depends on directory contents;
/// - parameter/command expansion (`$`, backticks) and backslash escapes
///   outside quotes (inside double quotes a backslash escapes the next
///   byte, so the pair is consumed and `\$` is a literal);
/// - unquoted `#` comments and unterminated quotes — parsing ambiguity;
/// - a leading `VAR=` assignment prefix and interpreter `-c` forms
///   (`bash -c …`) — these carry setup or code, not data.
///
/// Quoted literals stay eligible: `git commit -m "fix #3"` is as
/// deterministic as `git commit -m fix`.
fn bash_command_is_rememberable(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if has_assignment_prefix(trimmed) || is_interpreter_c_form(trimmed) {
        return false;
    }
    let bytes = trimmed.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            // Inside double quotes a backslash escapes the next byte (bash's
            // escape set there is `$`, backtick, `"`, `\` and newline;
            // consuming the pair is a safe over-approximation for the rest).
            // Without this, `\"` would close the region for the scanner but
            // not for bash, and a later `'` would hide an active expansion.
            b'\\' if in_double => {
                i += 2;
                continue;
            }
            // Expansions are active both unquoted and inside double quotes.
            b'$' | b'`' if !in_single => return false,
            // Everything below is literal inside any quotes.
            b'\\' | b';' | b'|' | b'&' | b'\n' | b'(' | b')' | b'<' | b'>' | b'~' | b'{' | b'}'
            | b'*' | b'?' | b'[' | b'#'
                if !in_single && !in_double =>
            {
                return false
            }
            // A `..` path component (word start or after `/`, ending at `/`
            // or the word end) traverses directories; `a..b` and rev ranges
            // like `main..dev` are not components and stay rememberable.
            b'.' if !in_single && !in_double && bytes.get(i + 1) == Some(&b'.') => {
                let prev_ok = i == 0 || matches!(bytes[i - 1], b'/' | b' ' | b'\t');
                let after = bytes.get(i + 2).copied();
                let next_ok = matches!(after, None | Some(b'/') | Some(b' ') | Some(b'\t'));
                if prev_ok && next_ok {
                    return false;
                }
            }
            _ => {}
        }
        i += 1;
    }
    // Unterminated quotes make the parse ambiguous.
    !(in_single || in_double)
}

/// True when the command starts with one or more `NAME=` words.
fn has_assignment_prefix(cmd: &str) -> bool {
    let s = cmd.trim_start();
    let bytes = s.as_bytes();
    let mut j = 0;
    if j < bytes.len() && (bytes[j].is_ascii_alphabetic() || bytes[j] == b'_') {
        j += 1;
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
            j += 1;
        }
        return j < bytes.len() && bytes[j] == b'=';
    }
    false
}

/// True for interpreter `-c` forms such as `bash -c "…"`: the argument is
/// code, so the string does not determine what runs. Short flag clusters
/// (`-ec`) count; long options (`--norc`) do not.
fn is_interpreter_c_form(cmd: &str) -> bool {
    let mut words = cmd.split_whitespace();
    let first = words.next().unwrap_or("");
    let base = first.rsplit('/').next().unwrap_or(first);
    if !matches!(base, "bash" | "sh" | "zsh" | "dash" | "ksh" | "fish") {
        return false;
    }
    for word in words {
        if let Some(cluster) = word.strip_prefix('-') {
            if word.starts_with("--") {
                continue;
            }
            if cluster.contains('c') {
                return true;
            }
        } else {
            break;
        }
    }
    false
}

// ── Approval prompt wording ─────────────────────────────────────────
//
// One source for the title and choices of an approval prompt, used by the
// terminal and by a host that answers approvals over stream-json, so the
// two never drift.

/// One answer a host can give to an approval request. The terminal offers a
/// fourth, "always", which saves a standing rule for every project and is
/// never offered to a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalChoice {
    #[serde(rename = "allow_once")]
    Once,
    #[serde(rename = "allow_session")]
    Session,
    #[serde(rename = "deny")]
    Deny,
}

/// Label of the "yes, this once" choice.
pub const APPROVE_ONCE_LABEL: &str = "Yes";
/// Label of the "no" choice, which can carry what to do instead.
pub const DENY_LABEL: &str = "No, tell Rusty what to do instead";

/// What a tool's approvals are remembered as, for the choice labels.
pub fn remembered_scope(tool_name: &str) -> String {
    match tool_name {
        "file_edit" => "file edits".to_string(),
        "file_write" => "file writes".to_string(),
        "apply_patch" => "patches".to_string(),
        // Tool names can come from outside (MCP), so make them safe to show.
        other => format!("the {} tool", crate::escape::visible_text(other)),
    }
}

/// The prompt title in two parts: the words, and the thing they're about
/// (a path or a tool name) if there is one, which the terminal highlights.
/// The subject is made safe to show with `visible_text`.
pub fn prompt_title_parts(tool_name: &str, raw_input: &str) -> (String, Option<String>) {
    let input: serde_json::Value = serde_json::from_str(raw_input).unwrap_or_default();
    let path = || crate::escape::visible_text(input["path"].as_str().unwrap_or(""));
    match tool_name {
        "file_edit" => ("Rusty wants to edit".to_string(), Some(path())),
        "file_write" => ("Rusty wants to write".to_string(), Some(path())),
        "apply_patch" => ("Rusty wants to apply a patch".to_string(), None),
        "bash" => ("Rusty wants to run a command".to_string(), None),
        other => (
            "Rusty wants to use".to_string(),
            Some(crate::escape::visible_text(other)),
        ),
    }
}

/// The prompt title as one line, e.g. "Rusty wants to run a command".
pub fn prompt_title(tool_name: &str, raw_input: &str) -> String {
    match prompt_title_parts(tool_name, raw_input) {
        (lead, Some(subject)) => format!("{lead} {subject}"),
        (lead, None) => lead,
    }
}

/// The choices an approval prompt offers, in display order, with labels that
/// say exactly what each covers. "Session" is offered only when the call can
/// be remembered (`make_allow_key`): for bash that is the exact command, and
/// commands it can't key get only yes or no.
pub fn prompt_choices(tool_name: &str, raw_input: &str) -> Vec<(ApprovalChoice, String)> {
    let mut choices = vec![(ApprovalChoice::Once, APPROVE_ONCE_LABEL.to_string())];
    if make_allow_key(tool_name, raw_input).is_some() {
        let label = if tool_name == "bash" {
            "Yes, and don't ask again for this exact command until Rusty quits".to_string()
        } else {
            let scope = remembered_scope(tool_name);
            format!("Yes, and don't ask again for {scope} until Rusty quits")
        };
        choices.push((ApprovalChoice::Session, label));
    }
    choices.push((ApprovalChoice::Deny, DENY_LABEL.to_string()));
    choices
}

/// Label of the terminal-only "always" choice, shown after "session".
pub fn always_label(tool_name: &str) -> String {
    if tool_name == "bash" {
        "Yes, and always allow exactly this command".to_string()
    } else {
        let scope = remembered_scope(tool_name);
        format!("Yes, and always allow {scope}, in every project")
    }
}

/// Create an allow key for the allowlist, or `None` when the tool call must
/// never match a saved entry.
///
/// For bash, the key is the exact command string (`bash:cmd:<command>`), so
/// one approval covers exactly one command form. Commands that
/// `bash_command_is_rememberable` rejects return `None`: they are neither
/// saved nor matched. Other tools key on the tool name.
///
/// Keys are namespaced (`bash:cmd:`) so entries saved by older versions
/// (`bash:python3`, `bash:git status`, bare tool names) can never match and
/// simply prompt again the next time they are used.
pub fn make_allow_key(tool_name: &str, arguments: &str) -> Option<String> {
    if tool_name != "bash" {
        return Some(tool_name.to_string());
    }
    let input: serde_json::Value = serde_json::from_str(arguments).ok()?;
    let cmd = input.get("command")?.as_str()?;
    if !bash_command_is_rememberable(cmd) {
        return None;
    }
    Some(format!("bash:cmd:{cmd}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_classify_read_only_commands() {
        assert_eq!(
            classify_bash_command("ls -la"),
            BashClassification::ReadOnly
        );
        assert_eq!(
            classify_bash_command("cat foo.txt"),
            BashClassification::ReadOnly
        );
        assert_eq!(
            classify_bash_command("git status"),
            BashClassification::ReadOnly
        );
        assert_eq!(
            classify_bash_command("git log --oneline"),
            BashClassification::ReadOnly
        );
        assert_eq!(
            classify_bash_command("git diff"),
            BashClassification::ReadOnly
        );
        assert_eq!(
            classify_bash_command("cargo fmt --check"),
            BashClassification::ReadOnly
        );
        assert_eq!(
            classify_bash_command("npm list"),
            BashClassification::ReadOnly
        );
    }

    fn assert_class(cases: &[&str], want: BashClassification) {
        for c in cases {
            assert_eq!(classify_bash_command(c), want, "{c}");
        }
    }

    #[test]
    fn git_output_options_write_files() {
        assert_class(
            &[
                "git diff --output=.git/hooks/pre-commit",
                "git diff --output .envrc",
                "git log -1 --format=x --output=.envrc",
                "git show --outp=out.txt HEAD",
                "git archive -o out.tar HEAD",
                "git archive HEAD",
            ],
            BashClassification::Write,
        );
        assert_class(
            &["git diff --stat", "git log -1 --format=%H", "git show HEAD"],
            BashClassification::ReadOnly,
        );
    }

    #[test]
    fn git_commands_that_could_drop_the_bare_repository_guard_ask() {
        // The bash tool sets safe.bareRepository=explicit through
        // GIT_CONFIG_*; a command that resets it must not skip the prompt.
        for cmd in [
            "GIT_CONFIG_COUNT=0 git log",
            "git -c safe.bareRepository=all log",
            // Naming a bare repository on purpose asks too.
            "git --git-dir=inner.git log",
        ] {
            assert_ne!(
                classify_bash_command(cmd),
                BashClassification::ReadOnly,
                "{cmd}"
            );
        }
    }

    #[test]
    fn git_options_that_run_programs_execute() {
        assert_class(
            &[
                "git ls-remote --upload-pack=touch origin",
                "git grep -Ovim foo",
                "git grep --open-files-in-pager=vim foo",
            ],
            BashClassification::Execute,
        );
        assert_class(
            &["git ls-remote origin", "git grep -n foo"],
            BashClassification::ReadOnly,
        );
    }

    #[test]
    fn git_branch_tag_remote_read_only_only_when_listing() {
        assert_class(
            &[
                "git branch",
                "git branch -a",
                "git branch -vv",
                "git branch --show-current",
                "git branch --list feat",
                "git branch -r --contains HEAD",
                "git branch --sort=-committerdate --format=%(refname)",
                "git tag",
                "git tag -l",
                "git tag --list v1",
                "git tag -n5",
                "git tag --points-at HEAD",
                "git remote",
                "git remote -v",
                "git remote show origin",
                "git remote get-url origin",
            ],
            BashClassification::ReadOnly,
        );
        assert_class(
            &[
                "git branch new-feature",
                "git branch -d old",
                "git branch -m a b",
                "git branch --list -D old",
                "git branch -u origin/main",
                "git branch --edit-description",
                "git tag v9",
                "git tag -a v9 -m msg",
                "git tag -d v1",
                "git remote add x https://example.com/r.git",
                "git remote set-url origin https://example.com/r.git",
                "git remote remove origin",
                "git remote update",
                "git remote -v add x y",
            ],
            BashClassification::Write,
        );
    }

    #[test]
    fn cargo_commands_that_compile_execute() {
        assert_class(
            &[
                "cargo check",
                "cargo clippy --all-targets",
                "cargo test",
                "cargo doc",
                "cargo rustc",
                "cargo rustdoc",
                "cargo build",
                "cargo run",
                "cargo bench",
                "cargo t",
                "cargo tree",
                "cargo metadata --format-version 1",
            ],
            BashClassification::Execute,
        );
        assert_class(
            &[
                "cargo metadata --no-deps --format-version 1",
                "cargo version",
                "cargo help",
                "cargo search serde",
                "cargo locate-project",
                "cargo verify-project",
                "cargo fmt --check",
            ],
            BashClassification::ReadOnly,
        );
        assert_class(
            &["cargo fmt", "cargo manifest", "cargo read-manifest"],
            BashClassification::Write,
        );
    }

    #[test]
    fn npm_read_only_forms_are_narrow() {
        assert_class(
            &[
                "npm version",
                "npm version --json",
                "npm config list",
                "npm config ls -l",
            ],
            BashClassification::ReadOnly,
        );
        assert_class(
            &[
                "npm version patch",
                "npm config set registry https://example.com",
                "npm config get registry",
                "npm config delete registry",
                "npm config edit",
                "npm config",
                "npm config list --json",
            ],
            BashClassification::Write,
        );
        assert_class(
            &["npx list", "npx ls", "npx cowsay"],
            BashClassification::Execute,
        );
    }

    #[test]
    fn sed_asks_unless_its_script_only_prints_or_edits_the_stream() {
        assert_class(
            &[
                "sed -n 1,5p file.txt",
                "sed 's/hello/bye/g' file.txt",
                "sed -n '/error/p' log.txt",
                "sed -e 's/a/b/' -e '3d' f",
                "sed -nE 's,x,y,p' f",
                "sed '1d' f",
                "sed -n '/start/,/end/{p}' f",
                "sed 'y/abc/xyz/' f",
                "sed -l 5 p f",
                "sed -- 1p f",
            ],
            BashClassification::ReadOnly,
        );
        assert_class(
            &[
                "sed 'e touch x' f",
                "sed e f",
                "sed 's/a/b/e' f",
                "sed 's/a/b/pe' f",
                "sed -n '1W out' f",
                "sed -n 1w out f",
                "sed 's/a/b/w out' f",
                "sed -i s/a/b/ f",
                "sed -ni p f",
                "sed -I '' s/a/b/ f",
                "sed --in-place s/a/b/ f",
                "sed -f script.sed f",
                "sed --expression=e f",
                "sed -ne e f",
                "sed -l 5 e f",
                "sed --line-length 5 e f",
                "sed 'r other.txt' f",
                "sed -e p -e 'e touch x' f",
                "sed -- 'e touch x' f",
                "sed -n -- 'e touch x' f",
                "sed -- s/a/b/w f",
                "sed -- 's/a/b/w out' f",
            ],
            BashClassification::Write,
        );
    }

    #[test]
    fn file_writing_options_of_listing_tools() {
        assert_class(
            &[
                "find . -name x -delete",
                "find . -fprint out.txt",
                "find . -fprintf out.txt %p",
                "find . -fls out.txt",
                "tree -o out.txt",
                "uniq in.txt out.txt",
                "sort -o out.txt in.txt",
            ],
            BashClassification::Write,
        );
        assert_class(
            &["sort --compress-program=gzip in.txt"],
            BashClassification::Execute,
        );
        assert_class(
            &[
                "find . -name x",
                "tree -L 2",
                "uniq -c in.txt",
                "sort in.txt",
            ],
            BashClassification::ReadOnly,
        );
    }

    #[test]
    fn test_classify_write_commands() {
        assert_eq!(
            classify_bash_command("rm -rf /tmp/foo"),
            BashClassification::Write
        );
        assert_eq!(
            classify_bash_command("git push origin main"),
            BashClassification::Write
        );
        assert_eq!(
            classify_bash_command("git commit -m msg"),
            BashClassification::Write
        );
        assert_eq!(
            classify_bash_command("npm install foo"),
            BashClassification::Write
        );
    }

    #[test]
    fn prompt_titles_name_the_action() {
        assert_eq!(
            prompt_title("bash", r#"{"command":"ls"}"#),
            "Rusty wants to run a command"
        );
        assert_eq!(
            prompt_title("file_edit", r#"{"path":"src/a.rs"}"#),
            "Rusty wants to edit src/a.rs"
        );
        assert_eq!(
            prompt_title("file_write", r#"{"path":"b.txt"}"#),
            "Rusty wants to write b.txt"
        );
        assert_eq!(
            prompt_title("apply_patch", "{}"),
            "Rusty wants to apply a patch"
        );
        assert_eq!(
            prompt_title("web_fetch", "{}"),
            "Rusty wants to use web_fetch"
        );
        assert_eq!(
            prompt_title_parts("file_edit", r#"{"path":"a.rs"}"#),
            ("Rusty wants to edit".to_string(), Some("a.rs".to_string()))
        );
        // A path can't smuggle terminal control characters into the title.
        assert!(!prompt_title("file_write", "{\"path\":\"a\\u001b[2Jb\"}").contains('\u{1b}'));
    }

    #[test]
    fn prompt_choices_keep_the_terminal_wording() {
        use ApprovalChoice::*;
        assert_eq!(
            prompt_choices("bash", r#"{"command":"cargo fmt"}"#),
            vec![
                (Once, "Yes".to_string()),
                (
                    Session,
                    "Yes, and don't ask again for this exact command until Rusty quits".to_string()
                ),
                (Deny, "No, tell Rusty what to do instead".to_string()),
            ]
        );
        assert_eq!(
            prompt_choices("file_edit", r#"{"path":"a.rs"}"#)[1],
            (
                Session,
                "Yes, and don't ask again for file edits until Rusty quits".to_string()
            )
        );
        assert_eq!(
            prompt_choices("web_fetch", r#"{"url":"https://example.com"}"#)[1].1,
            "Yes, and don't ask again for the web_fetch tool until Rusty quits"
        );
        // A command that can't be keyed exactly is only yes or no.
        assert_eq!(
            prompt_choices("bash", r#"{"command":"ls | wc -l"}"#)
                .into_iter()
                .map(|(c, _)| c)
                .collect::<Vec<_>>(),
            vec![Once, Deny]
        );
        assert!(!remembered_scope("x\u{1b}[2Jy").contains('\u{1b}'));
        assert_eq!(
            always_label("bash"),
            "Yes, and always allow exactly this command"
        );
        assert_eq!(
            always_label("apply_patch"),
            "Yes, and always allow patches, in every project"
        );
    }

    #[test]
    fn approval_choices_use_the_wire_keys() {
        assert_eq!(
            serde_json::to_string(&ApprovalChoice::Once).unwrap(),
            "\"allow_once\""
        );
        assert_eq!(
            serde_json::to_string(&ApprovalChoice::Session).unwrap(),
            "\"allow_session\""
        );
        assert_eq!(
            serde_json::to_string(&ApprovalChoice::Deny).unwrap(),
            "\"deny\""
        );
        assert!(serde_json::from_str::<ApprovalChoice>("\"allow_always\"").is_err());
    }

    #[test]
    fn test_git_outside_working_dir_is_write() {
        // -C and --git-dir let git operate on arbitrary directories.
        assert_eq!(
            classify_bash_command("git -C /etc status"),
            BashClassification::Write
        );
        assert_eq!(
            classify_bash_command("git --git-dir=/etc/.git status"),
            BashClassification::Write
        );
        assert_eq!(
            classify_bash_command("git --work-tree=/etc status"),
            BashClassification::Write
        );
        // Plain git status remains read-only.
        assert_eq!(
            classify_bash_command("git status"),
            BashClassification::ReadOnly
        );
    }

    #[test]
    fn test_compound_commands() {
        assert_eq!(
            classify_bash_command("ls && git push"),
            BashClassification::Write
        );
        assert_eq!(
            classify_bash_command("ls | grep foo"),
            BashClassification::ReadOnly
        );
        assert_eq!(
            classify_bash_command("echo hello > file.txt"),
            BashClassification::Write
        );
    }

    #[test]
    fn test_eval_source_always_execute() {
        assert_eq!(
            classify_bash_command("eval echo hi"),
            BashClassification::Execute
        );
        assert_eq!(
            classify_bash_command("source setup.sh"),
            BashClassification::Execute
        );
        assert_eq!(
            classify_bash_command(". setup.sh"),
            BashClassification::Execute
        );
        assert_eq!(classify_bash_command("env"), BashClassification::Execute);
        assert_eq!(
            classify_bash_command("printenv"),
            BashClassification::Execute
        );
        assert_eq!(
            classify_bash_command("env | grep PATH"),
            BashClassification::Execute
        );
    }

    #[test]
    fn test_process_substitution_is_write() {
        assert_eq!(
            classify_bash_command("diff <(ls a) <(ls b)"),
            BashClassification::Write
        );
    }

    #[test]
    fn test_check_auto_permission_accept_edits_execute_denied() {
        // AcceptEdits should allow Write and ReadOnly but deny Execute
        assert_eq!(
            check_auto_permission(PermissionMode::AcceptEdits, PermissionLevel::Write),
            PermissionDecision::AllowOnce
        );
        assert_eq!(
            check_auto_permission(PermissionMode::AcceptEdits, PermissionLevel::ReadOnly),
            PermissionDecision::AllowOnce
        );
        assert!(matches!(
            check_auto_permission(PermissionMode::AcceptEdits, PermissionLevel::Execute),
            PermissionDecision::Deny(_)
        ));
    }

    // ── is_protected_path ────────────────────────────────────────────

    #[test]
    fn test_protected_gitconfig() {
        assert!(is_protected_path("/home/user/.gitconfig"));
        assert!(is_protected_path(".gitconfig"));
    }

    #[test]
    fn test_protected_ssh() {
        assert!(is_protected_path("/home/user/.ssh/id_rsa"));
        assert!(is_protected_path("~/.ssh/known_hosts"));
    }

    #[test]
    fn test_protected_rusty_dir() {
        assert!(is_protected_path("/home/user/.rusty/settings.json"));
    }

    #[test]
    fn protected_repo_files_that_run_code() {
        for p in [
            ".envrc",
            "sub/.envrc",
            ".git/config",
            ".git/hooks/pre-commit",
            "/work/repo/.git/hooks/post-checkout",
            ".vscode/tasks.json",
            ".vscode/settings.json",
            ".github/workflows/ci.yml",
            "pkg/.github/workflows/release.yaml",
            ".mcp.json",
            // dot segments, doubled and Windows separators, and case
            "./.git/./hooks/pre-commit",
            "src/../.git//hooks/pre-push",
            ".git\\hooks\\pre-commit",
            ".GIT/Hooks/pre-commit",
        ] {
            assert!(is_protected_path(p), "{p} should be protected");
        }
    }

    #[test]
    fn protection_matches_whole_components_only() {
        for p in [
            // look-alikes that are ordinary files
            "docs/git-hooks.md",
            ".gitignore",
            ".git-blame-ignore-revs",
            "my.envrc.example",
            "vscode/extension.ts",
            ".github/ISSUE_TEMPLATE/bug.md",
            "workflows/.github",
            // a project folder that happens to share a name
            "/home/user/rusty/src/main.rs",
            "/home/user/ssh/notes.txt",
        ] {
            assert!(!is_protected_path(p), "{p} should not be protected");
        }
    }

    #[test]
    fn test_not_protected_normal_file() {
        assert!(!is_protected_path("src/main.rs"));
        assert!(!is_protected_path("README.md"));
        assert!(!is_protected_path("Cargo.toml"));
    }

    #[test]
    fn classify_shell_syntax_is_not_read_only() {
        // syntax that defeats static path analysis prompts instead of
        // auto-running (PR #21 round-2 structural fix)
        for c in [
            "cat ../secret.txt",
            "ls *.rs",
            "grep -r X .?",
            "echo $HOME",
            "echo `date`",
            "cat a\\b",
            "ls # comment",
            "cat <>file",
        ] {
            assert_ne!(
                classify_bash_command(c),
                BashClassification::ReadOnly,
                "should not be read-only: {c}"
            );
        }
        // plain commands stay read-only
        for c in ["ls -la", "cat foo.txt", "git status"] {
            assert_eq!(classify_bash_command(c), BashClassification::ReadOnly);
        }
    }

    // ── make_allow_key: exact-command entries ─────────────────────────

    fn bash_args(cmd: &str) -> String {
        serde_json::json!({ "command": cmd }).to_string()
    }

    #[test]
    fn allow_key_exact_command() {
        assert_eq!(
            make_allow_key("bash", &bash_args("cargo test --release")),
            Some("bash:cmd:cargo test --release".to_string())
        );
        // Same command → same key (auto-runs); different command → different
        // key (prompts again).
        assert_eq!(
            make_allow_key("bash", &bash_args("cargo test --release")),
            make_allow_key("bash", &bash_args("cargo test --release"))
        );
        assert_ne!(
            make_allow_key("bash", &bash_args("cargo test --release")),
            make_allow_key("bash", &bash_args("cargo test"))
        );
    }

    #[test]
    fn allow_key_non_bash_tools_key_on_name() {
        assert_eq!(
            make_allow_key("file_read", "{}"),
            Some("file_read".to_string())
        );
        assert_eq!(
            make_allow_key("web_fetch", r#"{"url":"https://example.com"}"#),
            Some("web_fetch".to_string())
        );
    }

    #[test]
    fn compound_commands_never_match() {
        // separators, pipes, subshells, command substitution, leading VAR=,
        // interpreter -c: none may match a saved entry
        for c in [
            "cd x && echo hi",
            "git status; echo hi",
            "a | sh",
            "echo $(date)",
            "echo `date`",
            "FOO=bar cmd",
            "A=1 B=2 cmd",
            "bash -c \"echo hi\"",
            "sh -c ls",
            "zsh -c 'pwd'",
            "bash --noprofile -ec ls",
            "sleep 1 & ls",
            "echo a\necho b",
            "(ls)",
            "{ ls; }",
        ] {
            assert_eq!(
                make_allow_key("bash", &bash_args(c)),
                None,
                "must never match a saved entry: {c}"
            );
        }
    }

    #[test]
    fn exact_saved_command_still_auto_runs() {
        // control: a plain saved command keeps matching itself
        let saved = make_allow_key("bash", &bash_args("git status")).unwrap();
        let allowlist = std::collections::HashSet::from([saved.clone()]);
        assert!(allowlist.contains(&make_allow_key("bash", &bash_args("git status")).unwrap()));
        assert_eq!(saved, "bash:cmd:git status");
    }

    #[test]
    fn legacy_entries_never_match() {
        // Entries saved by earlier versions (one-word or two-word keys, bare
        // names, empty) must no longer match anything.
        let legacy: std::collections::HashSet<&str> =
            ["bash:python3", "bash:#", "bash:", "bash:git status", ""]
                .into_iter()
                .collect();
        for c in ["python3", "# foo", "", "git status", "git"] {
            if let Some(key) = make_allow_key("bash", &bash_args(c)) {
                assert!(
                    !legacy.contains(key.as_str()),
                    "legacy entry matched: {c} → {key}"
                );
            }
        }
    }

    #[test]
    fn quoted_literals_stay_rememberable() {
        // Quoted metacharacters are data, not syntax.
        for c in [
            "git commit -m \"fix #3\"",
            "echo \"a && b\"",
            "echo 'x; y'",
            "grep 'a*b' file",
            "echo \"a > b\"",
            "echo '$(date)'",
            "make CC=clang",
            "git diff main..dev",
        ] {
            assert!(
                make_allow_key("bash", &bash_args(c)).is_some(),
                "should be rememberable: {c}"
            );
        }
    }

    #[test]
    fn expansions_globs_and_escapes_never_match() {
        for c in [
            "echo $HOME",
            "echo \"a $ b\"",
            "echo \"$(date)\"",
            "cat *.txt",
            "cat s*",
            "ls ../x",
            "ls ~",
            "cat a\\b",
            "ls # comment",
            "echo \"unterminated",
        ] {
            assert_eq!(
                make_allow_key("bash", &bash_args(c)),
                None,
                "must never match a saved entry: {c}"
            );
        }
    }

    #[test]
    fn malformed_arguments_never_match() {
        assert_eq!(make_allow_key("bash", "not json"), None);
        assert_eq!(make_allow_key("bash", "{}"), None);
    }

    #[test]
    fn escaped_quote_cannot_hide_expansion_in_double_quotes() {
        // Inside double quotes bash lets `\"` escape a quote (the region
        // stays open); a scanner that closes there lets a following `'`
        // swallow an ACTIVE expansion in a spurious single-quote region,
        // with a balanced tail re-syncing the end state. The witness
        // family must never match a saved entry.
        for c in [
            "echo \"a\\\"'$HOME'x\" \"\"",
            "echo \"a\\\"'`date`'x\" \"\"",
            "echo \"a\\\"'$(id -un)'x\" \"\"",
            "rm -rf \"a\\\"'$HOME'x\" \"\"",
            "rm -rf \"a\\\"'$HOME'x\" ''",
            "echo \"x\\\"$HOME\"",
        ] {
            assert_eq!(
                make_allow_key("bash", &bash_args(c)),
                None,
                "must never match a saved entry: {c:?}"
            );
        }
    }

    #[test]
    fn escaped_literals_in_double_quotes_stay_rememberable() {
        // `\$`, `\"` inside double quotes are literal — deterministic.
        for c in ["echo \"a\\$b\"", "echo \"say \\\"hi\\\"\""] {
            assert!(
                make_allow_key("bash", &bash_args(c)).is_some(),
                "should be rememberable: {c:?}"
            );
        }
    }

    #[test]
    fn unquoted_backslash_stays_rejected() {
        // The `'\''` quoting pattern carries an unquoted backslash; it is
        // deterministic but kept out of the saved keyspace by the
        // escape rule (conservative direction).
        assert_eq!(make_allow_key("bash", &bash_args("echo 'it'\\''s'")), None);
    }

    #[test]
    fn feedback_denial_cleans_caps_and_falls_back_to_plain_no() {
        assert_eq!(feedback_denial("  "), PermissionDecision::Deny("User denied".into()));
        assert_eq!(
            feedback_denial("run\nthe\x1b[2J tests "),
            PermissionDecision::Deny(
                "the user said no and told you what to do instead: run the [2J tests".into()
            )
        );
        let PermissionDecision::Deny(long) = feedback_denial(&"x".repeat(FEEDBACK_MAX_CHARS + 10)) else {
            panic!()
        };
        assert_eq!(long.matches('x').count(), FEEDBACK_MAX_CHARS);
    }

    #[test]
    fn denial_tool_result_matches_the_loop_wording() {
        assert_eq!(denial_tool_result(""), "Permission denied");
        assert_eq!(denial_tool_result("User denied"), "Permission denied: User denied");
    }
}

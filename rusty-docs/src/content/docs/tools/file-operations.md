---
title: File Operations
description: Read, write, and edit files
---


## file_read

Read the contents of a file. Supports reading specific line ranges.

### Parameters

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `path` | string | Yes | Path to the file (relative to the working directory, or absolute inside it) |
| `offset` | integer | No | Line number to start reading from (0-based) |
| `limit` | integer | No | Maximum number of lines to read |

### Example

Reading a file with a line range:

```json
{
  "path": "src/main.rs",
  "offset": 10,
  "limit": 20
}
```

This reads lines 11-30 of `src/main.rs`.

---

## file_write

Create or overwrite a file. Automatically creates parent directories if they do not exist.

### Parameters

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `path` | string | Yes | Path to the file |
| `content` | string | Yes | Content to write |

### Example

```json
{
  "path": "src/utils.rs",
  "content": "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n"
}
```

:::caution
`file_write` overwrites the entire file. For targeted edits, use `file_edit` or `apply_patch` instead.
:::

---

## file_edit

Edit a file by replacing an exact string match. The `old_string` must match exactly once in the file.

### Parameters

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `path` | string | Yes | Path to the file |
| `old_string` | string | Yes | Exact text to find (must be unique in the file) |
| `new_string` | string | Yes | Replacement text |

### Example

```json
{
  "path": "src/main.rs",
  "old_string": "fn main() {\n    println!(\"Hello\");\n}",
  "new_string": "fn main() {\n    println!(\"Hello, world!\");\n}"
}
```

If `old_string` matches multiple locations or is not found, the edit fails with an error.

---

## apply_patch

Create, update and delete several files in one call. The tool takes a single `patch` string in its own patch format (not a plain unified diff).

### Patch Format

```
*** Begin Patch
*** Add File: path/to/new_file.rs
+line 1
+line 2
*** Update File: path/to/existing.rs
@@ -10,3 +10,3 @@
 context line
-old line
+new line
 context line
*** Delete File: path/to/old_file.rs
*** End Patch
```

### Patch Sections

| Section | Description |
|---------|-------------|
| `*** Add File` | Create a new file with the specified content |
| `*** Update File` | Modify an existing file. Each change is a hunk that starts with an `@@ -start,count +start,count @@` header, followed by context (` `), removed (`-`) and added (`+`) lines. |
| `*** Delete File` | Remove a file |

### Fuzzy Matching

When applying updates, lines are compared with whitespace runs collapsed, and if a context or removed line is not at the expected position, the tool looks up to 3 lines away for it. This makes patches more resilient to minor whitespace differences and small line shifts.

### Example

```
*** Begin Patch
*** Update File: src/lib.rs
@@ -1,7 +1,7 @@
 use std::io;

-pub fn read_input() -> String {
+pub fn read_input() -> Result<String, io::Error> {
     let mut input = String::new();
-    std::io::stdin().read_line(&mut input).unwrap();
-    input
+    std::io::stdin().read_line(&mut input)?;
+    Ok(input)
 }
*** End Patch
```

---

## Working-Directory Checks

All file tools use `resolve_path()` to keep paths inside the working directory, in every permission mode:

- Paths are canonicalized, resolving symlinks and `..` components.
- Any path that escapes the working directory is rejected.
- Writes to protected files (credentials, shell start-up files, Rusty's settings, `.git/config`, `.git/hooks`, `.vscode`, `.github/workflows` and similar) always ask first, even in accept-edits and bypass mode. See [Protected Files](/configuration/permissions/#protected-files).
- **TOCTOU hardening**: The implementation avoids checking `path.exists()` before `canonicalize()` to prevent symlink race conditions. Pre-write verification (`verify_not_escaping_symlink()`) runs before file creation, and post-write re-verification (`verify_no_symlink_escape()`) runs after writes to guard against symlink attacks.

#!/usr/bin/env python3
"""Public-repo hygiene guard.

This repository is public. Nothing in it may reference private infrastructure:
no private network addresses, no internal hostnames, no non-public email
domains. This script checks generic patterns only; naming checks for people,
services or organisations remain a manual review step, because a list of
forbidden internal words cannot itself live in a public repository.

Modes:
  python3 scripts/check-public-hygiene.py --diff <base>   check lines added
      since <base> (used by CI on pull requests). Default base: HEAD~1.
  python3 scripts/check-public-hygiene.py --all            advisory full-repo
      report (some existing files legitimately document IP blocklists).

A flagged line can be allowed by putting `hygiene-allow` in a comment on that
line or the line above.

Exits non-zero when a checked line matches a pattern.
"""

import re
import subprocess
import sys

# Files that legitimately contain the pattern definitions.
SELF = {"scripts/check-public-hygiene.py"}

TEXT_SUFFIXES = {
    ".rs", ".toml", ".md", ".yml", ".yaml", ".json", ".sh", ".py", ".js",
    ".ts", ".tsx", ".html", ".css", ".txt", ".mjs", ".astro", ".cfg", ".ini",
    ".lock", ".service", ".example", ".env",
}

PRIVATE_IP = re.compile(
    r"\b(?:10\.\d{1,3}\.\d{1,3}\.\d{1,3}"
    r"|192\.168\.\d{1,3}\.\d{1,3}"
    r"|172\.(?:1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3})\b")
INTERNAL_HOST = re.compile(
    r"\b[\w-]+\.(?:local|internal|lan|corp|intranet)\b", re.IGNORECASE)
EMAIL = re.compile(r"\b[\w.+-]+@([\w-]+\.[A-Za-z]{2,})\b")

EMAIL_ALLOW = {
    "pdg-global.com",
    "users.noreply.github.com",
    "example.com",
    "example.org",
    "example.net",
}

PATTERNS = [
    ("private IPv4 address", PRIVATE_IP, None),
    ("internal hostname suffix", INTERNAL_HOST, None),
    ("non-public email domain", EMAIL, EMAIL_ALLOW),
]


def allowed(line: str, prev_line: str) -> bool:
    return "hygiene-allow" in line or "hygiene-allow" in prev_line


def check_line(path: str, lineno: int, line: str, prev_line: str, out: list) -> None:
    if allowed(line, prev_line):
        return
    for name, pattern, allow in PATTERNS:
        for match in pattern.finditer(line):
            if allow is not None and match.group(1).lower() in allow:
                continue
            out.append(f"{path}:{lineno}: [{name}] {line.strip()}")


def scan_diff(base: str, out: list) -> int:
    diff = subprocess.run(
        ["git", "diff", "-U0", f"{base}...HEAD"],
        capture_output=True, text=True)
    if diff.returncode != 0:
        # Shallow clones and single-commit ranges: fall back to a two-dot diff.
        diff = subprocess.run(
            ["git", "diff", "-U0", base],
            capture_output=True, text=True, check=True)
    path, prev = "?", ""
    lineno = 0
    for line in diff.stdout.splitlines():
        if line.startswith("+++ b/"):
            path = line[6:]
            prev = ""
        elif line.startswith("@@"):
            m = re.match(r"@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@", line)
            lineno = int(m.group(1)) if m else 0
        elif line.startswith("+") and not line.startswith("+++"):
            content = line[1:]
            if path not in SELF and Path_ok(path):
                check_line(path, lineno, content, prev, out)
            prev = content
            if lineno:
                lineno += 1
    return 0


def Path_ok(path: str) -> bool:
    name = path.rsplit("/", 1)[-1]
    suffix = "." + name.rsplit(".", 1)[-1] if "." in name else ""
    return suffix in TEXT_SUFFIXES or name in {"LICENSE", "Makefile"}


def scan_all(out: list) -> int:
    files = subprocess.run(
        ["git", "ls-files"], capture_output=True, text=True, check=True
    ).stdout.splitlines()
    for path in files:
        if path in SELF or not Path_ok(path):
            continue
        try:
            lines = open(path, encoding="utf-8").read().splitlines()
        except (UnicodeDecodeError, OSError):
            continue
        prev = ""
        for i, line in enumerate(lines, start=1):
            check_line(path, i, line, prev, out)
            prev = line
    return 0


def main() -> int:
    args = sys.argv[1:]
    out: list = []
    if args and args[0] == "--all":
        scan_all(out)
    else:
        base = "HEAD~1"
        if args and args[0] == "--diff" and len(args) > 1:
            base = args[1]
        scan_diff(base, out)
    if out:
        print("Public hygiene check FAILED:")
        for finding in out:
            print("  " + finding)
        print("\nRemove private addresses, internal hostnames and non-public")
        print("email domains from new lines, or annotate legitimate uses with")
        print("`hygiene-allow`. Internal people/service names are checked in")
        print("review, not here.")
        return 1
    print("Public hygiene check passed.")
    return 0


if __name__ == "__main__":
    sys.exit(main())

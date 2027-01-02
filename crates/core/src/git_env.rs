// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Environment for git commands Rusty runs on the user's behalf.

/// Environment entries that make git ignore bare repositories it only finds
/// by walking into a directory (`safe.bareRepository=explicit`). A bare
/// repository checked into a project can carry its own config, and with it
/// programs git would run; this keeps even read-only git commands from
/// picking that up. The entry goes after any `GIT_CONFIG_*` entries already
/// set, so the user's own are kept. `get` reads the current environment
/// (`|k| std::env::var(k).ok()`).
pub fn git_safety_env(get: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let count = get("GIT_CONFIG_COUNT")
        .and_then(|c| c.trim().parse::<usize>().ok())
        .filter(|c| *c < usize::MAX)
        .unwrap_or(0);
    vec![
        (
            format!("GIT_CONFIG_KEY_{count}"),
            "safe.bareRepository".to_string(),
        ),
        (format!("GIT_CONFIG_VALUE_{count}"), "explicit".to_string()),
        ("GIT_CONFIG_COUNT".to_string(), (count + 1).to_string()),
    ]
}

#[cfg(test)]
mod tests {
    use super::git_safety_env;

    #[test]
    fn adds_after_the_users_own_entries() {
        assert_eq!(
            git_safety_env(|_| None),
            vec![
                (
                    "GIT_CONFIG_KEY_0".to_string(),
                    "safe.bareRepository".to_string()
                ),
                ("GIT_CONFIG_VALUE_0".to_string(), "explicit".to_string()),
                ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
            ]
        );
        let two = git_safety_env(|k| (k == "GIT_CONFIG_COUNT").then(|| "2".to_string()));
        assert_eq!(two[0].0, "GIT_CONFIG_KEY_2");
        assert_eq!(two[2].1, "3");
        // A count git itself would reject is treated as none.
        let junk = git_safety_env(|k| (k == "GIT_CONFIG_COUNT").then(|| "x".to_string()));
        assert_eq!(junk[0].0, "GIT_CONFIG_KEY_0");
        let huge = git_safety_env(|k| (k == "GIT_CONFIG_COUNT").then(|| usize::MAX.to_string()));
        assert_eq!(huge[0].0, "GIT_CONFIG_KEY_0");
    }
}

// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Model registry — thin wrapper around `rusty_core::ModelEntry` for TUI use.
//!
//! Re-exports the core `ModelEntry` and adds display helpers for the settings overlay.

// Re-export the core type so the rest of the TUI crate can use
// `crate::model_registry::ModelEntry` without depending directly on rusty_core.
pub use rusty_core::ModelEntry;

use rusty_core::ThinkingLevel;

/// Models shown in /settings when nothing is saved yet: the built-in
/// presets, from the one table the setup wizard and `--preset` also use.
pub fn default_model_list() -> Vec<ModelEntry> {
    rusty_core::setup_wizard::ProviderPreset::default_entries()
}

/// Extract the host portion of `api_base` for compact display.
///
/// `"https://token-plan-cn.xiaomimimo.com/v1"` -> `"token-plan-cn.xiaomimimo.com"`
/// Returns the raw string unchanged if it has no scheme prefix.
pub fn host_of(api_base: &str) -> &str {
    let rest = api_base
        .strip_prefix("https://")
        .or_else(|| api_base.strip_prefix("http://"))
        .unwrap_or(api_base);
    match rest.find('/') {
        Some(i) => &rest[..i],
        None => rest,
    }
}

/// Human-readable token count: `32K`, `1M`, or `"-"` when zero.
pub fn format_tokens(count: u32) -> String {
    if count == 0 {
        return "-".to_string();
    }
    if count >= 1_000_000 {
        format!("{}M", count / 1_000_000)
    } else if count >= 1000 {
        format!("{}K", count / 1000)
    } else {
        count.to_string()
    }
}

/// Cycle to the next thinking level: off → minimal → normal → deep → extended → off.
pub fn next_thinking_level(current: Option<ThinkingLevel>) -> Option<ThinkingLevel> {
    match current {
        None => Some(ThinkingLevel::Minimal),
        Some(ThinkingLevel::Minimal) => Some(ThinkingLevel::Normal),
        Some(ThinkingLevel::Normal) => Some(ThinkingLevel::Deep),
        Some(ThinkingLevel::Deep) => Some(ThinkingLevel::Extended),
        Some(ThinkingLevel::Extended) => None,
    }
}

/// Display label for an optional thinking level.
pub fn thinking_level_label(level: Option<ThinkingLevel>) -> &'static str {
    match level {
        None => "off",
        Some(ThinkingLevel::Minimal) => "minimal",
        Some(ThinkingLevel::Normal) => "normal",
        Some(ThinkingLevel::Deep) => "deep",
        Some(ThinkingLevel::Extended) => "extended",
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_thinking_cycle() {
        assert_eq!(next_thinking_level(None), Some(ThinkingLevel::Minimal));
        assert_eq!(
            next_thinking_level(Some(ThinkingLevel::Minimal)),
            Some(ThinkingLevel::Normal)
        );
        assert_eq!(
            next_thinking_level(Some(ThinkingLevel::Normal)),
            Some(ThinkingLevel::Deep)
        );
        assert_eq!(
            next_thinking_level(Some(ThinkingLevel::Deep)),
            Some(ThinkingLevel::Extended)
        );
        assert_eq!(next_thinking_level(Some(ThinkingLevel::Extended)), None);
    }

    #[test]
    fn test_host_of() {
        assert_eq!(
            host_of("https://token-plan-cn.xiaomimimo.com/v1"),
            "token-plan-cn.xiaomimimo.com"
        );
        assert_eq!(host_of("http://localhost:11434/v1"), "localhost:11434");
        assert_eq!(host_of("https://api.deepseek.com"), "api.deepseek.com");
        assert_eq!(host_of("not-a-url"), "not-a-url");
    }

    #[test]
    fn test_format_tokens() {
        assert_eq!(format_tokens(0), "-");
        assert_eq!(format_tokens(512), "512");
        assert_eq!(format_tokens(4096), "4K");
        assert_eq!(format_tokens(32_768), "32K");
        assert_eq!(format_tokens(1_048_576), "1M");
        assert_eq!(format_tokens(2_000_000), "2M");
    }
}

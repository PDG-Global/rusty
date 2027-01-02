// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Making untrusted text safe to show for approval: every character that a
//! terminal (or a host UI) wouldn't draw as itself is escaped as `\u{..}`.
//! Shared by the terminal prompt and any host that shows approvals, so both
//! apply exactly the same rules.

/// Characters a terminal doesn't show as themselves: control (Cc), format
/// (Cf, including bidi overrides, zero-width characters and the Unicode tag
/// block used for invisible "ASCII smuggling"), line/paragraph separators
/// (Zl, Zp), private use (Co), noncharacters, variation selectors and the
/// Hangul fillers, and unassigned code points (Cn, see `unassigned`).
pub fn is_hidden_char(c: char) -> bool {
    if c.is_control() {
        return true;
    }
    let u = c as u32;
    matches!(u,
        // Cf
        0x00AD | 0x034F | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891
        | 0x08E2 | 0x17B4..=0x17B5 | 0x180B..=0x180F | 0x200B..=0x200F | 0x202A..=0x202E
        | 0x2060..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F
        | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0000..=0xE007F
        // Zl, Zp
        | 0x2028 | 0x2029
        // Co
        | 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD
        // noncharacters
        | 0xFDD0..=0xFDEF
        // variation selectors
        | 0xFE00..=0xFE0F | 0xE0100..=0xE01EF
        // Hangul fillers
        | 0x115F | 0x1160 | 0x3164 | 0xFFA0
    ) || (u & 0xFFFE) == 0xFFFE
        || crate::unassigned::is_unassigned(c)
}

/// Make every character of an approval preview visible as what it is: hidden
/// characters (see `is_hidden_char`) are shown as `\u{..}` escapes instead of
/// being interpreted or hidden by the terminal.
pub fn visible_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    // Combining marks in a row on one letter. Past `MAX_STACKED_MARKS` they
    // are escaped too: stacked marks ("Zalgo" text) can draw over the lines
    // above and below and hide part of a command.
    let mut stacked = 0;
    for c in text.chars() {
        let mark = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) == 0 && !c.is_control();
        stacked = if mark { stacked + 1 } else { 0 };
        if is_hidden_char(c) || stacked > MAX_STACKED_MARKS {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Combining marks shown as themselves on one letter; more are escaped.
pub const MAX_STACKED_MARKS: usize = 2;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_and_invisible_characters_are_escaped() {
        assert_eq!(visible_text("a\u{1b}[2Jb"), "a\\u{1b}[2Jb");
        assert_eq!(visible_text("x\ry\tz"), "x\\u{d}y\\u{9}z");
        assert_eq!(visible_text("ab\u{202e}cd\u{200b}"), "ab\\u{202e}cd\\u{200b}");
        assert_eq!(visible_text("plain && ok"), "plain && ok");
    }

    #[test]
    fn smuggled_and_invisible_characters_are_escaped() {
        // "rm" hidden in Unicode tag characters after a harmless command.
        let smuggled: String = "ls"
            .chars()
            .chain("rm".chars().map(|c| char::from_u32(0xE0000 + c as u32).unwrap()))
            .collect();
        assert_eq!(visible_text(&smuggled), "ls\\u{e0072}\\u{e006d}");
        for (c, esc) in [
            ('\u{ad}', "\\u{ad}"),
            ('\u{2028}', "\\u{2028}"),
            ('\u{2029}', "\\u{2029}"),
            ('\u{fe0f}', "\\u{fe0f}"),
            ('\u{3164}', "\\u{3164}"),
            ('\u{115f}', "\\u{115f}"),
            ('\u{e000}', "\\u{e000}"),
            ('\u{fffe}', "\\u{fffe}"),
        ] {
            assert_eq!(visible_text(&c.to_string()), esc, "{:x}", c as u32);
        }
        assert_eq!(visible_text("naïve 日本 ok"), "naïve 日本 ok");
    }

    #[test]
    fn stacked_combining_marks_are_escaped_past_two() {
        // Real accents stay as they are.
        assert_eq!(visible_text("café e\u{301}\u{323} ok"), "café e\u{301}\u{323} ok");
        // A third mark and beyond is escaped.
        let zalgo = format!("rm{}", "\u{336}".repeat(5));
        assert_eq!(
            visible_text(&zalgo),
            "rm\u{336}\u{336}\\u{336}\\u{336}\\u{336}"
        );
        // The count starts again at the next letter.
        assert_eq!(visible_text("a\u{301}\u{301}b\u{301}\u{301}"), "a\u{301}\u{301}b\u{301}\u{301}");
    }

    #[test]
    fn unassigned_code_points_are_escaped() {
        assert_eq!(visible_text("a\u{378}b"), "a\\u{378}b");
        assert_eq!(visible_text("ls\u{D0000}"), "ls\\u{d0000}");
        // Assigned letters, CJK and emoji are left alone.
        assert_eq!(visible_text("naïve 日本 😀"), "naïve 日本 😀");
    }

}

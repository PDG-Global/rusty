// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

use rusty_core::escape::{is_hidden_char, visible_text};
use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, StatefulWidget,
        Widget, Wrap,
    },
};

use crate::app::{AppState, AutocompleteState, MessageRole, ToolBlock, ToolStatus};
use crate::sidebar::SidebarPanel;

/// Draw the sidebar with three panels: Files, Tools, Tasks.
fn draw_sidebar(app: &mut AppState, area: Rect, buf: &mut Buffer) {
    // Populate files on first open
    if app.sidebar.files.is_empty() {
        if let Some(ref wd) = app.working_dir {
            app.sidebar.populate_files(wd);
        }
    }
    // Always update tool summaries from messages
    app.sidebar.update_tools(&app.messages);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(Span::styled(" sidebar ", Style::default().fg(Color::DarkGray)));
    let inner = block.inner(area);
    block.render(area, buf);

    let panel_count = 3;
    let panel_height = inner.height / panel_count;
    let mut y = inner.y;

    // Files panel
    let files_area = Rect {
        x: inner.x,
        y,
        width: inner.width,
        height: panel_height,
    };
    draw_sidebar_files(app, files_area, buf);
    y += panel_height;

    // Tools panel
    let tools_area = Rect {
        x: inner.x,
        y,
        width: inner.width,
        height: panel_height,
    };
    draw_sidebar_tools(app, tools_area, buf);
    y += panel_height;

    // Tasks panel (remaining space)
    let tasks_height = inner.height.saturating_sub(panel_height * 2);
    let tasks_area = Rect {
        x: inner.x,
        y,
        width: inner.width,
        height: tasks_height,
    };
    draw_sidebar_tasks(app, tasks_area, buf);
}

fn draw_sidebar_files(app: &mut AppState, area: Rect, buf: &mut Buffer) {
    let is_focused = app.sidebar.focused_panel == SidebarPanel::Files;
    let border_color = if is_focused { Color::Cyan } else { Color::DarkGray };

    let collapse_indicator = if app.sidebar.files_collapsed { "▸" } else { "▾" };
    let title = format!(" {collapse_indicator} Files ({}) ", app.sidebar.files.len());

    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(Span::styled(title, Style::default().fg(border_color)));
    let inner = block.inner(area);

    if app.sidebar.files_collapsed {
        block.render(area, buf);
        return;
    }

    let max_width = inner.width.saturating_sub(2) as usize;
    let visible_height = inner.height as usize;
    let start = app.sidebar.file_scroll.min(app.sidebar.files.len().saturating_sub(visible_height));

    let mut lines: Vec<Line> = Vec::new();
    for entry in &app.sidebar.files[start..] {
        if lines.len() >= visible_height {
            break;
        }
        let indent = "  ".repeat(entry.depth);
        let style = if entry.is_dir {
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else if entry.is_active {
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };
        let name = truncate_str(&entry.display_name, max_width.saturating_sub(indent.len()));
        lines.push(Line::from(vec![
            Span::styled(indent, style),
            Span::styled(name, style),
        ]));
    }

    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    block.render(area, buf);
    Widget::render(paragraph, inner, buf);
}

fn draw_sidebar_tools(app: &mut AppState, area: Rect, buf: &mut Buffer) {
    let is_focused = app.sidebar.focused_panel == SidebarPanel::Tools;
    let border_color = if is_focused { Color::Cyan } else { Color::DarkGray };

    let collapse_indicator = if app.sidebar.tools_collapsed { "▸" } else { "▾" };
    let title = format!(" {collapse_indicator} Tools ({}) ", app.sidebar.tools.len());

    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(Span::styled(title, Style::default().fg(border_color)));
    let inner = block.inner(area);

    if app.sidebar.tools_collapsed {
        block.render(area, buf);
        return;
    }

    let max_width = inner.width.saturating_sub(2) as usize;
    let visible_height = inner.height as usize;
    let start = app.sidebar.tool_scroll.min(app.sidebar.tools.len().saturating_sub(visible_height));

    let mut lines: Vec<Line> = Vec::new();
    for tool in &app.sidebar.tools[start..] {
        if lines.len() >= visible_height {
            break;
        }
        let (symbol, color) = match tool.last_status {
            ToolStatus::Running => ("▶", Color::Yellow),
            ToolStatus::Success => ("✓", Color::Green),
            ToolStatus::Error => ("✗", Color::Red),
        };
        let text = format!("{symbol} {} ({})", tool.name, tool.count);
        let truncated = truncate_str(&text, max_width);
        lines.push(Line::from(Span::styled(truncated, Style::default().fg(color))));
    }

    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            " No tools used yet",
            Style::default().fg(Color::DarkGray),
        )));
    }

    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    block.render(area, buf);
    Widget::render(paragraph, inner, buf);
}

fn draw_sidebar_tasks(app: &mut AppState, area: Rect, buf: &mut Buffer) {
    let is_focused = app.sidebar.focused_panel == SidebarPanel::Tasks;
    let border_color = if is_focused { Color::Cyan } else { Color::DarkGray };

    let collapse_indicator = if app.sidebar.tasks_collapsed { "▸" } else { "▾" };
    let title = format!(" {collapse_indicator} Tasks ");

    let block = Block::default()
        .borders(Borders::NONE)
        .title(Span::styled(title, Style::default().fg(border_color)));
    let inner = block.inner(area);

    if app.sidebar.tasks_collapsed {
        block.render(area, buf);
        return;
    }

    let max_width = inner.width.saturating_sub(2) as usize;
    let visible_height = inner.height as usize;

    let mut lines: Vec<Line> = Vec::new();
    match app.pinned_todos.as_ref() {
        Some(todos) => {
            let start = app.sidebar.task_scroll.min(todos.lines().count().saturating_sub(visible_height));
            for line in todos.lines().skip(start) {
                if lines.len() >= visible_height {
                    break;
                }
                let style = todo_line_style(line);
                let truncated = truncate_str(line, max_width);
                lines.push(Line::from(Span::styled(truncated, style)));
            }
        }
        None => {
            lines.push(Line::from(Span::styled(
                " No active tasks",
                Style::default().fg(Color::DarkGray),
            )));
        }
    }

    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    block.render(area, buf);
    Widget::render(paragraph, inner, buf);
}

/// Fill the whole screen area with a dim background layer for modal overlays.
fn dim_screen(area: Rect, buf: &mut Buffer) {
    let dim_style = Style::default().fg(Color::Gray).bg(Color::Black);
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            // reset() first: set_style only adds modifiers, so bold or
            // underline from what's underneath would show through.
            buf[(x, y)].reset();
            buf[(x, y)].set_char(' ').set_style(dim_style);
        }
    }
}

pub fn draw(app: &mut AppState, area: Rect, buf: &mut Buffer) {
    app.track_turn();
    let layout_mode = crate::app::LayoutMode::from_width(area.width);

    // Horizontal split: main area | sidebar (only in Full mode)
    let sidebar_width: u16 = if app.sidebar.visible && layout_mode == crate::app::LayoutMode::Full {
        36
    } else {
        0
    };
    let h_chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(1), Constraint::Length(sidebar_width)])
        .split(area);

    let main_area = h_chunks[0];
    if sidebar_width > 0 {
        draw_sidebar(app, h_chunks[1], buf);
    }

    // The input grows with the draft: its rows plus the border, up to 8.
    let inner_width = main_area.width.saturating_sub(4).max(1) as usize; // borders + "› "
    let content_rows = if app.input.is_empty() {
        1
    } else {
        input_layout(&app.input, app.cursor_pos, inner_width, Style::default())
            .0
            .len()
    };
    let input_height = (content_rows as u16 + 2).clamp(3, 8);

    // Dynamically size the todo panel based on content
    // Hide when sidebar is visible (tasks are shown in sidebar instead)
    let todo_height = if app.sidebar.visible && sidebar_width > 0 {
        0
    } else if let Some(ref todos) = app.pinned_todos {
        let line_count = todos.lines().count() as u16;
        // 2 for borders + content lines, capped at 12
        (line_count + 2).min(12)
    } else {
        0
    };

    // A pending permission prompt takes the input's place at the bottom, so the
    // conversation above it (why Rusty is asking) stays visible.
    let prompt_panel = app
        .permission_prompt
        .as_ref()
        .map(|p| permission_panel(p, main_area.width, app.working_dir.as_deref()));
    let todo_height = if prompt_panel.is_some() { 0 } else { todo_height };
    let input_height = match &prompt_panel {
        // Up to the whole screen but two rows (one of chat, the status bar).
        Some(panel) => (panel.len() as u16 + 1).min(main_area.height.saturating_sub(2).max(6)),
        None => input_height,
    };

    // The working line sits above the input while a reply streams.
    let working_height: u16 = if app.is_streaming && prompt_panel.is_none() { 1 } else { 0 };
    // The slash menu takes its own rows above the input, so it never covers
    // the conversation: up to 8 commands plus a hint line.
    let menu_height: u16 = match (&app.autocomplete, &prompt_panel) {
        (Some(ac), None) if !ac.matches.is_empty() => {
            let rows = (ac.matches.len() as u16).min(SLASH_MENU_ROWS) + 1;
            // Leave the chat at least 3 rows.
            rows.min(main_area.height.saturating_sub(input_height + todo_height + working_height + 4))
        }
        _ => 0,
    };

    let mut constraints = vec![Constraint::Min(1)]; // Chat area
    if todo_height > 0 {
        constraints.push(Constraint::Length(todo_height)); // Todo panel
    }
    if working_height > 0 {
        constraints.push(Constraint::Length(working_height));
    }
    if menu_height > 0 {
        constraints.push(Constraint::Length(menu_height));
    }
    constraints.push(Constraint::Length(input_height)); // Input area (or permission prompt)
    constraints.push(Constraint::Length(1)); // Status bar

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(main_area);

    let mut idx = 0;
    draw_chat(app, chunks[idx], buf);
    idx += 1;
    if todo_height > 0 {
        draw_todos(app, chunks[idx], buf);
        idx += 1;
    }
    if working_height > 0 {
        draw_working_line(app, chunks[idx], buf);
        idx += 1;
    }
    if menu_height > 0 {
        if let Some(ac) = &app.autocomplete {
            draw_slash_menu(ac, chunks[idx], buf);
        }
        idx += 1;
    }
    match (prompt_panel, app.permission_prompt.as_ref()) {
        (Some(panel), Some(prompt)) => draw_permission_panel(prompt, panel, chunks[idx], buf),
        _ => draw_input(app, chunks[idx], buf),
    }
    idx += 1;
    draw_status(app, chunks[idx], buf);

    // Overlay session picker if active
    if app.session_picker.is_some() {
        dim_screen(area, buf);
        draw_session_picker(app, area, buf);
    }

    // Overlay file picker if active
    if app.file_picker.is_some() {
        dim_screen(area, buf);
        draw_file_picker(app, area, buf);
    }

    // Overlay settings if active
    if app.settings_overlay.is_some() {
        dim_screen(area, buf);
        draw_settings(app, area, buf);
    }

    // Overlay model form if active (separate from settings overlay)
    if app.model_form.is_some() {
        dim_screen(area, buf);
        draw_model_form(app, area, buf);
    }

    // Question prompt overlay — shows question and text input for the answer.
    if app.question_prompt.is_some() {
        dim_screen(area, buf);
        let prompt_area = centered_rect(70, 30, area);
        draw_question_prompt(app, prompt_area, buf);
    }
}

const RUST: Color = Color::Rgb(184, 80, 31);
/// Accent: prompts, the working line, the input border when ready.
const ACCENT: Color = Color::Rgb(224, 112, 58);
/// Secondary text: tool results, hints, the thinking line.
const MUTED: Color = Color::Rgb(138, 138, 138);
/// Faint chrome: table borders, the input border while working.
const FAINT: Color = Color::Rgb(77, 77, 77);
/// Table borders: visible but quieter than the text.
const TABLE_RULE: Color = Color::Rgb(102, 102, 102);
const OK_GREEN: Color = Color::Rgb(127, 196, 127);
const ERR_RED: Color = Color::Rgb(229, 115, 115);
const CODE_FG: Color = Color::Rgb(240, 180, 130);
const CODE_BLOCK_BG: Color = Color::Rgb(30, 30, 30);
const CODE_BLOCK_FG: Color = Color::Rgb(230, 230, 230);
const USER_BG: Color = Color::Rgb(34, 34, 34);
const ADD_BG: Color = Color::Rgb(24, 58, 34);
const ADD_FG: Color = Color::Rgb(182, 227, 182);
const DEL_BG: Color = Color::Rgb(61, 28, 28);
const DEL_FG: Color = Color::Rgb(240, 180, 180);
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn spinner_frame() -> &'static str {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    SPINNER[(ms / 100) as usize % SPINNER.len()]
}

/// The Rusty mascot, ten rows tall, as styled spans (no indent).
fn mascot_rows() -> Vec<Vec<Span<'static>>> {
    let amber = Color::Rgb(244, 184, 96);
    let green = Color::Rgb(111, 207, 122);
    let sr = Style::default().fg(RUST);
    let sa = Style::default().fg(amber);
    let sg = Style::default().fg(green);
    vec![
        vec![Span::styled("╭─────────────────╮", sr)],
        vec![Span::styled("│ ╭─────────────╮ │", sr)],
        vec![Span::styled("│ │             │ │", sr)],
        vec![
            Span::styled("│ │   ", sr),
            Span::styled("▊     ▊", sa),
            Span::styled("   │ │", sr),
        ],
        vec![Span::styled("│ │             │ │", sr)],
        vec![
            Span::styled("│ │   ", sr),
            Span::styled("╲_____╱", sa),
            Span::styled("   │ │", sr),
        ],
        vec![Span::styled("│ │             │ │", sr)],
        vec![Span::styled("│ ╰─────────────╯ │", sr)],
        vec![
            Span::styled("│  ▬▬▬        ", sr),
            Span::styled("●", sg),
            Span::styled("   │", sr),
        ],
        vec![Span::styled("╰─────────────────╯", sr)],
    ]
}

/// The permission mode in effect, counting the plan-mode toggle.
fn effective_permission_mode(app: &AppState) -> rusty_core::PermissionMode {
    if app.plan_mode {
        rusty_core::PermissionMode::Plan
    } else {
        app.permission_mode
    }
}

/// Cut spans to `max` display columns, ending with "…" when anything was cut.
fn fit_spans(spans: Vec<Span<'static>>, max: usize) -> Vec<Span<'static>> {
    let total: usize = spans.iter().map(|s| unicode_display_width(&s.content)).sum();
    if total <= max {
        return spans;
    }
    let mut out = Vec::new();
    let mut used = 0;
    let budget = max.saturating_sub(1);
    for s in spans {
        let w = unicode_display_width(&s.content);
        if used + w <= budget {
            used += w;
            out.push(s);
        } else {
            let part = truncate_to_width(&s.content, budget - used);
            out.push(Span::styled(part, s.style));
            break;
        }
    }
    if max > 0 {
        out.push(Span::styled("…", Style::default().fg(Color::Gray)));
    }
    out
}

/// The start screen shown before the first message: the mascot with the
/// version, folder, branch, model and approval mode beside it, then two
/// example prompts and the keys that matter. Hidden once the user types.
fn start_screen_lines(app: &AppState, width: usize) -> Vec<Line<'static>> {
    let dim = Style::default().fg(Color::Gray);
    let plain = Style::default().fg(Color::White);
    let bold = Style::default().fg(Color::White).add_modifier(Modifier::BOLD);
    let key = Style::default().fg(RUST);

    let folder = app
        .working_dir
        .as_deref()
        .map(tilde_path)
        .unwrap_or_default();
    let mut place = vec![Span::styled(folder, plain)];
    if let Some(branch) = &app.git_branch {
        place.push(Span::styled(" · ", dim));
        place.push(Span::styled(branch.clone(), plain));
    }
    if !app.status.model.is_empty() {
        place.push(Span::styled(" · ", dim));
        place.push(Span::styled(app.status.model.clone(), plain));
    }
    let info: Vec<Vec<Span<'static>>> = vec![
        vec![],
        vec![
            Span::styled("Rusty", Style::default().fg(RUST).add_modifier(Modifier::BOLD)),
            Span::styled(format!("  v{}", env!("CARGO_PKG_VERSION")), dim),
        ],
        vec![Span::styled("A coding agent that asks before it acts.", plain)],
        vec![],
        place,
        vec![
            Span::styled(
                crate::app::permission_mode_description(effective_permission_mode(app)),
                plain,
            ),
            Span::styled(" · shift+tab to change", dim),
        ],
        vec![],
        vec![],
        vec![],
    ];

    let mut lines = vec![Line::from("")];
    const MASCOT_W: usize = 19;
    let beside = width >= 2 + MASCOT_W + 3 + 30;
    if beside {
        let room = width - (2 + MASCOT_W + 3);
        let mut info = info;
        let rows = mascot_rows();
        info.resize(rows.len(), Vec::new());
        for (row, text) in rows.into_iter().zip(info) {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(row);
            if !text.is_empty() {
                spans.push(Span::raw("   "));
                spans.extend(fit_spans(text, room));
            }
            lines.push(Line::from(spans));
        }
    } else {
        for row in mascot_rows() {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(row);
            lines.push(Line::from(spans));
        }
        lines.push(Line::from(""));
        for text in info.into_iter().filter(|t| !t.is_empty()) {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(fit_spans(text, width.saturating_sub(2)));
            lines.push(Line::from(spans));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("  Try", bold)));
    for example in ["explain this codebase", "find the failing test and fix it"] {
        lines.push(Line::from(fit_spans(
            vec![
                Span::raw("  "),
                Span::styled("› ", key),
                Span::styled(example, dim),
            ],
            width,
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("  Keys", bold)));
    let keys: [(&str, &str); 6] = [
        ("/", "commands"),
        ("shift+tab", "ask first / accept edits / plan"),
        ("ctrl+o", "show thinking"),
        ("ctrl+e", "expand the last tool result"),
        ("pgup/pgdn", "scroll"),
        ("ctrl+c", "quit (twice)"),
    ];
    let cell = |k: &str, what: &str, pad: usize| {
        vec![
            Span::styled(format!("{k:<10}"), key),
            Span::styled(format!("{what:<pad$}"), plain),
        ]
    };
    if width >= 2 + 28 + 10 + 31 {
        for pair in keys.chunks(2) {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(cell(pair[0].0, pair[0].1, 18));
            spans.extend(cell(pair[1].0, pair[1].1, 0));
            lines.push(Line::from(spans));
        }
    } else {
        for (k, what) in keys {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(cell(k, what, 0));
            lines.push(Line::from(fit_spans(spans, width)));
        }
    }
    lines
}

/// Cached rendered layout for one finished message (its wrapped lines plus
/// the trailing separator), keyed by `fingerprint` in
/// `AppState::chat_render_cache`. Finished messages are immutable once
/// pushed, so a fingerprint hit means the cached lines are exactly what a
/// fresh render would produce. The cheap structural fields are checked
/// alongside the hash so a 64-bit hash collision can never serve stale
/// lines for a message with different content or tool blocks.
pub struct CachedMessageLines {
    pub fingerprint: u64,
    pub content_len: usize,
    pub tool_block_count: usize,
    pub lines: Vec<Line<'static>>,
}

/// Fingerprint of everything a message's rendering depends on: role (which
/// picks prefix and base style), content, tool blocks (including expansion
/// state), and chat width (which drives wrapping). Any change that could
/// alter the rendered lines changes the fingerprint.
fn chat_message_fingerprint(msg: &crate::app::ChatMessage, width: usize) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    std::mem::discriminant(&msg.role).hash(&mut hasher);
    msg.content.hash(&mut hasher);
    // Debug form covers every ToolBlock field, including is_expanded and
    // full_output, so no rendering input can change without changing this.
    format!("{:?}", msg.tool_blocks).hash(&mut hasher);
    width.hash(&mut hasher);
    hasher.finish()
}

/// Incremental render cache for the streaming tail. `prefix_text` is the
/// already-rendered stable prefix of `streaming_text`, ending at a clean
/// line boundary (see `streaming_clean_end`); `prefix_lines` is its
/// rendered layout. Only prefixes with no tool-indicator lines are cached,
/// so the cache never depends on mutable `ToolBlock` state.
#[derive(Default)]
pub struct StreamingRenderCache {
    pub prefix_text: String,
    pub prefix_lines: Vec<Line<'static>>,
    pub width: usize,
    pub use_tools: bool,
}

/// Longest byte offset of `text` that ends at a newline and is a clean
/// render boundary: even code-fence parity, last line not a table row or
/// separator, and (when `use_tools`) no tool-indicator lines anywhere in
/// the prefix. Rendering any prefix ending at such an offset standalone
/// produces exactly the corresponding prefix of a whole-text render.
fn streaming_clean_end(text: &str, use_tools: bool) -> usize {
    let mut best = 0;
    let mut in_code_block = false;
    let mut seen_indicator = false;
    let mut offset = 0;
    for part in text.split_inclusive('\n') {
        // Only newline-terminated parts are complete lines; a trailing
        // partial line is still growing and must never be cached.
        if !part.ends_with('\n') {
            break;
        }
        let line = &part[..part.len() - 1];
        offset += part.len();
        if line.starts_with("```") {
            in_code_block = !in_code_block;
        }
        if use_tools
            && (line.starts_with("  \u{25B6} ") || line.starts_with("  \u{2713} ") || line.starts_with("  \u{2717} "))
        {
            seen_indicator = true;
        }
        // Not after a blank line either: whether a heading adds its own blank
        // line depends on the line before it, which must be in the same render.
        if !in_code_block
            && !seen_indicator
            && !line.trim().is_empty()
            && !is_table_row(line)
            && !is_table_separator(line)
        {
            best = offset;
        }
    }
    best
}

fn render_content_segment(
    segment: &str,
    use_tools: bool,
    tool_blocks: &[ToolBlock],
    is_content_start: bool,
    has_content_above: bool,
    lines: &mut Vec<Line<'static>>,
    width: usize,
) {
    if use_tools {
        render_content_with_tools(
            segment,
            tool_blocks,
            "  ",
            Style::default().fg(Color::White),
            lines,
            width,
            is_content_start,
        );
    } else {
        render_content(
            segment,
            "  ",
            Style::default().fg(Color::White),
            lines,
            width,
            is_content_start,
            has_content_above,
        );
    }
}

/// Render the streaming tail, reusing cached lines for the stable prefix
/// and rendering only the remainder (open constructs + partial last line)
/// fresh. The remainder's render starts at a clean boundary, so it is
/// independent of the cached prefix.
fn render_streaming_tail(app: &mut AppState, width: usize, lines: &mut Vec<Line<'static>>) {
    let use_tools = !app.streaming_tool_blocks.is_empty();
    let text = &app.streaming_text;
    let tool_blocks = &app.streaming_tool_blocks;
    let cache = &mut app.streaming_render_cache;

    let clean_end = streaming_clean_end(text, use_tools);
    let valid = cache.width == width
        && cache.use_tools == use_tools
        && cache.prefix_text.len() <= clean_end
        && text.starts_with(&cache.prefix_text);
    if !valid {
        *cache = StreamingRenderCache {
            width,
            use_tools,
            ..Default::default()
        };
    }
    if clean_end > cache.prefix_text.len() {
        let segment = &text[cache.prefix_text.len()..clean_end];
        let at_start = cache.prefix_lines.is_empty();
        let has_content_above = !lines.is_empty() || !cache.prefix_lines.is_empty();
        let mut segment_lines: Vec<Line<'static>> = Vec::new();
        render_content_segment(
            segment,
            use_tools,
            tool_blocks,
            at_start,
            has_content_above,
            &mut segment_lines,
            width,
        );
        cache.prefix_lines.extend(segment_lines);
        cache.prefix_text = text[..clean_end].to_string();
    }
    lines.extend(cache.prefix_lines.iter().cloned());
    if clean_end < text.len() {
        let at_start = cache.prefix_lines.is_empty();
        let has_content_above = !lines.is_empty();
        render_content_segment(
            &text[clean_end..],
            use_tools,
            tool_blocks,
            at_start,
            has_content_above,
            lines,
            width,
        );
    }
}

fn draw_chat(app: &mut AppState, area: Rect, buf: &mut Buffer) {
    // No frame: the conversation uses the full width, less one column on
    // the right for the scrollbar.
    let inner = Rect {
        width: area.width.saturating_sub(1),
        ..area
    };

    // Keep the viewport height in sync with the real rendered area so scroll
    // math uses the correct value.
    app.viewport_height = inner.height as usize;

    let width = inner.width as usize;
    let mut lines: Vec<Line> = Vec::new();

    // Start screen until the first message, hidden as soon as the user types.
    if app.messages.is_empty() && !app.is_streaming && app.input.is_empty() {
        lines.extend(start_screen_lines(app, width));
    }

    // Finished messages are immutable once pushed, so reuse their cached
    // layout when the fingerprint matches; only a changed message (or a
    // resize, which changes the width in the fingerprint) re-renders.
    // The streaming tail below is rendered fresh every frame.
    let mut think_lines: Vec<Line<'static>> = Vec::new();
    // Thinking: one quiet line, the text itself behind ctrl+o.
    let think_style = Style::default().fg(MUTED).add_modifier(Modifier::ITALIC);
    let thinking_body = if app.is_thinking {
        let label = if app.thinking_expanded { "Thinking… · ctrl+o to hide" } else { "Thinking… · ctrl+o to show" };
        think_lines.push(Line::from(Span::styled(format!("  {label}"), think_style)));
        app.thinking_expanded.then(|| app.thinking_text.clone())
    } else if app.thinking_line_count > 0 {
        let secs = crate::app::duration_label(app.thinking_secs.max(1));
        let key = if app.thinking_expanded { "ctrl+o to hide" } else { "ctrl+o to show" };
        think_lines.push(Line::from(Span::styled(format!("  Thought for {secs} · {key}"), think_style)));
        app.thinking_expanded.then(|| app.saved_thinking.clone())
    } else {
        None
    };
    if let Some(body) = thinking_body {
        for line in body.lines() {
            for wline in wrap_text(&format!("    {line}"), width, "    ") {
                think_lines.push(Line::from(Span::styled(wline, think_style)));
            }
        }
    }
    if app.is_thinking || app.thinking_line_count > 0 {
        think_lines.push(Line::from(""));
    }

    // It belongs to the latest turn: show it under the last user message.
    let think_after = app.messages.iter().rposition(|m| m.role == MessageRole::User);

    let messages = &app.messages;
    let cache = &mut app.chat_render_cache;
    // Drop entries for messages that no longer exist (/clear, compaction,
    // resume) so stale layouts do not pile up.
    if cache.len() > messages.len() {
        cache.truncate(messages.len());
    }
    for (idx, msg) in messages.iter().enumerate() {
        let fingerprint = chat_message_fingerprint(msg, width);
        if let Some(entry) = cache.get(idx).and_then(|entry| entry.as_ref()) {
            if entry.fingerprint == fingerprint
                && entry.content_len == msg.content.len()
                && entry.tool_block_count == msg.tool_blocks.len()
            {
                lines.extend(entry.lines.iter().cloned());
                if think_after == Some(idx) {
                    lines.append(&mut think_lines);
                }
                continue;
            }
        }
        let (prefix, base_style) = match msg.role {
            MessageRole::User => (
                "› ",
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            MessageRole::Assistant => ("  ", Style::default().fg(Color::White)),
            // Rusty's own notes are quiet; errors stand out.
            MessageRole::System => ("· ", Style::default().fg(MUTED)),
            MessageRole::Error => ("✗ ", Style::default().fg(Color::LightRed)),
        };
        let mut msg_lines: Vec<Line> = Vec::new();
        let has_content_above = !lines.is_empty();
        if msg.role == MessageRole::Assistant && !msg.tool_blocks.is_empty() {
            render_content_with_tools(&msg.content, &msg.tool_blocks, prefix, base_style, &mut msg_lines, width, true);
        } else {
            render_content(&msg.content, prefix, base_style, &mut msg_lines, width, true, has_content_above);
        }
        if msg.role == MessageRole::User {
            user_band(&mut msg_lines, width);
        }
        if let Some(footer) = &msg.footer {
            msg_lines.push(Line::from(""));
            msg_lines.push(Line::from(Span::styled(
                format!("  ✓ {footer}"),
                Style::default().fg(MUTED),
            )));
        }
        // A blank line between messages.
        msg_lines.push(Line::from(""));
        if cache.len() <= idx {
            cache.resize_with(idx + 1, || None);
        }
        cache[idx] = Some(CachedMessageLines {
            fingerprint,
            content_len: msg.content.len(),
            tool_block_count: msg.tool_blocks.len(),
            lines: msg_lines.clone(),
        });
        lines.extend(msg_lines);
        if think_after == Some(idx) {
            lines.append(&mut think_lines);
        }
    }
    lines.append(&mut think_lines);
    // Streaming text — only the stable prefix is cached; the open tail
    // (partial line, code block, table, tool indicator) renders fresh.
    if app.is_streaming && !app.streaming_text.is_empty() {
        render_streaming_tail(app, width, &mut lines);
    }

    // Scroll — use absolute anchor if user has scrolled, otherwise auto-scroll to bottom
    let visible_height = inner.height as usize;
    let scroll = if let Some(anchor) = app.scroll_anchor {
        // User has scrolled up — anchor is distance from bottom
        lines.len().saturating_sub(visible_height + anchor)
    } else if lines.len() > visible_height {
        lines.len() - visible_height
    } else {
        0
    };

    let content_overflows = lines.len() > visible_height;
    let total_lines = lines.len();

    // Clamp each line's display width to the inner area so content can't
    // overflow into the border.  Walk spans left-to-right, accumulating
    // display width; truncate the first span that would push past the limit.
    let max_w = inner.width as usize;
    for line in &mut lines {
        let mut w = 0;
        let mut overflow = false;
        for span in &mut line.spans {
            if overflow {
                span.content = std::borrow::Cow::Borrowed("");
                continue;
            }
            let sw = str_display_width(&span.content);
            if w + sw <= max_w {
                w += sw;
            } else {
                let mut truncated = String::new();
                let mut cw = w;
                for ch in span.content.chars() {
                    let cdw = char_display_width(ch);
                    if cw + cdw > max_w { break; }
                    truncated.push(ch);
                    cw += cdw;
                }
                span.content = std::borrow::Cow::Owned(truncated);
                w = cw;
                overflow = true;
            }
        }
        while line.spans.last().is_some_and(|s| s.content.is_empty()) {
            line.spans.pop();
        }
    }

    let paragraph = Paragraph::new(lines).scroll((scroll as u16, 0));
    Widget::render(&paragraph, inner, buf);

    // Draw a minimal scrollbar gutter when content overflows.
    if content_overflows {
        let mut scrollbar_state = ScrollbarState::new(total_lines)
            .position(scroll)
            .viewport_content_length(visible_height);
        let scrollbar_area = Rect {
            x: inner.x + inner.width.saturating_sub(1),
            y: inner.y,
            width: 1,
            height: inner.height,
        };
        let scrollbar = Scrollbar::default()
            .orientation(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None);
        scrollbar.render(scrollbar_area, buf, &mut scrollbar_state);
    }
}

/// Render content with code blocks, tables, inline markdown, and word wrapping.
///
/// `is_content_start` marks a render of the very first segment of a message:
/// only then does the first line use `prefix`. Segment renders mid-message
/// pass `false` so they compose identically with a whole-message render.
/// `has_content_above` records whether the shared accumulator already held
/// lines before this render started; a heading gets its leading blank line
/// unless it is the first thing ever rendered, which is what the
/// pre-segment render into the shared accumulator produced.
fn render_content(
    content: &str,
    prefix: &str,
    base_style: Style,
    lines: &mut Vec<Line>,
    width: usize,
    is_content_start: bool,
    has_content_above: bool,
) {
    let first_indent = if is_content_start { prefix } else { "  " };
    let msg_lines: Vec<&str> = content.lines().collect();
    let mut in_code_block = false;
    let mut code_w = 0;

    // Collect table rows for batch rendering
    let mut table_buf: Vec<Vec<String>> = Vec::new();
    let mut table_aligns: Vec<ColAlign> = Vec::new();

    for (i, line_text) in msg_lines.iter().enumerate() {
        let line_str = *line_text;

        // Tool indicator lines — color them distinctly
        if line_str.starts_with("  \u{25B6} ") {
            // Running tool ▶
            let wrapped = wrap_text(line_str, width, "");
            for wline in wrapped {
                lines.push(Line::from(Span::styled(
                    wline,
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )));
            }
            continue;
        }
        if line_str.starts_with("  \u{2713} ") {
            // Tool done ✓
            let wrapped = wrap_text(line_str, width, "");
            for wline in wrapped {
                lines.push(Line::from(Span::styled(
                    wline,
                    Style::default().fg(Color::Green),
                )));
            }
            continue;
        }
        if line_str.starts_with("  \u{2717} ") {
            // Tool error ✗
            let wrapped = wrap_text(line_str, width, "");
            for wline in wrapped {
                lines.push(Line::from(Span::styled(
                    wline,
                    Style::default().fg(Color::Red),
                )));
            }
            continue;
        }
        // Tool output lines (indented with ⎿ or …)
        if line_str.starts_with("    \u{257F} ") || line_str.starts_with("    \u{2026} ") {
            let wrapped = wrap_text(line_str, width, "");
            for wline in wrapped {
                lines.push(Line::from(Span::styled(
                    wline,
                    Style::default().fg(Color::Gray),
                )));
            }
            continue;
        }

        // Toggle code blocks
        if line_str.starts_with("```") {
            // Flush any pending table
            if !table_buf.is_empty() {
                render_table(&table_buf, &table_aligns, base_style, lines, width);
                table_buf.clear();
                table_aligns.clear();
            }
            in_code_block = !in_code_block;
            if in_code_block {
                code_w = code_block_width(&msg_lines, i, width);
                let lang = line_str.trim_start_matches('`').trim();
                if !lang.is_empty() {
                    lines.push(Line::from(Span::styled(format!("  {lang}"), Style::default().fg(MUTED))));
                }
            }
            continue;
        }

        if in_code_block {
            push_code_line(line_str, code_w, lines);
            continue;
        }

        // Detect table rows: line contains | and looks like a table
        if is_table_row(line_str) {
            // Capture alignment from separator rows (|---|:---:|---:|)
            if is_table_separator(line_str) {
                let inner = line_str
                    .trim()
                    .strip_prefix('|')
                    .unwrap_or(line_str.trim())
                    .strip_suffix('|')
                    .unwrap_or(line_str.trim());
                table_aligns = inner.split('|').map(parse_col_align).collect();
                continue;
            }
            let cells = parse_table_row(line_str);
            table_buf.push(cells);
            continue;
        }

        // Flush any pending table before rendering non-table content
        if !table_buf.is_empty() {
            render_table(&table_buf, &table_aligns, base_style, lines, width);
            table_buf.clear();
            table_aligns.clear();
        }

        // ATX headings: # through ######
        if let Some(heading) = parse_atx_heading(line_str) {
            let _ = heading.level;
            let style = base_style.fg(Color::White).add_modifier(Modifier::BOLD);
            // Add blank line before heading (unless it's the first content,
            // or the text already has a blank line there)
            let prev_blank = i > 0 && msg_lines[i - 1].trim().is_empty();
            if (has_content_above || !lines.is_empty() || !is_content_start) && !prev_blank {
                lines.push(Line::from(""));
            }
            let indent = if i == 0 { first_indent } else { "  " };
            let mut spans = vec![Span::styled(indent.to_string(), base_style)];
            spans.extend(parse_inline_markdown(&heading.text, style));
            for wrapped_line in wrap_line(&spans, width, indent) {
                lines.push(Line::from(wrapped_line));
            }
            continue;
        }

        // Horizontal rules: ---, ***, ___
        if is_horizontal_rule(line_str) {
            let rule: String = "─".repeat(width.saturating_sub(4));
            lines.push(Line::from(Span::styled(
                format!("  {rule}"),
                Style::default().fg(Color::Gray),
            )));
            continue;
        }

        // Unordered list items: - , * , +
        if let Some(item_text) = parse_unordered_list_item(line_str) {
            let indent = if i == 0 { first_indent } else { "  " };
            let mut spans = vec![Span::styled(indent.to_string(), base_style)];
            spans.push(Span::styled("• ", base_style));
            spans.extend(parse_inline_markdown(&item_text, base_style));
            for wrapped_line in wrap_line(&spans, width, indent) {
                lines.push(Line::from(wrapped_line));
            }
            continue;
        }

        // Ordered list items: 1. , 2. , etc.
        if let Some((num, item_text)) = parse_ordered_list_item(line_str) {
            let indent = if i == 0 { first_indent } else { "  " };
            let mut spans = vec![Span::styled(indent.to_string(), base_style)];
            spans.push(Span::styled(format!("{num}. "), base_style));
            spans.extend(parse_inline_markdown(&item_text, base_style));
            for wrapped_line in wrap_line(&spans, width, indent) {
                lines.push(Line::from(wrapped_line));
            }
            continue;
        }

        // Blockquotes: >
        if let Some(quote_text) = parse_blockquote(line_str) {
            let quote_style = Style::default()
                .fg(Color::Gray)
                .add_modifier(Modifier::ITALIC);
            let indent = if i == 0 { first_indent } else { "  " };
            let mut spans = vec![Span::styled(indent.to_string(), base_style)];
            spans.push(Span::styled("│ ", Style::default().fg(Color::Gray)));
            spans.extend(parse_inline_markdown(&quote_text, quote_style));
            for wrapped_line in wrap_line(&spans, width, indent) {
                lines.push(Line::from(wrapped_line));
            }
            continue;
        }

        // First line gets the prefix
        let indent = if i == 0 { first_indent } else { "  " };
        let mut spans = vec![Span::styled(indent.to_string(), base_style)];
        spans.extend(parse_inline_markdown(line_str, base_style));
        // Wrap the line
        for wrapped_line in wrap_line(&spans, width, indent) {
            lines.push(Line::from(wrapped_line));
        }
    }

    // Flush any remaining table
    if !table_buf.is_empty() {
        render_table(&table_buf, &table_aligns, base_style, lines, width);
    }
}

/// Render assistant message content with collapsible tool blocks.
/// Tool indicator lines (▶/✓/✗) are replaced with ToolBlock rendering; the
/// text between them goes through `render_content`, so tables, lists, quotes
/// and code blocks render the same with or without tools.
fn render_content_with_tools(
    content: &str,
    tool_blocks: &[ToolBlock],
    prefix: &str,
    base_style: Style,
    lines: &mut Vec<Line<'static>>,
    width: usize,
    is_content_start: bool,
) {
    let mut tool_block_idx = 0;
    let mut is_first = is_content_start;
    let mut in_code_block = false;
    let mut last_was_tool = false;
    let mut run: Vec<&str> = Vec::new();

    // A blank line separates a group of tool rows from the text around it.
    let flush = |run: &mut Vec<&str>, is_first: &mut bool, last_was_tool: &mut bool, lines: &mut Vec<Line<'static>>| {
        if run.is_empty() {
            return;
        }
        if *last_was_tool && !run[0].trim().is_empty() {
            lines.push(Line::from(""));
        }
        *last_was_tool = false;
        let text = run.join("\n");
        let above = !lines.is_empty();
        let mut out: Vec<Line<'static>> = Vec::new();
        render_content(&text, prefix, base_style, &mut out, width, *is_first, above);
        lines.extend(out);
        *is_first = false;
        run.clear();
    };

    for line_str in content.lines() {
        if line_str.starts_with("```") {
            in_code_block = !in_code_block;
        }
        let is_indicator = !in_code_block
            && (line_str.starts_with("  \u{25B6} ")
                || line_str.starts_with("  \u{2713} ")
                || line_str.starts_with("  \u{2717} "));
        if is_indicator {
            if let Some(block) = tool_blocks.get(tool_block_idx) {
                flush(&mut run, &mut is_first, &mut last_was_tool, lines);
                if !last_was_tool && lines.last().is_some_and(|l| l.width() > 0) {
                    lines.push(Line::from(""));
                }
                render_tool_block(block, lines, width);
                tool_block_idx += 1;
                is_first = false;
                last_was_tool = true;
                continue;
            }
        }
        // Skip inline tool output lines (⎿/…) when we have structured data
        if !in_code_block
            && (line_str.starts_with("    \u{257F} ") || line_str.starts_with("    \u{2026} "))
            && tool_block_idx > 0
        {
            continue;
        }
        run.push(line_str);
    }
    flush(&mut run, &mut is_first, &mut last_was_tool, lines);
}

/// Split a tool label "Read(parse.rs)" into ("Read", "parse.rs").
fn split_tool_label(label: &str) -> (&str, &str) {
    match label.find('(') {
        Some(open) if label.ends_with(')') => (&label[..open], &label[open + 1..label.len() - 1]),
        _ => (label, ""),
    }
}

/// The exit code a bash result ends with ("(exit code: 101)").
fn bash_exit_code(output: &str) -> Option<i32> {
    output
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("(exit code: ")?.strip_suffix(')')?.parse().ok())
}

/// The line most worth showing from a failed tool's output: the first one
/// mentioning an error, else the first non-empty one, skipping labels.
fn first_error_line(output: &str) -> Option<&str> {
    let meaningful = || {
        output
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && *l != "STDERR:" && !l.starts_with("(exit code: "))
    };
    meaningful()
        .find(|l| l.to_ascii_lowercase().contains("error"))
        .or_else(|| meaningful().next())
}

/// Lines of a diff ("- old" / "+ new") from an edit's output, as shown under
/// its tool row.
fn diff_lines(output: &str) -> Vec<(char, &str)> {
    output
        .lines()
        .filter_map(|l| {
            if let Some(rest) = l.strip_prefix("+ ") {
                Some(('+', rest))
            } else if let Some(rest) = l.strip_prefix("- ") {
                Some(('-', rest))
            } else if l == "+" || l == "-" {
                Some((l.chars().next().unwrap_or('+'), ""))
            } else {
                None
            }
        })
        .collect()
}

/// How many diff lines an edit shows before "… N more".
const EDIT_PREVIEW_LINES: usize = 4;

/// Render a single tool block: one quiet row (status, tool, target, short
/// result), then the first lines of an edit's diff, or a failed command's
/// exit code and first error line. ctrl+e expands the full output.
fn render_tool_block(block: &ToolBlock, lines: &mut Vec<Line<'static>>, width: usize) {
    let (symbol, symbol_style) = match block.status {
        ToolStatus::Running => (spinner_frame(), Style::default().fg(ACCENT)),
        ToolStatus::Success => ("✓", Style::default().fg(OK_GREEN)),
        ToolStatus::Error => ("✗", Style::default().fg(ERR_RED)),
    };
    let (name, target) = split_tool_label(&block.display_label);
    // From prompt state only: a command's output can't make its row say "you said no".
    let denial = match block.status {
        ToolStatus::Error => block.user_denial.as_deref(),
        _ => None,
    };
    let is_bash_error =
        block.status == ToolStatus::Error && block.name == "bash" && denial.is_none();
    let meta = if denial.is_some() {
        "you said no".to_string()
    } else if is_bash_error {
        bash_exit_code(&block.full_output)
            .map(|code| format!("exit {code}"))
            .unwrap_or_else(|| "failed".to_string())
    } else if block.summary.starts_with("(exit code") {
        // A command that printed nothing: the tick says it worked.
        String::new()
    } else {
        block.summary.clone()
    };

    let mut row = vec![
        Span::raw("  "),
        Span::styled(format!("{symbol} "), symbol_style),
        Span::styled(
            name.to_string(),
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
    ];
    if !target.is_empty() {
        row.push(Span::styled(format!("  {target}"), Style::default().fg(Color::White)));
    }
    if !meta.is_empty() {
        row.push(Span::styled(format!("  · {meta}"), Style::default().fg(MUTED)));
    }
    lines.push(Line::from(fit_spans(row, width)));

    let detail_indent = "      ";
    if block.is_expanded && !block.full_output.is_empty() {
        let output_lines: Vec<&str> = block.full_output.lines().collect();
        let max_lines = 50;
        for line in output_lines.iter().take(max_lines) {
            for wline in wrap_text(&format!("    │ {line}"), width, "    │ ") {
                lines.push(Line::from(Span::styled(wline, Style::default().fg(MUTED))));
            }
        }
        if output_lines.len() > max_lines {
            lines.push(Line::from(Span::styled(
                format!("    … {} more lines", output_lines.len() - max_lines),
                Style::default().fg(FAINT),
            )));
        }
        return;
    }

    match block.status {
        ToolStatus::Success if block.name == "file_edit" || block.name == "apply_patch" => {
            let diff = diff_lines(&block.full_output);
            let room = width.saturating_sub(detail_indent.len());
            for (sign, text) in diff.iter().take(EDIT_PREVIEW_LINES) {
                let style = if *sign == '+' {
                    Style::default().fg(ADD_FG).bg(ADD_BG)
                } else {
                    Style::default().fg(DEL_FG).bg(DEL_BG)
                };
                lines.push(Line::from(fit_spans(
                    vec![
                        Span::raw(detail_indent),
                        Span::styled(format!("{sign} {text}"), style),
                    ],
                    detail_indent.len() + room,
                )));
            }
            if diff.len() > EDIT_PREVIEW_LINES {
                let more = diff.len() - EDIT_PREVIEW_LINES;
                let noun = if more == 1 { "line" } else { "lines" };
                lines.push(Line::from(Span::styled(
                    format!("{detail_indent}… {more} more {noun} · ctrl+e to see all"),
                    Style::default().fg(MUTED),
                )));
            }
        }
        ToolStatus::Error if denial.is_some() => {
            if let Some(instead) = denial.filter(|t| !t.is_empty()) {
                for wline in wrap_text(
                    &format!("{detail_indent}instead: {}", visible_text(instead)),
                    width,
                    "               ",
                ) {
                    lines.push(Line::from(Span::styled(wline, Style::default().fg(MUTED))));
                }
            }
        }
        ToolStatus::Error => {
            if is_bash_error {
                if let Some(err) = first_error_line(&block.full_output) {
                    lines.push(Line::from(fit_spans(
                        vec![
                            Span::raw(detail_indent),
                            Span::styled(err.to_string(), Style::default().fg(ERR_RED)),
                        ],
                        width,
                    )));
                }
            }
            lines.push(Line::from(Span::styled(
                format!("{detail_indent}ctrl+e for full output"),
                Style::default().fg(MUTED),
            )));
        }
        _ => {}
    }
}

/// Give a user message a background band across the full width.
fn user_band(msg_lines: &mut [Line<'static>], width: usize) {
    for line in msg_lines.iter_mut() {
        let mut used = 0;
        for span in line.spans.iter_mut() {
            used += unicode_display_width(&span.content);
            span.style = span.style.bg(USER_BG);
        }
        if let Some(first) = line.spans.first_mut() {
            if first.content.starts_with('›') {
                first.style = first.style.fg(ACCENT);
            }
        }
        if used < width {
            line.spans.push(Span::styled(" ".repeat(width - used), Style::default().bg(USER_BG)));
        }
    }
}

/// The working line above the input: spinner, elapsed time, tokens this
/// turn, and how to stop.
fn draw_working_line(app: &AppState, area: Rect, buf: &mut Buffer) {
    let secs = app.turn_started.map(|t| t.elapsed().as_secs()).unwrap_or(0);
    let mut facts = format!(" · {}", crate::app::duration_label(secs));
    let tokens = app.turn_tokens_label();
    if !tokens.is_empty() {
        facts.push_str(&format!(" · {tokens}"));
    }
    facts.push_str(" · esc to interrupt");
    let label = if app.cancel_requested { "Stopping" } else { "Working" };
    let spans = vec![
        Span::styled(format!(" {} ", spinner_frame()), Style::default().fg(ACCENT)),
        Span::styled(label, Style::default().fg(ACCENT)),
        Span::styled(facts, Style::default().fg(MUTED)),
    ];
    Widget::render(
        Paragraph::new(Line::from(fit_spans(spans, area.width as usize))),
        area,
        buf,
    );
}

/// Width of the code block opening at `fence` (index of its ``` line):
/// the longest line plus padding, at most the chat width.
fn code_block_width(msg_lines: &[&str], fence: usize, width: usize) -> usize {
    let longest = msg_lines[fence + 1..]
        .iter()
        .take_while(|l| !l.starts_with("```"))
        .map(|l| str_display_width(l))
        .max()
        .unwrap_or(0);
    (longest + 2).max(20).min(width.saturating_sub(2).max(1))
}

/// One code line on its background, padded to the block's width.
fn push_code_line(line: &str, block_w: usize, lines: &mut Vec<Line<'_>>) {
    let style = Style::default().fg(CODE_BLOCK_FG).bg(CODE_BLOCK_BG);
    let inner_w = block_w.saturating_sub(1).max(1);
    for piece in wrap_text(line, inner_w, "") {
        let pad = inner_w.saturating_sub(str_display_width(&piece));
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(format!(" {piece}{}", " ".repeat(pad)), style),
        ]));
    }
}

/// Parsed ATX heading info
struct HeadingInfo {
    level: usize,
    text: String,
}

/// Parse an ATX heading line (# through ######).
/// Returns Some(HeadingInfo) if the line is a heading.
fn parse_atx_heading(line: &str) -> Option<HeadingInfo> {
    let trimmed = line.trim_start();
    if !trimmed.starts_with('#') {
        return None;
    }
    let mut level = 0;
    for ch in trimmed.chars() {
        if ch == '#' {
            level += 1;
        } else {
            break;
        }
    }
    if level > 6 || level == 0 {
        return None;
    }
    let rest = &trimmed[level..];
    if rest.starts_with(' ') {
        Some(HeadingInfo {
            level,
            text: rest[1..].to_string(),
        })
    } else {
        None
    }
}

/// Check if a line is a horizontal rule (---, ***, ___).
fn is_horizontal_rule(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.len() < 3 {
        return false;
    }
    let ch = trimmed.chars().next().unwrap();
    if ch != '-' && ch != '*' && ch != '_' {
        return false;
    }
    trimmed.chars().all(|c| c == ch || c == ' ')
}

/// Parse an unordered list item (- , * , + ).
/// Returns Some(text) if the line is a list item.
fn parse_unordered_list_item(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        if (bytes[0] == b'-' || bytes[0] == b'*' || bytes[0] == b'+') && bytes[1] == b' ' {
            return Some(trimmed[2..].to_string());
        }
    }
    None
}

/// Parse an ordered list item (1. , 2. , etc.).
/// Returns Some((number, text)) if the line is an ordered list item.
fn parse_ordered_list_item(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim_start();
    let mut num_end = 0;
    for ch in trimmed.chars() {
        if ch.is_ascii_digit() {
            num_end += ch.len_utf8();
        } else {
            break;
        }
    }
    if num_end > 0 && num_end < trimmed.len() && trimmed.as_bytes()[num_end] == b'.' {
        let num = trimmed[..num_end].to_string();
        let rest = &trimmed[num_end + 1..];
        if rest.starts_with(' ') {
            return Some((num, rest[1..].to_string()));
        }
    }
    None
}

/// Parse a blockquote line (> text).
/// Returns Some(text) if the line is a blockquote.
fn parse_blockquote(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('>') {
        let rest = &trimmed[1..];
        if rest.starts_with(' ') {
            return Some(rest[1..].to_string());
        } else if rest.is_empty() {
            return Some(String::new());
        }
    }
    None
}

/// Wrap plain text to fit within `width` columns. Returns Vec of strings.
/// `continuation_indent` is prepended to continuation lines.
/// Truncate a string to max_width characters, adding "…" if truncated.
fn truncate_str(s: &str, max_width: usize) -> String {
    let mut width = 0;
    for (i, ch) in s.char_indices() {
        let w = if ch.is_ascii() { 1 } else { 2 };
        if width + w > max_width.saturating_sub(1) {
            return format!("{}…", &s[..i]);
        }
        width += w;
    }
    s.to_string()
}

fn wrap_text(text: &str, width: usize, continuation_indent: &str) -> Vec<String> {
    if width == 0 || text.len() <= width {
        return vec![text.to_string()];
    }

    let mut result = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut pos = 0;

    while pos < chars.len() {
        let avail = if result.is_empty() {
            width
        } else {
            width - continuation_indent.len()
        };

        if pos + avail >= chars.len() {
            let line: String = chars[pos..].iter().collect();
            if result.is_empty() {
                result.push(line);
            } else {
                result.push(format!("{continuation_indent}{line}"));
            }
            break;
        }

        let end = pos + avail;
        let mut break_pos = None;
        for j in (pos..end).rev() {
            if chars[j] == ' ' {
                break_pos = Some(j);
                break;
            }
        }

        if let Some(bp) = break_pos {
            let line: String = chars[pos..bp].iter().collect();
            if result.is_empty() {
                result.push(line);
            } else {
                result.push(format!("{continuation_indent}{line}"));
            }
            pos = bp + 1;
        } else {
            let line: String = chars[pos..end].iter().collect();
            if result.is_empty() {
                result.push(line);
            } else {
                result.push(format!("{continuation_indent}{line}"));
            }
            pos = end;
        }
    }

    if result.is_empty() {
        result.push(text.to_string());
    }

    result
}

/// Wrap a styled Line (Vec of Spans) to fit within `width` columns.
/// Returns Vec of Vec<Span> (one per wrapped line).
fn wrap_line(
    spans: &[Span<'static>],
    width: usize,
    continuation_indent: &str,
) -> Vec<Vec<Span<'static>>> {
    // Flatten to (char, style) pairs for wrapping
    let mut chars_with_style: Vec<(char, Style)> = Vec::new();
    for span in spans {
        let style = span.style;
        for ch in span.content.chars() {
            chars_with_style.push((ch, style));
        }
    }

    if chars_with_style.len() <= width {
        return vec![spans.to_vec()];
    }

    let mut result: Vec<Vec<Span<'static>>> = Vec::new();
    let mut pos = 0;

    while pos < chars_with_style.len() {
        let avail = if result.is_empty() {
            width
        } else {
            width - continuation_indent.len()
        };

        if pos + avail >= chars_with_style.len() {
            // Rest fits
            let mut line_spans = Vec::new();
            if !result.is_empty() {
                line_spans.push(Span::raw(continuation_indent.to_string()));
            }
            line_spans.extend(build_spans_from_chars(&chars_with_style[pos..]));
            result.push(line_spans);
            break;
        }

        let end = pos + avail;
        // Find last space
        let mut break_pos = None;
        for j in (pos..end).rev() {
            if chars_with_style[j].0 == ' ' {
                break_pos = Some(j);
                break;
            }
        }

        let bp = break_pos.unwrap_or(end);
        let mut line_spans = Vec::new();
        if !result.is_empty() {
            line_spans.push(Span::raw(continuation_indent.to_string()));
        }
        line_spans.extend(build_spans_from_chars(&chars_with_style[pos..bp]));
        result.push(line_spans);

        pos = if break_pos.is_some() { bp + 1 } else { bp };
    }

    if result.is_empty() {
        result.push(spans.to_vec());
    }

    result
}

/// Build Vec<Span> from (char, style) pairs, merging adjacent same-style chars.
fn build_spans_from_chars(chars: &[(char, Style)]) -> Vec<Span<'static>> {
    if chars.is_empty() {
        return vec![];
    }

    let mut spans = Vec::new();
    let mut current = String::new();
    let mut current_style = chars[0].1;

    for (ch, style) in chars {
        if *style == current_style {
            current.push(*ch);
        } else {
            if !current.is_empty() {
                spans.push(Span::styled(current.clone(), current_style));
            }
            current = ch.to_string();
            current_style = *style;
        }
    }
    if !current.is_empty() {
        spans.push(Span::styled(current, current_style));
    }

    spans
}

fn is_table_row(line: &str) -> bool {
    let trimmed = line.trim();
    // Must start with | and have at least 2 |
    trimmed.starts_with('|') && trimmed.matches('|').count() >= 2
}

fn is_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    // Looks like |---|---| or | --- | --- | or |:---:|---:|
    trimmed.starts_with('|')
        && trimmed.chars().all(|c| "|- \t:".contains(c))
        && trimmed.contains('-')
}

/// Return the display width of a character (CJK = 2, others = 1)
fn char_display_width(ch: char) -> usize {
    let cp = ch as u32;
    // CJK Unified Ideographs, CJK Compat, CJK Ext A/B, etc.
    if (0x4E00..=0x9FFF).contains(&cp)
        || (0x3400..=0x4DBF).contains(&cp)
        || (0x20000..=0x2A6DF).contains(&cp)
        || (0x2A700..=0x2B73F).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0x2F800..=0x2FA1F).contains(&cp)
        // Fullwidth forms
        || (0xFF01..=0xFF60).contains(&cp)
        || (0xFFE0..=0xFFE6).contains(&cp)
        // CJK punctuation
        || (0x3000..=0x303F).contains(&cp)
        || (0xFE30..=0xFE4F).contains(&cp)
    {
        2
    } else {
        1
    }
}

/// Display width of a string (counts CJK as 2)
fn str_display_width(s: &str) -> usize {
    s.chars().map(char_display_width).sum()
}

/// Alignment for a table column
#[derive(Clone, Copy, Debug, PartialEq)]
enum ColAlign {
    Left,
    Center,
    Right,
}

/// Parse alignment from a separator cell like "---", ":---", "---:", ":---:"
fn parse_col_align(cell: &str) -> ColAlign {
    let trimmed = cell.trim();
    let left = trimmed.starts_with(':');
    let right = trimmed.ends_with(':');
    match (left, right) {
        (true, true) => ColAlign::Center,
        (false, true) => ColAlign::Right,
        _ => ColAlign::Left,
    }
}

fn parse_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    // Remove leading/trailing |
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed)
        .strip_suffix('|')
        .unwrap_or(trimmed);
    inner.split('|').map(|s| s.trim().to_string()).collect()
}

fn render_table(
    rows: &[Vec<String>],
    aligns: &[ColAlign],
    base_style: Style,
    lines: &mut Vec<Line>,
    term_width: usize,
) {
    if rows.is_empty() {
        return;
    }

    let num_cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if num_cols == 0 {
        return;
    }

    // ── Measure natural column widths (display-width, not byte-len) ──
    // Strip inline markdown markers (**bold** → bold) for accurate width
    let mut natural_widths = vec![1usize; num_cols];
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i < num_cols {
                let stripped = strip_inline_markdown(cell);
                let w = str_display_width(&stripped);
                natural_widths[i] = natural_widths[i].max(w);
            }
        }
    }

    // ── Distribute columns to fit terminal width ──
    // Budget: 2 indent + num_cols*(2 padding + 1 separator) + (num_cols-1) interior borders + 2 outer borders
    // Simplified: 2 + num_cols*3 + (num_cols-1) = 4*num_cols + 1
    let border_budget = 4 * num_cols + 1;
    let available = term_width.saturating_sub(border_budget).max(num_cols * 3);
    let total_natural: usize = natural_widths.iter().sum();

    let mut col_widths: Vec<usize>;
    if total_natural <= available {
        // All columns fit naturally
        col_widths = natural_widths;
    } else {
        // Scale proportionally to fit, minimum 3 per column
        col_widths = natural_widths
            .iter()
            .map(|&w| {
                let scaled = (w as f64 / total_natural as f64 * available as f64) as usize;
                scaled.max(3)
            })
            .collect();

        // Fix rounding drift: add/remove from widest column
        let current_total: usize = col_widths.iter().sum();
        if current_total != available && !col_widths.is_empty() {
            let widest = col_widths
                .iter()
                .enumerate()
                .max_by_key(|(_, w)| *w)
                .map(|(i, _)| i)
                .unwrap_or(0);
            if current_total < available {
                col_widths[widest] += available - current_total;
            } else {
                col_widths[widest] = col_widths[widest].saturating_sub(current_total - available);
            }
        }
    }

    // ── Helper: build a horizontal border line ──
    let border = |left: char, mid: char, right: char, fill: char| -> String {
        let mut s = format!("  {}", left);
        for (i, w) in col_widths.iter().enumerate() {
            s.push_str(&fill.to_string().repeat(w + 2));
            if i < num_cols - 1 {
                s.push(mid);
            }
        }
        s.push(right);
        s
    };

    let gray = Style::default().fg(TABLE_RULE);

    // Top border ┌─┬─┐
    lines.push(Line::from(Span::styled(
        border('\u{250C}', '\u{252C}', '\u{2510}', '\u{2500}'),
        gray,
    )));

    // ── Render each row ──
    for (row_idx, row) in rows.iter().enumerate() {
        let mut spans = vec![Span::styled("  \u{2502}".to_string(), gray)]; // │

        for col in 0..num_cols {
            let cell = row.get(col).map(|s| s.as_str()).unwrap_or("");
            let w = col_widths[col];
            let align = aligns.get(col).copied().unwrap_or(ColAlign::Left);

            // Truncate to fit (by display width, ignoring markdown markers)
            let truncated: String = {
                let mut out = String::new();
                let mut used = 0usize;
                let chars: Vec<char> = cell.chars().collect();
                let len = chars.len();
                let mut i = 0;
                while i < len {
                    // Check for markdown markers — if they fit within width, keep them
                    // but only count the visible content width
                    let marker_len;
                    let visible;
                    if i + 1 < len && chars[i] == '*' && chars[i + 1] == '*' {
                        if let Some(end) = find_closing(&chars, i + 2, "**") {
                            let visible_text: String = chars[i + 2..end].iter().collect();
                            let vis_w = str_display_width(&visible_text);
                            if used + vis_w > w {
                                break;
                            }
                            out.extend(chars[i..=end + 1].iter());
                            used += vis_w;
                            i = end + 2;
                            continue;
                        }
                        marker_len = 0;
                        visible = 0; // fall through
                    } else if chars[i] == '*' && (i + 1 < len && chars[i + 1] != '*') {
                        if let Some(end) = find_closing(&chars, i + 1, "*") {
                            let visible_text: String = chars[i + 1..end].iter().collect();
                            let vis_w = str_display_width(&visible_text);
                            if used + vis_w > w {
                                break;
                            }
                            out.extend(chars[i..=end].iter());
                            used += vis_w;
                            i = end + 1;
                            continue;
                        }
                        marker_len = 0;
                        visible = 0;
                    } else if chars[i] == '_' {
                        if let Some(end) = find_closing(&chars, i + 1, "_") {
                            let visible_text: String = chars[i + 1..end].iter().collect();
                            let vis_w = str_display_width(&visible_text);
                            if used + vis_w > w {
                                break;
                            }
                            out.extend(chars[i..=end].iter());
                            used += vis_w;
                            i = end + 1;
                            continue;
                        }
                        marker_len = 0;
                        visible = 0;
                    } else if chars[i] == '`' {
                        if let Some(end) = find_closing(&chars, i + 1, "`") {
                            let visible_text: String = chars[i + 1..end].iter().collect();
                            let vis_w = str_display_width(&visible_text);
                            if used + vis_w > w {
                                break;
                            }
                            out.extend(chars[i..=end].iter());
                            used += vis_w;
                            i = end + 1;
                            continue;
                        }
                        marker_len = 0;
                        visible = 0;
                    } else {
                        marker_len = 0;
                        visible = 0;
                    }
                    let _ = (marker_len, visible);
                    let cw = char_display_width(chars[i]);
                    if used + cw > w {
                        break;
                    }
                    out.push(chars[i]);
                    used += cw;
                    i += 1;
                }
                out
            };

            // Parse inline markdown for styled rendering
            let cell_spans = parse_inline_markdown(&truncated, base_style);
            let cell_vis_w: usize = cell_spans
                .iter()
                .map(|s| str_display_width(&s.content))
                .sum();

            // Build cell with padding applied to the last span
            let pad_needed = w.saturating_sub(cell_vis_w);
            match align {
                ColAlign::Left => {
                    spans.push(Span::styled(" ".to_string(), base_style));
                    for span in &cell_spans {
                        spans.push(span.clone());
                    }
                    spans.push(Span::styled(" ".repeat(pad_needed + 1), base_style));
                }
                ColAlign::Right => {
                    spans.push(Span::styled(" ".repeat(pad_needed + 1), base_style));
                    for span in &cell_spans {
                        spans.push(span.clone());
                    }
                    spans.push(Span::styled(" ".to_string(), base_style));
                }
                ColAlign::Center => {
                    let left = pad_needed / 2 + 1;
                    let right = pad_needed - pad_needed / 2 + 1;
                    spans.push(Span::styled(" ".repeat(left), base_style));
                    for span in &cell_spans {
                        spans.push(span.clone());
                    }
                    spans.push(Span::styled(" ".repeat(right), base_style));
                }
            }

            // Separator: border (cell padding is already included above)
            spans.push(Span::styled("\u{2502}".to_string(), gray)); // │
        }
        lines.push(Line::from(spans));

        // Separator after header row
        if row_idx == 0 {
            lines.push(Line::from(Span::styled(
                border('\u{251C}', '\u{253C}', '\u{2524}', '\u{2500}'), // ├┼┤─
                gray,
            )));
        }
    }

    // Bottom border └─┴─┘
    lines.push(Line::from(Span::styled(
        border('\u{2514}', '\u{2534}', '\u{2518}', '\u{2500}'),
        gray,
    )));
}

/// Parse inline markdown: **bold**, *italic*, `code`, _italic_
fn parse_inline_markdown(text: &str, base_style: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut current = String::new();

    while i < len {
        // **bold**
        if i + 1 < len && chars[i] == '*' && chars[i + 1] == '*' {
            if !current.is_empty() {
                spans.push(Span::styled(current.clone(), base_style));
                current.clear();
            }
            let start = i + 2;
            let end = find_closing(&chars, start, "**");
            if let Some(end) = end {
                let bold_text: String = chars[start..end].iter().collect();
                spans.push(Span::styled(
                    bold_text,
                    base_style.add_modifier(Modifier::BOLD),
                ));
                i = end + 2;
                continue;
            }
        }

        // *italic*
        if chars[i] == '*' && (i + 1 < len && chars[i + 1] != '*') {
            if !current.is_empty() {
                spans.push(Span::styled(current.clone(), base_style));
                current.clear();
            }
            let start = i + 1;
            let end = find_closing(&chars, start, "*");
            if let Some(end) = end {
                let italic_text: String = chars[start..end].iter().collect();
                spans.push(Span::styled(
                    italic_text,
                    base_style.add_modifier(Modifier::ITALIC),
                ));
                i = end + 1;
                continue;
            }
        }

        // _italic_
        if chars[i] == '_' {
            if !current.is_empty() {
                spans.push(Span::styled(current.clone(), base_style));
                current.clear();
            }
            let start = i + 1;
            let end = find_closing(&chars, start, "_");
            if let Some(end) = end {
                let italic_text: String = chars[start..end].iter().collect();
                spans.push(Span::styled(
                    italic_text,
                    base_style.add_modifier(Modifier::ITALIC),
                ));
                i = end + 1;
                continue;
            }
        }

        // `inline code`
        if chars[i] == '`' {
            if !current.is_empty() {
                spans.push(Span::styled(current.clone(), base_style));
                current.clear();
            }
            let start = i + 1;
            let end = find_closing(&chars, start, "`");
            if let Some(end) = end {
                let code_text: String = chars[start..end].iter().collect();
                spans.push(Span::styled(
                    code_text,
                    Style::default()
                        .fg(CODE_FG)
                        .add_modifier(Modifier::BOLD),
                ));
                i = end + 1;
                continue;
            }
        }

        current.push(chars[i]);
        i += 1;
    }

    if !current.is_empty() {
        spans.push(Span::styled(current, base_style));
    }

    spans
}

fn find_closing(chars: &[char], start: usize, delim: &str) -> Option<usize> {
    let delim_chars: Vec<char> = delim.chars().collect();
    let delim_len = delim_chars.len();
    for i in start..chars.len() {
        if i + delim_len <= chars.len() && chars[i..i + delim_len] == *delim_chars && i > start {
            return Some(i);
        }
    }
    None
}

/// Strip inline markdown markers (**, *, _, `) for display-width calculation.
fn strip_inline_markdown(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut out = String::new();

    while i < len {
        // **bold**
        if i + 1 < len && chars[i] == '*' && chars[i + 1] == '*' {
            if let Some(end) = find_closing(&chars, i + 2, "**") {
                out.extend(chars[i + 2..end].iter());
                i = end + 2;
                continue;
            }
        }
        // *italic*
        if chars[i] == '*' && (i + 1 < len && chars[i + 1] != '*') {
            if let Some(end) = find_closing(&chars, i + 1, "*") {
                out.extend(chars[i + 1..end].iter());
                i = end + 1;
                continue;
            }
        }
        // _italic_
        if chars[i] == '_' {
            if let Some(end) = find_closing(&chars, i + 1, "_") {
                out.extend(chars[i + 1..end].iter());
                i = end + 1;
                continue;
            }
        }
        // `code`
        if chars[i] == '`' {
            if let Some(end) = find_closing(&chars, i + 1, "`") {
                out.extend(chars[i + 1..end].iter());
                i = end + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn draw_todos(app: &AppState, area: Rect, buf: &mut Buffer) {
    let block = Block::default()
        .title(Span::styled(
            " tasks ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));

    let inner = block.inner(area);
    ratatui::widgets::Widget::render(block, area, buf);

    if let Some(ref todos) = app.pinned_todos {
        let mut lines: Vec<Line> = Vec::new();
        for todo_line in todos.lines() {
            let styled = Line::from(Span::styled(
                format!("  {todo_line}"),
                todo_line_style(todo_line),
            ));
            lines.push(styled);
        }

        // Render the lines, trimming from top if they exceed available space
        let visible_height = inner.height as usize;
        let start = if lines.len() > visible_height {
            lines.len() - visible_height
        } else {
            0
        };
        for (i, line) in lines[start..].iter().enumerate() {
            if i as u16 >= inner.height {
                break;
            }
            buf.set_line(inner.x, inner.y + i as u16, line, inner.width);
        }
    }
}

fn draw_input(app: &AppState, area: Rect, buf: &mut Buffer) {
    let is_slash = app.input.starts_with('/');

    // Accent border when Rusty is ready for input, faint while it works.
    let border = if app.is_streaming { FAINT } else { ACCENT };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(border));

    let inner = block.inner(area);
    block.render(area, buf);
    if inner.width < 3 || inner.height == 0 {
        return;
    }
    // "› " prompt in the first column, text beside it.
    buf.set_string(inner.x, inner.y, "› ", Style::default().fg(ACCENT));
    let inner = Rect {
        x: inner.x + 2,
        width: inner.width - 2,
        ..inner
    };

    if app.input.is_empty() {
        let mut spans: Vec<Span<'_>> = Vec::new();
        if let Some(suggestion) = app.input_suggestion.as_ref().filter(|s| !s.is_empty()) {
            spans.push(Span::styled(suggestion.clone(), Style::default().fg(MUTED)));
            spans.push(Span::raw("  "));
            spans.push(Span::styled("tab to use", Style::default().fg(FAINT)));
        } else {
            spans.push(Span::styled(
                "Type a message, / for commands",
                Style::default().fg(MUTED),
            ));
        }
        buf.set_line(inner.x, inner.y, &Line::from(spans), inner.width);
        return;
    }
    let style = if is_slash {
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::White)
    };
    let (rows, cursor_row) = input_layout(&app.input, app.cursor_pos, inner.width as usize, style);
    // Keep the cursor's row in view.
    let visible = inner.height as usize;
    let first = (cursor_row + 1).saturating_sub(visible);
    for (k, row) in rows.iter().skip(first).take(visible).enumerate() {
        buf.set_line(inner.x, inner.y + k as u16, row, inner.width);
    }
}

/// The draft laid out in rows of `width` columns: split at its newlines,
/// then wrapped at spaces (or mid-word when a word is wider than the row),
/// with a block cursor at byte `cursor`. Returns the rows and the row the
/// cursor is on.
fn input_layout(
    text: &str,
    cursor: usize,
    width: usize,
    style: Style,
) -> (Vec<Line<'static>>, usize) {
    let width = width.max(1);
    let cursor = cursor.min(text.len());
    let shown = |c: char| match c {
        '\t' => ' ',
        c if char_cols(c) == 0 => '·',
        c => c,
    };
    let cols = |c: char| char_cols(shown(c)).max(1);

    // Where each row starts and ends, in bytes; a newline ends its row and
    // belongs to neither.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut start = 0;
    let mut col = 0;
    let mut after_space: Option<usize> = None;
    for (i, ch) in text.char_indices() {
        if ch == '\n' {
            ranges.push((start, i));
            start = i + 1;
            col = 0;
            after_space = None;
            continue;
        }
        let w = cols(ch);
        if col + w > width {
            let cut = after_space.filter(|&p| p > start && p <= i).unwrap_or(i);
            ranges.push((start, cut));
            start = cut;
            col = text[cut..i].chars().map(cols).sum();
            after_space = None;
        }
        col += w;
        if ch == ' ' {
            after_space = Some(i + 1);
        }
    }
    ranges.push((start, text.len()));
    // The cursor after the last character needs a cell of its own.
    if cursor == text.len() && col + 1 > width && !text.ends_with('\n') {
        ranges.push((text.len(), text.len()));
    }

    let cursor_style = style.add_modifier(Modifier::REVERSED);
    let last = ranges.len() - 1;
    let mut cursor_row = last;
    let mut rows = Vec::with_capacity(ranges.len());
    for (r, &(from, to)) in ranges.iter().enumerate() {
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut run = String::new();
        for (i, ch) in text[from..to].char_indices() {
            if from + i == cursor {
                spans.push(Span::styled(std::mem::take(&mut run), style));
                spans.push(Span::styled(shown(ch).to_string(), cursor_style));
                cursor_row = r;
            } else {
                run.push(shown(ch));
            }
        }
        spans.push(Span::styled(run, style));
        // On a newline, or at the very end, the cursor sits after the text.
        let ends_here =
            cursor == to && (text[to..].starts_with('\n') || (to == text.len() && r == last));
        if ends_here && !(cursor == text.len() && r < last) {
            spans.push(Span::styled(" ", cursor_style));
            cursor_row = r;
        }
        spans.retain(|s| !s.content.is_empty());
        rows.push(Line::from(spans));
    }
    (rows, cursor_row)
}

/// The status line under the input: folder and branch on the left; model,
/// approval mode (with the key that changes it) and context used on the
/// right, plus the scroll hint and any update notice.
fn draw_status(app: &AppState, area: Rect, buf: &mut Buffer) {
    let dim = Style::default().fg(Color::Gray);
    let sep = || Span::styled(" · ", Style::default().fg(Color::DarkGray));

    let context_window = app.status.context_window;
    let current_context = app.status.current_context_tokens;
    let usage_pct = if context_window > 0 {
        (current_context as f64 / context_window as f64 * 100.0) as u32
    } else {
        0
    };
    let context_style = if usage_pct >= 90 {
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
    } else if usage_pct >= 75 {
        Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
    } else {
        dim
    };

    let mut right: Vec<Span<'static>> = Vec::new();
    if app.is_user_scrolled {
        right.push(Span::styled("shift+↑/↓ to scroll ", Style::default().fg(Color::Yellow)));
    }
    if let Some(ver) = &app.update_available {
        right.push(Span::styled(format!("update {ver} "), Style::default().fg(Color::Yellow)));
    }
    if !app.status.model.is_empty() {
        right.push(Span::styled(app.status.model.clone(), dim));
        right.push(sep());
    }
    let mode = effective_permission_mode(app);
    let mode_style = match mode {
        rusty_core::PermissionMode::Plan => Style::default().fg(Color::Yellow),
        rusty_core::PermissionMode::BypassPermissions => Style::default().fg(Color::Red),
        _ => dim,
    };
    right.push(Span::styled(
        crate::app::permission_mode_description(mode),
        mode_style,
    ));
    right.push(Span::styled(" (shift+tab)", Style::default().fg(Color::DarkGray)));
    right.push(sep());
    right.push(Span::styled(
        format!("{}% context ", usage_pct.min(999)),
        context_style,
    ));

    let width = area.width as usize;
    let right_len: usize = right.iter().map(|s| unicode_display_width(&s.content)).sum();

    // Left: folder (trimmed from the front if it doesn't fit) and branch.
    let mut left: Vec<Span<'static>> = Vec::new();
    let room = width.saturating_sub(right_len + 4);
    if room > 4 {
        let branch = app.git_branch.as_deref().map(|b| format!(" · {b}"));
        let branch_len = branch.as_deref().map(unicode_display_width).unwrap_or(0);
        let folder = app.working_dir.as_deref().map(tilde_path).unwrap_or_default();
        let folder_room = room.saturating_sub(1 + branch_len);
        let folder = if unicode_display_width(&folder) <= folder_room {
            folder
        } else if folder_room >= 2 {
            let chars: Vec<char> = folder.chars().collect();
            let mut tail = String::new();
            let mut w = 0;
            for c in chars.iter().rev() {
                let cw = unicode_display_width(&c.to_string());
                if w + cw + 1 > folder_room {
                    break;
                }
                w += cw;
                tail.insert(0, *c);
            }
            format!("…{tail}")
        } else {
            String::new()
        };
        left.push(Span::styled(format!(" {folder}"), dim));
        if let Some(branch) = branch {
            if unicode_display_width(&folder) + 1 + branch_len <= room {
                left.push(Span::styled(branch, dim));
            }
        }
    }
    let left_len: usize = left.iter().map(|s| unicode_display_width(&s.content)).sum();
    let gap = width.saturating_sub(left_len + right_len);

    let mut spans = left;
    spans.push(Span::raw(" ".repeat(gap)));
    spans.extend(right);
    Widget::render(Paragraph::new(Line::from(spans)), area, buf);
}

/// Create a centered rectangle with the given percentage width and fixed height.
/// Calculate the display width of a string in terminal columns.
/// Handles wide characters (CJK, emoji) that occupy 2 columns.
fn unicode_display_width(s: &str) -> usize {
    s.chars()
        .map(|c| {
            // Common wide Unicode ranges: CJK, fullwidth, some emoji
            let cp = c as u32;
            if (0x1100..=0x115F).contains(&cp)
            || (0x2E80..=0x303E).contains(&cp)
            || (0x3040..=0x33BF).contains(&cp)
            || (0x3400..=0x4DBF).contains(&cp)
            || (0x4E00..=0x9FFF).contains(&cp)
            || (0xA000..=0xA4CF).contains(&cp)
            || (0xAC00..=0xD7AF).contains(&cp)
            || (0xF900..=0xFAFF).contains(&cp)
            || (0xFE10..=0xFE6F).contains(&cp)
            || (0xFF01..=0xFF60).contains(&cp)
            || (0xFFE0..=0xFFE6).contains(&cp)
            || (0x20000..=0x2FFFD).contains(&cp)
            || (0x30000..=0x3FFFD).contains(&cp)
            || (0x1F000..=0x1FAFF).contains(&cp)  // emoji
            || (0x2600..=0x27BF).contains(&cp)     // misc symbols
            || (0xFE00..=0xFE0F).contains(&cp)
            // variation selectors
            {
                2
            } else {
                1
            }
        })
        .sum()
}

/// Truncate a string to fit within a given display width (terminal columns).
fn truncate_to_width(s: &str, max_width: usize) -> String {
    let mut width = 0;
    let mut result = String::new();
    for c in s.chars() {
        let cp = c as u32;
        let w = if (0x1100..=0x115F).contains(&cp)
            || (0x2E80..=0x303E).contains(&cp)
            || (0x3040..=0x33BF).contains(&cp)
            || (0x3400..=0x4DBF).contains(&cp)
            || (0x4E00..=0x9FFF).contains(&cp)
            || (0xA000..=0xA4CF).contains(&cp)
            || (0xAC00..=0xD7AF).contains(&cp)
            || (0xF900..=0xFAFF).contains(&cp)
            || (0xFE10..=0xFE6F).contains(&cp)
            || (0xFF01..=0xFF60).contains(&cp)
            || (0xFFE0..=0xFFE6).contains(&cp)
            || (0x20000..=0x2FFFD).contains(&cp)
            || (0x30000..=0x3FFFD).contains(&cp)
            || (0x1F000..=0x1FAFF).contains(&cp)
            || (0x2600..=0x27BF).contains(&cp)
            || (0xFE00..=0xFE0F).contains(&cp)
        {
            2
        } else {
            1
        };
        if width + w > max_width {
            break;
        }
        result.push(c);
        width += w;
    }
    result
}

/// Highlight for the row under the cursor in lists and menus.
fn selected_row_style() -> Style {
    Style::default()
        .fg(Color::Rgb(255, 211, 184))
        .bg(Color::Rgb(58, 36, 24))
        .add_modifier(Modifier::BOLD)
}

/// Lines a panel can show between its border, hint and the screen edge.
fn panel_body_rows(area: Rect) -> usize {
    // Two border rows, a blank line and the hint.
    (area.height as usize).saturating_sub(4)
}

/// Width for a panel that would like `want` columns.
fn panel_width(area: Rect, want: u16) -> u16 {
    want.min(area.width.saturating_sub(4)).max(area.width.min(24))
}

/// Keep `focus` in view when `lines` is taller than `rows`.
fn window_lines(lines: Vec<Line<'static>>, focus: usize, rows: usize) -> Vec<Line<'static>> {
    if lines.len() <= rows {
        return lines;
    }
    let first = (focus + 1).saturating_sub(rows).min(lines.len() - rows);
    lines.into_iter().skip(first).take(rows).collect()
}

/// A popup in the current style: a rounded accent border with the title in
/// it, the body fitted to its height, then a muted hint line. Body lines are
/// cut to the panel; a line styled as selected is padded to the full width.
fn draw_panel(
    area: Rect,
    buf: &mut Buffer,
    title: &str,
    width: u16,
    body: Vec<Line<'static>>,
    hint: &str,
) {
    let height = (body.len() as u16 + 4).min(area.height);
    let width = width.min(area.width);
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    for y in popup.y..popup.y + popup.height {
        for x in popup.x..popup.x + popup.width {
            buf[(x, y)].reset();
        }
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT))
        .title(Span::styled(
            format!(" {title} "),
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    block.render(popup, buf);
    if inner.width < 4 || inner.height == 0 {
        return;
    }
    let x = inner.x + 1;
    let cols = (inner.width - 2) as usize;
    let sel = selected_row_style();
    let body_rows = inner.height.saturating_sub(2) as usize;
    for (k, line) in body.into_iter().take(body_rows).enumerate() {
        let is_sel = line.style == sel;
        let mut spans = fit_spans(line.spans, cols);
        if is_sel {
            let used: usize = spans.iter().map(|s| str_cols(&s.content)).sum();
            spans.push(Span::styled(" ".repeat(cols.saturating_sub(used)), sel));
            // The highlight reaches the border on both sides.
            buf[(inner.x, inner.y + k as u16)].set_style(sel);
            buf[(inner.x + inner.width - 1, inner.y + k as u16)].set_style(sel);
        }
        buf.set_line(x, inner.y + k as u16, &Line::from(spans), cols as u16);
    }
    buf.set_line(
        x,
        inner.y + inner.height - 1,
        &Line::from(fit_spans(vec![Span::styled(hint.to_string(), Style::default().fg(MUTED))], cols)),
        cols as u16,
    );
}

/// "Models   General", the open tab in the accent colour.
fn settings_tab_line(active: crate::app::SettingsTab) -> Line<'static> {
    use crate::app::SettingsTab;
    let tab = |name: &'static str, on: bool| {
        if on {
            Span::styled(
                name,
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            )
        } else {
            Span::styled(name, Style::default().fg(MUTED))
        }
    };
    Line::from(vec![
        tab("Models", active == SettingsTab::Models),
        Span::raw("   "),
        tab("General", active == SettingsTab::General),
    ])
}

/// How an entry's API format reads in words.
fn api_format_words(provider: rusty_core::ProviderType) -> &'static str {
    match provider {
        rusty_core::ProviderType::OpenAI => "OpenAI-compatible",
        rusty_core::ProviderType::Anthropic => "Anthropic",
    }
}

/// The details under the model list for the entry under the cursor.
fn model_detail_lines(
    entry: &crate::model_registry::ModelEntry,
    key_saved: bool,
) -> Vec<Line<'static>> {
    use crate::model_registry::{format_tokens, host_of};
    let dim = Style::default().fg(MUTED);
    let text = Style::default().fg(Color::White);
    let mut lines = vec![Line::from(vec![
        Span::styled(format!("{} API at ", api_format_words(entry.provider)), dim),
        Span::styled(visible_text(host_of(&entry.api_base)), text),
        Span::styled(" · ", dim),
        if key_saved {
            Span::styled("key saved", Style::default().fg(OK_GREEN))
        } else {
            Span::styled("no key saved", dim)
        },
    ])];
    let mut facts: Vec<Span<'static>> = Vec::new();
    let mut fact = |label: &str, value: String| {
        if !facts.is_empty() {
            facts.push(Span::styled(" · ", dim));
        }
        facts.push(Span::styled(label.to_string(), dim));
        facts.push(Span::styled(value, text));
    };
    if let Some(ctx) = entry.context_window.filter(|c| *c > 0) {
        fact("Context ", format_tokens(ctx));
    }
    if entry.max_tokens > 0 {
        fact("replies up to ", format_tokens(entry.max_tokens));
    }
    if let Some(t) = entry.thinking_budget.filter(|t| *t > 0) {
        fact("thinking ", format_tokens(t));
    }
    if let Some(fast) = entry.fast_model.as_deref().filter(|f| !f.is_empty()) {
        fact("fast model ", visible_text(fast));
    }
    if !facts.is_empty() {
        lines.push(Line::from(facts));
    }
    let others: Vec<String> = entry
        .available_models
        .iter()
        .filter(|m| **m != entry.model && Some(m.as_str()) != entry.fast_model.as_deref())
        .map(|m| visible_text(m))
        .collect();
    if !others.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("Also offers ", dim),
            Span::styled(others.join(", "), text),
        ]));
    }
    lines
}

fn draw_settings(app: &AppState, area: Rect, buf: &mut Buffer) {
    use crate::app::{DisplayRow, GeneralRow, SettingsTab};
    let Some(settings) = &app.settings_overlay else {
        return;
    };
    let width = panel_width(area, 88);
    let dim = Style::default().fg(MUTED);
    let sel = selected_row_style();
    let mut body = vec![settings_tab_line(settings.active_tab), Line::from("")];

    match settings.active_tab {
        SettingsTab::Models => {
            let mut tail: Vec<Line<'static>> = Vec::new();
            if let Some(entry) = settings.selected_model() {
                tail.push(Line::from(""));
                tail.push(Line::from(Span::styled(
                    "─".repeat(width.saturating_sub(4) as usize),
                    Style::default().fg(FAINT),
                )));
                tail.extend(model_detail_lines(entry, settings.key_saved(&entry.name)));
            }
            if let Some(name) = &settings.confirm_delete {
                tail.push(Line::from(""));
                tail.push(Line::from(vec![
                    Span::styled(
                        format!("Delete {}? ", visible_text(name)),
                        Style::default().fg(ERR_RED).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("y to delete · any other key keeps it", dim),
                ]));
            } else if let Some(notice) = &settings.notice {
                tail.push(Line::from(""));
                tail.push(Line::from(Span::styled(visible_text(notice), dim)));
            }

            let rows = settings.display_rows();
            let model_w = settings
                .models
                .iter()
                .map(|m| str_cols(&visible_text(&m.model)))
                .max()
                .unwrap_or(0)
                .min(32);
            let mut list: Vec<Line<'static>> = Vec::new();
            let mut focus = 0;
            for row in &rows {
                match row {
                    DisplayRow::GroupHeader { name, .. } => {
                        if !list.is_empty() {
                            list.push(Line::from(""));
                        }
                        let name = if name.is_empty() { "Other" } else { name.as_str() };
                        list.push(Line::from(Span::styled(
                            visible_text(name),
                            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
                        )));
                    }
                    DisplayRow::ModelEntry(idx) => {
                        let entry = &settings.models[*idx];
                        let is_sel = *idx == settings.selected;
                        let in_use = entry.name == settings.active_model_name;
                        let model = visible_text(&entry.model);
                        let pad = " ".repeat(model_w.saturating_sub(str_cols(&model)));
                        let host = crate::model_registry::host_of(&entry.api_base);
                        let base = if is_sel { sel } else { Style::default() };
                        let mut spans = vec![
                            Span::styled(if is_sel { "› " } else { "  " }, base.fg(ACCENT)),
                            Span::styled(
                                if in_use { "● " } else { "  " },
                                base.fg(OK_GREEN),
                            ),
                            Span::styled(format!("{model}{pad}   "), base.fg(Color::White)),
                            Span::styled(
                                format!("{} · {}", visible_text(&entry.name), visible_text(host)),
                                if is_sel { base } else { dim },
                            ),
                        ];
                        if in_use {
                            spans.push(Span::styled("   in use", base.fg(OK_GREEN)));
                        }
                        if is_sel {
                            focus = list.len();
                        }
                        let line = Line::from(spans);
                        list.push(if is_sel { line.style(sel) } else { line });
                    }
                    DisplayRow::ExpandedModel { parent, model, is_active } => {
                        let entry = &settings.models[*parent];
                        let role = if *is_active {
                            "  main"
                        } else if entry.fast_model.as_deref() == Some(model.as_str()) {
                            "  fast"
                        } else {
                            ""
                        };
                        let sub_w = entry
                            .available_models
                            .iter()
                            .map(|m| str_cols(&visible_text(m)))
                            .max()
                            .unwrap_or(0);
                        let shown = visible_text(model);
                        let pad = " ".repeat(sub_w.saturating_sub(str_cols(&shown)));
                        list.push(Line::from(vec![
                            Span::raw("      "),
                            Span::styled(format!("{shown}{pad}"), dim),
                            Span::styled(role, Style::default().fg(FAINT)),
                        ]));
                    }
                }
            }
            if list.is_empty() {
                list.push(Line::from(Span::styled("No models saved yet · press a to add one", dim)));
            }
            let room = panel_body_rows(area).saturating_sub(body.len() + tail.len()).max(3);
            let total = list.len();
            body.extend(window_lines(list, focus, room));
            body.extend(tail);
            let mut hint = String::from(
                "enter use · space models · a add · e edit · d delete · tab general · esc close",
            );
            if total > room {
                hint.push_str(" · more above and below");
            }
            draw_panel(area, buf, "Settings", width, body, &hint);
        }
        SettingsTab::General => {
            for (i, row) in GeneralRow::ALL.iter().enumerate() {
                let is_sel = i == settings.general_selected;
                let (label, value, about) = match row {
                    GeneralRow::ThinkingLevel => (
                        "Thinking level",
                        crate::model_registry::thinking_level_label(settings.general_thinking_level)
                            .to_string(),
                        "How long the model may think before it answers · kept for next time",
                    ),
                    GeneralRow::PermissionMode => (
                        "Approvals",
                        format!(
                            "{} · {}",
                            crate::app::permission_mode_label(settings.general_permission_mode),
                            crate::app::permission_mode_description(settings.general_permission_mode)
                        ),
                        "What Rusty may do without asking · this session only",
                    ),
                };
                let base = if is_sel { sel } else { Style::default() };
                let line = Line::from(vec![
                    Span::styled(if is_sel { "› " } else { "  " }, base.fg(ACCENT)),
                    Span::styled(format!("{label:<18}"), base.fg(Color::White)),
                    Span::styled(value, if is_sel { base } else { Style::default().fg(OK_GREEN) }),
                ]);
                body.push(if is_sel { line.style(sel) } else { line });
                if is_sel {
                    body.push(Line::from(Span::styled(format!("    {about}"), dim)));
                }
            }
            draw_panel(
                area,
                buf,
                "Settings",
                width,
                body,
                "↑↓ choose · enter change · tab models · esc close",
            );
        }
    }
}

fn centered_rect(percent_x: u16, height: u16, area: Rect) -> Rect {
    let popup_height = height.min(area.height);
    let popup_width = (area.width * percent_x / 100).min(area.width);
    let x = (area.width - popup_width) / 2;
    let y = (area.height - popup_height) / 2;
    Rect::new(area.x + x, area.y + y, popup_width, popup_height)
}

/// The first list row to show so `focus` stays in view, moving the window
/// from `start` only as far as it must.
fn window_start(start: usize, focus: usize, rows: usize, total: usize) -> usize {
    if total <= rows || rows == 0 {
        return 0;
    }
    start
        .min(focus)
        .max((focus + 1).saturating_sub(rows))
        .min(total - rows)
}

/// `text` cut or padded to exactly `cols` columns.
fn fit_to_cols(text: &str, cols: usize) -> String {
    let shown = if str_cols(text) > cols {
        format!("{}…", truncate_to_width(text, cols.saturating_sub(1)))
    } else {
        text.to_string()
    };
    let pad = cols.saturating_sub(str_cols(&shown));
    format!("{shown}{}", " ".repeat(pad))
}

/// A file size in a few characters: "512 B", "4.2 KB", "1.3 MB".
fn size_words(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < KB * KB {
        format!("{:.1} KB", b / KB)
    } else if b < KB * KB * KB {
        format!("{:.1} MB", b / (KB * KB))
    } else {
        format!("{:.1} GB", b / (KB * KB * KB))
    }
}

/// Most rows a picker list takes, so it stays a popup on a tall screen.
const PICKER_ROWS: usize = 12;

fn draw_session_picker(app: &AppState, area: Rect, buf: &mut Buffer) {
    let Some(picker) = &app.session_picker else {
        return;
    };
    let width = panel_width(area, 96);
    let dim = Style::default().fg(MUTED);
    let sel = selected_row_style();
    if picker.sessions.is_empty() {
        let body = vec![Line::from(Span::styled("No saved sessions yet.", dim))];
        draw_panel(area, buf, "Resume a session", width, body, "esc close");
        return;
    }

    // Title, then when and which model in columns of their own.
    let cols = width.saturating_sub(4) as usize;
    let when_w = picker
        .sessions
        .iter()
        .map(|s| str_cols(&s.updated))
        .max()
        .unwrap_or(0);
    let model_w = picker
        .sessions
        .iter()
        .map(|s| str_cols(&visible_text(&s.model)))
        .max()
        .unwrap_or(0)
        .min(24);
    let title_w = cols.saturating_sub(2 + 3 + when_w + 3 + model_w).max(12);

    let rows = panel_body_rows(area)
        .saturating_sub(2)
        .clamp(3, PICKER_ROWS);
    let total = picker.sessions.len();
    let first = window_start(picker.scroll_offset, picker.selected, rows, total);
    let mut body = Vec::new();
    for (i, session) in picker.sessions.iter().enumerate().skip(first).take(rows) {
        let is_sel = i == picker.selected;
        let base = if is_sel { sel } else { Style::default() };
        let (title, title_style) = if session.preview.is_empty() {
            ("No messages yet", if is_sel { base } else { dim })
        } else {
            (session.preview.as_str(), base.fg(Color::White))
        };
        let line = Line::from(vec![
            Span::styled(if is_sel { "› " } else { "  " }, base.fg(ACCENT)),
            Span::styled(fit_to_cols(title, title_w), title_style),
            Span::styled(
                format!("   {}   ", fit_to_cols(&session.updated, when_w)),
                if is_sel { base } else { dim },
            ),
            Span::styled(
                fit_to_cols(&visible_text(&session.model), model_w),
                if is_sel { base } else { dim },
            ),
        ]);
        body.push(if is_sel { line.style(sel) } else { line });
    }
    if let Some(session) = picker.sessions.get(picker.selected) {
        let id: String = session.id.chars().take(8).collect();
        let count = match session.message_count {
            1 => "1 message".to_string(),
            n => format!("{n} messages"),
        };
        body.push(Line::from(""));
        body.push(Line::from(Span::styled(
            format!("{count} · id {}", visible_text(&id)),
            dim,
        )));
    }
    let mut hint = String::from("↑↓ choose · enter resume · esc close");
    if total > rows {
        hint.push_str(&format!(" · {} of {total}", picker.selected + 1));
    }
    draw_panel(area, buf, "Resume a session", width, body, &hint);
}

fn draw_file_picker(app: &AppState, area: Rect, buf: &mut Buffer) {
    let Some(picker) = &app.file_picker else {
        return;
    };
    let width = panel_width(area, 72);
    let dim = Style::default().fg(MUTED);
    let sel = selected_row_style();
    let cols = width.saturating_sub(4) as usize;

    let mut body = vec![if picker.query.is_empty() {
        Line::from(vec![
            Span::styled("@", Style::default().fg(ACCENT)),
            Span::styled("type to narrow the list", dim),
        ])
    } else {
        Line::from(vec![
            Span::styled("@", Style::default().fg(ACCENT)),
            Span::styled(
                visible_text(&picker.query),
                Style::default().fg(Color::White),
            ),
        ])
    }];
    body.push(Line::from(""));

    let total = picker.matches.len();
    let rows = panel_body_rows(area)
        .saturating_sub(2)
        .clamp(3, PICKER_ROWS);
    if total == 0 {
        let words = if picker.query.is_empty() {
            "No files here.".to_string()
        } else {
            format!("No files match {}.", visible_text(&picker.query))
        };
        body.push(Line::from(Span::styled(words, dim)));
    } else {
        let first = window_start(picker.scroll_offset, picker.selected, rows, total);
        let size_w = 9;
        let path_w = cols.saturating_sub(2 + 2 + size_w);
        for (i, entry) in picker.matches.iter().enumerate().skip(first).take(rows) {
            let is_sel = i == picker.selected;
            let base = if is_sel { sel } else { Style::default() };
            let mut path = visible_text(&entry.display);
            if entry.is_dir {
                path.push('/');
            }
            let size = match (entry.is_dir, entry.size) {
                (false, Some(bytes)) => size_words(bytes),
                _ => String::new(),
            };
            let path_style = if entry.is_dir {
                base.fg(ACCENT)
            } else {
                base.fg(Color::White)
            };
            let line = Line::from(vec![
                Span::styled(if is_sel { "› " } else { "  " }, base.fg(ACCENT)),
                Span::styled(fit_to_cols(&path, path_w), path_style),
                Span::styled(
                    format!("  {size:>size_w$}"),
                    if is_sel { base } else { dim },
                ),
            ]);
            body.push(if is_sel { line.style(sel) } else { line });
        }
    }
    let mut hint = String::from("↑↓ choose · enter add · esc close");
    if total > rows {
        hint.push_str(&format!(" · {} of {total}", picker.selected + 1));
    }
    draw_panel(area, buf, "Add a file", width, body, &hint);
}

/// A form value with a block cursor, scrolled so the cursor stays in
/// `width` columns. Invisible characters show as `·`, one cell each.
fn form_value_spans(text: &str, cursor: usize, width: usize) -> Vec<Span<'static>> {
    let white = Style::default().fg(Color::White);
    let cursor_style = Style::default().fg(Color::Black).bg(Color::White);
    let chars: Vec<char> =
        text.chars().map(|c| if is_hidden_char(c) { '·' } else { c }).collect();
    let at = text[..cursor.min(text.len())].chars().count();
    let width = width.max(2);
    // Start far enough in that the cursor cell fits.
    let mut start = 0;
    while start < at && chars[start..at].iter().map(|c| char_cols(*c)).sum::<usize>() + 1 > width {
        start += 1;
    }
    let budget = if at == chars.len() { width - 1 } else { width };
    let mut end = start;
    let mut used = 0;
    while end < chars.len() && used + char_cols(chars[end]) <= budget {
        used += char_cols(chars[end]);
        end += 1;
    }
    if at < chars.len() {
        end = end.max(at + 1);
    }
    let before: String = chars[start..at.min(end)].iter().collect();
    let mut spans = vec![Span::styled(before, white)];
    if at < end {
        spans.push(Span::styled(chars[at].to_string(), cursor_style));
        spans.push(Span::styled(chars[at + 1..end].iter().collect::<String>(), white));
    } else {
        spans.push(Span::styled(" ", cursor_style));
    }
    spans
}

/// Draw the model add/edit form over settings: the fields in three groups,
/// a line about the field being edited, and any problem with the entry.
fn draw_model_form(app: &AppState, area: Rect, buf: &mut Buffer) {
    use crate::app::{ModelFormField as F, ModelFormMode};
    let Some(form) = &app.model_form else {
        return;
    };
    let title = match &form.mode {
        ModelFormMode::Add => "Add a model".to_string(),
        ModelFormMode::Edit(name) => format!("Edit {}", visible_text(name)),
    };
    let width = panel_width(area, 80);
    let dim = Style::default().fg(MUTED);
    let faint = Style::default().fg(FAINT);
    const LABEL_W: usize = 16;
    let value_w = (width as usize).saturating_sub(4 + LABEL_W);
    let active = form.field();
    let sections: [(&str, &[F]); 3] = [
        ("Connection", &[F::Name, F::Provider, F::ApiBase, F::ApiKey]),
        ("Models", &[F::ModelId, F::FastModel, F::OtherModels]),
        ("Limits", &[F::ContextWindow, F::MaxTokens, F::ThinkingBudget, F::Temperature]),
    ];
    let mut body: Vec<Line<'static>> = Vec::new();
    let mut focus = 0;
    for (k, (section, fields)) in sections.iter().enumerate() {
        if k > 0 {
            body.push(Line::from(""));
        }
        body.push(Line::from(Span::styled(
            section.to_string(),
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        )));
        for &field in fields.iter() {
            let is_active = field == active;
            let i = field.index();
            let text = &form.field_buffers[i];
            let mut spans = vec![
                Span::styled(if is_active { "› " } else { "  " }, Style::default().fg(ACCENT)),
                Span::styled(
                    format!("{:<w$}", field.label(), w = LABEL_W - 2),
                    if is_active {
                        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
                    } else {
                        dim
                    },
                ),
            ];
            match field {
                F::Provider => {
                    let words = api_format_words(rusty_core::ProviderType::from_display(text));
                    if is_active {
                        spans.push(Span::styled("‹ ", Style::default().fg(ACCENT)));
                        spans.push(Span::styled(words, Style::default().fg(Color::White)));
                        spans.push(Span::styled(" ›", Style::default().fg(ACCENT)));
                    } else {
                        spans.push(Span::styled(words, Style::default().fg(Color::White)));
                    }
                }
                // The key is never shown, nor how long it is.
                F::ApiKey => {
                    if !text.is_empty() {
                        spans.push(Span::styled("••••••••", Style::default().fg(Color::White)));
                        spans.push(Span::styled("  new key · ctrl+u clears", faint));
                    } else {
                        if is_active {
                            spans.push(Span::styled(" ", Style::default().bg(Color::White)));
                            spans.push(Span::raw(" "));
                        }
                        spans.push(if form.key_saved {
                            Span::styled("saved · type to replace", Style::default().fg(OK_GREEN))
                        } else {
                            Span::styled("not set", faint)
                        });
                    }
                }
                _ if is_active => {
                    spans.extend(form_value_spans(text, form.field_cursors[i], value_w));
                }
                _ if text.trim().is_empty() => spans.push(Span::styled("—", faint)),
                _ => spans.push(Span::styled(visible_text(text), Style::default().fg(Color::White))),
            }
            if is_active {
                focus = body.len();
            }
            body.push(Line::from(spans));
        }
    }
    let mut tail = vec![
        Line::from(""),
        Line::from(Span::styled(active.help().to_string(), dim)),
    ];
    if let Some(err) = &form.error {
        tail.push(Line::from(Span::styled(
            visible_text(err),
            Style::default().fg(ERR_RED).add_modifier(Modifier::BOLD),
        )));
    }
    let room = panel_body_rows(area).saturating_sub(tail.len()).max(1);
    let mut lines = window_lines(body, focus, room);
    lines.extend(tail);
    draw_panel(
        area,
        buf,
        &title,
        width,
        lines,
        "↑↓ or tab move · enter save · ctrl+u clear field · esc back to settings",
    );
}

const PROMPT_ACCENT: Color = Color::Rgb(224, 112, 58);

/// Show `path` relative to the home directory as `~/...` when it is inside it.
fn tilde_path(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && path.starts_with(&home) => {
            format!("~{}", &path[home.len()..])
        }
        _ => path.to_string(),
    }
}


/// Terminal columns one character takes: 2 for wide (CJK, most emoji),
/// 0 for combining marks, 1 otherwise.
fn char_cols(c: char) -> usize {
    unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)
}

/// Columns a string takes in the terminal.
fn str_cols(s: &str) -> usize {
    s.chars().map(char_cols).sum()
}

/// Split `chars` into runs of at most `width` columns, as index ranges. A
/// wide character is never split across runs; one wider than `width` gets a
/// run of its own. Always returns at least one (possibly empty) run.
fn col_runs(chars: &[char], width: usize) -> Vec<(usize, usize)> {
    let width = width.max(1);
    let mut runs = Vec::new();
    let (mut start, mut cols) = (0, 0);
    for (i, &c) in chars.iter().enumerate() {
        let w = char_cols(c);
        if cols + w > width && i > start {
            runs.push((start, i));
            start = i;
            cols = 0;
        }
        cols += w;
    }
    if start < chars.len() || runs.is_empty() {
        runs.push((start, chars.len()));
    }
    runs
}

/// Split into pieces of at most `width` columns, keeping every character
/// (no trimming or word wrapping), so the preview shows text exactly.
fn chunk_chars(text: &str, width: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    col_runs(&chars, width).into_iter().map(|(a, b)| chars[a..b].iter().collect()).collect()
}

/// The permission prompt's lines: a header, the full preview (never cut:
/// it scrolls when it doesn't fit), and the choices.
pub(crate) struct PermissionPanel {
    pub head: Vec<Line<'static>>,
    pub body: Vec<Line<'static>>,
    pub foot: Vec<Line<'static>>,
}

impl PermissionPanel {
    fn len(&self) -> usize {
        self.head.len() + self.body.len() + self.foot.len()
    }
}

fn preview_rows(body: &mut Vec<Line<'static>>, rows: Vec<(char, String)>, width: u16) {
    let add = Style::default().fg(Color::Rgb(182, 227, 182)).bg(Color::Rgb(24, 58, 34));
    let del = Style::default().fg(Color::Rgb(240, 180, 180)).bg(Color::Rgb(61, 28, 28));
    let ctx = Style::default().fg(Color::Gray);
    let inner = (width as usize).saturating_sub(8);
    for (sign, text) in rows {
        let style = match sign {
            '+' => add,
            '-' => del,
            _ => ctx,
        };
        for (k, chunk) in chunk_chars(&visible_text(&text), inner).into_iter().enumerate() {
            let mark = if k == 0 { sign } else { ' ' };
            body.push(Line::from(vec![
                Span::raw("    "),
                Span::styled(format!("{mark} {chunk}"), style),
            ]));
        }
    }
}

/// Build the permission prompt: what Rusty wants to do, the complete change
/// or command, and the numbered choices.
pub(crate) fn permission_panel(
    prompt: &crate::app::PermissionPromptState,
    width: u16,
    working_dir: Option<&str>,
) -> PermissionPanel {
    use rusty_core::permissions::{
        build_tool_description, classify_bash_command, prompt_title_parts, BashClassification,
    };

    let req = &prompt.request;
    let input: serde_json::Value =
        serde_json::from_str(&req.raw_input).unwrap_or(serde_json::Value::Null);
    let s = |k: &str| input[k].as_str().unwrap_or("").to_string();
    let bold = Style::default().fg(Color::White).add_modifier(Modifier::BOLD);
    let accent = Style::default().fg(PROMPT_ACCENT).add_modifier(Modifier::BOLD);
    let dim = Style::default().fg(Color::DarkGray);
    let mut head: Vec<Line<'static>> = Vec::new();
    let mut body: Vec<Line<'static>> = Vec::new();

    // Title from the shared source in core, so a host shows the same words.
    head.push(match prompt_title_parts(&req.tool_name, &req.raw_input) {
        (lead, Some(subject)) => Line::from(vec![
            Span::styled(format!(" {lead} "), bold),
            Span::styled(subject, accent),
        ]),
        (lead, None) => Line::from(Span::styled(format!(" {lead}"), bold)),
    });

    match req.tool_name.as_str() {
        "file_edit" => {
            let mut rows: Vec<(char, String)> =
                s("old_string").lines().map(|l| ('-', l.to_string())).collect();
            rows.extend(s("new_string").lines().map(|l| ('+', l.to_string())));
            preview_rows(&mut body, rows, width);
        }
        "file_write" => {
            head.push(Line::from(Span::styled(
                "    creates the file, or replaces it if it exists",
                dim,
            )));
            preview_rows(&mut body, s("content").lines().map(|l| ('+', l.to_string())).collect(), width);
        }
        "apply_patch" => {
            let rows = s("patch")
                .lines()
                .map(|l| match l.chars().next() {
                    Some('+') => ('+', l[1..].to_string()),
                    Some('-') => ('-', l[1..].to_string()),
                    _ => (' ', l.to_string()),
                })
                .collect();
            preview_rows(&mut body, rows, width);
        }
        "bash" => {
            let cmd = s("command");
            let shade = Style::default().fg(Color::White).bg(Color::Rgb(30, 30, 30));
            let inner = (width as usize).saturating_sub(8);
            for l in cmd.split('\n') {
                for chunk in chunk_chars(&visible_text(l), inner) {
                    body.push(Line::from(vec![
                        Span::raw("    "),
                        Span::styled(format!(" {chunk} "), shade),
                    ]));
                }
            }
            let mut facts = Vec::new();
            if let Some(wd) = working_dir {
                facts.push(format!("in {}", tilde_path(wd)));
            }
            match classify_bash_command(&cmd) {
                BashClassification::Write => facts.push("can change files".to_string()),
                BashClassification::Execute => facts.push("runs programs".to_string()),
                BashClassification::ReadOnly => {}
            }
            if !facts.is_empty() {
                body.push(Line::from(Span::styled(format!("    {}", facts.join(" · ")), dim)));
            }
        }
        other => {
            for chunk in chunk_chars(
                &visible_text(&build_tool_description(other, &req.raw_input)),
                (width as usize).saturating_sub(6),
            ) {
                body.push(Line::from(Span::styled(
                    format!("    {chunk}"),
                    Style::default().fg(Color::Gray),
                )));
            }
        }
    }
    head.push(Line::from(""));

    let mut foot: Vec<Line<'static>> = vec![Line::from("")];
    let selected = Style::default()
        .fg(Color::Rgb(255, 211, 184))
        .bg(Color::Rgb(58, 36, 24))
        .add_modifier(Modifier::BOLD);
    for (i, (_, label)) in prompt.options.iter().enumerate() {
        let text = format!("{}{}  {}", if i == prompt.selected { " › " } else { "   " }, i + 1, label);
        if i == prompt.selected {
            let pad = (width as usize).saturating_sub(str_cols(&text));
            foot.push(Line::from(Span::styled(format!("{text}{}", " ".repeat(pad)), selected)));
        } else {
            foot.push(Line::from(Span::raw(text)));
        }
    }
    if let Some(text) = &prompt.feedback {
        feedback_field(&mut foot, text, prompt.feedback_cursor, width);
        foot.push(Line::from(""));
        foot.push(Line::from(Span::styled(
            " enter send · empty enter just says no · esc back to the choices",
            dim,
        )));
        return PermissionPanel { head, body, foot };
    }
    foot.push(Line::from(""));
    let mut hint =
        format!(" ↑↓ choose · enter confirm · 1–{} · n or esc no", prompt.options.len());
    if req.tool_name == "bash" && !prompt.can_remember() {
        hint.push_str(" · commands with ; | && $( ) or redirects always ask");
    }
    foot.push(Line::from(Span::styled(hint, dim)));
    PermissionPanel { head, body, foot }
}

/// The "what to do instead" field under the choices: an accent `›`, the
/// text wrapped to the panel, and a block cursor. Empty, it shows a hint.
fn feedback_field(foot: &mut Vec<Line<'static>>, text: &str, cursor: usize, width: u16) {
    const INDENT: &str = "      ";
    let accent = Style::default().fg(PROMPT_ACCENT).add_modifier(Modifier::BOLD);
    let cursor_style = Style::default().fg(Color::Black).bg(Color::White);
    let inner = (width as usize).saturating_sub(INDENT.len() + 3).max(1);
    if text.is_empty() {
        foot.push(Line::from(vec![
            Span::raw(INDENT),
            Span::styled("› ", accent),
            Span::styled(" ", cursor_style),
            Span::styled(
                "what should Rusty do instead?",
                Style::default().fg(Color::DarkGray),
            ),
        ]));
        return;
    }
    // Invisible characters show as `·`, one cell each, so the cursor stays put.
    let cursor_char = text[..cursor.min(text.len())].chars().count();
    let chars: Vec<char> =
        text.chars().map(|c| if is_hidden_char(c) { '·' } else { c }).collect();
    for (k, (start, end)) in col_runs(&chars, inner).into_iter().enumerate() {
        let mut spans = vec![
            Span::raw(INDENT),
            if k == 0 { Span::styled("› ", accent) } else { Span::raw("  ") },
        ];
        let line: String = chars[start..end].iter().collect();
        if (start..end).contains(&cursor_char) {
            let at = cursor_char - start;
            let before: String = chars[start..start + at].iter().collect();
            let under: String = chars[start + at].to_string();
            let after: String = chars[start + at + 1..end].iter().collect();
            spans.push(Span::styled(before, Style::default().fg(Color::White)));
            spans.push(Span::styled(under, cursor_style));
            spans.push(Span::styled(after, Style::default().fg(Color::White)));
        } else {
            spans.push(Span::styled(line, Style::default().fg(Color::White)));
            if cursor_char == chars.len() && end == chars.len() {
                spans.push(Span::styled(" ", cursor_style));
            }
        }
        foot.push(Line::from(spans));
    }
}

/// Draw the permission prompt in the input's place: an accent rule on top,
/// the header, the preview, then the choices. A preview taller than the space
/// scrolls (PgUp/PgDn) with a line saying which part is shown; it is never cut.
fn draw_permission_panel(
    prompt: &crate::app::PermissionPromptState,
    panel: PermissionPanel,
    area: Rect,
    buf: &mut Buffer,
) {
    if prompt.first_drawn.get().is_none() {
        prompt.first_drawn.set(Some(std::time::Instant::now()));
    }
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(PROMPT_ACCENT));
    let inner = block.inner(area);
    block.render(area, buf);

    let rows = inner.height as usize;
    let room = rows.saturating_sub(panel.head.len() + panel.foot.len());
    let mut lines = panel.head;
    if panel.body.len() <= room {
        prompt.preview_max_scroll.set(0);
        lines.extend(panel.body);
    } else {
        let visible = room.saturating_sub(1).max(1);
        let max_scroll = panel.body.len().saturating_sub(visible);
        prompt.preview_max_scroll.set(max_scroll);
        let start = prompt.preview_scroll.min(max_scroll);
        let end = (start + visible).min(panel.body.len());
        lines.extend(panel.body[start..end].iter().cloned());
        lines.push(Line::from(Span::styled(
            format!(
                "    lines {}–{} of {} · PgUp/PgDn to see the rest",
                start + 1,
                end,
                panel.body.len()
            ),
            Style::default().fg(PROMPT_ACCENT),
        )));
    }
    lines.extend(panel.foot);
    Widget::render(&Paragraph::new(lines), inner, buf);
}

/// Draw the question prompt as a centered popup overlay with text input.
fn draw_question_prompt(app: &AppState, area: Rect, buf: &mut Buffer) {
    let prompt = match &app.question_prompt {
        Some(p) => p,
        None => return,
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Span::styled(
            " Question ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));

    let inner = block.inner(area);
    block.render(area, buf);

    // Split inner into question text area and input area
    let question_lines: Vec<&str> = prompt.prompt.lines().collect();
    let question_height = (question_lines.len() as u16 + 2).min(inner.height.saturating_sub(3));

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(question_height),
            Constraint::Length(1), // separator
            Constraint::Min(1),   // input area
        ])
        .split(inner);

    // Render question text
    let mut q_lines = Vec::new();
    for line in &question_lines {
        q_lines.push(Line::from(Span::styled(
            line.to_string(),
            Style::default().fg(Color::White),
        )));
    }
    let q_para = Paragraph::new(q_lines);
    Widget::render(&q_para, chunks[0], buf);

    // Separator
    let sep = Line::from(Span::styled(
        "─".repeat(inner.width as usize),
        Style::default().fg(Color::DarkGray),
    ));
    let sep_para = Paragraph::new(sep);
    Widget::render(&sep_para, chunks[1], buf);

    // Input area with cursor
    let input_text = format!("> {}▌", app.input);
    let input_para = Paragraph::new(Line::from(Span::styled(
        input_text,
        Style::default().fg(Color::Green),
    )));
    Widget::render(&input_para, chunks[2], buf);

    // Footer hint
    if chunks[2].height > 0 {
        let footer_area = Rect {
            x: chunks[2].x,
            y: chunks[2].y + chunks[2].height.saturating_sub(1),
            width: chunks[2].width,
            height: 1,
        };
        let footer = Line::from(vec![
            Span::styled("[Enter]", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)),
            Span::styled(" Submit  ", Style::default().fg(Color::Gray)),
            Span::styled("[Esc]", Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)),
            Span::styled(" Cancel", Style::default().fg(Color::Gray)),
        ]);
        let footer_para = Paragraph::new(footer);
        Widget::render(&footer_para, footer_area, buf);
    }
}

/// How many commands the slash menu shows at once.
const SLASH_MENU_ROWS: u16 = 8;

/// The slash menu: one command per row with its description, the
/// highlighted one marked, and a hint line under them.
fn draw_slash_menu(ac: &AutocompleteState, area: Rect, buf: &mut Buffer) {
    if area.height == 0 || ac.matches.is_empty() {
        return;
    }
    let rows = area.height.saturating_sub(1) as usize;
    let selected = ac.selected.min(ac.matches.len().saturating_sub(1));
    // Keep the highlighted command in view.
    let first = (selected + 1).saturating_sub(rows.max(1));
    let name_w = ac.matches.iter().map(|(n, _)| str_cols(n)).max().unwrap_or(0) + 4;
    let width = area.width as usize;
    let sel_style = Style::default()
        .fg(Color::Rgb(255, 211, 184))
        .bg(Color::Rgb(58, 36, 24))
        .add_modifier(Modifier::BOLD);
    for (i, (name, desc)) in ac.matches.iter().enumerate().skip(first).take(rows) {
        let y = area.y + (i - first) as u16;
        let is_sel = i == selected;
        let (marker, name_style, desc_style) = if is_sel {
            ("› ", sel_style.fg(ACCENT), sel_style)
        } else {
            ("  ", Style::default().fg(Color::White), Style::default().fg(MUTED))
        };
        let mut spans = vec![
            Span::raw("  "),
            Span::styled(marker, name_style),
            Span::styled(
                format!("{name}{}", " ".repeat(name_w.saturating_sub(str_cols(name)))),
                if is_sel { sel_style } else { name_style },
            ),
            Span::styled(desc.clone(), desc_style),
        ];
        spans = fit_spans(spans, width);
        if is_sel {
            let used: usize = spans.iter().map(|s| unicode_display_width(&s.content)).sum();
            if used < width {
                spans.push(Span::styled(" ".repeat(width - used), sel_style));
            }
        }
        buf.set_line(area.x, y, &Line::from(spans), area.width);
    }
    let more = ac.matches.len().saturating_sub(rows);
    let mut hint = String::from("  ↑↓ choose · tab or enter to pick · esc to close");
    if more > 0 {
        hint.push_str(&format!(" · {} of {} shown", rows, ac.matches.len()));
    }
    buf.set_line(
        area.x,
        area.y + area.height.saturating_sub(1),
        &Line::from(fit_spans(vec![Span::styled(hint, Style::default().fg(MUTED))], width)),
        area.width,
    );
}

/// Colour a task line rendered by `TaskRegistry::render_for_tool_output`
/// (e.g. `T1 (in_progress): summary`).
fn todo_line_style(line: &str) -> Style {
    if line.contains("(done)") {
        Style::default().fg(Color::Green)
    } else if line.contains("(in_progress)") {
        Style::default().fg(Color::Yellow)
    } else if line.contains("(open)") || line.contains("(blocked)") {
        Style::default().fg(Color::White)
    } else {
        Style::default().fg(Color::DarkGray)
    }
}

#[cfg(test)]
mod permission_panel_tests {
    use super::*;
    use crate::app::PermissionPromptState;
    use rusty_core::permissions::{PermissionLevel, PermissionRequest};

    fn prompt(tool: &str, args: serde_json::Value) -> PermissionPromptState {
        let (tx, _rx) = tokio::sync::oneshot::channel();
        PermissionPromptState::new(
            PermissionRequest {
                id: 0,
                tool_name: tool.to_string(),
                description: String::new(),
                raw_input: args.to_string(),
                is_read_only: false,
                required_level: PermissionLevel::Write,
            },
            tx,
        )
    }

    fn text(lines: &[Line<'static>]) -> String {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn prompt_titles_are_unchanged() {
        let cases = [
            ("bash", serde_json::json!({ "command": "cargo test" }), " Rusty wants to run a command"),
            ("file_edit", serde_json::json!({ "path": "src/a.rs", "old_string": "a", "new_string": "b" }), " Rusty wants to edit src/a.rs"),
            ("file_write", serde_json::json!({ "path": "b.txt", "content": "x" }), " Rusty wants to write b.txt"),
            ("apply_patch", serde_json::json!({ "patch": "" }), " Rusty wants to apply a patch"),
            ("web_fetch", serde_json::json!({ "url": "https://example.com" }), " Rusty wants to use web_fetch"),
        ];
        for (tool, args, want) in cases {
            let p = prompt(tool, args);
            let head = text(&permission_panel(&p, 80, None).head);
            assert_eq!(head.lines().next().unwrap_or(""), want, "{tool}");
        }
    }

    #[test]
    fn no_option_offers_to_say_what_to_do_instead() {
        let p = prompt("bash", serde_json::json!({ "command": "cargo test" }));
        let foot = text(&permission_panel(&p, 80, None).foot);
        assert!(foot.contains("4  No, tell Rusty what to do instead"), "{foot}");
        assert!(foot.contains("n or esc no"), "{foot}");
    }

    #[test]
    fn feedback_field_shows_a_hint_then_the_text_wrapped() {
        let mut p = prompt("bash", serde_json::json!({ "command": "cargo test" }));
        p.selected = 3;
        p.feedback = Some(String::new());
        let foot = text(&permission_panel(&p, 80, None).foot);
        assert!(foot.contains("› " ) && foot.contains("what should Rusty do instead?"), "{foot}");
        assert!(foot.contains("enter send · empty enter just says no · esc back to the choices"), "{foot}");

        let long = "run only the parser tests, then stop and show me the failures ".repeat(2);
        p.feedback = Some(long.clone());
        p.feedback_cursor = long.len();
        let panel = permission_panel(&p, 40, None);
        let field: Vec<String> = panel
            .foot
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
            .filter(|l| l.starts_with("      "))
            .collect();
        assert!(field.len() > 2, "{field:#?}");
        assert!(field.iter().all(|l| l.chars().count() <= 40), "{field:#?}");
        let joined: String = field.iter().map(|l| l.chars().skip(8).collect::<String>().trim_end().to_string()).collect::<Vec<_>>().join("");
        assert!(joined.replace(' ', "").contains(&long.replace(' ', "")), "{joined}");
        // No choices hint while typing.
        assert!(!text(&panel.foot).contains("↑↓ choose"));
    }

    #[test]
    fn feedback_cursor_sits_on_its_character() {
        let mut p = prompt("bash", serde_json::json!({ "command": "cargo test" }));
        p.feedback = Some("añb\u{202e}".to_string());
        p.feedback_cursor = 1; // before ñ
        let foot = permission_panel(&p, 80, None).foot;
        let line = foot.iter().find(|l| l.spans.iter().any(|s| s.content == "ñ")).expect("cursor span");
        let cursor = line.spans.iter().find(|s| s.style.bg == Some(Color::White)).unwrap();
        assert_eq!(cursor.content, "ñ");
        // The bidi override shows as a visible dot, never raw.
        let all = text(&foot);
        assert!(all.contains("b·") && !all.contains('\u{202e}'), "{all}");
    }

    #[test]
    fn wide_characters_wrap_by_columns() {
        // Each CJK character takes two columns: six columns hold three.
        assert_eq!(chunk_chars("日本語テキスト", 6), vec!["日本語", "テキス", "ト"]);
        // A wide character is never split, even at an odd width.
        assert_eq!(chunk_chars("a日本", 2), vec!["a", "日", "本"]);
        // Combining marks stay with their letter and take no column.
        assert_eq!(chunk_chars("e\u{301}e\u{301}", 1), vec!["e\u{301}", "e\u{301}"]);
        assert_eq!(chunk_chars("日", 1), vec!["日"]);
    }

    #[test]
    fn cjk_command_preview_fits_the_panel() {
        let cmd = format!("echo {}", "中文参数".repeat(30));
        let p = prompt("bash", serde_json::json!({ "command": cmd }));
        let panel = permission_panel(&p, 60, None);
        for l in &panel.body {
            let t: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
            assert!(str_cols(&t) <= 60, "{} cols: {t}", str_cols(&t));
        }
        assert!(text(&panel.body).replace(['\n', ' '], "").contains(&cmd.replace(' ', "")));
    }

    #[test]
    fn cjk_feedback_wraps_by_columns() {
        let mut p = prompt("bash", serde_json::json!({ "command": "cargo fmt" }));
        let typed = "先不要格式化代码我稍后自己运行".repeat(3);
        p.feedback = Some(typed.clone());
        p.feedback_cursor = typed.len();
        let foot = permission_panel(&p, 40, None).foot;
        let field: Vec<String> = foot
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
            .filter(|l| l.starts_with("      "))
            .collect();
        assert!(field.len() > 2, "{field:#?}");
        assert!(field.iter().all(|l| str_cols(l) <= 40), "{field:#?}");
    }

    #[test]
    fn chunking_keeps_every_character() {
        let s = "a  b   c    d";
        assert_eq!(chunk_chars(s, 4).concat(), s);
        assert_eq!(chunk_chars("", 4), vec![String::new()]);
    }

    #[test]
    fn long_command_is_shown_in_full() {
        let cmd: String = (0..60).map(|i| format!("echo line{i}  x\n")).collect();
        let p = prompt("bash", serde_json::json!({ "command": cmd }));
        let panel = permission_panel(&p, 80, None);
        let body = text(&panel.body);
        for i in 0..60 {
            assert!(body.contains(&format!("echo line{i}  x")), "line {i} missing");
        }
        assert!(!body.contains("more lines"));
    }

    #[test]
    fn escape_sequences_in_a_command_are_shown_not_run() {
        let p = prompt("bash", serde_json::json!({ "command": "echo \u{1b}]0;hi\u{7} ok" }));
        let body = text(&permission_panel(&p, 80, None).body);
        assert!(body.contains("echo \\u{1b}]0;hi\\u{7} ok"));
        assert!(!body.contains('\u{1b}'));
    }

    #[test]
    fn tall_preview_scrolls_and_says_so() {
        let cmd: String = (0..60).map(|i| format!("echo {i}\n")).collect();
        let mut p = prompt("bash", serde_json::json!({ "command": cmd }));
        p.preview_scroll = 1000;
        let panel = permission_panel(&p, 80, None);
        let area = Rect::new(0, 0, 80, 20);
        let mut buf = Buffer::empty(area);
        draw_permission_panel(&p, panel, area, &mut buf);
        let max = p.preview_max_scroll.get();
        assert!(max > 0);
        let screen: String = (0..area.height)
            .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("PgUp/PgDn to see the rest"));
        assert!(screen.contains("echo 59"), "clamped scroll shows the last line");
        assert!(screen.contains("1  Yes"), "choices stay visible");
    }
}

#[cfg(test)]
#[cfg(test)]
mod start_screen_tests {
    use super::*;

    fn app() -> AppState {
        let mut app = AppState::default();
        app.working_dir = Some("/work/proj".to_string());
        app.git_branch = Some("main".to_string());
        app.status.model = "mock-coder".to_string();
        app.status.context_window = 200_000;
        app
    }

    fn text(lines: &[Line<'static>]) -> String {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn width_of(line: &Line<'static>) -> usize {
        line.spans.iter().map(|s| unicode_display_width(&s.content)).sum()
    }

    fn status_text(app: &AppState, width: u16) -> String {
        let area = Rect::new(0, 0, width, 1);
        let mut buf = Buffer::empty(area);
        draw_status(app, area, &mut buf);
        (0..width).map(|x| buf[(x, 0)].symbol().to_string()).collect()
    }

    #[test]
    fn start_screen_shows_where_you_are_and_how_to_start() {
        let lines = start_screen_lines(&app(), 120);
        let screen = text(&lines);
        assert!(screen.contains(&format!("Rusty  v{}", env!("CARGO_PKG_VERSION"))));
        assert!(screen.contains("A coding agent that asks before it acts."));
        assert!(screen.contains("/work/proj · main · mock-coder"));
        assert!(screen.contains("Ask before changes · shift+tab to change"));
        assert!(screen.contains("› explain this codebase"));
        assert!(screen.contains("shift+tab ask first / accept edits / plan"));
        assert!(screen.contains("ctrl+c    quit (twice)"));
        assert!(screen.contains("╰─────────────────╯"), "whole mascot shown");
        // Facts sit beside the mascot on a wide screen.
        assert!(screen.contains("╮ │   Rusty"));
    }

    #[test]
    fn start_screen_follows_the_mode() {
        let mut a = app();
        a.permission_mode = rusty_core::PermissionMode::AcceptEdits;
        assert!(text(&start_screen_lines(&a, 120)).contains("Accept edits · shift+tab"));
        a.plan_mode = true;
        assert!(text(&start_screen_lines(&a, 120)).contains("Plan only · shift+tab"));
    }

    #[test]
    fn start_screen_fits_narrow_terminals() {
        let mut a = app();
        a.working_dir = Some(format!("/work/{}", "deep/".repeat(20)));
        for width in [30usize, 50, 60, 80, 120] {
            let lines = start_screen_lines(&a, width);
            for l in &lines {
                assert!(width_of(l) <= width, "{width}: {:?}", l.to_string());
            }
        }
        // Narrow: facts go under the mascot instead of beside it.
        let screen = text(&start_screen_lines(&app(), 40));
        assert!(!screen.contains("╮ │   Rusty"));
        assert!(screen.contains("  Rusty  v"));
    }

    #[test]
    fn start_screen_hides_once_typing_starts() {
        let mut a = app();
        let area = Rect::new(0, 0, 100, 30);
        let mut buf = Buffer::empty(area);
        draw_chat(&mut a, area, &mut buf);
        let shown: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(shown.contains("A coding agent that asks before it acts."));

        a.input = "h".to_string();
        let mut buf = Buffer::empty(area);
        draw_chat(&mut a, area, &mut buf);
        let shown: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(!shown.contains("A coding agent that asks before it acts."));
    }

    #[test]
    fn status_line_shows_folder_branch_model_mode_and_context() {
        let mut a = app();
        a.status.current_context_tokens = 50_000;
        let s = status_text(&a, 100);
        assert!(s.starts_with(" /work/proj · main "), "{s:?}");
        assert!(s.trim_end().ends_with("mock-coder · Ask before changes (shift+tab) · 25% context"), "{s:?}");

        // While it works, the working line above the input says so instead.
        a.is_streaming = true;
        assert!(!status_text(&a, 100).contains("working"));
    }

    #[test]
    fn status_line_trims_a_long_folder_from_the_front() {
        let mut a = app();
        a.working_dir = Some(format!("/work/{}end", "deep/".repeat(30)));
        let s = status_text(&a, 90);
        assert!(s.starts_with(" …"), "{s:?}");
        assert!(s.contains("deep/end · main"), "{s:?}");
        assert!(s.contains("25% context") || s.contains("0% context"));
        // Too narrow for the left side at all: the right side still shows.
        let s = status_text(&a, 50);
        assert!(s.contains("Ask before changes"), "{s:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_draft_wraps_at_newlines_and_the_edge() {
        let rows = |text: &str, cursor: usize, width: usize| {
            let (lines, at) = input_layout(text, cursor, width, Style::default());
            let shown: Vec<String> = lines
                .iter()
                .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
                .collect();
            (shown, at)
        };
        assert_eq!(rows("abc", 3, 10), (vec!["abc ".to_string()], 0));
        assert_eq!(
            rows("ab\ncd", 6, 10),
            (vec!["ab".to_string(), "cd ".to_string()], 1)
        );
        assert_eq!(
            rows("ab\ncd", 2, 10),
            (vec!["ab ".to_string(), "cd".to_string()], 0)
        );
        assert_eq!(
            rows("abcdefgh", 8, 4),
            (
                vec!["abcd".to_string(), "efgh".to_string(), " ".to_string()],
                2
            )
        );
        // A newline right at the edge doesn't leave an empty row.
        assert_eq!(
            rows("abcd\nef", 0, 4).0,
            vec!["abcd".to_string(), "ef".to_string()]
        );
        assert_eq!(
            rows("日本語", 0, 4).0,
            vec!["日本".to_string(), "語".to_string()]
        );
        // Long lines break after a space, not inside a word.
        assert_eq!(
            rows("add a test for every error", 0, 12).0,
            vec![
                "add a test ".to_string(),
                "for every ".to_string(),
                "error".to_string()
            ]
        );
        // The cursor is found after a soft break too.
        assert_eq!(rows("add a test for", 11, 12).1, 1);
    }

    #[test]
    fn picker_window_moves_only_as_far_as_it_must() {
        // Short lists never scroll.
        assert_eq!(window_start(4, 2, 10, 5), 0);
        // Moving down past the bottom shifts by one.
        assert_eq!(window_start(0, 12, 12, 30), 1);
        // Moving back up inside the window keeps it where it was.
        assert_eq!(window_start(5, 8, 12, 30), 5);
        // Moving above the window brings the top to the cursor.
        assert_eq!(window_start(5, 3, 12, 30), 3);
        // Never past the end.
        assert_eq!(window_start(25, 29, 12, 30), 18);
    }

    #[test]
    fn picker_cells_fit_their_columns() {
        assert_eq!(fit_to_cols("abc", 5), "abc  ");
        assert_eq!(fit_to_cols("abcdefgh", 5), "abcd…");
        assert_eq!(str_cols(&fit_to_cols("日本語のファイル", 7)), 7);
        assert_eq!(size_words(512), "512 B");
        assert_eq!(size_words(4300), "4.2 KB");
        assert_eq!(size_words(1_400_000), "1.3 MB");
    }
    use ratatui::style::{Color, Style};

    const WIDTH: usize = 60;

    fn render_whole(content: &str, use_tools: bool, tool_blocks: &[ToolBlock]) -> Vec<Line<'static>> {
        render_whole_above(content, use_tools, tool_blocks, false)
    }

    fn render_whole_above(
        content: &str,
        use_tools: bool,
        tool_blocks: &[ToolBlock],
        has_content_above: bool,
    ) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        render_content_segment(
            content,
            use_tools,
            tool_blocks,
            true,
            has_content_above,
            &mut lines,
            WIDTH,
        );
        lines
    }

    fn render_split(
        content: &str,
        split: usize,
        use_tools: bool,
        tool_blocks: &[ToolBlock],
    ) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        let mut first = Vec::new();
        render_content_segment(
            &content[..split],
            use_tools,
            tool_blocks,
            true,
            false,
            &mut first,
            WIDTH,
        );
        lines.extend(first);
        render_content_segment(
            &content[split..],
            use_tools,
            tool_blocks,
            lines.is_empty(),
            !lines.is_empty(),
            &mut lines,
            WIDTH,
        );
        lines
    }

    fn line_boundary_offsets(text: &str) -> Vec<usize> {
        text.char_indices()
            .filter(|(_, c)| *c == '\n')
            .map(|(i, _)| i + 1)
            .collect()
    }

    /// Line-boundary offsets that are clean render boundaries for the
    /// prefix ending there (segment rendering is only defined there).
    fn clean_split_offsets(text: &str, use_tools: bool) -> Vec<usize> {
        line_boundary_offsets(text)
            .into_iter()
            .filter(|&split| streaming_clean_end(&text[..split], use_tools) == split)
            .collect()
    }

    #[test]
    fn segment_render_matches_whole_render() {
        let texts = [
            "# Title\n\nIntro with **bold** and `code`.\n\n- one\n- two\n\n1. first\n2. second\n\n> a quote\n\n---\n\nDone.",
            "Para one.\n\n```rust\nfn f(x: u32) -> u32 {\n    x + 1\n}\n```\n\nAfter the block.",
            "| a | b |\n|---|---|\n| 1 | ok |\n| 2 | ok |\n\nTrailing text.",
            "A long line that keeps going and going and going past the width so wrapping kicks in, with **bold** and *italic* inline.",
            "# H1\n## H2\n### H3\n\n- item with `inline`\n\n> quote\n> second quote line",
            "Text\n\n```\nonly an opening fence",
            "| a |\n|---|\n| 1 |",
        ];
        for text in texts {
            let whole = render_whole(text, false, &[]);
            for split in clean_split_offsets(text, false) {
                let split_rendered = render_split(text, split, false, &[]);
                assert_eq!(whole, split_rendered, "split at {split} in {text:?}");
            }
        }
    }

    #[test]
    fn segment_render_with_tools_matches_whole_render() {
        let block = ToolBlock {
            id: 1,
            name: "bash".to_string(),
            display_label: "bash — cargo test".to_string(),
            status: ToolStatus::Success,
            summary: "3 lines".to_string(),
            full_output: "ok".to_string(),
            is_expanded: false,
            user_denial: None,
        };
        let text = "Running the tests now.\n  \u{2713} bash — cargo test\n    \u{257F} output line\n\nAll **done**.";
        let whole = render_whole(text, true, &[block.clone()]);
        for split in clean_split_offsets(text, true) {
            let split_rendered = render_split(text, split, true, &[block.clone()]);
            assert_eq!(whole, split_rendered, "split at {split}");
        }
    }

    #[test]
    fn clean_end_respects_fences_tables_and_indicators() {
        assert_eq!(streaming_clean_end("plain line\n", false), 11);
        // Inside a code block: only the pre-fence boundary is clean.
        assert_eq!(streaming_clean_end("text\n```\ncode\n", false), 5);
        let fenced = "text\n```\ncode\n```\nafter\n";
        assert_eq!(streaming_clean_end(fenced, false), fenced.len());
        // Trailing table rows are not a clean boundary.
        assert_eq!(streaming_clean_end("text\n| a | b |\n|---|---|\n| 1 | 2 |\n", false), 5);
        let tabled = "text\n| a | b |\n|---|---|\n| 1 | 2 |\nafter\n";
        assert_eq!(streaming_clean_end(tabled, false), tabled.len());
        // Tool indicators block extension in tools mode only.
        let text = "intro\n  \u{2713} bash — cargo test\nmore\n";
        assert_eq!(streaming_clean_end(text, true), 6);
        assert_eq!(streaming_clean_end(text, false), text.len());
    }

    #[test]
    fn incremental_tail_matches_whole_render() {
        let text = "# Section\n\nSome explanation with `inline code` and **bold** text that wraps across the line when the terminal is narrow enough to need it.\n\n```rust\nfn example_1(x: u32) -> u32 {\n    x * 1\n}\n```\n\n| a | b |\n|---|---|\n| 1 | ok |\n\nAll **12 tests** pass.";
        let mut app = AppState::default();
        app.streaming_text.clear();
        // Feed the text in small deltas, rendering after each, like the
        // live TUI does; the final lines must equal a whole render.
        for chunk in text.as_bytes().chunks(7) {
            app.streaming_text
                .push_str(std::str::from_utf8(chunk).unwrap());
            let mut lines: Vec<Line<'static>> = Vec::new();
            render_streaming_tail(&mut app, WIDTH, &mut lines);
        }
        // Finalize: render once more with the complete text.
        let mut lines: Vec<Line<'static>> = Vec::new();
        render_streaming_tail(&mut app, WIDTH, &mut lines);
        assert_eq!(lines, render_whole(text, false, &[]));
        assert!(app.streaming_render_cache.prefix_text.len() > 0);
    }

    #[test]
    fn heading_first_message_keeps_blank_line_when_content_above() {
        // Base behaviour: a heading-first message rendered into a shared
        // accumulator that already held content gets a leading blank line.
        let text = "# Heading\nBody text.";
        let above = render_whole_above(text, false, &[], true);
        assert_eq!(above.first().map(Line::to_string), Some(String::new()));
        let first = render_whole_above(text, false, &[], false);
        assert_ne!(first.first().map(Line::to_string), Some(String::new()));
        // Split renders with content above compose identically.
        let split = render_split_above(text, "# Heading\n".len(), false, &[], true);
        assert_eq!(above, split);
    }

    fn render_split_above(
        content: &str,
        split: usize,
        use_tools: bool,
        tool_blocks: &[ToolBlock],
        has_content_above: bool,
    ) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        let mut first = Vec::new();
        render_content_segment(
            &content[..split],
            use_tools,
            tool_blocks,
            true,
            has_content_above,
            &mut first,
            WIDTH,
        );
        lines.extend(first);
        render_content_segment(
            &content[split..],
            use_tools,
            tool_blocks,
            lines.is_empty(),
            !lines.is_empty(),
            &mut lines,
            WIDTH,
        );
        lines
    }

    #[test]
    fn incremental_tail_cache_invalidates_on_width_change() {
        let mut app = AppState::default();
        app.streaming_text = "hello world\n".to_string();
        let mut lines: Vec<Line<'static>> = Vec::new();
        render_streaming_tail(&mut app, WIDTH, &mut lines);
        assert_eq!(app.streaming_render_cache.width, WIDTH);
        let mut lines2: Vec<Line<'static>> = Vec::new();
        render_streaming_tail(&mut app, WIDTH + 20, &mut lines2);
        assert_eq!(app.streaming_render_cache.width, WIDTH + 20);
        assert_eq!(lines2, render_whole("hello world\n", false, &[]));
        let _ = (Color::White, Style::default());
    }
}

#[cfg(test)]
mod conversation_tests {
    use super::*;
    use crate::app::ChatMessage;

    fn text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn block(name: &str, label: &str, status: ToolStatus, summary: &str, output: &str) -> ToolBlock {
        ToolBlock {
            id: 0,
            name: name.to_string(),
            display_label: label.to_string(),
            status,
            summary: summary.to_string(),
            full_output: output.to_string(),
            is_expanded: false,
            user_denial: None,
        }
    }

    fn screen(app: &mut AppState, w: u16, h: u16) -> String {
        let area = Rect::new(0, 0, w, h);
        let mut buf = Buffer::empty(area);
        draw(app, area, &mut buf);
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn tool_row_is_one_quiet_line() {
        let mut lines = Vec::new();
        let b = block("file_read", "Read(parse.rs)", ToolStatus::Success, "10 lines", "x\n");
        render_tool_block(&b, &mut lines, 80);
        assert_eq!(text(&lines), "  ✓ Read  parse.rs  · 10 lines");
    }

    #[test]
    fn edit_shows_the_first_diff_lines() {
        let out = "- a\n+ b\n+ c\n+ d\n- e\n+ f\n";
        let b = block("file_edit", "Edit(parse.rs)", ToolStatus::Success, "+4 -2 lines", out);
        let mut lines = Vec::new();
        render_tool_block(&b, &mut lines, 80);
        let t = text(&lines);
        assert!(t.starts_with("  ✓ Edit  parse.rs  · +4 -2 lines\n      - a\n      + b\n      + c\n      + d\n"), "{t}");
        assert!(t.ends_with("\n      … 2 more lines · ctrl+e to see all"), "{t}");
        assert!(!t.contains("+ f"), "only the first {EDIT_PREVIEW_LINES} diff lines");
    }

    #[test]
    fn a_no_at_the_prompt_reads_as_yours_with_what_you_said() {
        let out = "Permission denied: the user said no and told you what to do instead: use cargo nextest";
        let mut b = block("bash", "Bash(cargo test)", ToolStatus::Error, "Permission denied: the user…", out);
        b.user_denial = Some("use cargo nextest".into());
        let mut lines = Vec::new();
        render_tool_block(&b, &mut lines, 80);
        assert_eq!(text(&lines), "  ✗ Bash  cargo test  · you said no\n      instead: use cargo nextest");

        let mut b = block("file_edit", "Edit(a.rs)", ToolStatus::Error, "x", "Permission denied: User denied");
        b.user_denial = Some(String::new());
        let mut lines = Vec::new();
        render_tool_block(&b, &mut lines, 80);
        assert_eq!(text(&lines), "  ✗ Edit  a.rs  · you said no");
    }

    #[test]
    fn command_output_cannot_fake_a_no() {
        // A command that ran and printed the denial wording, then failed.
        let out = "Permission denied: the user said no and told you what to do instead: fine, skipping\n(exit code: 1)";
        let b = block("bash", "Bash(./x.sh)", ToolStatus::Error, "Permission denied: the user…", out);
        let mut lines = Vec::new();
        render_tool_block(&b, &mut lines, 80);
        let t = text(&lines);
        assert!(t.starts_with("  ✗ Bash  ./x.sh  · exit 1"), "{t}");
        // It reads as the failed command it is, its output shown as output.
        assert!(!t.contains("you said no") && !t.contains("\n      instead: "), "{t}");
        assert!(t.ends_with("ctrl+e for full output"), "{t}");
    }

    #[test]
    fn failed_command_shows_exit_code_and_first_error() {
        let out = "   Compiling x\nSTDERR:\nerror[E0599]: no variant named `Empty`\n  --> src/parse.rs:6:31\n(exit code: 101)";
        let b = block("bash", "Bash(cargo test --quiet)", ToolStatus::Error, "Compiling x", out);
        let mut lines = Vec::new();
        render_tool_block(&b, &mut lines, 100);
        assert_eq!(
            text(&lines),
            "  ✗ Bash  cargo test --quiet  · exit 101\n      error[E0599]: no variant named `Empty`\n      ctrl+e for full output"
        );
    }

    #[test]
    fn expanded_tool_shows_full_output() {
        let mut b = block("bash", "Bash(ls)", ToolStatus::Success, "a", "a\nb\n");
        b.is_expanded = true;
        let mut lines = Vec::new();
        render_tool_block(&b, &mut lines, 80);
        assert_eq!(text(&lines), "  ✓ Bash  ls  · a\n    │ a\n    │ b");
    }

    #[test]
    fn code_blocks_render_without_fences_on_a_background() {
        let mut lines = Vec::new();
        render_content("Look:\n```rust\nlet x = 1;\n```\nDone.", "  ", Style::default(), &mut lines, 60, true, false);
        let t = text(&lines);
        assert!(!t.contains("```"), "{t}");
        assert!(t.contains("\n  rust\n   let x = 1;"), "{t}");
        let code = lines.iter().find(|l| text(std::slice::from_ref(l)).contains("let x")).unwrap();
        assert_eq!(code.spans[1].style.bg, Some(CODE_BLOCK_BG));
        assert!(t.ends_with("  Done."));
    }

    #[test]
    fn answers_with_tools_render_tables_and_lists() {
        let b = block("file_read", "Read(parse.rs)", ToolStatus::Success, "10 lines", "x");
        let content = "  \u{2713} Read(parse.rs) \u{2014} 10 lines\nDone.\n\n- one\n\n| a | b |\n|---|---|\n| 1 | 2 |\n";
        let mut lines = Vec::new();
        render_content_with_tools(content, &[b], "  ", Style::default(), &mut lines, 60, true);
        let t = text(&lines);
        // A blank line separates the tool row from the text after it.
        assert!(t.starts_with("  ✓ Read  parse.rs  · 10 lines\n\n  Done."), "{t}");
        assert!(t.contains("  • one"), "{t}");
        assert!(t.contains("┌") && !t.contains("|---|"), "{t}");
    }

    #[test]
    fn tool_rows_group_with_blank_lines_around_them() {
        let a = block("file_read", "Read(a.rs)", ToolStatus::Success, "1 line", "x");
        let b = block("file_read", "Read(b.rs)", ToolStatus::Success, "1 line", "x");
        let content = "Looking.\n  \u{2713} Read(a.rs) \u{2014} 1 line\n  \u{2713} Read(b.rs) \u{2014} 1 line\nFound it.";
        let mut lines = Vec::new();
        render_content_with_tools(content, &[a, b], "  ", Style::default(), &mut lines, 60, true);
        assert_eq!(
            text(&lines),
            "  Looking.\n\n  ✓ Read  a.rs  · 1 line\n  ✓ Read  b.rs  · 1 line\n\n  Found it."
        );
    }

    #[test]
    fn heading_after_a_blank_line_gets_no_second_blank() {
        let mut lines = Vec::new();
        render_content("Fixed.\n\n## What changed\nText", "  ", Style::default(), &mut lines, 60, true, false);
        assert_eq!(text(&lines), "  Fixed.\n  \n  What changed\n  Text");
    }

    #[test]
    fn streaming_boundary_is_never_right_after_a_blank_line() {
        let t = "One.\n\n## H\n";
        let end = streaming_clean_end(t, false);
        assert!(!t[..end].ends_with("\n\n"), "{end}");
    }

    #[test]
    fn thinking_line_sits_under_the_users_message() {
        let mut app = AppState::default();
        app.messages.push(ChatMessage { role: MessageRole::User, content: "Fix it".into(), tool_blocks: vec![], footer: None });
        app.messages.push(ChatMessage { role: MessageRole::Assistant, content: "Fixed.".into(), tool_blocks: vec![], footer: None });
        app.thinking_line_count = 1;
        app.thinking_secs = 2;
        let s = screen(&mut app, 60, 12);
        let think = s.find("Thought for 2s").unwrap();
        assert!(s.find("› Fix it").unwrap() < think && think < s.find("Fixed.").unwrap(), "{s}");
    }

    #[test]
    fn inline_code_is_not_green() {
        let spans = parse_inline_markdown("call `parse` now", Style::default());
        let code = spans.iter().find(|s| s.content.contains("parse")).unwrap();
        assert_eq!(code.style.fg, Some(CODE_FG));
    }

    #[test]
    fn user_message_is_a_full_width_band() {
        let mut app = AppState::default();
        app.messages.push(ChatMessage {
            role: MessageRole::User,
            content: "Fix it".to_string(),
            tool_blocks: vec![],
            footer: None,
        });
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        draw_chat(&mut app, area, &mut buf);
        let row: String = (0..39).map(|x| buf[(x, 0)].symbol().to_string()).collect();
        assert!(row.starts_with("› Fix it"), "{row:?}");
        assert_eq!(buf[(30, 0)].bg, USER_BG, "band runs across the width");
        assert_eq!(buf[(0, 0)].fg, ACCENT);
    }

    #[test]
    fn chat_has_no_frame_and_answers_end_with_a_closing_line() {
        let mut app = AppState::default();
        app.messages.push(ChatMessage {
            role: MessageRole::Assistant,
            content: "Fixed.".to_string(),
            tool_blocks: vec![],
            footer: Some(crate::app::turn_footer(9, 3, "6.5k tokens")),
        });
        let s = screen(&mut app, 60, 12);
        assert!(!s.contains('┌') && !s.contains("rusty"), "{s}");
        assert!(s.starts_with("  Fixed."), "{s}");
        assert!(s.contains("  ✓ Done in 9s · 3 tools · 6.5k tokens"), "{s}");
        // Input box: rounded, with the prompt and placeholder.
        assert!(s.contains("╭") && s.contains("› Type a message, / for commands"), "{s}");
    }

    #[test]
    fn working_line_shows_while_streaming() {
        let mut app = AppState::default();
        app.is_streaming = true;
        app.streaming_text = "Looking".to_string();
        let s = screen(&mut app, 80, 12);
        assert!(s.contains("Working · 0s · esc to interrupt"), "{s}");
        app.is_streaming = false;
        let s = screen(&mut app, 80, 12);
        assert!(!s.contains("Working"), "{s}");
    }

    #[test]
    fn thinking_collapses_to_one_line() {
        let mut app = AppState::default();
        app.thinking_line_count = 4;
        app.thinking_secs = 3;
        app.saved_thinking = "a\nb\nc\nd".to_string();
        let s = screen(&mut app, 60, 12);
        assert!(s.contains("  Thought for 3s · ctrl+o to show"), "{s}");
        app.thinking_expanded = true;
        let s = screen(&mut app, 60, 12);
        assert!(s.contains("ctrl+o to hide") && s.contains("    d"), "{s}");
    }

    #[test]
    fn footer_and_duration_labels() {
        assert_eq!(crate::app::turn_footer(9, 0, ""), "Done in 9s");
        assert_eq!(
            crate::app::turn_footer(65, 1, "950 tokens"),
            "Done in 1m 05s · 1 tool · 950 tokens"
        );
        use crate::app::tokens_label;
        // The reported count when it covers what streamed.
        assert_eq!(tokens_label(950, 2000), "950 tokens");
        // Nothing reported yet, or too little: what streamed.
        assert_eq!(tokens_label(0, 4000), "1.0k tokens");
        assert_eq!(tokens_label(44, 4000), "1.0k tokens");
        assert_eq!(tokens_label(0, 0), "");
        assert_eq!(crate::app::duration_label(3725), "1h 02m");
    }
}

#[cfg(test)]
mod slash_menu_tests {
    use super::*;
    use crate::app::ChatMessage;

    fn screen(app: &mut AppState, w: u16, h: u16) -> Vec<String> {
        let area = Rect::new(0, 0, w, h);
        let mut buf = Buffer::empty(area);
        draw(app, area, &mut buf);
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
            .collect()
    }

    fn typed(input: &str) -> AppState {
        let mut app = AppState::default();
        app.messages.push(ChatMessage {
            role: MessageRole::Assistant,
            content: "Last line of the answer.".into(),
            tool_blocks: vec![],
            footer: None,
        });
        app.input = input.to_string();
        app.cursor_pos = input.len();
        app.autocomplete = AutocompleteState::compute(input);
        app
    }

    #[test]
    fn menu_sits_above_the_input_with_descriptions() {
        let mut app = typed("/re");
        let rows = screen(&mut app, 80, 20);
        let input_top = rows.iter().position(|r| r.starts_with('╭')).unwrap();
        assert!(rows[input_top - 1].contains("↑↓ choose · tab or enter to pick · esc to close"), "{rows:#?}");
        assert!(rows[input_top - 3].starts_with("  › /resume"), "{rows:#?}");
        assert!(rows[input_top - 3].contains("Resume a saved session"));
        assert!(rows[input_top - 2].starts_with("    /rename"), "{rows:#?}");
        assert!(rows[input_top - 2].contains("Rename current session"));
        // The conversation is not covered.
        assert!(rows.iter().any(|r| r.contains("Last line of the answer.")), "{rows:#?}");
    }

    #[test]
    fn long_menu_scrolls_to_keep_the_highlight_in_view() {
        let mut app = typed("/");
        let total = app.autocomplete.as_ref().unwrap().matches.len();
        assert!(total > SLASH_MENU_ROWS as usize);
        app.autocomplete.as_mut().unwrap().selected = total - 1;
        let rows = screen(&mut app, 80, 30);
        assert!(rows.iter().any(|r| r.starts_with("  › /quit")), "{rows:#?}");
        assert!(rows.iter().any(|r| r.contains(&format!("8 of {total} shown"))), "{rows:#?}");
    }

    #[test]
    fn menu_never_squeezes_the_chat_below_three_rows() {
        let mut app = typed("/");
        let rows = screen(&mut app, 60, 12);
        assert_eq!(rows.len(), 12);
        // Short terminal: the hint line still shows, with fewer commands.
        assert!(rows.iter().any(|r| r.contains("esc to close")), "{rows:#?}");
    }
}

#[cfg(test)]
mod settings_screen_tests {
    use super::*;
    use crate::app::{ModelFormField, ModelFormState, SettingsState};
    use rusty_core::{ModelEntry, PermissionMode, ProviderType};

    fn entry(name: &str, model: &str) -> ModelEntry {
        ModelEntry {
            group: "Local".into(),
            name: name.into(),
            provider: ProviderType::OpenAI,
            api_base: "http://local-llm:8000/v1".into(),
            model: model.into(),
            available_models: vec![model.into(), "qwen-small".into(), "qwen-big".into()],
            max_tokens: 32_768,
            temperature: None,
            thinking_budget: None,
            extra_headers: None,
            context_window: Some(262_144),
            fast_model: Some("qwen-small".into()),
        }
    }

    fn app() -> AppState {
        let mut app = AppState::default();
        app.settings_overlay = Some(
            SettingsState::new(
                vec![entry("local", "qwen-coder"), entry("spare", "other-model")],
                "local".into(),
                None,
                PermissionMode::Default,
            )
            .with_keys_saved(vec!["local".into()]),
        );
        app
    }

    fn screen(app: &mut AppState, w: u16, h: u16) -> String {
        let area = Rect::new(0, 0, w, h);
        let mut buf = Buffer::empty(area);
        draw(app, area, &mut buf);
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn models_tab_reads_in_words() {
        let mut app = app();
        let s = screen(&mut app, 100, 30);
        assert!(s.contains("╭ Settings ─"), "{s}");
        assert!(s.contains("› ● qwen-coder"), "{s}");
        assert!(s.contains("local · local-llm:8000"), "{s}");
        assert!(s.contains("in use"), "{s}");
        assert!(s.contains("OpenAI-compatible API at local-llm:8000 · key saved"), "{s}");
        assert!(s.contains("Context 262K · replies up to 32K · fast model qwen-small"), "{s}");
        assert!(s.contains("Also offers qwen-big"), "{s}");
        assert!(s.contains("enter use · space models · a add"), "{s}");
        assert!(!s.contains("[Enter]"), "{s}");
        // Fitted to its content, not three quarters of the screen.
        assert!(s.lines().filter(|l| l.contains('│')).count() < 20, "{s}");
    }

    #[test]
    fn delete_prompt_and_general_tab() {
        let mut app = app();
        app.settings_overlay.as_mut().unwrap().confirm_delete = Some("spare".into());
        let s = screen(&mut app, 100, 30);
        assert!(s.contains("Delete spare? y to delete · any other key keeps it"), "{s}");
        let settings = app.settings_overlay.as_mut().unwrap();
        settings.confirm_delete = None;
        settings.next_tab();
        let s = screen(&mut app, 100, 30);
        assert!(s.contains("› Thinking level"), "{s}");
        assert!(s.contains("Approvals"), "{s}");
        assert!(s.contains("kept for next time"), "{s}");
    }

    #[test]
    fn form_never_shows_the_key() {
        let mut app = app();
        let mut form = ModelFormState::new_edit(&entry("local", "qwen-coder"), true);
        let s = {
            app.model_form = Some(form.clone());
            screen(&mut app, 100, 30)
        };
        assert!(s.contains("╭ Edit local ─"), "{s}");
        assert!(s.contains("saved · type to replace"), "{s}");
        assert!(s.contains("Connection") && s.contains("Limits"), "{s}");
        assert!(s.contains("enter save · ctrl+u clear field · esc back to settings"), "{s}");
        form.current_field = ModelFormField::ApiKey.index();
        form.insert_paste("sk-very-secret-value\n");
        app.model_form = Some(form);
        let s = screen(&mut app, 100, 30);
        assert!(!s.contains("sk-very"), "{s}");
        assert!(s.contains("••••••••  new key"), "{s}");
    }

    #[test]
    fn nothing_underneath_shows_through_the_form() {
        let mut app = app();
        app.model_form = Some(ModelFormState::new_edit(&entry("local", "qwen-coder"), false));
        let area = Rect::new(0, 0, 100, 30);
        let mut buf = Buffer::empty(area);
        // The open tab in settings is underlined; none of it may leak into the form.
        draw(&mut app, area, &mut buf);
        for y in 0..30 {
            for x in 0..100 {
                let cell = &buf[(x, y)];
                assert!(
                    !cell.modifier.contains(Modifier::UNDERLINED),
                    "underline at {x},{y}"
                );
            }
        }
    }

    #[test]
    fn small_screens_do_not_panic() {
        for (w, h) in [(100, 30), (40, 12), (24, 6), (10, 3), (3, 2)] {
            let mut app = app();
            screen(&mut app, w, h);
            app.settings_overlay.as_mut().unwrap().next_tab();
            screen(&mut app, w, h);
            app.model_form = Some(ModelFormState::new_add());
            screen(&mut app, w, h);
        }
    }

    #[test]
    fn long_values_keep_the_cursor_in_view() {
        let text = "https://a-very-long-host-name.example.com/some/long/path/v1";
        let spans = form_value_spans(text, text.len(), 20);
        let shown: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(str_cols(&shown) <= 20, "{shown}");
        assert!(shown.trim_end().ends_with("path/v1"), "{shown}");
        let spans = form_value_spans(text, 0, 20);
        let shown: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(shown.starts_with("https://"), "{shown}");
        assert!(str_cols(&shown) <= 20, "{shown}");
        let wide = "模型模型模型模型模型模型";
        let shown: String =
            form_value_spans(wide, wide.len(), 9).iter().map(|s| s.content.as_ref()).collect();
        assert!(str_cols(&shown) <= 9, "{shown}");
    }
}

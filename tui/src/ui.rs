//! Rendering. Colors match the web interface palette.

use ratatui::{
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
    Frame,
};

use crate::{
    app::{App, Role},
    face,
};

pub const ACCENT: Color = Color::Rgb(56, 189, 248);
pub const SCAN: Color = Color::Rgb(125, 211, 252);
pub const USER: Color = Color::Rgb(167, 139, 250);
pub const SUCCESS: Color = Color::Rgb(34, 197, 94);
pub const WARN: Color = Color::Rgb(251, 191, 36);
pub const ERROR: Color = Color::Rgb(248, 113, 113);
pub const MUTED: Color = Color::Rgb(130, 146, 169);
pub const BORDER: Color = Color::Rgb(36, 51, 74);
pub const TEXT: Color = Color::Rgb(229, 237, 248);

/// Room for timings, toggles and device protection status.
const STATS_ROWS: u16 = 11;
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// The side panel grows on wide terminals so the face has room.
fn side_width(total: u16) -> u16 {
    match total {
        150.. => 50,
        120.. => 42,
        _ => 32,
    }
}

fn panel(title: &str) -> Block<'_> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER))
        .title(Span::styled(
            format!(" {title} "),
            Style::default().fg(ACCENT).bold(),
        ))
}

pub fn draw(frame: &mut Frame, app: &App) {
    let [header, body, input, help] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(8),
        Constraint::Length(3),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    draw_header(frame, header, app);
    let side_width = side_width(body.width);
    if app.focus {
        draw_focus(frame, body, app);
    } else if body.width >= side_width + 30 {
        let [side, chat] =
            Layout::horizontal([Constraint::Length(side_width), Constraint::Min(30)]).areas(body);
        draw_side(frame, side, app);
        draw_conversation(frame, chat, app);
    } else {
        // Narrow terminals: conversation only.
        draw_conversation(frame, body, app);
    }
    draw_input(frame, input, app);
    draw_help(frame, help, app);
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let (dot, label) = match (&app.status, &app.connection_error) {
        (Some(status), _) if status.ollama.reachable => (SUCCESS, "ONLINE"),
        (Some(_), _) => (WARN, "OLLAMA OFFLINE"),
        (None, Some(_)) => (ERROR, "SERVER OFFLINE"),
        (None, None) => (WARN, "CONNECTING"),
    };
    let mut spans = vec![
        Span::styled(" J.A.R.V.I.S. ", Style::default().fg(ACCENT).bold()),
        Span::styled("● ", Style::default().fg(dot)),
        Span::styled(label, Style::default().fg(dot).bold()),
    ];
    if let Some(status) = &app.status {
        spans.push(Span::styled(
            format!("  │ {}", status.model),
            Style::default().fg(MUTED),
        ));
        if let Some(version) = &status.ollama.version {
            spans.push(Span::styled(
                format!("  │ ollama {version}"),
                Style::default().fg(MUTED),
            ));
        }
    }
    spans.push(Span::styled(
        format!("  │ session {}", app.session()),
        Style::default().fg(MUTED),
    ));
    frame.render_widget(Line::from(spans), area);

    if let Some(resources) = &app.resources {
        let text = format!(
            "load {:.2}  mem {}% ",
            resources.load_1m, resources.memory_used_percent
        );
        let width = text.chars().count() as u16;
        if area.width > width + 60 {
            let right = Rect {
                x: area.right() - width,
                width,
                ..area
            };
            frame.render_widget(Span::styled(text, Style::default().fg(MUTED)), right);
        }
    }
}

/// Brightness levels; neighbouring cells with the same level share a span.
const SHADES: f32 = 12.0;

fn shade(base: Color, cell: &face::Cell) -> Color {
    let Color::Rgb(r, g, b) = base else {
        return base;
    };
    let level = (cell.light.clamp(0.0, 1.0) * SHADES).round() / SHADES;
    let channel = |c: u8| {
        if cell.glow {
            // Emissive parts: brighter and shifted towards white.
            ((c as f32 * 0.6 + 255.0 * 0.4) * (0.5 + 0.5 * level)) as u8
        } else {
            (c as f32 * (0.15 + 0.85 * level)) as u8
        }
    };
    Color::Rgb(channel(r), channel(g), channel(b))
}

fn face_line(row: &[face::Cell], base: Color) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut run = String::new();
    let mut run_color = None;
    for cell in row {
        let color = (cell.glyph != ' ').then(|| shade(base, cell));
        if color != run_color && !run.is_empty() {
            spans.push(styled_run(std::mem::take(&mut run), run_color));
        }
        run_color = color;
        run.push(cell.glyph);
    }
    if !run.is_empty() {
        spans.push(styled_run(run, run_color));
    }
    Line::from(spans)
}

fn styled_run(text: String, color: Option<Color>) -> Span<'static> {
    match color {
        Some(color) => Span::styled(text, Style::default().fg(color)),
        None => Span::raw(text),
    }
}

/// The face plus its state label, sized to `rows` x `cols`.
fn face_lines(app: &App, rows: usize, cols: usize) -> Vec<Line<'static>> {
    let state = app.face_state();
    let grid = face::render(state, app.tick, rows, cols, face::CELL_ASPECT);
    let mut lines: Vec<Line> = grid
        .iter()
        .map(|row| face_line(row, state.color()).centered())
        .collect();
    let indicator = if app.activity.is_some() {
        SPINNER[(app.tick % 10) as usize]
    } else {
        "◆"
    };
    lines.push(
        Line::from(Span::styled(
            format!("{indicator} {}", state.label()),
            Style::default().fg(state.color()).bold(),
        ))
        .centered(),
    );
    lines
}

/// Large presence view: the face fills the body, the current answer runs below.
fn draw_focus(frame: &mut Frame, area: Rect, app: &App) {
    let block = panel("J.A.R.V.I.S.");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [face_area, reply_area] =
        Layout::vertical([Constraint::Min(6), Constraint::Length(6)]).areas(inner);

    let rows = face_area.height.saturating_sub(1) as usize;
    let lines = face_lines(app, rows, face_area.width as usize);
    // Centre the face vertically in the available space.
    let top = face_area.height.saturating_sub(lines.len() as u16) / 2;
    let face_rect = Rect {
        y: face_area.y + top,
        height: face_area.height - top,
        ..face_area
    };
    frame.render_widget(Paragraph::new(lines), face_rect);

    let reply = app
        .entries
        .iter()
        .rev()
        .find(|e| e.role == Role::Assistant)
        .map(|e| e.text.as_str())
        .filter(|t| !t.is_empty())
        .unwrap_or(if app.activity.is_some() { "…" } else { "" });
    let paragraph = Paragraph::new(Text::styled(reply.to_string(), Style::default().fg(TEXT)))
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(BORDER)),
        );
    let total = paragraph.line_count(reply_area.width) as u16;
    let offset = total.saturating_sub(reply_area.height);
    frame.render_widget(paragraph.scroll((offset, 0)), reply_area);
}

fn seconds(ms: u64) -> String {
    format!("{:.1}s", ms as f64 / 1000.0)
}

fn metric(name: &str, value: String) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{name:<9}"), Style::default().fg(MUTED)),
        Span::styled(value, Style::default().fg(TEXT)),
    ])
}

fn draw_side(frame: &mut Frame, area: Rect, app: &App) {
    let block = panel("SYSTEM");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Leave room below the face for the state label, stats and a few log lines.
    let face_rows = ((inner.width.saturating_sub(2) as f32 / face::CELL_ASPECT) as u16)
        .min(inner.height.saturating_sub(STATS_ROWS + 5))
        .max(3);
    let [face_area, stats_area, log_area] = Layout::vertical([
        Constraint::Length(face_rows + 1),
        Constraint::Length(STATS_ROWS),
        Constraint::Min(0),
    ])
    .areas(inner);

    let lines = face_lines(app, face_rows as usize, inner.width as usize);
    frame.render_widget(Paragraph::new(lines), face_area);

    let mut stats = Vec::new();
    match (&app.activity, &app.last_summary) {
        (Some(activity), _) => {
            stats.push(metric(
                "Elapsed",
                seconds(activity.started.elapsed().as_millis() as u64),
            ));
            stats.push(metric(
                "1st tok",
                activity
                    .first_token
                    .map(|d| seconds(d.as_millis() as u64))
                    .unwrap_or_else(|| "waiting".into()),
            ));
        }
        (None, Some(summary)) => {
            stats.push(metric("Last", seconds(summary.timings.total_ms)));
            stats.push(metric(
                "1st tok",
                summary
                    .timings
                    .first_token_ms
                    .map(seconds)
                    .unwrap_or_else(|| "–".into()),
            ));
            stats.push(metric(
                "Speed",
                summary
                    .tokens_per_second
                    .map(|v| format!("{v:.2} tok/s"))
                    .unwrap_or_else(|| "–".into()),
            ));
            if let Some(m) = &summary.metrics {
                stats.push(metric(
                    "Tokens",
                    format!(
                        "{} → {}",
                        m.prompt_eval_count.unwrap_or(0),
                        m.eval_count.unwrap_or(0)
                    ),
                ));
            }
        }
        (None, None) => stats.push(metric("Ready", "awaiting input".into())),
    }
    let on_off = |on: bool| if on { "ON" } else { "OFF" };
    let search_available = app.status.as_ref().is_none_or(|s| s.web_search_enabled);
    stats.push(metric(
        "Search",
        if search_available {
            on_off(app.use_search).into()
        } else {
            "disabled".into()
        },
    ));
    let voice = match (&app.player, &app.status) {
        (None, _) => "no player".to_string(),
        (_, Some(s)) if !s.tts_enabled => "not configured".to_string(),
        (_, Some(s)) if s.tts_reachable == Some(false) => "TTS offline".to_string(),
        _ => on_off(app.voice_on).to_string(),
    };
    stats.push(metric("Voice", voice));
    if let Some(governor) = app.status.as_ref().and_then(|s| s.governor.as_ref()) {
        if let Some(temp) = governor.reading("thermal", "package_c") {
            stats.push(metric("CPU", format!("{temp:.0} °C")));
        }
        let color = match governor.level.as_str() {
            "normal" => SUCCESS,
            "reduced" => WARN,
            _ => ERROR,
        };
        stats.push(Line::from(vec![
            Span::styled(format!("{:<9}", "Power"), Style::default().fg(MUTED)),
            Span::styled(governor.level.to_uppercase(), Style::default().fg(color)),
        ]));
        for restriction in &governor.restrictions {
            stats.push(Line::from(Span::styled(
                format!("› {}: {}", restriction.module, restriction.reason),
                Style::default().fg(WARN),
            )));
        }
    }
    frame.render_widget(Paragraph::new(stats), stats_area);

    let height = log_area.height.saturating_sub(1) as usize;
    let mut logs = vec![Line::from(Span::styled(
        "ACTIVITY",
        Style::default().fg(ACCENT).bold(),
    ))];
    let start = app.logs.len().saturating_sub(height);
    logs.extend(app.logs.iter().skip(start).map(|line| {
        Line::from(Span::styled(
            format!("› {line}"),
            Style::default().fg(MUTED),
        ))
    }));
    frame.render_widget(Paragraph::new(logs), log_area);
}

fn content_lines(text: &str, style: Style) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut in_code = false;
    for raw in text.lines() {
        let fence = raw.trim_start().starts_with("```");
        if fence {
            in_code = !in_code;
        }
        let line_style = if in_code || fence {
            Style::default().fg(SCAN).add_modifier(Modifier::DIM)
        } else {
            style
        };
        lines.push(Line::from(Span::styled(raw.to_string(), line_style)));
    }
    lines
}

fn draw_conversation(frame: &mut Frame, area: Rect, app: &App) {
    let block = panel("CONVERSATION");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut text = Text::default();
    if app.entries.is_empty() {
        text.lines.push(Line::from(""));
        text.lines.push(
            Line::from(Span::styled(
                "J.A.R.V.I.S.",
                Style::default().fg(ACCENT).bold(),
            ))
            .centered(),
        );
        text.lines.push(
            Line::from(Span::styled(
                "Systems online. Awaiting your instructions.",
                Style::default().fg(MUTED),
            ))
            .centered(),
        );
    }
    for entry in &app.entries {
        let (label, color) = match entry.role {
            Role::User => ("YOU", USER),
            Role::Assistant => ("JARVIS", ACCENT),
            Role::System => ("SYSTEM", ERROR),
        };
        text.lines.push(Line::from(Span::styled(
            label,
            Style::default().fg(color).bold(),
        )));
        if entry.text.is_empty() && entry.role == Role::Assistant {
            let dots = ".".repeat((app.tick / 4 % 4) as usize);
            text.lines.push(Line::from(Span::styled(
                format!("processing{dots}"),
                Style::default().fg(MUTED).italic(),
            )));
        } else {
            let style = Style::default().fg(if entry.role == Role::System {
                ERROR
            } else {
                TEXT
            });
            text.lines.extend(content_lines(&entry.text, style));
        }
        if let Some(note) = &entry.note {
            for line in note.lines() {
                text.lines.push(Line::from(Span::styled(
                    line.to_string(),
                    Style::default().fg(MUTED).italic(),
                )));
            }
        }
        text.lines.push(Line::from(""));
    }

    let paragraph = Paragraph::new(text).wrap(Wrap { trim: false });
    let total = paragraph.line_count(inner.width) as u16;
    let max_offset = total.saturating_sub(inner.height);
    let offset = max_offset.saturating_sub(app.scroll.min(max_offset));
    frame.render_widget(paragraph.scroll((offset, 0)), inner);
}

fn draw_input(frame: &mut Frame, area: Rect, app: &App) {
    let busy = app.activity.is_some();
    let title = if busy {
        "WORKING · Esc to cancel"
    } else {
        "MESSAGE"
    };
    let block = panel(title).border_style(Style::default().fg(if busy { WARN } else { ACCENT }));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Horizontal scrolling keeps the cursor visible for long input.
    let width = inner.width.saturating_sub(1) as usize;
    let offset = app.cursor.saturating_sub(width);
    let visible: String = app.input.chars().skip(offset).take(width + 1).collect();
    let line = if app.input.is_empty() && !busy {
        Line::from(Span::styled("Type a message…", Style::default().fg(MUTED)))
    } else {
        Line::from(Span::styled(visible, Style::default().fg(TEXT)))
    };
    frame.render_widget(Paragraph::new(line), inner);
    frame.set_cursor_position(Position::new(
        inner.x + (app.cursor - offset) as u16,
        inner.y,
    ));
}

fn draw_help(frame: &mut Frame, area: Rect, _app: &App) {
    let keys = [
        ("Enter", "send"),
        ("Esc", "cancel/clear"),
        ("Ctrl+S", "search"),
        ("Ctrl+T", "voice"),
        ("Ctrl+F", "face"),
        ("PgUp/PgDn", "scroll"),
        ("Ctrl+C", "quit"),
    ];
    let mut spans = vec![Span::raw(" ")];
    for (key, action) in keys {
        spans.push(Span::styled(key, Style::default().fg(ACCENT)));
        spans.push(Span::styled(
            format!(" {action}   "),
            Style::default().fg(MUTED),
        ));
    }
    frame.render_widget(Line::from(spans), area);
}

//! Renders frames without a display: `cargo run -p rpai-render --example dump
//! -- [state] [frames] [cols] [rows] [nodes]` prints the last frame as ANSI.

use ratatui_core::{buffer::Buffer, layout::Rect, style::Color};
use rpai_proto::{AssistantState, Envelope, Event, ServerMsg};
use rpai_render::{fixture, Scene};

fn ansi(buf: &Buffer) -> String {
    let mut out = String::new();
    let area = buf.area;
    for y in 0..area.height {
        for x in 0..area.width {
            let Some(cell) = buf.cell((x, y)) else {
                continue;
            };
            if let Color::Rgb(r, g, b) = cell.fg {
                out.push_str(&format!("\x1b[38;2;{r};{g};{b}m"));
            }
            if let Color::Rgb(r, g, b) = cell.bg {
                out.push_str(&format!("\x1b[48;2;{r};{g};{b}m"));
            }
            out.push_str(cell.symbol());
        }
        out.push_str("\x1b[0m\n");
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |i: usize, d: &str| args.get(i).cloned().unwrap_or_else(|| d.to_string());
    let state = match arg(1, "idle").as_str() {
        "thinking" => AssistantState::Thinking,
        "tool" => AssistantState::Tool,
        "speaking" => AssistantState::Speaking,
        "error" => AssistantState::Error,
        _ => AssistantState::Idle,
    };
    let frames: usize = arg(2, "90").parse().unwrap_or(90);
    let cols: u16 = arg(3, "112").parse().unwrap_or(112);
    let rows: u16 = arg(4, "40").parse().unwrap_or(40);
    let nodes: usize = arg(5, "70").parse().unwrap_or(70);

    let mut scene = Scene::new(42, cols as usize, rows as usize);
    scene.apply(&ServerMsg::Snapshot(Box::new(fixture::snapshot(nodes, 7))));
    let mut seq = 0;
    let mut send = |scene: &mut Scene, event: Event| {
        seq += 1;
        scene.apply(&ServerMsg::Event(Envelope { seq, event }));
    };
    send(&mut scene, Event::StateChanged { state });
    if state == AssistantState::Tool {
        send(
            &mut scene,
            Event::ToolCallStarted {
                tool: "web.search".into(),
                category: "web".into(),
                args_summary: "ratatui news".into(),
            },
        );
    }
    scene.chat.push_user("what is new in ratatui?");
    scene.chat.push_assistant(
        "Version 0.30 split the core crate.\n```rust\nuse ratatui::prelude::*;\n```",
    );
    for _ in 0..frames {
        scene.tick(1.0 / 30.0);
    }
    let area = Rect::new(0, 0, cols, rows);
    let mut buf = Buffer::empty(area);
    scene.draw(&mut buf, area);
    print!("{}", ansi(&buf));
}

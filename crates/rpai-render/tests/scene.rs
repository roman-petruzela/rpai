use ratatui_core::{buffer::Buffer, layout::Rect};
use rpai_proto::{AssistantState, Envelope, Event, ServerMsg};
use rpai_render::{fixture, Scene};

fn render(seed: u64, nodes: usize, frames: usize, state: AssistantState) -> String {
    let (cols, rows) = (100u16, 36u16);
    let mut scene = Scene::new(seed, cols as usize, rows as usize);
    scene.intro = false;
    scene.apply(&ServerMsg::Snapshot(Box::new(fixture::snapshot(nodes, 3))));
    scene.apply(&ServerMsg::Event(Envelope {
        seq: 1,
        event: Event::StateChanged { state },
    }));
    for _ in 0..frames {
        scene.tick(1.0 / 30.0);
    }
    let area = Rect::new(0, 0, cols, rows);
    let mut buf = Buffer::empty(area);
    scene.draw(&mut buf, area);
    let mut out = String::new();
    for y in 0..rows {
        for x in 0..cols {
            if let Some(cell) = buf.cell((x, y)) {
                out.push_str(cell.symbol());
            }
        }
        out.push('\n');
    }
    out
}

#[test]
fn rendering_is_deterministic() {
    let a = render(11, 60, 60, AssistantState::Thinking);
    let b = render(11, 60, 60, AssistantState::Thinking);
    assert_eq!(a, b);
    assert_ne!(a, render(12, 60, 60, AssistantState::Thinking));
}

#[test]
fn draws_hud_text() {
    let frame = render(1, 40, 30, AssistantState::Idle);
    assert!(frame.contains("RPAI"));
    assert!(frame.contains("idle"));
    assert!(frame.contains("neurons"));
    assert!(frame.contains("nek ›"));
}

#[test]
fn empty_and_capped_graphs_render() {
    for n in [0usize, 1, 400] {
        let frame = render(5, n, 20, AssistantState::Tool);
        let labels = [
            "[memory]",
            "[web]",
            "[projects]",
            "[people]",
            "[tools]",
            "[shell]",
        ];
        assert!(
            labels.iter().any(|l| frame.contains(l)),
            "some hub label is visible for n={n}"
        );
    }
}

#[test]
fn duplicate_and_old_events_are_dropped() {
    let mut scene = Scene::new(1, 80, 24);
    let mut snap = fixture::snapshot(3, 1);
    snap.seq = 10;
    scene.apply(&ServerMsg::Snapshot(Box::new(snap)));
    let created = |seq| {
        ServerMsg::Event(Envelope {
            seq,
            event: Event::NodeCreated {
                id: 99,
                category: "web".into(),
                label: "x".into(),
            },
        })
    };
    scene.apply(&created(10)); // already covered by the snapshot
    assert_eq!(scene.graph.entity_count(), 3);
    scene.apply(&created(11));
    scene.apply(&created(12)); // upsert by id
    assert_eq!(scene.graph.entity_count(), 4);
}

#[test]
fn error_state_shows_error_label() {
    let frame = render(2, 30, 30, AssistantState::Error);
    assert!(frame.contains("error"));
}

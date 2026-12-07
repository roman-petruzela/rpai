//! The living scene: graph, camera, pulses and effects, driven by events.
//!
//! Inputs are only `dt`, a seed, server messages and the terminal size, so
//! the same code runs natively and on wasm and renders deterministically.

use std::f32::consts::{PI, TAU};

use ratatui_core::{buffer::Buffer, layout::Rect};
use rpai_proto::{AssistantState, Envelope, Event, Metrics, ServerMsg, Snapshot};

use crate::{
    canvas::Canvas,
    category::{self, COLORS, COUNT},
    color::{clamp, mix, ColorMode, Rgb, ICE, RED, WHITE},
    director::Director,
    graph::{EdgeKind, Graph},
    head::{Head, HeadInput, Mood},
    i18n::Lang,
    rng::Rng,
};

/// Length of the boot sequence in seconds.
pub const BOOT_LEN: f32 = 4.6;

pub const STATE_COLORS: [(AssistantState, Rgb); 7] = [
    (AssistantState::Idle, [120.0, 210.0, 235.0]),
    (AssistantState::Thinking, [185.0, 140.0, 255.0]),
    (AssistantState::Tool, [70.0, 225.0, 240.0]),
    (AssistantState::Speaking, [110.0, 235.0, 175.0]),
    (AssistantState::Error, [255.0, 70.0, 80.0]),
    (AssistantState::Queued, [245.0, 215.0, 90.0]),
    (AssistantState::Paused, [255.0, 160.0, 70.0]),
];

pub fn state_color(state: AssistantState) -> Rgb {
    STATE_COLORS
        .iter()
        .find(|(s, _)| *s == state)
        .map(|(_, c)| *c)
        .unwrap_or(ICE)
}

#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    pub dist: f32,
    pub look: [f32; 3],
    pub scale: f32,
}

struct Pulse {
    edge: usize,
    t: f32,
    speed: f32,
    /// Travels from `b` to `a` when set.
    reverse: bool,
    /// Reaching a hub starts a cascade (only for first-generation pulses).
    cascade: bool,
}

struct Shock {
    node: usize,
    r: f32,
    life: f32,
}

pub struct LogLine {
    pub text: String,
    pub error: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ViewMode {
    /// Big network, small chat.
    #[default]
    Show,
    /// Chat over most of the screen, network dimmed.
    Read,
}

pub struct Scene {
    pub graph: Graph,
    pub cam: Camera,
    pub director: Director,
    pub lang: Lang,
    pub color_mode: ColorMode,
    pub scanlines: bool,
    pub lite: bool,
    pub reduced_motion: bool,
    pub view: ViewMode,
    pub bot_name: String,
    pub user_name: String,
    pub host: String,
    pub model: String,
    pub connected: bool,
    /// Web search is permitted for outgoing messages (shown in the HUD).
    pub search_on: bool,
    pub metrics: Metrics,
    pub logs: Vec<LogLine>,
    /// Latest streamed answer text, shown on the prompt line.
    pub speak_tail: String,
    pub chat: crate::chat::ChatLog,
    /// Text of the input line (set by the app).
    pub prompt: String,
    pub(crate) rng: Rng,
    pub(crate) t: f32,
    pub(crate) canvas: Canvas,
    seen_seq: u64,
    pulses: Vec<Pulse>,
    shocks: Vec<Shock>,
    dust: Vec<[f32; 4]>,
    token_times: Vec<f32>,
    pub(crate) tok: f32,
    pub(crate) spark: Vec<f32>,
    spark_t: f32,
    pub(crate) frame: u64,
    pub head: Head,
    hub_screen: [(f32, f32); COUNT],
    mood: Mood,
    mood_timer: f32,
    writing: bool,
    /// 0 = low (head recomputed rarely), 1 = normal.
    pub quality: u8,
    /// Seconds since the boot sequence started; `None` before the first
    /// snapshot arrives or when the intro is disabled.
    pub(crate) boot: Option<f32>,
    boot_done: bool,
    pub intro: bool,
}

impl Scene {
    pub fn new(seed: u64, cols: usize, rows: usize) -> Self {
        let mut rng = Rng::new(seed);
        let dust = (0..140)
            .map(|_| {
                [
                    rng.range(-2.6, 2.6),
                    rng.range(-1.8, 1.8),
                    rng.range(-2.6, 2.6),
                    rng.range(0.0, 6.0),
                ]
            })
            .collect();
        Self {
            graph: Graph::new(),
            cam: Camera {
                yaw: 0.0,
                pitch: 0.34,
                dist: 2.9,
                look: [0.0; 3],
                scale: 1.0,
            },
            director: Director::new(),
            lang: Lang::En,
            color_mode: ColorMode::TrueColor,
            scanlines: true,
            lite: false,
            reduced_motion: false,
            view: ViewMode::Show,
            bot_name: "RPAI".into(),
            user_name: "user".into(),
            host: "localhost".into(),
            model: String::new(),
            connected: false,
            search_on: false,
            metrics: Metrics::default(),
            logs: Vec::new(),
            speak_tail: String::new(),
            chat: crate::chat::ChatLog::default(),
            prompt: String::new(),
            rng,
            t: 0.0,
            canvas: Canvas::new(cols.max(1), rows.max(1)),
            seen_seq: 0,
            pulses: Vec::new(),
            shocks: Vec::new(),
            dust,
            token_times: Vec::new(),
            tok: 0.0,
            spark: Vec::new(),
            spark_t: 0.0,
            frame: 0,
            head: Head::new(),
            hub_screen: [(0.0, 0.0); COUNT],
            mood: Mood::None,
            mood_timer: 0.0,
            writing: false,
            quality: 1,
            boot: None,
            boot_done: false,
            intro: true,
        }
    }

    pub fn state(&self) -> AssistantState {
        self.director.state
    }

    pub fn log(&mut self, text: impl Into<String>, error: bool) {
        self.logs.push(LogLine {
            text: text.into(),
            error,
        });
        if self.logs.len() > 8 {
            self.logs.remove(0);
        }
    }

    /// Applies a server message. Envelopes already covered by the snapshot are dropped.
    pub fn apply(&mut self, message: &ServerMsg) {
        match message {
            ServerMsg::Snapshot(snapshot) => self.apply_snapshot(snapshot),
            ServerMsg::Event(envelope) => self.apply_envelope(envelope),
        }
    }

    fn apply_snapshot(&mut self, s: &Snapshot) {
        self.connected = true;
        self.graph = Graph::from_snapshot(&s.nodes, &s.edges);
        self.seen_seq = s.seq;
        self.director.set_state(s.state);
        self.metrics = s.metrics;
        self.bot_name = s.bot_name.clone();
        self.user_name = s.user_name.clone();
        self.lang = Lang::from_code(&s.language);
        self.host = s.host.clone();
        self.model = s.model.clone();
        self.pulses.clear();
        self.shocks.clear();
        if self.intro && self.boot.is_none() && !self.boot_done {
            self.boot = Some(0.0);
        }
        self.boot_done = true;
    }

    pub fn booting(&self) -> bool {
        self.boot.is_some()
    }

    pub fn skip_boot(&mut self) {
        self.boot = None;
    }

    fn apply_envelope(&mut self, envelope: &Envelope) {
        if envelope.seq <= self.seen_seq {
            return;
        }
        self.seen_seq = envelope.seq;
        self.apply_event(&envelope.event);
    }

    fn burst(&mut self, cat: usize, reverse: bool, n: usize) {
        let edges = self.graph.hub_edges[cat].clone();
        if edges.is_empty() {
            return;
        }
        for _ in 0..n {
            let e = edges[self.rng.below(edges.len())];
            let speed = self.rng.range(0.7, 1.2);
            self.pulses.push(Pulse {
                edge: e,
                t: 0.0,
                speed,
                reverse,
                cascade: false,
            });
        }
    }

    pub fn apply_event(&mut self, event: &Event) {
        match event {
            Event::StateChanged { state } => {
                self.director.set_state(*state);
                if *state == AssistantState::Thinking {
                    self.speak_tail.clear();
                }
            }
            Event::Token { text, .. } => {
                self.token_times.push(self.t);
                self.speak_tail.push_str(text);
                let excess = self.speak_tail.chars().count().saturating_sub(400);
                if excess > 0 {
                    self.speak_tail = self.speak_tail.chars().skip(excess).collect();
                }
            }
            Event::Done { .. } => {}
            Event::ToolCallStarted {
                tool,
                category,
                args_summary,
            } => {
                let cat = if category.is_empty() {
                    category::TOOLS
                } else {
                    category::index(category)
                };
                self.director.focus_on(cat, 2.0, true);
                self.mood = Mood::Focused;
                self.mood_timer = f32::MAX;
                self.burst(cat, true, 4);
                let hub = self.graph.hubs[cat];
                self.graph.nodes[hub].flash = 1.6;
                self.log(format!("{:<5} {tool} {args_summary}", category), false);
            }
            Event::ToolCallFinished {
                tool, category, ok, ..
            } => {
                self.director.release(1.5);
                self.mood = Mood::None;
                self.mood_timer = 0.0;
                let cat = category::index(category);
                self.burst(cat, true, 6);
                self.log(
                    format!(
                        "{:<5} {tool} {}",
                        category,
                        if *ok { "done" } else { "failed" }
                    ),
                    !*ok,
                );
            }
            Event::MemoryRecalled { node_ids, scores } => {
                let mut first = None;
                for id in node_ids {
                    if let Some(i) = self.graph.index_of(*id) {
                        self.graph.nodes[i].flash = 1.8;
                        first.get_or_insert(self.graph.nodes[i].cat);
                    }
                }
                let cat = first.unwrap_or(category::MEMORY);
                self.director.focus_on(cat, 2.5, false);
                self.mood = Mood::Satisfied;
                self.mood_timer = 2.5;
                self.burst(cat, false, 5);
                let top = scores.iter().cloned().fold(0.0f32, f32::max);
                self.log(
                    format!("mem   recall {} nodes {top:.2}", node_ids.len()),
                    false,
                );
            }
            Event::NodeCreated {
                id,
                category,
                label,
            } => {
                let info = rpai_proto::NodeInfo {
                    id: *id,
                    category: category.clone(),
                    label: label.clone(),
                    uses: 0,
                };
                let i = self.graph.add_node(&info);
                self.graph.nodes[i].flash = 3.0;
                let cat = self.graph.nodes[i].cat;
                self.shocks.push(Shock {
                    node: i,
                    r: 0.0,
                    life: 1.0,
                });
                self.director.focus_on(cat, 2.5, false);
                self.mood = Mood::Satisfied;
                self.mood_timer = 2.5;
                self.writing = true;
                self.burst(cat, false, 6);
                self.log(format!("mem   + {label}"), false);
            }
            Event::EdgeCreated { from, to, .. } => {
                if self.graph.add_edge(*from, *to).is_some() {
                    for id in [from, to] {
                        if let Some(i) = self.graph.index_of(*id) {
                            self.graph.nodes[i].flash = 1.5;
                        }
                    }
                }
            }
            Event::NodesMerged { kept, removed } => {
                for id in removed {
                    self.graph.remove_node(*id);
                }
                if let Some(i) = self.graph.index_of(*kept) {
                    self.graph.nodes[i].flash = 2.5;
                }
                self.pulses.clear();
                self.log(format!("mem   merged {} nodes", removed.len() + 1), false);
            }
            Event::NodeRemoved { id } => {
                self.graph.remove_node(*id);
                self.pulses.clear();
            }
            Event::TaskProgress {
                step,
                total,
                message,
                ..
            } => self.log(format!("task  {step}/{total} {message}"), false),
            Event::Metrics(m) => self.metrics = *m,
            Event::Log { channel, text } => self.log(format!("{channel:<5} {text}"), false),
            Event::Error { kind, message } => {
                self.director.set_state(AssistantState::Error);
                self.log(format!("ERR   {kind}: {message}"), true);
            }
        }
    }

    /// Advances simulation by `dt` seconds.
    pub fn tick(&mut self, dt: f32) {
        let dt = dt.clamp(0.0, 0.1);
        self.t += dt;
        self.frame += 1;
        if let Some(b) = self.boot.as_mut() {
            *b += dt;
            if *b > BOOT_LEN {
                self.boot = None;
                self.log("core  online", false);
            }
        }
        self.director.tick(dt);
        self.graph.advance(dt);
        self.graph.decay_flash(dt);

        // Camera.
        let target = self.director.cam_target(&self.graph);
        let k = 1.0 - (-dt * 1.8).exp();
        let speed = if self.reduced_motion { 0.25 } else { 1.0 };
        match target.yaw_to {
            Some(yaw) => {
                let diff = (yaw - self.cam.yaw + PI).rem_euclid(TAU) - PI;
                self.cam.yaw += diff * k * 1.3;
            }
            None => self.cam.yaw += dt * target.yaw_speed * speed,
        }
        self.cam.dist += (target.dist - self.cam.dist) * k;
        self.cam.scale += (target.scale - self.cam.scale) * k * 1.5;
        for a in 0..3 {
            self.cam.look[a] += (target.look[a] - self.cam.look[a]) * k;
        }
        let pitch = 0.34 + (self.t * 0.21).sin() * 0.1 * speed;
        self.cam.pitch += (pitch - self.cam.pitch) * k;

        // Pulses.
        let rate = self.director.pulse_rate();
        if rate > 0.0 && self.rng.chance(rate * dt) && !self.graph.edges.is_empty() {
            let focus = self.director.focus();
            let mut pick = self.rng.below(self.graph.edges.len());
            for _ in 0..14 {
                pick = self.rng.below(self.graph.edges.len());
                let e = &self.graph.edges[pick];
                match focus {
                    None => break,
                    Some(c) if self.graph.nodes[e.a].cat == c || self.graph.nodes[e.b].cat == c => {
                        break
                    }
                    _ => {}
                }
            }
            let reverse = self.rng.chance(0.5);
            let speed = self.rng.range(0.7, 1.2);
            self.pulses.push(Pulse {
                edge: pick,
                t: 0.0,
                speed,
                reverse,
                cascade: true,
            });
        }
        let mut arrived: Vec<(usize, bool)> = Vec::new();
        for p in &mut self.pulses {
            p.t += p.speed * dt * 1.5;
            if p.t >= 1.0 {
                arrived.push((p.edge, p.reverse));
            }
        }
        let cascade: Vec<bool> = self
            .pulses
            .iter()
            .filter(|p| p.t >= 1.0)
            .map(|p| p.cascade)
            .collect();
        self.pulses.retain(|p| p.t < 1.0);
        for ((edge, reverse), casc) in arrived.into_iter().zip(cascade) {
            let Some(e) = self.graph.edges.get(edge) else {
                continue;
            };
            let target = if reverse { e.a } else { e.b };
            self.graph.nodes[target].flash = self.graph.nodes[target].flash.max(1.4);
            if casc && self.graph.nodes[target].hub {
                let cat = self.graph.nodes[target].cat;
                self.burst(cat, false, 3);
            }
        }
        for s in &mut self.shocks {
            s.r += dt * 50.0;
            s.life -= dt * 0.9;
        }
        self.shocks.retain(|s| s.life > 0.0);

        // Head, mood and nerve fibers.
        if self.mood_timer != f32::MAX {
            self.mood_timer -= dt;
            if self.mood_timer <= 0.0 {
                self.mood = Mood::None;
                self.writing = false;
            }
        }
        if !self.lite {
            self.head_step(dt);
        }

        // Token rate from real token events.
        self.token_times.retain(|t| self.t - *t < 1.5);
        let measured = self.token_times.len() as f32 / 1.5;
        self.tok += (measured - self.tok) * (1.0 - (-dt * 4.0).exp());
        self.spark_t += dt;
        if self.spark_t > 0.25 {
            self.spark_t = 0.0;
            self.spark.push(self.tok);
            if self.spark.len() > 24 {
                self.spark.remove(0);
            }
        }
    }

    fn head_input(&self) -> HeadInput {
        let focus = self.director.focus().map(|c| self.hub_screen[c]);
        let recent = self
            .token_times
            .iter()
            .filter(|t| self.t - **t < 0.6)
            .count() as f32;
        HeadInput {
            state: self.director.state,
            mood: self.mood,
            focus,
            speech: (recent / 4.0).min(1.0),
            canvas_w: self.canvas.width(),
            canvas_h: self.canvas.height(),
            hubs: self.hub_screen,
        }
    }

    fn head_step(&mut self, dt: f32) {
        let input = self.head_input();
        let mut rng = self.rng.clone();
        let hit = self.head.update(dt, &input, &mut rng);
        // Nerve traffic follows the real flow of work.
        let state = self.director.state;
        let focus = self.director.focus();
        let rate = match (state, focus) {
            (AssistantState::Tool, Some(_)) => 4.0,
            (_, Some(_)) if self.writing => 6.0,
            (AssistantState::Thinking, _) => 9.0,
            (AssistantState::Speaking, _) => 3.0,
            (AssistantState::Error, _) => 0.8,
            _ => 0.0,
        };
        if rate > 0.0 && rng.chance(rate * dt) {
            match (state, focus) {
                (AssistantState::Tool, Some(c)) => self.head.spawn_fiber(c, -1.0, 1.0),
                (_, Some(c)) if self.writing => self.head.spawn_fiber(c, 1.0, 1.0),
                (AssistantState::Thinking, _) => {
                    let hub = rng.below(COUNT);
                    let dir = if rng.chance(0.5) { 1.0 } else { -1.0 };
                    self.head.spawn_fiber(hub, dir, rng.range(0.7, 1.2));
                }
                _ => {
                    let hub = rng.below(COUNT);
                    self.head.spawn_fiber(hub, 1.0, rng.range(0.7, 1.2));
                }
            }
        }
        self.rng = rng;
        for hub in hit {
            let idx = self.graph.hubs[hub];
            self.graph.nodes[idx].flash = self.graph.nodes[idx].flash.max(1.6);
            self.burst(hub, false, 3);
        }
    }

    /// Screen projection: `(x, y, depth, perspective)` in braille sub-pixels.
    pub(crate) fn project(&self, p: [f32; 3]) -> (f32, f32, f32, f32) {
        let c = &self.cam;
        let (w, h) = (self.canvas.width(), self.canvas.height());
        let s = w.min(h) * 0.38;
        let (px, py, pz) = (p[0] - c.look[0], p[1] - c.look[1], p[2] - c.look[2]);
        let (ca, sa, cb, sb) = (c.yaw.cos(), c.yaw.sin(), c.pitch.cos(), c.pitch.sin());
        let x = px * ca - pz * sa;
        let z = px * sa + pz * ca;
        let y = py * cb - z * sb;
        let z = py * sb + z * cb;
        let pr = 2.8 / (c.dist + z).max(0.35);
        (
            w / 2.0 + x * s * pr * 1.3,
            h / 2.0 + y * s * pr * 0.95,
            z,
            pr,
        )
    }

    fn node_color(&self, cat: usize, on: bool) -> Rgb {
        if on {
            COLORS[cat]
        } else {
            mix(ICE, COLORS[cat], 0.18)
        }
    }

    /// Renders one frame into `buf` over `area`.
    pub fn draw(&mut self, buf: &mut Buffer, area: Rect) {
        self.canvas
            .resize(area.width as usize, area.height as usize);
        self.canvas.clear();
        self.draw_network();
        if !self.lite {
            let assemble = self.assemble();
            let input = self.head_input();
            let color = state_color(self.director.state);
            let focus = self.director.focus();
            let mut rng = self.rng.clone();
            self.head.draw(
                &mut self.canvas,
                &input,
                color,
                self.quality,
                self.t,
                &mut rng,
                focus,
                assemble,
            );
            self.rng = rng;
        }
        self.draw_effects();
        self.draw_hud();
        let canvas = std::mem::replace(&mut self.canvas, Canvas::new(1, 1));
        canvas.render(buf, area, self.color_mode, self.scanlines);
        self.canvas = canvas;
    }

    /// Fraction of the network lit so far during boot (1.0 normally).
    fn reveal(&self) -> f32 {
        match self.boot {
            Some(t) => ((t - 0.9) / 2.3).clamp(0.0, 1.0),
            None => 1.0,
        }
    }

    /// 0..1 progress of the head assembling out of noise (1.0 normally).
    fn assemble(&self) -> f32 {
        match self.boot {
            Some(t) => ((t - 2.6) / 1.6).clamp(0.0, 1.0),
            None => 1.0,
        }
    }

    fn node_visible(&self, idx: usize, reveal: f32) -> bool {
        idx <= COUNT || crate::rng::hash_f32(idx as u64, 77) < reveal
    }

    fn net_alpha(&self) -> f32 {
        if self.view == ViewMode::Read {
            0.35
        } else {
            1.0
        }
    }

    fn draw_network(&mut self) {
        let alpha = self.net_alpha();
        let state = self.director.state;
        let focus = self.director.focus();
        let lit_all = self.director.all_lit();
        let t = self.t;

        // Dust with parallax.
        let dust = self.dust.clone();
        let n_dust = if self.lite {
            dust.len() / 3
        } else {
            dust.len()
        };
        for d in dust.iter().take(n_dust) {
            let (sx, sy, z, _) = self.project([d[0], d[1] + (t * 0.3 + d[3]).sin() * 0.05, d[2]]);
            self.canvas
                .dot(sx, sy, ICE, clamp(0.32 - z * 0.08, 0.08, 0.4) * alpha);
        }
        // Two orbital rings with tick marks.
        if !self.lite {
            for ring in 0..2 {
                let radius = 1.85;
                let tilt = if ring == 1 { 0.9f32 } else { -0.5 };
                let spin = if ring == 1 { t * 0.08 } else { -t * 0.05 };
                for a in 0..=160 {
                    let an = a as f32 / 160.0 * TAU + spin;
                    let (x, y0, z0) = (an.cos() * radius, 0.0f32, an.sin() * radius);
                    let y = y0 * tilt.cos() - z0 * tilt.sin();
                    let z = y0 * tilt.sin() + z0 * tilt.cos();
                    let (sx, sy, zz, _) = self.project([x, y, z]);
                    let tick = a % 10 == 0;
                    let i = clamp(0.3 - zz * 0.07, 0.06, 0.3) * if tick { 1.8 } else { 1.0 };
                    self.canvas.dot(sx, sy, ICE, i * alpha);
                    if tick {
                        self.canvas.dot(sx, sy - 1.0, ICE, i * alpha);
                    }
                }
            }
        }

        // Project nodes.
        let breathe = if self.reduced_motion { 0.0 } else { 1.0 };
        let proj: Vec<(f32, f32, f32, f32, f32)> = self
            .graph
            .nodes
            .iter()
            .map(|n| {
                let j = if n.hub || n.id.is_none() {
                    0.0
                } else if state == AssistantState::Thinking {
                    0.045
                } else {
                    0.022
                } * breathe;
                let s = self.cam.scale;
                let (sx, sy, z, p) = self.project([
                    n.pos[0] * s + (t * 0.8 + n.phase).sin() * j,
                    n.pos[1] * s + (t * 0.7 + n.phase).cos() * j,
                    n.pos[2] * s,
                ]);
                (sx, sy, z, p, clamp((1.5 - z) / 2.1, 0.18, 1.0))
            })
            .collect();

        for c in 0..COUNT {
            let p = proj[self.graph.hubs[c]];
            self.hub_screen[c] = (p.0, p.1);
        }

        // Edges.
        let edges = std::mem::take(&mut self.graph.edges);
        let reveal = self.reveal();
        for e in &edges {
            if !self.node_visible(e.a, reveal) || !self.node_visible(e.b, reveal) {
                continue;
            }
            let (a, b) = (&self.graph.nodes[e.a], &self.graph.nodes[e.b]);
            let (pa, pb) = (proj[e.a], proj[e.b]);
            let on = focus.is_some_and(|c| a.cat == c || b.cat == c) || lit_all;
            let mut col = self.node_color(a.cat, on);
            if state == AssistantState::Error && (e.a + e.b) % 3 == 0 {
                col = mix(col, RED, 0.6);
            }
            let d = (pa.4 + pb.4) / 2.0;
            let base = match e.kind {
                EdgeKind::Hub => 0.14 + d * 0.16,
                EdgeKind::Relation => 0.22 + d * 0.2,
                EdgeKind::Link => 0.2 + d * 0.15,
            };
            let i = if on { 0.55 + d * 0.2 } else { base } * alpha;
            let dash = if d < 0.45 { 3 } else { 0 };
            let end = e.grow.clamp(0.0, 1.0);
            self.curve(pa.0, pa.1, pb.0, pb.1, e.bend, col, i, dash, end);
        }
        self.graph.edges = edges;

        // Pulses with trails.
        for p in &self.pulses {
            let Some(e) = self.graph.edges.get(p.edge) else {
                continue;
            };
            let (mut a, mut b) = (proj[e.a], proj[e.b]);
            let mut bend = e.bend;
            if p.reverse {
                std::mem::swap(&mut a, &mut b);
                bend = -bend;
            }
            let col = mix(
                self.node_color(self.graph.nodes[e.a].cat, true),
                WHITE,
                0.35,
            );
            for k in 0..5 {
                let tt = (p.t - k as f32 * 0.035).clamp(0.0, 1.0);
                let (x, y) = bez(a.0, a.1, b.0, b.1, bend, tt);
                self.canvas.dot(x, y, col, (1.0 - k as f32 * 0.2) * alpha);
            }
        }

        // Shock waves.
        for s in &self.shocks {
            let (sx, sy, _, _, _) = proj[s.node.min(proj.len() - 1)];
            let col = self.node_color(self.graph.nodes[s.node.min(proj.len() - 1)].cat, true);
            let n = ((s.r * 3.0) as usize).max(12);
            for a in 0..n {
                let an = a as f32 / n as f32 * TAU;
                self.canvas.dot(
                    sx + an.cos() * s.r,
                    sy + an.sin() * s.r * 0.8,
                    col,
                    clamp(s.life, 0.0, 1.0) * 0.8 * alpha,
                );
            }
        }

        // Nodes.
        for (i, n) in self.graph.nodes.iter().enumerate() {
            if i == 0 || !self.node_visible(i, reveal) {
                continue;
            }
            let (sx, sy, _, p, d) = proj[i];
            let on = focus == Some(n.cat) || lit_all || n.flash > 0.3;
            let mut col = self.node_color(n.cat, on);
            if n.flash > 0.05 {
                col = mix(col, WHITE, (n.flash * 0.45).min(1.0));
            }
            if state == AssistantState::Error && n.hub {
                col = mix(col, RED, 0.6);
            }
            let inten = (d * if on { 1.0 } else { 0.75 }).min(1.0) * alpha;
            if n.hub {
                let r = n.r * p * (1.0 + n.flash.min(2.0) * 0.4) + (t * 2.0 + n.phase).sin() * 0.5;
                self.canvas
                    .circle(sx, sy, r.max(2.0) * 2.2, col, (inten * 1.1).min(1.0));
                self.canvas.disc(sx, sy, (r * 0.7).max(1.0), col, inten);
                for k in 0..4 {
                    let an = t * 0.9 + n.phase + k as f32 * PI / 2.0;
                    let rr = r.max(2.0) * 3.6;
                    self.canvas.dot(
                        sx + an.cos() * rr,
                        sy + an.sin() * rr * 0.8,
                        col,
                        inten * 0.9,
                    );
                }
                let label = format!("[{}]", self.lang.categories()[n.cat]);
                let lx = (sx / 2.0) as i32 - label.chars().count() as i32 / 2;
                let ly = (sy / 4.0) as i32 - 2;
                let lc = if on {
                    n.cat_color()
                } else {
                    mix(ICE, n.cat_color(), 0.3)
                };
                self.canvas
                    .text(lx, ly, &label, lc, (0.55 + d * 0.4) * alpha);
            } else {
                let r = n.r * p * (1.0 + n.flash.min(2.0) * 0.6) * 1.1;
                self.canvas.disc(sx, sy, r, col, inten);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn curve(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        bend: f32,
        c: Rgb,
        i: f32,
        dash: usize,
        end: f32,
    ) {
        let n = (((x1 - x0).abs() + (y1 - y0).abs()) * 1.1) as usize;
        let n = n.max(4);
        let last = (n as f32 * end) as usize;
        for s in 0..=last {
            if dash > 0 && s % dash == 1 {
                continue;
            }
            let (x, y) = bez(x0, y0, x1, y1, bend, s as f32 / n as f32);
            self.canvas.dot(x, y, c, i);
        }
    }
}

/// Quadratic bezier with a control point offset perpendicular to the chord.
pub fn bez(x0: f32, y0: f32, x1: f32, y1: f32, bend: f32, t: f32) -> (f32, f32) {
    let (mx, my) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let (qx, qy) = (mx - (y1 - y0) * bend, my + (x1 - x0) * bend);
    let u = 1.0 - t;
    (
        u * u * x0 + 2.0 * u * t * qx + t * t * x1,
        u * u * y0 + 2.0 * u * t * qy + t * t * y1,
    )
}

impl crate::graph::Node {
    pub(crate) fn cat_color(&self) -> Rgb {
        COLORS[self.cat.min(COUNT - 1)]
    }
}

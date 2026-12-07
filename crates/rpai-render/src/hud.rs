//! HUD overlay: corner brackets, status, log, counters, sparkline, chat
//! panel and prompt line. Plus the calm glitch effect.

use rpai_proto::AssistantState;

use crate::{
    chat::{LineKind, Role},
    color::{mix, Rgb, ICE, RED},
    scene::{state_color, Scene, ViewMode},
};

const SPARK: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
const DIM: Rgb = [90.0, 140.0, 150.0];
const BRACKET: Rgb = [110.0, 175.0, 185.0];

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

impl Scene {
    pub(crate) fn draw_effects(&mut self) {
        if self.reduced_motion {
            return;
        }
        let error = self.state() == AssistantState::Error;
        let rows = self.canvas.rows;
        let cols = self.canvas.cols;
        if rows < 8 {
            return;
        }
        let p = if error { 0.12 } else { 0.004 };
        if self.rng.chance(p) {
            let r0 = 2 + self.rng.below(rows - 5);
            let h = 1 + self.rng.below(3);
            let shift = if self.rng.chance(0.5) { -1 } else { 1 } * (1 + self.rng.below(5) as i8);
            for r in r0..(r0 + h).min(rows - 2) {
                self.canvas.row_shift[r] = shift;
            }
        }
        let corrupt = if error {
            10
        } else {
            usize::from(self.rng.chance(0.01))
        };
        for _ in 0..corrupt {
            let x = self.rng.below(cols) as i32;
            let y = 2 + self.rng.below(rows - 4) as i32;
            let ch = *self.rng.pick(&[
                '▓', '▒', '░', '#', '$', '%', '&', '@', '!', '?', '<', '>', '/', '\\', '┼', '╳',
            ]);
            let col = if self.rng.chance(0.5) {
                RED
            } else {
                crate::category::COLORS[self.rng.below(crate::category::COUNT)]
            };
            let i = self.rng.range(0.5, 1.0);
            self.canvas.corrupt(x, y, ch, col, i);
        }
    }

    pub(crate) fn draw_hud(&mut self) {
        let cols = self.canvas.cols as i32;
        let rows = self.canvas.rows as i32;
        if cols < 20 || rows < 6 {
            return;
        }
        let state = self.state();
        let sc = state_color(state);

        if let Some(t) = self.boot_time() {
            self.draw_post(t);
        }

        // Chat panel first, so HUD text can sit on top of it.
        self.draw_chat_panel(cols, rows);

        // Corner brackets.
        self.canvas.text(0, 0, "┏━━", BRACKET, 0.8);
        self.canvas.text(cols - 3, 0, "━━┓", BRACKET, 0.8);
        self.canvas.text(0, rows - 1, "┗━━", BRACKET, 0.8);
        self.canvas.text(cols - 3, rows - 1, "━━┛", BRACKET, 0.8);

        // Title.
        let title = format!("· lattice/01 · {} · {}", self.host, self.model);
        let name = self.bot_name.clone();
        self.canvas.text(4, 0, &name, [220.0, 235.0, 240.0], 1.0);
        let avail = (cols - 4 - name.chars().count() as i32 - 14).max(0) as usize;
        self.canvas.text(
            5 + name.chars().count() as i32,
            0,
            &truncate(&title, avail),
            DIM,
            0.75,
        );

        // State label.
        let label = if self.connected {
            format!(" {} ", self.lang.state(state))
        } else {
            format!(" {} ", self.lang.connecting())
        };
        let lw = label.chars().count() as i32;
        let blink = if (self.t * 5.0).sin() > -0.4 {
            1.0
        } else {
            0.55
        };
        self.canvas.put(cols - lw - 6, 0, '▌', sc, 1.0);
        self.canvas.text(cols - lw - 5, 0, &label, sc, blink);

        // Counters.
        let rows_c = [
            (self.lang.neurons(), self.graph.entity_count()),
            (self.lang.synapses(), self.graph.edges.len()),
            (self.lang.fibers(), self.head.fibers.len()),
        ];
        for (i, (name, n)) in rows_c.iter().enumerate() {
            let line = format!("{name:<9}{n:>5}");
            self.canvas.text(cols - 16, 2 + i as i32, &line, DIM, 0.7);
        }

        let search = if self.search_on { "web:on" } else { "web:off" };
        self.canvas.text(cols - 16, 6, search, DIM, 0.6);

        // Event log, older lines fade.
        let count = self.logs.len().max(1) as f32;
        let lines: Vec<(String, bool)> = self
            .logs
            .iter()
            .map(|l| (truncate(&l.text, 34), l.error))
            .collect();
        for (i, (text, error)) in lines.iter().enumerate() {
            let col = if *error { RED } else { [130.0, 190.0, 200.0] };
            self.canvas.text(
                2,
                3 + i as i32,
                text,
                col,
                0.25 + 0.7 * (i as f32 + 1.0) / count,
            );
        }

        // tok/s + sparkline above the prompt.
        let spark_y = rows - 3;
        let tps = if self.tok > 0.05 { self.tok } else { 0.0 };
        self.canvas
            .text(cols - 38, spark_y, &format!("tok/s {tps:>4.1}"), DIM, 0.75);
        let top = self.spark.iter().cloned().fold(1.0f32, f32::max);
        let spark = self.spark.clone();
        for (i, v) in spark.iter().enumerate() {
            let level = ((v / top) * 7.0).round().clamp(0.0, 7.0) as usize;
            self.canvas
                .put(cols - 27 + i as i32, spark_y, SPARK[level], sc, 0.85);
        }

        // Prompt line.
        let cursor = if (self.t * 8.0).sin() > 0.0 {
            '▊'
        } else {
            ' '
        };
        let (line, col) = if state == AssistantState::Speaking && self.prompt.is_empty() {
            let tail: String = self
                .speak_tail
                .chars()
                .rev()
                .take((cols - 16).max(0) as usize)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            (
                format!("{} › {}{cursor}", self.bot_name, tail.replace('\n', " ")),
                [215.0, 240.0, 235.0],
            )
        } else {
            (
                format!("{} › {}{cursor}", self.user_name, self.prompt),
                [140.0, 195.0, 205.0],
            )
        };
        let width = (cols - 8).max(0) as usize;
        let shown = if line.chars().count() > width {
            line.chars().skip(line.chars().count() - width).collect()
        } else {
            line
        };
        self.canvas.text_solid(4, rows - 2, &shown, col, 0.95);
    }

    fn draw_chat_panel(&mut self, cols: i32, rows: i32) {
        let (x, y, w, h) = match self.view {
            ViewMode::Read => (2, 2, cols - 4, rows - 5),
            ViewMode::Show => {
                let w = ((cols * 40) / 100).clamp(24, 60).min(cols - 4);
                let y = 3 + 8 + 1;
                (2, y, w, rows - 5 - y)
            }
        };
        if h < 3 || w < 16 || self.chat.msgs.is_empty() {
            return;
        }
        self.canvas.panel(x - 1, y - 1, w + 2, h + 2);
        let inner = (w - 2) as usize;
        let lines = self.chat.lines(inner);
        let total = lines.len();
        let max_scroll = total.saturating_sub(h as usize);
        self.chat.scroll = self.chat.scroll.min(max_scroll);
        let end = total - self.chat.scroll;
        let start = end.saturating_sub(h as usize);
        let bot = self.bot_name.clone();
        let user = self.user_name.clone();
        for (row, (kind, text)) in lines[start..end].iter().enumerate() {
            let yy = y + row as i32;
            match kind {
                LineKind::Header(Role::User) => {
                    self.canvas
                        .text(x, yy, &format!("{user} ›"), [255.0, 105.0, 165.0], 0.9)
                }
                LineKind::Header(Role::Assistant) => self.canvas.text(
                    x,
                    yy,
                    &format!("{bot} ›"),
                    state_color(AssistantState::Speaking),
                    0.9,
                ),
                LineKind::Text => self
                    .canvas
                    .text(x + 1, yy, text, [200.0, 225.0, 230.0], 0.95),
                LineKind::Code => self.canvas.text_solid(
                    x + 1,
                    yy,
                    text,
                    mix(ICE, [245.0, 215.0, 90.0], 0.5),
                    0.9,
                ),
            }
        }
        if self.chat.scroll > 0 {
            self.canvas.text(x + w - 8, y + h, "▼ more", DIM, 0.8);
        }
    }
}

impl Scene {
    pub(crate) fn boot_time(&self) -> Option<f32> {
        self.boot
    }

    /// Fake POST listing with real figures from the loaded graph.
    fn draw_post(&mut self, t: f32) {
        let lines = [
            format!("{} BIOS v2  lattice/01", self.bot_name),
            format!("host     {}  [ok]", self.host),
            format!("model    {}  [ok]", self.model),
            format!("lattice  {} neurons", self.graph.entity_count()),
            format!("synapses {} linked", self.graph.edges.len()),
            "nerve ports 6/6  [ok]".to_string(),
            "head     assembling...".to_string(),
        ];
        for (i, line) in lines.iter().enumerate() {
            if t > i as f32 * 0.35 {
                self.canvas
                    .text_solid(4, 2 + i as i32, line, [130.0, 200.0, 190.0], 0.9);
            }
        }
        if t > 4.0 {
            self.canvas
                .text_solid(4, 10, "ready.", [110.0, 235.0, 175.0], 1.0);
        }
        self.canvas.text(
            4,
            (self.canvas.rows as i32 - 4).max(11),
            "press any key to skip",
            DIM,
            0.5,
        );
    }
}

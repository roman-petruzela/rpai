//! Two layers over a character grid: a braille layer (2x4 sub-pixels per
//! cell) for thin lines, nodes and particles, and an overlay layer of glyphs
//! (head, text, HUD) that takes precedence.

use ratatui_core::{buffer::Buffer, layout::Rect, style::Style};

use crate::color::{to_color, ColorMode, Rgb, BG};

const BRAILLE: [[u8; 2]; 4] = [[1, 8], [2, 16], [4, 32], [64, 128]];

pub struct Canvas {
    pub cols: usize,
    pub rows: usize,
    bits: Vec<u8>,
    bcol: Vec<Rgb>,
    bint: Vec<f32>,
    och: Vec<char>,
    ocol: Vec<Rgb>,
    /// Cells with a darkened backing (chat panel).
    panel: Vec<bool>,
    /// Per-row horizontal glitch shift in cells (0 = none).
    pub row_shift: Vec<i8>,
}

impl Canvas {
    pub fn new(cols: usize, rows: usize) -> Self {
        let n = cols * rows;
        Self {
            cols,
            rows,
            bits: vec![0; n],
            bcol: vec![[0.0; 3]; n],
            bint: vec![0.0; n],
            och: vec!['\0'; n],
            ocol: vec![[0.0; 3]; n],
            panel: vec![false; n],
            row_shift: vec![0; rows],
        }
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        if cols != self.cols || rows != self.rows {
            *self = Self::new(cols, rows);
        }
    }

    pub fn clear(&mut self) {
        self.bits.fill(0);
        self.bint.fill(0.0);
        self.och.fill('\0');
        self.panel.fill(false);
        self.row_shift.fill(0);
    }

    /// Width in braille sub-pixels.
    pub fn width(&self) -> f32 {
        (self.cols * 2) as f32
    }

    /// Height in braille sub-pixels.
    pub fn height(&self) -> f32 {
        (self.rows * 4) as f32
    }

    pub fn dot(&mut self, px: f32, py: f32, col: Rgb, intensity: f32) {
        if px < 0.0 || py < 0.0 {
            return;
        }
        let (px, py) = (px as usize, py as usize);
        if px >= self.cols * 2 || py >= self.rows * 4 {
            return;
        }
        let k = (py >> 2) * self.cols + (px >> 1);
        self.bits[k] |= BRAILLE[py & 3][px & 1];
        if intensity > self.bint[k] {
            self.bint[k] = intensity;
            self.bcol[k] = col;
        }
    }

    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, col: Rgb, intensity: f32) {
        let n = (x1 - x0).abs().max((y1 - y0).abs()) as usize;
        for s in 0..=n {
            let t = if n == 0 { 0.0 } else { s as f32 / n as f32 };
            self.dot(x0 + (x1 - x0) * t, y0 + (y1 - y0) * t, col, intensity);
        }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, col: Rgb, intensity: f32) {
        let n = ((r * 6.0) as usize).max(14);
        for a in 0..n {
            let an = a as f32 / n as f32 * std::f32::consts::TAU;
            self.dot(cx + an.cos() * r, cy + an.sin() * r, col, intensity);
        }
    }

    pub fn disc(&mut self, cx: f32, cy: f32, r: f32, col: Rgb, intensity: f32) {
        if r < 1.1 {
            self.dot(cx, cy, col, intensity);
            return;
        }
        let ri = r.ceil() as i32;
        for dy in -ri..=ri {
            for dx in -ri..=ri {
                if (dx * dx + dy * dy) as f32 <= r * r {
                    self.dot(cx + dx as f32, cy + dy as f32, col, intensity);
                }
            }
        }
    }

    /// Writes a glyph at a character cell. Colour is scaled by `intensity`.
    pub fn put(&mut self, cx: i32, cy: i32, ch: char, col: Rgb, intensity: f32) {
        if cx < 0 || cy < 0 || cx as usize >= self.cols || cy as usize >= self.rows {
            return;
        }
        let k = cy as usize * self.cols + cx as usize;
        self.och[k] = ch;
        self.ocol[k] = [col[0] * intensity, col[1] * intensity, col[2] * intensity];
    }

    pub fn text(&mut self, cx: i32, cy: i32, s: &str, col: Rgb, intensity: f32) {
        for (i, ch) in s.chars().enumerate() {
            if ch != ' ' {
                self.put(cx + i as i32, cy, ch, col, intensity);
            }
        }
    }

    /// Like `text` but also writes spaces, hiding the network behind it.
    pub fn text_solid(&mut self, cx: i32, cy: i32, s: &str, col: Rgb, intensity: f32) {
        for (i, ch) in s.chars().enumerate() {
            self.put(cx + i as i32, cy, ch, col, intensity);
        }
    }

    /// Marks a rectangle as a dark panel: braille behind it is hidden.
    pub fn panel(&mut self, x: i32, y: i32, w: i32, h: i32) {
        for yy in y.max(0)..(y + h).min(self.rows as i32) {
            for xx in x.max(0)..(x + w).min(self.cols as i32) {
                let k = yy as usize * self.cols + xx as usize;
                self.panel[k] = true;
            }
        }
    }

    /// Replaces random cells with corruption glyphs (used by the error glitch).
    pub fn corrupt(&mut self, cx: i32, cy: i32, ch: char, col: Rgb, intensity: f32) {
        self.put(cx, cy, ch, col, intensity);
    }

    /// Cell glyph, colour and whether a panel backs it. `None` when empty.
    fn cell(&self, k: usize) -> Option<(char, Rgb)> {
        let o = self.och[k];
        if o != '\0' {
            if o == ' ' {
                return None;
            }
            return Some((o, self.ocol[k]));
        }
        if self.panel[k] || self.bits[k] == 0 {
            return None;
        }
        let ch = char::from_u32(0x2800 + u32::from(self.bits[k]))?;
        let i = self.bint[k];
        let c = self.bcol[k];
        Some((ch, [c[0] * i, c[1] * i, c[2] * i]))
    }

    /// Draws the canvas into `buf` at `area`. Odd rows are dimmed slightly
    /// when `scanlines` is set. Rows with a glitch shift get a red/cyan tint
    /// on the shifted edge.
    pub fn render(&self, buf: &mut Buffer, area: Rect, mode: ColorMode, scanlines: bool) {
        let bg = to_color(BG, mode);
        let mut symbol = [0u8; 4];
        for row in 0..self.rows.min(area.height as usize) {
            let shift = i32::from(self.row_shift[row]);
            let dim = if scanlines && row % 2 == 1 { 0.82 } else { 1.0 };
            for col in 0..self.cols.min(area.width as usize) {
                let src = col as i32 - shift;
                let cell = buf.cell_mut((area.x + col as u16, area.y + row as u16));
                let Some(cell) = cell else { continue };
                cell.set_bg(bg);
                if src < 0 || src as usize >= self.cols {
                    cell.set_symbol(" ");
                    continue;
                }
                match self.cell(row * self.cols + src as usize) {
                    Some((ch, c)) => {
                        let mut c = [c[0] * dim, c[1] * dim, c[2] * dim];
                        if shift != 0 && (col as i32 - shift == 0 || col == self.cols - 1) {
                            c = if shift > 0 {
                                [255.0, 40.0, 90.0]
                            } else {
                                [40.0, 230.0, 255.0]
                            };
                        }
                        cell.set_symbol(ch.encode_utf8(&mut symbol));
                        cell.set_style(Style::default().fg(to_color(c, mode)).bg(bg));
                    }
                    None => {
                        cell.set_symbol(" ");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::WHITE;

    #[test]
    fn dot_sets_braille_bit() {
        let mut c = Canvas::new(2, 1);
        c.dot(0.0, 0.0, WHITE, 1.0);
        c.dot(1.0, 3.0, WHITE, 1.0);
        assert_eq!(c.bits[0], 1 | 128);
        let (ch, _) = c.cell(0).expect("cell");
        assert_eq!(ch, '\u{2881}');
    }

    #[test]
    fn overlay_wins_over_braille() {
        let mut c = Canvas::new(1, 1);
        c.dot(0.0, 0.0, WHITE, 1.0);
        c.put(0, 0, 'X', WHITE, 1.0);
        assert_eq!(c.cell(0).map(|x| x.0), Some('X'));
    }

    #[test]
    fn panel_hides_braille_only() {
        let mut c = Canvas::new(1, 1);
        c.dot(0.0, 0.0, WHITE, 1.0);
        c.panel(0, 0, 1, 1);
        assert!(c.cell(0).is_none());
        c.put(0, 0, 'a', WHITE, 1.0);
        assert!(c.cell(0).is_some());
    }

    #[test]
    fn out_of_bounds_is_ignored() {
        let mut c = Canvas::new(2, 2);
        c.dot(-1.0, 0.0, WHITE, 1.0);
        c.dot(100.0, 100.0, WHITE, 1.0);
        c.put(-1, 5, 'x', WHITE, 1.0);
        assert!(c.bits.iter().all(|b| *b == 0));
    }
}

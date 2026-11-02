//! Procedurally rendered ASCII-art head.
//!
//! Each character cell is computed from a small geometric model: a lit head
//! with a narrowing jaw (brightness mapped to a density ramp of characters),
//! recessed eye sockets with glowing pupils, brows, nose and a mouth drawn
//! with slope-aware strokes, plus a rotating holographic ring. Geometry uses
//! normalized coordinates (x and y in -1..1, y down, visually square), so
//! the head scales to any size and gains detail when it is larger.
//!
//! Expressions are parameter sets. The speaking mouth alternates openings;
//! it is not lip-synchronised, because the audio pipeline provides no
//! phoneme or timing data.

use ratatui::style::Color;
use std::f32::consts::TAU;

/// Terminal cells are roughly twice as tall as they are wide.
pub const CELL_ASPECT: f32 = 2.0;

/// Character density ramp from darkest to brightest.
const RAMP: [char; 9] = ['.', ':', '-', '=', '+', '*', '#', '%', '@'];

const HEAD_RX: f32 = 0.62;
const HEAD_RY: f32 = 0.86;
const RING_RADIUS: f32 = 0.97;
const EYE_X: f32 = 0.23;
const EYE_Y: f32 = -0.1;
const MOUTH_Y: f32 = 0.47;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaceState {
    Idle,
    Listening,
    Thinking,
    Searching,
    Speaking,
    Success,
    Error,
}

impl FaceState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::Listening => "LISTENING",
            Self::Thinking => "THINKING",
            Self::Searching => "SEARCHING",
            Self::Speaking => "SPEAKING",
            Self::Success => "DONE",
            Self::Error => "ERROR",
        }
    }

    pub fn color(self) -> Color {
        match self {
            Self::Idle => crate::ui::ACCENT,
            Self::Listening => crate::ui::USER,
            Self::Thinking => crate::ui::WARN,
            Self::Searching => crate::ui::SCAN,
            Self::Speaking => crate::ui::ACCENT,
            Self::Success => crate::ui::SUCCESS,
            Self::Error => crate::ui::ERROR,
        }
    }
}

/// One character cell. `glyph == ' '` means empty.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    pub glyph: char,
    /// Brightness from 0 to 1.
    pub light: f32,
    /// Emissive parts (pupils, ring, data band) are drawn brighter and whiter.
    pub glow: bool,
}

const EMPTY: Cell = Cell {
    glyph: ' ',
    light: 0.0,
    glow: false,
};

fn cell(glyph: char, light: f32) -> Cell {
    Cell {
        glyph,
        light,
        glow: false,
    }
}

fn glowing(glyph: char, light: f32) -> Cell {
    Cell {
        glyph,
        light,
        glow: true,
    }
}

#[derive(Clone, Copy)]
enum Mouth {
    /// A stroke; positive `curve` smiles, negative frowns.
    Line { curve: f32, width: f32, shift: f32 },
    /// Open, rounded mouth; `open` from 0 to 1.
    Open { open: f32, width: f32 },
    /// Wide open smile with a flat top edge.
    Grin { width: f32 },
}

#[derive(Clone, Copy, PartialEq)]
enum Glitch {
    Rare,
    Constant,
}

struct Expression {
    /// Pupil offset, -1..1 on each axis.
    gaze: (f32, f32),
    /// Eye opening per eye; 1 is normal, below 0.25 is closed.
    open: [f32; 2],
    pupil: f32,
    /// Brow height offset per eye (negative = raised).
    brow_lift: [f32; 2],
    /// Positive lowers the inner brow ends (anger, focus).
    brow_tilt: f32,
    mouth: Mouth,
    /// Ring rotation in turns.
    ring_phase: f32,
    ring_arc: f32,
    scan: Option<f32>,
    glitch: Glitch,
}

fn phase(tick: u64, period: u64, frames: u64) -> u64 {
    (tick / period) % frames
}

/// Natural-looking blink: two ticks closed, at uneven intervals.
pub fn is_blinking(tick: u64) -> bool {
    matches!(tick % 53, 0 | 1) || matches!(tick % 131, 0 | 1)
}

/// Deterministic pseudo-random number (SplitMix64).
fn noise(seed: u64) -> u64 {
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn unit_noise(seed: u64) -> f32 {
    (noise(seed) % 2001) as f32 / 1000.0 - 1.0
}

fn expression(state: FaceState, tick: u64) -> Expression {
    let t = tick as f32;
    let drift = (0.6 * (t / 29.0).sin(), 0.3 * (t / 41.0).sin());
    let blink = if is_blinking(tick) { 0.0 } else { 1.0 };
    let base = Expression {
        gaze: drift,
        open: [blink, blink],
        pupil: 1.0,
        brow_lift: [0.0, 0.0],
        brow_tilt: 0.0,
        mouth: Mouth::Line {
            curve: 0.03,
            width: 0.17,
            shift: 0.0,
        },
        ring_phase: t * 0.003,
        ring_arc: 0.05,
        scan: None,
        glitch: Glitch::Rare,
    };
    match state {
        FaceState::Idle => base,
        FaceState::Listening => Expression {
            gaze: (0.0, -0.1),
            open: [1.25, 1.25],
            brow_lift: [-0.035, -0.035],
            mouth: Mouth::Line {
                curve: 0.0,
                width: 0.13,
                shift: 0.0,
            },
            ring_phase: t * 0.006,
            ..base
        },
        FaceState::Thinking => {
            let side = if phase(tick, 15, 2) == 0 { -1.0 } else { 1.0 };
            let raised = if side < 0.0 {
                [-0.05, 0.0]
            } else {
                [0.0, -0.05]
            };
            Expression {
                gaze: (0.8 * side, -0.9),
                open: if side < 0.0 { [1.0, 0.6] } else { [0.6, 1.0] },
                brow_lift: raised,
                mouth: Mouth::Line {
                    curve: -0.01,
                    width: 0.11,
                    shift: 0.06 * side,
                },
                ring_phase: t * 0.02,
                ring_arc: 0.08,
                ..base
            }
        }
        FaceState::Searching => Expression {
            gaze: ((t * 0.35).sin(), 0.0),
            open: [0.7, 0.7],
            brow_tilt: 0.4,
            mouth: Mouth::Line {
                curve: 0.0,
                width: 0.15,
                shift: 0.0,
            },
            ring_phase: t * 0.04,
            ring_arc: 0.1,
            scan: Some(((t * 0.06) % 2.0 - 1.0) * 0.9),
            ..base
        },
        FaceState::Speaking => Expression {
            mouth: Mouth::Open {
                open: [0.2, 0.7, 1.0, 0.5][phase(tick, 2, 4) as usize],
                width: 0.19,
            },
            ring_phase: t * 0.01,
            ring_arc: 0.07,
            ..base
        },
        FaceState::Success => Expression {
            gaze: (0.0, -0.6),
            open: [0.35, 0.35],
            brow_lift: [-0.04, -0.04],
            mouth: Mouth::Grin { width: 0.3 },
            ring_phase: t * 0.015,
            ring_arc: 0.1,
            ..base
        },
        FaceState::Error => Expression {
            gaze: (0.4 * unit_noise(tick / 2), 0.3 * unit_noise(tick / 2 + 7)),
            open: [1.3, 1.3],
            pupil: 0.6,
            brow_lift: [0.01, 0.01],
            brow_tilt: 0.9,
            mouth: Mouth::Line {
                curve: -0.07,
                width: 0.2,
                shift: 0.0,
            },
            ring_phase: (noise(tick / 3) % 1000) as f32 / 1000.0,
            ring_arc: 0.04,
            glitch: Glitch::Constant,
            ..base
        },
    }
}

/// Distances between neighbouring cell centres, in normalized units.
struct Grid {
    sx: f32,
    sy: f32,
}

impl Grid {
    fn on_row(&self, y: f32, target: f32) -> bool {
        (y - target).abs() <= self.sy * 0.5
    }
}

/// Half-width of the head at height `y`, with a narrowing jaw.
fn head_half_width(y: f32) -> Option<(f32, f32)> {
    let t = y / HEAD_RY;
    if t.abs() > 1.0 {
        return None;
    }
    let jaw = if y > 0.2 {
        let k = (y - 0.2) / (HEAD_RY - 0.2);
        1.0 - 0.38 * k * k
    } else {
        1.0
    };
    Some((HEAD_RX * jaw * (1.0 - t * t).sqrt(), HEAD_RX * jaw))
}

/// Head surface brightness: a key light from the upper left, a soft
/// ambient term and a cool rim light that keeps the shadowed side's
/// contour readable.
fn surface_light(x: f32, y: f32, radius_x: f32) -> f32 {
    let nx = x / radius_x;
    let ny = y / HEAD_RY;
    let nz = (1.0 - nx * nx - ny * ny).max(0.0).sqrt();
    let (lx, ly, lz) = (-0.45_f32, -0.55_f32, 0.7_f32);
    let norm = (lx * lx + ly * ly + lz * lz).sqrt();
    let key = ((nx * lx + ny * ly + nz * lz) / norm).max(0.0).powf(0.8);
    let rim = if nz < 0.45 && nx > 0.0 {
        0.25 * (1.0 - nz / 0.45)
    } else {
        0.0
    };
    (0.2 + 0.68 * key + rim).min(0.95)
}

fn ramp(light: f32) -> char {
    let index = (light.clamp(0.0, 1.0) * (RAMP.len() - 1) as f32).round() as usize;
    RAMP[index]
}

/// Picks a stroke character from the visual slope of a line.
fn stroke(slope: f32, flat: char) -> char {
    if slope.abs() < 0.3 {
        flat
    } else if slope > 0.0 {
        '\\'
    } else {
        '/'
    }
}

fn ring(x: f32, y: f32, grid: &Grid, expr: &Expression) -> Cell {
    let r = (x * x + y * y).sqrt();
    let angle = y.atan2(x);
    // One cell thick in every direction.
    let half = 0.55 * ((grid.sx * angle.cos()).powi(2) + (grid.sy * angle.sin()).powi(2)).sqrt();
    if (r - RING_RADIUS).abs() > half {
        return EMPTY;
    }
    let turn = (angle / TAU).rem_euclid(1.0);
    for k in 0..3 {
        let centre = (expr.ring_phase + k as f32 / 3.0).rem_euclid(1.0);
        let distance = (turn - centre).abs().min(1.0 - (turn - centre).abs());
        if distance < expr.ring_arc / 2.0 {
            let leading = distance < expr.ring_arc / 6.0;
            return glowing(
                if leading { '*' } else { '+' },
                if leading { 1.0 } else { 0.75 },
            );
        }
    }
    if (turn * 48.0).fract() < 0.22 {
        cell('.', 0.35)
    } else {
        EMPTY
    }
}

/// Eye socket, eyelid and pupil for the eye centred at `ex`.
fn eye(x: f32, y: f32, ex: f32, open: f32, grid: &Grid, expr: &Expression) -> Option<Cell> {
    let rx = 0.12;
    if open < 0.25 {
        let on_lid = grid.on_row(y, EYE_Y) && (x - ex).abs() <= rx;
        return on_lid.then(|| cell('-', 0.55));
    }
    let ry = (0.06 * open).max(grid.sy * 0.5);
    if ((x - ex) / rx).powi(2) + ((y - EYE_Y) / ry).powi(2) > 1.0 {
        return None;
    }
    let (px, py) = (ex + expr.gaze.0 * 0.05, EYE_Y + expr.gaze.1 * 0.03);
    let distance = ((x - px).powi(2) + (y - py).powi(2)).sqrt();
    let pupil = (0.028 * expr.pupil).max(grid.sx * 0.6);
    let iris = (0.06 * expr.pupil).max(pupil + grid.sx);
    Some(if distance < pupil {
        glowing('@', 1.0)
    } else if distance < iris {
        glowing('o', 0.8)
    } else {
        EMPTY
    })
}

fn brow(x: f32, y: f32, ex: f32, lift: f32, grid: &Grid, expr: &Expression) -> Option<Cell> {
    let half = 0.16;
    let u = (x - ex) / half;
    if u.abs() > 1.0 {
        return None;
    }
    // +1 when moving towards the nose.
    let inward = if ex < 0.0 { u } else { -u };
    let tilt = expr.brow_tilt * 0.05;
    let target = EYE_Y - 0.17 + lift - 0.035 * (1.0 - u * u) + tilt * inward;
    if !grid.on_row(y, target) {
        return None;
    }
    let slope = (0.07 * u + tilt * if ex < 0.0 { 1.0 } else { -1.0 }) / half;
    Some(cell(stroke(slope, '='), 0.3))
}

fn mouth(x: f32, y: f32, grid: &Grid, shape: Mouth) -> Option<Cell> {
    match shape {
        Mouth::Line {
            curve,
            width,
            shift,
        } => {
            let u = (x - shift) / width;
            if u.abs() > 1.0 {
                return None;
            }
            let line = MOUTH_Y + curve * (0.5 - u * u);
            if grid.on_row(y, line) {
                // The flat part is a dark groove; sloped corners get strokes.
                let slope = -2.0 * curve * u / width;
                return Some(match stroke(slope, ' ') {
                    ' ' => EMPTY,
                    corner => cell(corner, 0.4),
                });
            }
            None
        }
        Mouth::Open { open, width } => {
            let ry = (0.11 * open).max(grid.sy * 0.5);
            let d = (x / width).powi(2) + ((y - MOUTH_Y) / ry).powi(2);
            if d > 1.0 {
                return None;
            }
            let top = MOUTH_Y - ry;
            Some(if open > 0.45 && y - top < grid.sy {
                cell('"', 0.6)
            } else {
                EMPTY
            })
        }
        Mouth::Grin { width } => {
            let top = MOUTH_Y - 0.03;
            let inside = y >= top && (x / width).powi(2) + ((y - top) / 0.15).powi(2) <= 1.0;
            if !inside {
                return None;
            }
            Some(if y - top < grid.sy {
                cell('"', 0.7)
            } else {
                EMPTY
            })
        }
    }
}

fn shade_cell(x: f32, y: f32, tick: u64, col: usize, grid: &Grid, expr: &Expression) -> Cell {
    let Some((_, radius_x)) = head_half_width(y).filter(|(half, _)| x.abs() <= *half) else {
        return ring(x, y, grid, expr);
    };

    if let Some(band) = expr.scan {
        if grid.on_row(y, band) {
            let bit = if (col as u64 + tick).is_multiple_of(2) {
                '1'
            } else {
                '0'
            };
            return glowing(bit, 1.0);
        }
    }

    for (index, ex) in [-EYE_X, EYE_X].into_iter().enumerate() {
        if let Some(found) = eye(x, y, ex, expr.open[index], grid, expr) {
            return found;
        }
        if let Some(found) = brow(x, y, ex, expr.brow_lift[index], grid, expr) {
            return found;
        }
    }
    if let Some(found) = mouth(x, y, grid, expr.mouth) {
        return found;
    }

    let mut light = surface_light(x, y, radius_x);
    // Recessed eye sockets, darkest in the middle.
    for ex in [-EYE_X, EYE_X] {
        let d = ((x - ex) / 0.18).powi(2) + ((y - EYE_Y) / 0.12).powi(2);
        if d < 1.0 {
            light *= 0.35 + 0.65 * d;
        }
    }
    // Shadow along the right side of the nose bridge and under its tip.
    if (x - 0.03).abs() < 0.025 && (-0.04..0.2).contains(&y) {
        light *= 0.7;
    }
    if x.abs() < 0.07 && (0.2..0.27).contains(&y) {
        light *= 0.75;
    }
    for nostril in [-0.045, 0.045] {
        if (x - nostril).abs() <= grid.sx * 0.5 && grid.on_row(y, 0.24) {
            return cell(',', 0.35);
        }
    }
    // Shading around the mouth gives the lips some volume.
    let lip = ((x / 0.26).powi(2) + ((y - MOUTH_Y) / 0.1).powi(2)).sqrt();
    if lip < 1.0 {
        light *= 0.75 + 0.25 * lip;
    }
    cell(ramp(light), light)
}

/// Rare, brief glitches: a few rows slip sideways and flicker into data.
/// Constant short bursts in the error state.
fn glitch(grid: &mut [Vec<Cell>], mode: Glitch, tick: u64) {
    let active = match mode {
        Glitch::Constant => tick % 7 < 2,
        Glitch::Rare => tick % 211 < 3,
    };
    if !active {
        return;
    }
    let odds = if mode == Glitch::Constant { 5 } else { 4 };
    for (index, row) in grid.iter_mut().enumerate() {
        let roll = noise(tick.wrapping_mul(131) ^ index as u64);
        if !roll.is_multiple_of(odds) {
            continue;
        }
        let shift = (1 + (roll >> 8) as usize % 2).min(row.len());
        if (roll >> 16).is_multiple_of(2) {
            row.rotate_right(shift);
        } else {
            row.rotate_left(shift);
        }
        for (column, c) in row.iter_mut().enumerate() {
            if c.glyph != ' ' && noise(roll ^ column as u64).is_multiple_of(3) {
                *c = glowing(if column % 2 == 0 { '1' } else { '0' }, 0.9);
            }
        }
    }
}

/// Renders the head into at most `max_rows` x `max_cols` cells, keeping it
/// proportional for the given cell aspect ratio. All rows have equal length.
pub fn render(
    state: FaceState,
    tick: u64,
    max_rows: usize,
    max_cols: usize,
    aspect: f32,
) -> Vec<Vec<Cell>> {
    let rows = (max_rows as f32).min(max_cols as f32 / aspect).floor() as usize;
    if rows < 5 {
        return Vec::new();
    }
    let cols = ((rows as f32 * aspect).round() as usize).min(max_cols);
    let grid = Grid {
        sx: 2.0 / cols as f32,
        sy: 2.0 / rows as f32,
    };
    let expr = expression(state, tick);

    let mut cells: Vec<Vec<Cell>> = (0..rows)
        .map(|r| {
            let y = (r as f32 + 0.5) * grid.sy - 1.0;
            (0..cols)
                .map(|c| {
                    let x = (c as f32 + 0.5) * grid.sx - 1.0;
                    shade_cell(x, y, tick, c, &grid, &expr)
                })
                .collect()
        })
        .collect();
    glitch(&mut cells, expr.glitch, tick);
    cells
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATES: [FaceState; 7] = [
        FaceState::Idle,
        FaceState::Listening,
        FaceState::Thinking,
        FaceState::Searching,
        FaceState::Speaking,
        FaceState::Success,
        FaceState::Error,
    ];

    fn glyphs(grid: &[Vec<Cell>]) -> String {
        grid.iter()
            .map(|row| row.iter().map(|c| c.glyph).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn count(grid: &[Vec<Cell>], predicate: impl Fn(&Cell) -> bool) -> usize {
        grid.iter().flatten().filter(|c| predicate(c)).count()
    }

    #[test]
    fn fits_bounds_with_equal_rows() {
        for state in STATES {
            for tick in 0..300 {
                for (rows, cols) in [(10, 30), (21, 42), (40, 120), (3, 50)] {
                    let grid = render(state, tick, rows, cols, CELL_ASPECT);
                    assert!(grid.len() <= rows);
                    if let Some(first) = grid.first() {
                        assert!(first.len() <= cols);
                        assert!(grid.iter().all(|row| row.len() == first.len()));
                    }
                }
            }
        }
    }

    #[test]
    fn open_eyes_show_glowing_pupils_and_blinks_hide_them() {
        let pupils = |tick| {
            count(&render(FaceState::Idle, tick, 25, 50, CELL_ASPECT), |c| {
                c.glyph == '@' && c.glow
            })
        };
        assert!(pupils(10) >= 2, "both pupils should be visible");
        assert_eq!(pupils(53), 0, "pupils must disappear while blinking");
    }

    #[test]
    fn head_uses_the_shading_ramp() {
        let grid = render(FaceState::Idle, 10, 25, 50, CELL_ASPECT);
        let used: std::collections::HashSet<char> =
            grid.iter().flatten().map(|c| c.glyph).collect();
        assert!(
            RAMP.iter().filter(|c| used.contains(c)).count() >= 6,
            "{}",
            glyphs(&grid)
        );
    }

    #[test]
    fn speaking_mouth_and_ring_animate() {
        let frames: std::collections::HashSet<String> = (20..28)
            .map(|t| glyphs(&render(FaceState::Speaking, t, 25, 50, CELL_ASPECT)))
            .collect();
        assert!(frames.len() > 2);
        let ring = |t| glyphs(&render(FaceState::Searching, t, 25, 50, CELL_ASPECT));
        assert_ne!(ring(10), ring(14));
    }

    #[test]
    fn grin_shows_teeth() {
        let grid = render(FaceState::Success, 10, 30, 60, CELL_ASPECT);
        assert!(count(&grid, |c| c.glyph == '"') >= 3, "{}", glyphs(&grid));
    }
}

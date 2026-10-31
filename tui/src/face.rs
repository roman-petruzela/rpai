//! Procedurally rendered face: a shaded disc of characters with the eyes and
//! mouth cut out as negative space.
//!
//! Geometry lives in normalized coordinates (the head is the unit circle,
//! y grows downwards), so the face scales to any panel size. Expressions only
//! change feature parameters: eye size and gaze, mouth shape and opening.
//! The speaking mouth simply alternates openings; it is not lip-synchronised,
//! because the audio pipeline provides no phoneme or timing data.

use ratatui::style::Color;

/// Terminal cells are roughly twice as tall as they are wide.
pub const CELL_ASPECT: f32 = 2.0;
const FILL: char = '0';
const DATA: char = '1';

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

/// One character cell. `glyph == ' '` means empty (outside or cut out).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    pub glyph: char,
    /// Brightness from 0 to 1.
    pub light: f32,
}

const EMPTY: Cell = Cell {
    glyph: ' ',
    light: 0.0,
};

#[derive(Clone, Copy)]
enum EyeShape {
    Open,
    Cross,
}

#[derive(Clone, Copy)]
struct Eye {
    x: f32,
    y: f32,
    half_w: f32,
    half_h: f32,
    shape: EyeShape,
}

#[derive(Clone, Copy)]
enum Mouth {
    /// Flat top edge with a curved lower edge: a grin.
    Crescent { top: f32, rx: f32, ry: f32 },
    /// A thin horizontal cut.
    Slit { y: f32, rx: f32, dx: f32 },
    /// Flat bottom edge with a curved upper edge.
    Frown { bottom: f32, rx: f32, ry: f32 },
}

struct Features {
    eyes: [Eye; 2],
    mouth: Mouth,
    /// Normalized y of a sweeping data band, if any.
    scan: Option<f32>,
}

fn phase(tick: u64, period: u64, frames: u64) -> u64 {
    (tick / period) % frames
}

/// Natural-looking blink: two ticks closed, at uneven intervals.
pub fn is_blinking(tick: u64) -> bool {
    matches!(tick % 53, 0 | 1) || matches!(tick % 131, 0 | 1)
}

fn eye_pair(dx: f32, dy: f32, half_w: f32, half_h: [f32; 2], shape: EyeShape) -> [Eye; 2] {
    let eye = |x: f32, half_h: f32| Eye {
        x: x + dx,
        y: -0.28 + dy,
        half_w,
        half_h,
        shape,
    };
    [eye(-0.34, half_h[0]), eye(0.34, half_h[1])]
}

fn features(state: FaceState, tick: u64) -> Features {
    let t = tick as f32;
    // Slow, slightly uneasy gaze drift.
    let drift = (0.05 * (t / 23.0).sin(), 0.02 * (t / 37.0).sin());
    let open = 0.21;
    match state {
        FaceState::Idle | FaceState::Speaking => {
            let h = if state == FaceState::Idle && is_blinking(tick) {
                0.0
            } else {
                open
            };
            let mouth = if state == FaceState::Speaking {
                let ry = [0.07, 0.28, 0.4, 0.2][phase(tick, 2, 4) as usize];
                Mouth::Crescent {
                    top: 0.18,
                    rx: 0.55,
                    ry,
                }
            } else {
                Mouth::Crescent {
                    top: 0.18,
                    rx: 0.6,
                    ry: 0.23,
                }
            };
            Features {
                eyes: eye_pair(drift.0, drift.1, 0.13, [h, h], EyeShape::Open),
                mouth,
                scan: None,
            }
        }
        FaceState::Listening => Features {
            eyes: eye_pair(0.0, -0.02, 0.15, [0.25, 0.25], EyeShape::Open),
            mouth: Mouth::Slit {
                y: 0.32,
                rx: 0.28,
                dx: 0.0,
            },
            scan: None,
        },
        FaceState::Thinking => {
            // Looks up to one side, one eye narrowed, mouth pulled aside.
            let side = if phase(tick, 15, 2) == 0 { -1.0 } else { 1.0 };
            Features {
                eyes: eye_pair(0.07 * side, -0.06, 0.13, [0.09, 0.23], EyeShape::Open),
                mouth: Mouth::Slit {
                    y: 0.34,
                    rx: 0.22,
                    dx: 0.18 * side,
                },
                scan: None,
            }
        }
        FaceState::Searching => Features {
            eyes: eye_pair(
                0.09 * (t * 0.25).sin(),
                0.0,
                0.1,
                [0.13, 0.13],
                EyeShape::Open,
            ),
            mouth: Mouth::Slit {
                y: 0.32,
                rx: 0.4,
                dx: 0.0,
            },
            scan: Some((t * 0.08) % 2.4 - 1.2),
        },
        FaceState::Success => Features {
            eyes: eye_pair(0.0, -0.03, 0.14, [0.06, 0.06], EyeShape::Open),
            mouth: Mouth::Crescent {
                top: 0.14,
                rx: 0.72,
                ry: 0.5,
            },
            scan: None,
        },
        FaceState::Error => Features {
            eyes: eye_pair(0.0, 0.0, 0.15, [0.22, 0.22], EyeShape::Cross),
            mouth: Mouth::Frown {
                bottom: 0.58,
                rx: 0.5,
                ry: 0.28,
            },
            scan: None,
        },
    }
}

/// Cell spacing in normalized units; features never get thinner than one
/// cell, so they stay visible at small sizes.
struct Grid {
    step_x: f32,
    step_y: f32,
}

impl Grid {
    fn in_eye(&self, eye: &Eye, x: f32, y: f32) -> bool {
        let half_w = eye.half_w.max(self.step_x * 0.75);
        let half_h = eye.half_h.max(self.step_y * 0.5);
        let (dx, dy) = (x - eye.x, y - eye.y);
        if dx.abs() > half_w || dy.abs() > half_h {
            return false;
        }
        match eye.shape {
            EyeShape::Open => true,
            EyeShape::Cross => {
                let (u, v) = (dx / half_w, dy / half_h);
                (u - v).abs() < 0.5 || (u + v).abs() < 0.5
            }
        }
    }

    fn in_mouth(&self, mouth: Mouth, x: f32, y: f32) -> bool {
        let min_ry = self.step_y * 1.5;
        match mouth {
            Mouth::Crescent { top, rx, ry } => {
                let ry = ry.max(min_ry);
                y >= top && (x / rx).powi(2) + ((y - top) / ry).powi(2) <= 1.0
            }
            Mouth::Slit { y: line, rx, dx } => {
                (y - line).abs() <= self.step_y * 0.5 && (x - dx).abs() <= rx
            }
            Mouth::Frown { bottom, rx, ry } => {
                let ry = ry.max(min_ry);
                y <= bottom && (x / rx).powi(2) + ((y - bottom) / ry).powi(2) <= 1.0
            }
        }
    }
}

/// Lambert shading of a sphere lit from the upper left.
fn sphere_light(x: f32, y: f32) -> f32 {
    let z = (1.0 - x * x - y * y).max(0.0).sqrt();
    let (lx, ly, lz) = (-0.42_f32, -0.52_f32, 0.74_f32);
    let norm = (lx * lx + ly * ly + lz * lz).sqrt();
    let lambert = ((x * lx + y * ly + z * lz) / norm).max(0.0);
    0.22 + 0.78 * lambert
}

/// Deterministic pseudo-random number (SplitMix64).
fn noise(seed: u64) -> u64 {
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Rare, brief glitches: a few rows slip sideways and flicker into data.
/// Constant and stronger in the error state.
fn glitch(grid: &mut [Vec<Cell>], state: FaceState, tick: u64) {
    // Errors twitch in short bursts; other states glitch only rarely.
    let active = if state == FaceState::Error {
        tick % 7 < 2
    } else {
        tick % 211 < 3
    };
    if !active {
        return;
    }
    let odds = if state == FaceState::Error { 5 } else { 4 };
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
        for cell in row.iter_mut().filter(|c| c.glyph == FILL) {
            if noise(roll ^ cell.light.to_bits() as u64).is_multiple_of(3) {
                cell.glyph = DATA;
            }
        }
    }
}

/// Renders the face into at most `max_rows` x `max_cols` cells, keeping it
/// round for the given cell aspect ratio. All rows have equal length.
pub fn render(
    state: FaceState,
    tick: u64,
    max_rows: usize,
    max_cols: usize,
    aspect: f32,
) -> Vec<Vec<Cell>> {
    let rows = (max_rows as f32).min(max_cols as f32 / aspect).floor() as usize;
    if rows < 3 {
        return Vec::new();
    }
    let cols = ((rows as f32 * aspect).round() as usize).min(max_cols);
    let grid = Grid {
        step_x: 2.0 / cols as f32,
        step_y: 2.0 / rows as f32,
    };
    let face = features(state, tick);

    let coords = |r: usize, c: usize| {
        (
            (c as f32 + 0.5) * grid.step_x - 1.0,
            (r as f32 + 0.5) * grid.step_y - 1.0,
        )
    };
    let inside = |x: f32, y: f32| x * x + y * y <= 1.0;
    let hole = |x: f32, y: f32| {
        face.eyes.iter().any(|eye| grid.in_eye(eye, x, y)) || grid.in_mouth(face.mouth, x, y)
    };

    let holes: Vec<Vec<bool>> = (0..rows)
        .map(|r| {
            (0..cols)
                .map(|c| {
                    let (x, y) = coords(r, c);
                    inside(x, y) && hole(x, y)
                })
                .collect()
        })
        .collect();
    let next_to_hole = |r: usize, c: usize| {
        [(0isize, 1isize), (0, -1), (1, 0), (-1, 0)]
            .iter()
            .any(|(dr, dc)| {
                let (nr, nc) = (r as isize + dr, c as isize + dc);
                nr >= 0
                    && nc >= 0
                    && (nr as usize) < rows
                    && (nc as usize) < cols
                    && holes[nr as usize][nc as usize]
            })
    };

    let mut cells: Vec<Vec<Cell>> = (0..rows)
        .map(|r| {
            (0..cols)
                .map(|c| {
                    let (x, y) = coords(r, c);
                    if !inside(x, y) || holes[r][c] {
                        return EMPTY;
                    }
                    let mut light = sphere_light(x, y);
                    // Ambient occlusion makes the cut-outs read as depth.
                    if next_to_hole(r, c) {
                        light *= 0.6;
                    }
                    match face.scan {
                        Some(band) if (y - band).abs() <= grid.step_y * 0.5 => Cell {
                            glyph: DATA,
                            light: 1.0,
                        },
                        _ => Cell { glyph: FILL, light },
                    }
                })
                .collect()
        })
        .collect();

    glitch(&mut cells, state, tick);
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

    fn holes(grid: &[Vec<Cell>]) -> usize {
        let rows = grid.len();
        let cols = grid.first().map_or(0, Vec::len);
        // Empty cells strictly inside the head's silhouette.
        (0..rows)
            .flat_map(|r| (0..cols).map(move |c| (r, c)))
            .filter(|&(r, c)| {
                let x = (c as f32 + 0.5) * 2.0 / cols as f32 - 1.0;
                let y = (r as f32 + 0.5) * 2.0 / rows as f32 - 1.0;
                x * x + y * y < 0.8 && grid[r][c].glyph == ' '
            })
            .count()
    }

    #[test]
    fn fits_bounds_with_equal_rows() {
        for state in STATES {
            for tick in 0..400 {
                for (rows, cols) in [(10, 30), (16, 40), (30, 30), (2, 50)] {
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
    fn every_expression_has_visible_features() {
        for state in STATES {
            let grid = render(state, 10, 16, 40, CELL_ASPECT);
            assert!(holes(&grid) >= 4, "{state:?} has no visible features");
        }
    }

    #[test]
    fn blinking_closes_the_eyes() {
        let open = holes(&render(FaceState::Idle, 10, 16, 40, CELL_ASPECT));
        let closed = holes(&render(FaceState::Idle, 53, 16, 40, CELL_ASPECT));
        assert!(closed < open);
    }

    #[test]
    fn speaking_mouth_opens_and_closes() {
        let sizes: std::collections::HashSet<usize> = (0..8)
            .map(|t| holes(&render(FaceState::Speaking, 20 + t, 18, 44, CELL_ASPECT)))
            .collect();
        assert!(sizes.len() > 1);
    }
}

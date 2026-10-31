//! Animated ASCII face.
//!
//! Every expression shares one frame layout so switching states never shifts
//! the layout. The mouth animation while speaking only alternates frames; it
//! is not lip-synchronised, because the audio pipeline provides no phoneme
//! or timing data.

use ratatui::style::Color;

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

/// Width of the face interior in columns.
const INNER: usize = 13;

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

/// Ticks are 100 ms apart.
fn phase(tick: u64, period: u64, frames: u64) -> u64 {
    (tick / period) % frames
}

/// Natural-looking blink: two ticks closed, at uneven intervals.
pub fn is_blinking(tick: u64) -> bool {
    matches!(tick % 53, 0 | 1) || matches!(tick % 131, 0 | 1)
}

fn eyes(state: FaceState, tick: u64) -> (char, char) {
    match state {
        FaceState::Idle if is_blinking(tick) => ('-', '-'),
        FaceState::Idle | FaceState::Speaking => ('o', 'o'),
        FaceState::Listening => ('O', 'O'),
        FaceState::Thinking => {
            if phase(tick, 6, 2) == 0 {
                ('o', 'O')
            } else {
                ('O', 'o')
            }
        }
        FaceState::Searching => ('@', '@'),
        FaceState::Success => ('^', '^'),
        FaceState::Error => ('x', 'x'),
    }
}

fn mouth(state: FaceState, tick: u64) -> &'static str {
    match state {
        FaceState::Speaking => {
            ["  ───  ", "  ( )  ", " (   ) ", "  ( )  "][phase(tick, 2, 4) as usize]
        }
        FaceState::Thinking => ["   .   ", "  . .  ", " . . . "][phase(tick, 4, 3) as usize],
        FaceState::Success => "  ╰─╯  ",
        FaceState::Error => "  ╭─╮  ",
        FaceState::Listening => "   ─   ",
        _ => "  ───  ",
    }
}

/// A sweeping bar used while searching; blank otherwise.
fn scan_row(state: FaceState, tick: u64) -> String {
    if state != FaceState::Searching {
        return " ".repeat(INNER);
    }
    let width = 3;
    let span = (INNER - width) as u64;
    let step = tick % (span * 2);
    let position = if step <= span { step } else { span * 2 - step } as usize;
    format!(
        "{}{}{}",
        " ".repeat(position),
        "━".repeat(width),
        " ".repeat(INNER - width - position)
    )
}

pub fn render(state: FaceState, tick: u64) -> Vec<String> {
    let (left, right) = eyes(state, tick);
    let row = |content: String| format!("│{content}│");
    vec![
        format!("╭{}╮", "─".repeat(INNER)),
        row(scan_row(state, tick)),
        row(format!("   {left}     {right}   ")),
        row(scan_row(state, tick + 5)),
        row(format!("   {}   ", mouth(state, tick))),
        format!("╰{}╯", "─".repeat(INNER)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_frame_has_constant_width() {
        let states = [
            FaceState::Idle,
            FaceState::Listening,
            FaceState::Thinking,
            FaceState::Searching,
            FaceState::Speaking,
            FaceState::Success,
            FaceState::Error,
        ];
        for state in states {
            for tick in 0..300 {
                let frame = render(state, tick);
                assert_eq!(frame.len(), 6);
                for line in frame {
                    assert_eq!(line.chars().count(), INNER + 2, "{state:?} {tick}: {line}");
                }
            }
        }
    }

    #[test]
    fn speaking_mouth_moves() {
        let frames: std::collections::HashSet<_> =
            (0..8).map(|t| mouth(FaceState::Speaking, t)).collect();
        assert!(frames.len() > 1);
    }
}

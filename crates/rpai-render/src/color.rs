//! Colours as float RGB (0..255) so intensity and mixing stay cheap.

pub type Rgb = [f32; 3];

pub const ICE: Rgb = [150.0, 178.0, 205.0];
pub const WHITE: Rgb = [255.0, 255.0, 255.0];
pub const RED: Rgb = [255.0, 60.0, 70.0];
pub const BG: Rgb = [4.0, 6.0, 10.0];

pub fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

pub fn scale(c: Rgb, k: f32) -> Rgb {
    [c[0] * k, c[1] * k, c[2] * k]
}

pub fn clamp(v: f32, lo: f32, hi: f32) -> f32 {
    v.max(lo).min(hi)
}

/// Terminal colour capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ColorMode {
    #[default]
    TrueColor,
    Ansi256,
}

/// Converts to a ratatui colour, quantising to the 256-colour cube if needed.
pub fn to_color(c: Rgb, mode: ColorMode) -> ratatui_core::style::Color {
    use ratatui_core::style::Color;
    let r = clamp(c[0], 0.0, 255.0) as u8;
    let g = clamp(c[1], 0.0, 255.0) as u8;
    let b = clamp(c[2], 0.0, 255.0) as u8;
    match mode {
        ColorMode::TrueColor => Color::Rgb(r, g, b),
        ColorMode::Ansi256 => {
            let q = |v: u8| -> u8 {
                if v < 48 {
                    0
                } else if v < 115 {
                    1
                } else {
                    (v - 35) / 40
                }
            };
            Color::Indexed(16 + 36 * q(r) + 6 * q(g) + q(b))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_endpoints() {
        assert_eq!(mix(ICE, RED, 0.0), ICE);
        assert_eq!(mix(ICE, RED, 1.0), RED);
    }

    #[test]
    fn quantises_to_cube() {
        use ratatui_core::style::Color;
        assert_eq!(
            to_color([0.0, 0.0, 0.0], ColorMode::Ansi256),
            Color::Indexed(16)
        );
        assert_eq!(
            to_color([255.0, 255.0, 255.0], ColorMode::Ansi256),
            Color::Indexed(231)
        );
        assert_eq!(
            to_color([1.0, 2.0, 3.0], ColorMode::TrueColor),
            Color::Rgb(1, 2, 3)
        );
    }
}

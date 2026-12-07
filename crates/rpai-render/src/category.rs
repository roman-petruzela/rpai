//! The six node categories (hubs) and their colours.

use crate::color::Rgb;

pub const COUNT: usize = 6;

pub const NAMES: [&str; COUNT] = ["memory", "web", "projects", "people", "tools", "shell"];
pub const NAMES_CS: [&str; COUNT] = ["paměť", "web", "projekty", "lidé", "nástroje", "shell"];

pub const COLORS: [Rgb; COUNT] = [
    [185.0, 140.0, 255.0],
    [70.0, 225.0, 240.0],
    [255.0, 160.0, 70.0],
    [255.0, 105.0, 165.0],
    [245.0, 215.0, 90.0],
    [95.0, 235.0, 160.0],
];

pub const MEMORY: usize = 0;
pub const WEB: usize = 1;
pub const TOOLS: usize = 4;

/// Maps a category name from the server onto a hub. Unknown names fold into
/// `memory`, because the head has exactly six ports.
pub fn index(name: &str) -> usize {
    let n = name.to_ascii_lowercase();
    match n.as_str() {
        "memory" | "paměť" | "pamet" => 0,
        "web" => 1,
        "projects" | "project" | "projekty" => 2,
        "people" | "person" | "lidé" | "lide" => 3,
        "tools" | "tool" | "nástroje" | "nastroje" => 4,
        "shell" => 5,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_folds_into_memory() {
        assert_eq!(index("whatever"), 0);
        assert_eq!(index("Web"), 1);
        assert_eq!(index("shell"), 5);
    }
}

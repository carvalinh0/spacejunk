//! The program's own colors, so it looks the same whatever the terminal's scheme.
//! `DARK` is the "Dark+" scheme of Windows Terminal and `LIGHT` its `VSCode
//! Light Modern` (with a darker green); the system's light/dark setting picks
//! one at startup. The UI keeps using named colors, translated here once the
//! frame is drawn: terminals without 24-bit color skip this step and show their
//! own.

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

use crate::platform;

/// The colors `ui.rs` uses, each as `(normal, bold)`.
pub struct Palette {
    background: u32,
    foreground: u32,
    /// The selected line (`Color::DarkGray` in `ui.rs`).
    selected: u32,
    black: (u32, u32),
    red: (u32, u32),
    green: (u32, u32),
    yellow: (u32, u32),
    blue: (u32, u32),
    cyan: (u32, u32),
}

// Terminals show bold text in the bright variant of a named color, but do not
// do it for exact colors, so `DARK` does it itself. `LIGHT` does not: bright
// colors are hard to read on white.
const DARK: Palette = Palette {
    background: 0x1e_1e1e,
    foreground: 0xcc_cccc,
    selected: 0x66_6666,
    black: (0x00_0000, 0x66_6666),
    red: (0xcd_3131, 0xf1_4c4c),
    green: (0x0d_bc79, 0x23_d18b),
    yellow: (0xe5_e510, 0xf5_f543),
    blue: (0x24_72c8, 0x3b_8eea),
    cyan: (0x11_a8cd, 0x29_b8db),
};

const LIGHT: Palette = Palette {
    background: 0xff_ffff,
    foreground: 0x3b_3b3b,
    selected: 0xe4_e4e4,
    black: (0x00_0000, 0x00_0000),
    red: (0xcd_3131, 0xcd_3131),
    green: (0x00_8a00, 0x00_8a00),
    yellow: (0x94_9800, 0x94_9800),
    blue: (0x04_51a5, 0x04_51a5),
    cyan: (0x05_98bc, 0x05_98bc),
};

/// The palette for this system, or `None` to keep the terminal's colors.
pub fn system() -> Option<&'static Palette> {
    platform::has_truecolor().then(|| {
        if platform::prefers_light() {
            &LIGHT
        } else {
            &DARK
        }
    })
}

pub fn apply(buf: &mut Buffer, palette: &Palette) {
    for cell in &mut buf.content {
        let bold = cell.modifier.contains(Modifier::BOLD);
        cell.fg = palette.rgb(cell.fg, bold, palette.foreground);
        cell.bg = palette.rgb(cell.bg, false, palette.background);
    }
}

impl Palette {
    /// `default` stands for the unset color.
    fn rgb(&self, color: Color, bold: bool, default: u32) -> Color {
        let (normal, bright) = match color {
            Color::Reset => (default, default),
            Color::Black => self.black,
            Color::Red => self.red,
            Color::Green => self.green,
            Color::Yellow => self.yellow,
            Color::Blue => self.blue,
            Color::Cyan => self.cyan,
            Color::DarkGray => (self.selected, self.selected),
            other => return other,
        };
        Color::from_u32(if bold { bright } else { normal })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;
    use ratatui::style::Style;

    fn themed_with(palette: &Palette, style: Style) -> (Color, Color) {
        let mut buf = Buffer::empty(Rect::new(0, 0, 1, 1));
        buf[(0, 0)].set_style(style);
        apply(&mut buf, palette);
        (buf[(0, 0)].fg, buf[(0, 0)].bg)
    }

    fn themed(style: Style) -> (Color, Color) {
        themed_with(&DARK, style)
    }

    #[test]
    fn light_is_dark_text_on_white_with_a_pale_selection() {
        assert_eq!(
            themed_with(&LIGHT, Style::new()),
            (Color::Rgb(0x3b, 0x3b, 0x3b), Color::Rgb(0xff, 0xff, 0xff))
        );
        let selected = Style::new().bg(Color::DarkGray);
        assert_eq!(
            themed_with(&LIGHT, selected).1,
            Color::Rgb(0xe4, 0xe4, 0xe4)
        );
    }

    #[test]
    fn unstyled_cells_get_the_theme_background_and_text() {
        assert_eq!(
            themed(Style::new()),
            (Color::Rgb(0xcc, 0xcc, 0xcc), Color::Rgb(0x1e, 0x1e, 0x1e))
        );
    }

    #[test]
    fn named_colors_become_the_theme_ones() {
        assert_eq!(
            themed(Style::new().fg(Color::Green).bg(Color::DarkGray)),
            (Color::Rgb(0x0d, 0xbc, 0x79), Color::Rgb(0x66, 0x66, 0x66))
        );
    }

    #[test]
    fn bold_text_is_bright_but_its_background_is_not() {
        let style = Style::new()
            .fg(Color::Blue)
            .bg(Color::Cyan)
            .add_modifier(Modifier::BOLD);
        assert_eq!(
            themed(style),
            (Color::Rgb(0x3b, 0x8e, 0xea), Color::Rgb(0x11, 0xa8, 0xcd))
        );
    }
}

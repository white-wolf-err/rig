use ratatui_core::buffer::Buffer;
use ratatui_core::layout::Rect;
use ratatui_core::style::{Color, Modifier, Style};
use ratatui_core::widgets::Widget;
use rig_core::{TermCellAttrs, TermColor, TermSnapshot};

use crate::theme::{ColorDepth, ResolvedTheme};

/// Renders an immutable `TermSnapshot` directly into a Ratatui `Buffer`.
/// Respects theme monochrome/`NO_COLOR` downgrades and skips wide-char trailing cells.
pub struct TermPaneWidget<'a> {
    pub snapshot: &'a TermSnapshot,
    pub theme: &'a ResolvedTheme,
}

impl<'a> TermPaneWidget<'a> {
    #[must_use]
    pub const fn new(snapshot: &'a TermSnapshot, theme: &'a ResolvedTheme) -> Self {
        Self { snapshot, theme }
    }

    fn map_color(&self, color: TermColor, default_color: Color) -> Color {
        if self.theme.monochrome {
            return Color::Reset;
        }
        match color {
            TermColor::Default => default_color,
            TermColor::Indexed(idx) => match self.theme.depth {
                ColorDepth::Ansi16 => map_indexed_to_ansi16(idx),
                _ => Color::Indexed(idx),
            },
            TermColor::Rgb(r, g, b) => match self.theme.depth {
                ColorDepth::Truecolor => Color::Rgb(r, g, b),
                ColorDepth::Xterm256 => Color::Indexed(rgb_to_xterm256_approx(r, g, b)),
                ColorDepth::Ansi16 => Color::Reset,
                ColorDepth::Monochrome => Color::Reset,
            },
        }
    }
}

impl Widget for TermPaneWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 {
            return;
        }

        let max_rows = area.height.min(self.snapshot.rows);
        let max_cols = area.width.min(self.snapshot.cols);

        for r in 0..max_rows {
            let row_cells = self.snapshot.row_cells(r);
            let y = area.y + r;
            let mut x_offset: u16 = 0;

            for (c_idx, cell) in row_cells.iter().take(usize::from(max_cols)).enumerate() {
                if cell.width == 0 {
                    // Wide-char trailing cell is owned by the preceding head cell.
                    x_offset = x_offset.saturating_add(1);
                    continue;
                }
                let x = area.x + x_offset;
                if x >= area.x + area.width {
                    break;
                }

                let fg = self.map_color(cell.fg, self.theme.text);
                let bg = self.map_color(cell.bg, self.theme.surface);
                let mut mods = Modifier::empty();
                if cell.attrs.contains(TermCellAttrs::BOLD) {
                    mods |= Modifier::BOLD;
                }
                if cell.attrs.contains(TermCellAttrs::FAINT) {
                    mods |= Modifier::DIM;
                }
                if cell.attrs.contains(TermCellAttrs::ITALIC) {
                    mods |= Modifier::ITALIC;
                }
                if cell.attrs.contains(TermCellAttrs::UNDERLINE) {
                    mods |= Modifier::UNDERLINED;
                }
                if cell.attrs.contains(TermCellAttrs::STRIKETHROUGH) {
                    mods |= Modifier::CROSSED_OUT;
                }
                if cell.attrs.contains(TermCellAttrs::BLINK) {
                    mods |= Modifier::SLOW_BLINK;
                }
                if cell.attrs.contains(TermCellAttrs::INVERSE) {
                    mods |= Modifier::REVERSED;
                }
                if self.snapshot.cursor.visible
                    && self.snapshot.cursor.row == r
                    && usize::from(self.snapshot.cursor.col) == c_idx
                {
                    mods |= Modifier::REVERSED;
                }

                if let Some(buf_cell) = buf.cell_mut((x, y)) {
                    let mut tmp = [0u8; 4];
                    let sym = cell.ch.encode_utf8(&mut tmp);
                    buf_cell.set_symbol(sym);
                    buf_cell.set_style(Style::default().fg(fg).bg(bg).add_modifier(mods));
                }

                x_offset = x_offset.saturating_add(1);
            }
        }
    }
}

fn map_indexed_to_ansi16(idx: u8) -> Color {
    match idx {
        0 => Color::Black,
        1 => Color::Red,
        2 => Color::Green,
        3 => Color::Yellow,
        4 => Color::Blue,
        5 => Color::Magenta,
        6 => Color::Cyan,
        7 => Color::Gray,
        8 => Color::DarkGray,
        9 => Color::LightRed,
        10 => Color::LightGreen,
        11 => Color::LightYellow,
        12 => Color::LightBlue,
        13 => Color::LightMagenta,
        14 => Color::LightCyan,
        15 => Color::White,
        _ => Color::Reset,
    }
}

fn rgb_to_xterm256_approx(r: u8, g: u8, b: u8) -> u8 {
    let to_cube = |v: u8| ((u16::from(v) * 5 + 127) / 255) as u8;
    16 + 36 * to_cube(r) + 6 * to_cube(g) + to_cube(b)
}

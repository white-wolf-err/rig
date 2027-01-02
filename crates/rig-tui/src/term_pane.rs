use ratatui_core::buffer::Buffer;
use ratatui_core::layout::Rect;
use ratatui_core::style::{Color, Modifier, Style};
use ratatui_core::widgets::Widget;
use rig_core::{TermCellAttrs, TermColor, TermSnapshot};

use crate::theme::{ColorDepth, ResolvedTheme, rgb_to_xterm256};

/// Renders an immutable `TermSnapshot` directly into a Ratatui `Buffer`.
/// Respects theme monochrome/`NO_COLOR` downgrades and skips wide-char trailing cells.
pub struct TermPaneWidget<'a> {
    pub snapshot: &'a TermSnapshot,
    pub theme: &'a ResolvedTheme,
    pub show_cursor: bool,
}

impl<'a> TermPaneWidget<'a> {
    #[must_use]
    pub const fn new(snapshot: &'a TermSnapshot, theme: &'a ResolvedTheme) -> Self {
        Self {
            snapshot,
            theme,
            show_cursor: true,
        }
    }

    #[must_use]
    pub const fn show_cursor(mut self, show: bool) -> Self {
        self.show_cursor = show;
        self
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
                ColorDepth::Xterm256 => Color::Indexed(rgb_to_xterm256(r, g, b)),
                ColorDepth::Ansi16 => map_rgb_to_ansi16(r, g, b),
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
            let mut last_bg: Option<Color> = None;

            for (c_idx, cell) in row_cells.iter().take(usize::from(max_cols)).enumerate() {
                if cell.width == 0 {
                    // Wide-char trailing cell is owned by the preceding head cell; preserve its background.
                    let x = area.x + x_offset;
                    if let Some(prev_bg) = last_bg
                        && x < area.x + area.width
                        && let Some(buf_cell) = buf.cell_mut((x, y))
                    {
                        buf_cell.set_bg(prev_bg);
                    }
                    x_offset = x_offset.saturating_add(1);
                    continue;
                }
                let x = area.x + x_offset;
                if x.saturating_add(u16::from(cell.width)) > area.x + area.width {
                    break;
                }

                let fg = self.map_color(cell.fg, self.theme.text);
                let bg = self.map_color(cell.bg, self.theme.surface);
                last_bg = Some(bg);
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
                if self.show_cursor
                    && self.snapshot.cursor.visible
                    && self.snapshot.cursor.row == r
                    && usize::from(self.snapshot.cursor.col) == c_idx
                {
                    mods ^= Modifier::REVERSED;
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

fn map_rgb_to_ansi16(r: u8, g: u8, b: u8) -> Color {
    const ANSI16: [(u8, u8, u8, Color); 16] = [
        (0, 0, 0, Color::Black),
        (170, 0, 0, Color::Red),
        (0, 170, 0, Color::Green),
        (170, 85, 0, Color::Yellow),
        (0, 0, 170, Color::Blue),
        (170, 0, 170, Color::Magenta),
        (0, 170, 170, Color::Cyan),
        (170, 170, 170, Color::Gray),
        (85, 85, 85, Color::DarkGray),
        (255, 85, 85, Color::LightRed),
        (85, 255, 85, Color::LightGreen),
        (255, 255, 85, Color::LightYellow),
        (85, 85, 255, Color::LightBlue),
        (255, 85, 255, Color::LightMagenta),
        (85, 255, 255, Color::LightCyan),
        (255, 255, 255, Color::White),
    ];
    ANSI16
        .iter()
        .min_by_key(|(ar, ag, ab, _)| {
            let dr = i32::from(r) - i32::from(*ar);
            let dg = i32::from(g) - i32::from(*ag);
            let db = i32::from(b) - i32::from(*ab);
            dr * dr + dg * dg + db * db
        })
        .map_or(Color::Reset, |&(_, _, _, c)| c)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{ColorDepth, resolve_theme};
    use ratatui_core::layout::Rect;
    use rig_core::{TermCell, TermCursor, ThemeId};

    #[test]
    fn renders_attributes_wide_chars_cursor_and_all_color_depths() {
        let cells = vec![
            TermCell {
                ch: 'A',
                width: 1,
                fg: TermColor::Rgb(255, 80, 80),
                bg: TermColor::Indexed(4),
                attrs: TermCellAttrs::from_bits(
                    TermCellAttrs::BOLD
                        | TermCellAttrs::FAINT
                        | TermCellAttrs::ITALIC
                        | TermCellAttrs::UNDERLINE
                        | TermCellAttrs::STRIKETHROUGH
                        | TermCellAttrs::BLINK
                        | TermCellAttrs::INVERSE,
                ),
            },
            TermCell {
                ch: '界',
                width: 2,
                fg: TermColor::Indexed(10),
                bg: TermColor::Rgb(10, 20, 30),
                attrs: TermCellAttrs::empty(),
            },
            TermCell {
                ch: ' ',
                width: 0,
                fg: TermColor::Default,
                bg: TermColor::Default,
                attrs: TermCellAttrs::empty(),
            },
            TermCell {
                ch: 'Z',
                width: 1,
                fg: TermColor::Default,
                bg: TermColor::Default,
                attrs: TermCellAttrs::empty(),
            },
        ];
        let snap = TermSnapshot {
            cols: 4,
            rows: 1,
            cells,
            cursor: TermCursor {
                row: 0,
                col: 3,
                visible: true,
            },
            dirty_gen: 1,
            scroll_offset: 0,
            scrollback_len: 0,
        };

        for depth in [
            ColorDepth::Truecolor,
            ColorDepth::Xterm256,
            ColorDepth::Ansi16,
            ColorDepth::Monochrome,
        ] {
            let theme = resolve_theme(&ThemeId::TokyoNight, depth);
            let mut buf = Buffer::empty(Rect::new(0, 0, 4, 1));
            TermPaneWidget::new(&snap, &theme)
                .show_cursor(true)
                .render(Rect::new(0, 0, 4, 1), &mut buf);
            assert_eq!(buf.cell((0, 0)).unwrap().symbol(), "A");
            assert!(buf.cell((0, 0)).unwrap().modifier.contains(Modifier::BOLD));
            assert!(
                buf.cell((0, 0))
                    .unwrap()
                    .modifier
                    .contains(Modifier::CROSSED_OUT)
            );
            assert!(
                buf.cell((3, 0))
                    .unwrap()
                    .modifier
                    .contains(Modifier::REVERSED)
            );
            if depth == ColorDepth::Monochrome {
                assert_eq!(buf.cell((0, 0)).unwrap().fg, Color::Reset);
            }
        }

        // Zero-sized rect and cursor-hidden path never panic.
        let theme = resolve_theme(&ThemeId::TokyoNight, ColorDepth::Truecolor);
        let mut empty_buf = Buffer::empty(Rect::new(0, 0, 1, 1));
        TermPaneWidget::new(&snap, &theme)
            .show_cursor(false)
            .render(Rect::new(0, 0, 0, 0), &mut empty_buf);
        TermPaneWidget::new(&snap, &theme)
            .show_cursor(false)
            .render(Rect::new(0, 0, 1, 1), &mut empty_buf);
        for i in 0u8..=16 {
            let _ = map_indexed_to_ansi16(i);
        }
        assert_eq!(map_rgb_to_ansi16(255, 255, 255), Color::White);
        assert_eq!(map_rgb_to_ansi16(0, 0, 0), Color::Black);
    }
}

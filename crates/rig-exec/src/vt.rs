use avt::Color as AvtColor;
use avt::Terminal as AvtTerminal;
use rig_core::{TermCell, TermCellAttrs, TermColor, TermCursor, TermSnapshot};

/// Internal VT emulator boundary (`DESIGN.md` §1.1 & §2.2).
/// Keeps `avt` completely encapsulated inside `rig-exec` so an alternate emulator
/// (e.g. `alacritty_terminal`) can swap in behind this trait if ever needed.
pub trait TerminalEmulator: Send {
    fn feed_bytes(&mut self, bytes: &[u8]);
    fn resize(&mut self, cols: u16, rows: u16);
    fn snapshot(&self, scroll_offset: usize) -> TermSnapshot;
    fn scrollback_len(&self) -> usize;
    fn screen_text_lines(&self) -> Vec<String>;
    fn tail_lines(&self, max: usize) -> Vec<String>;
}

struct Utf8Collector<'a> {
    out: &'a mut String,
}

impl utf8parse::Receiver for Utf8Collector<'_> {
    fn codepoint(&mut self, c: char) {
        self.out.push(c);
    }

    fn invalid_sequence(&mut self) {
        self.out.push('\u{FFFD}');
    }
}

/// `avt 0.21.0`-backed terminal emulator with horizontal resize reflow, full SGR,
/// bounded scrollback, and split-read UTF-8 safety.
pub struct AvtEmulator {
    terminal: AvtTerminal,
    utf8: utf8parse::Parser,
    utf8_scratch: String,
    dirty_gen: u64,
}

impl AvtEmulator {
    #[must_use]
    pub fn new(cols: u16, rows: u16, scrollback_limit: usize) -> Self {
        let c = usize::from(cols.max(1));
        let r = usize::from(rows.max(1));
        Self {
            terminal: AvtTerminal::with_scrollback(c, r, Some(scrollback_limit))
                .expect("cols and rows clamped >= 1"),
            utf8: utf8parse::Parser::new(),
            utf8_scratch: String::with_capacity(65_536),
            dirty_gen: 0,
        }
    }
}

fn map_avt_color(color: Option<AvtColor>) -> TermColor {
    match color {
        None => TermColor::Default,
        Some(AvtColor::Indexed(idx)) => TermColor::Indexed(idx),
        Some(AvtColor::RGB(rgb)) => TermColor::Rgb(rgb.r, rgb.g, rgb.b),
    }
}

fn map_avt_cell(cell: &avt::Cell) -> TermCell {
    let pen = cell.pen();
    let mut bits = 0_u8;
    if pen.is_bold() {
        bits |= TermCellAttrs::BOLD;
    }
    if pen.is_faint() {
        bits |= TermCellAttrs::FAINT;
    }
    if pen.is_italic() {
        bits |= TermCellAttrs::ITALIC;
    }
    if pen.is_underline() {
        bits |= TermCellAttrs::UNDERLINE;
    }
    if pen.is_strikethrough() {
        bits |= TermCellAttrs::STRIKETHROUGH;
    }
    if pen.is_blink() {
        bits |= TermCellAttrs::BLINK;
    }
    if pen.is_inverse() {
        bits |= TermCellAttrs::INVERSE;
    }
    TermCell {
        ch: cell.char(),
        width: cell.width(),
        fg: map_avt_color(pen.foreground()),
        bg: map_avt_color(pen.background()),
        attrs: TermCellAttrs::from_bits(bits),
    }
}

impl TerminalEmulator for AvtEmulator {
    fn feed_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.utf8_scratch.clear();
        let mut collector = Utf8Collector {
            out: &mut self.utf8_scratch,
        };
        for &b in bytes {
            self.utf8.advance(&mut collector, b);
        }
        if !self.utf8_scratch.is_empty() {
            self.terminal.feed(&self.utf8_scratch);
            self.dirty_gen = self.dirty_gen.wrapping_add(1);
        }
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        let c = usize::from(cols.max(1));
        let r = usize::from(rows.max(1));
        self.terminal.resize(c, r);
        self.dirty_gen = self.dirty_gen.wrapping_add(1);
    }

    fn snapshot(&self, scroll_offset: usize) -> TermSnapshot {
        let (cols_u, rows_u) = self.terminal.size();
        let cols = u16::try_from(cols_u).unwrap_or(u16::MAX);
        let rows = u16::try_from(rows_u).unwrap_or(u16::MAX);
        let screen = self.terminal.screen();
        let total_rows = screen.all_rows().count();
        let scrollback_len = total_rows.saturating_sub(rows_u);
        let clamped_offset = scroll_offset.min(scrollback_len);

        let mut cells = Vec::with_capacity(cols_u.saturating_mul(rows_u));
        if clamped_offset == 0 {
            for row in screen.visible_rows() {
                for cell in row.cells().iter().take(cols_u) {
                    cells.push(map_avt_cell(cell));
                }
                for _ in row.cells().len()..cols_u {
                    cells.push(TermCell::default());
                }
            }
        } else {
            let skip_rows = scrollback_len - clamped_offset;
            for row in screen.all_rows().skip(skip_rows).take(rows_u) {
                for cell in row.cells().iter().take(cols_u) {
                    cells.push(map_avt_cell(cell));
                }
                for _ in row.cells().len()..cols_u {
                    cells.push(TermCell::default());
                }
            }
        }

        let avt_cur = self.terminal.cursor();
        let cursor = TermCursor {
            col: u16::try_from(avt_cur.col).unwrap_or(u16::MAX),
            row: u16::try_from(avt_cur.row).unwrap_or(u16::MAX),
            visible: avt_cur.visible && clamped_offset == 0,
        };

        TermSnapshot {
            cols,
            rows,
            cells,
            cursor,
            scrollback_len,
            scroll_offset: clamped_offset,
            dirty_gen: self.dirty_gen,
        }
    }

    fn scrollback_len(&self) -> usize {
        let (_, rows_u) = self.terminal.size();
        self.terminal
            .screen()
            .all_rows()
            .count()
            .saturating_sub(rows_u)
    }

    fn screen_text_lines(&self) -> Vec<String> {
        self.terminal
            .screen()
            .visible_rows()
            .map(|r| r.text().trim_end().to_owned())
            .collect()
    }

    fn tail_lines(&self, max: usize) -> Vec<String> {
        let mut non_empty: Vec<String> = self
            .terminal
            .screen()
            .text()
            .into_iter()
            .filter(|l| !l.trim().is_empty())
            .collect();
        if non_empty.len() > max {
            non_empty.drain(..non_empty.len() - max);
        }
        non_empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rt01_cr_redraws_and_csi_update_grid_in_place_without_scrollback_bloat() {
        let mut vt = AvtEmulator::new(80, 10, 5_000);
        // Simulate 1,000 package-manager progress-bar \r redraws + 2 CSI cursor moves.
        for i in 0..1000 {
            let line = format!(
                "\rdownloading foo [{:<20}] {:>3}%",
                "#".repeat(i % 21),
                i % 101
            );
            vt.feed_bytes(line.as_bytes());
        }
        vt.feed_bytes(b"\r\ndone!\r\n");

        assert_eq!(vt.scrollback_len(), 0);
        let snap = vt.snapshot(0);
        let lines = snap.plain_lines();
        assert!(lines[0].starts_with("downloading foo ["));
        assert!(lines[0].ends_with(" 90%"));
        assert_eq!(lines[1], "done!");
    }

    #[test]
    fn rt03_scrollback_remains_strictly_bounded() {
        let mut vt = AvtEmulator::new(80, 24, 5_000);
        for i in 0..20_000 {
            vt.feed_bytes(format!("log-line-{i:05}\r\n").as_bytes());
        }
        assert!(vt.scrollback_len() <= 5_000);
        let tail = vt.tail_lines(3);
        assert_eq!(tail.last().map(String::as_str), Some("log-line-19999"));
    }

    #[test]
    fn split_multibyte_utf8_across_feeds_never_corrupts() {
        let mut vt = AvtEmulator::new(40, 4, 100);
        let bytes = "✓ progress: ▏▎▍▌▋▊▉█\r\n".as_bytes();
        for chunk in bytes.chunks(1) {
            vt.feed_bytes(chunk);
        }
        let lines = vt.screen_text_lines();
        assert_eq!(lines[0], "✓ progress: ▏▎▍▌▋▊▉█");
    }

    #[test]
    fn resize_reflows_wrapped_lines() {
        let mut vt = AvtEmulator::new(10, 6, 100);
        vt.feed_bytes(b"abcdefghij12345");
        assert_eq!(vt.screen_text_lines()[0], "abcdefghij");
        assert_eq!(vt.screen_text_lines()[1], "12345");

        vt.resize(20, 6);
        assert_eq!(vt.screen_text_lines()[0], "abcdefghij12345");
    }
}

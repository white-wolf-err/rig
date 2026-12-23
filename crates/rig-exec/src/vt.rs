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

fn total_rows_fast(screen: avt::Screen<'_>) -> usize {
    let iter = screen.all_rows();
    match iter.size_hint() {
        (lower, Some(upper)) if lower == upper => lower,
        _ => iter.count(),
    }
}

fn push_row_cells(cells: &mut Vec<TermCell>, row: &avt::Row, cols_u: usize) {
    let row_cells = row.cells();
    for cell in row_cells.iter().take(cols_u) {
        cells.push(map_avt_cell(cell));
    }
    for _ in row_cells.len()..cols_u {
        cells.push(TermCell::default());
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
        let total_rows = total_rows_fast(screen);
        let scrollback_len = total_rows.saturating_sub(rows_u);
        let clamped_offset = scroll_offset.min(scrollback_len);

        let mut cells = Vec::with_capacity(cols_u.saturating_mul(rows_u));
        if clamped_offset == 0 {
            for row in screen.visible_rows() {
                push_row_cells(&mut cells, row, cols_u);
            }
        } else {
            // Walk only the visible viewport window via O(1) `line_at` lookups instead of scanning scrollback.
            let start_coord = -isize::try_from(clamped_offset).unwrap_or(isize::MAX);
            let end_coord =
                start_coord.saturating_add(isize::try_from(rows_u).unwrap_or(isize::MAX));
            let mut coord = start_coord;
            while coord < end_coord {
                let Some(line) = screen.line_at(coord) else {
                    break;
                };
                let range = line.row_range();
                let skip_in_line = usize::try_from((coord - range.start).max(0)).unwrap_or(0);
                let take_in_line = usize::try_from((end_coord - coord).max(0)).unwrap_or(0);
                for row in line.rows().skip(skip_in_line).take(take_in_line) {
                    push_row_cells(&mut cells, row, cols_u);
                }
                coord = range.end;
            }
        }
        let target_len = cols_u.saturating_mul(rows_u);
        cells.resize(target_len, TermCell::default());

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
        total_rows_fast(self.terminal.screen()).saturating_sub(rows_u)
    }

    fn screen_text_lines(&self) -> Vec<String> {
        self.terminal
            .screen()
            .visible_rows()
            .map(|r| r.text().trim_end().to_owned())
            .collect()
    }

    fn tail_lines(&self, max: usize) -> Vec<String> {
        if max == 0 {
            return Vec::new();
        }
        let (_, rows_u) = self.terminal.size();
        let screen = self.terminal.screen();
        let mut coord = isize::try_from(rows_u)
            .unwrap_or(isize::MAX)
            .saturating_sub(1);
        let mut non_empty = Vec::with_capacity(max.min(64));
        let mut line_buf = String::new();

        while non_empty.len() < max {
            let Some(line) = screen.line_at(coord) else {
                break;
            };
            line_buf.clear();
            for row in line.rows() {
                line_buf.extend(row.chars());
            }
            let trimmed = line_buf.trim_end();
            if !trimmed.is_empty() {
                non_empty.push(trimmed.to_owned());
            }
            let start = line.row_range().start;
            if start == isize::MIN {
                break;
            }
            coord = start - 1;
        }
        non_empty.reverse();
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
    fn rt01_csi_cursor_up_down_redraws_multiline_progress_in_place() {
        let mut vt = AvtEmulator::new(80, 10, 5_000);
        vt.feed_bytes(b"pkg-a [----]   0%\r\npkg-b [----]   0%\r\npkg-c [----]   0%");
        for pct in (10..=100).step_by(10) {
            let seq = format!(
                "\x1b[2A\r\x1b[2Kpkg-a [####] {pct:>3}%\x1b[1B\r\x1b[2Kpkg-b [####] {pct:>3}%\x1b[1B\r\x1b[2Kpkg-c [####] {pct:>3}%"
            );
            vt.feed_bytes(seq.as_bytes());
        }
        assert_eq!(vt.scrollback_len(), 0);
        let lines = vt.screen_text_lines();
        assert_eq!(lines[0], "pkg-a [####] 100%");
        assert_eq!(lines[1], "pkg-b [####] 100%");
        assert_eq!(lines[2], "pkg-c [####] 100%");
    }

    #[test]
    fn rt03_scrollback_remains_strictly_bounded_for_50k_mixed_cr_and_log_lines() {
        let mut vt = AvtEmulator::new(80, 24, 5_000);
        for i in 0..50_000 {
            if i % 3 == 0 {
                vt.feed_bytes(format!("\rprogress {i:05}").as_bytes());
            } else {
                vt.feed_bytes(format!("\rlog-line-{i:05}\r\n").as_bytes());
            }
        }
        assert!(vt.scrollback_len() <= 5_000);
        assert_eq!(
            total_rows_fast(vt.terminal.screen()),
            vt.terminal.screen().all_rows().count()
        );
        let tail = vt.tail_lines(3);
        // 49998 emits `\rprogress 49998` without newline, then 49999 overwrites it via `\rlog-line-49999\r\n`.
        assert_eq!(tail.last().map(String::as_str), Some("log-line-49999"));
        assert_eq!(tail[tail.len() - 2], "log-line-49997");
        assert_eq!(tail[tail.len() - 3], "log-line-49996");

        // Verify scrolled snapshot matches full `all_rows().skip(...)` slice.
        let offset = 137;
        let snap = vt.snapshot(offset);
        let skip = vt.scrollback_len() - offset;
        let expected: Vec<String> = vt
            .terminal
            .screen()
            .all_rows()
            .skip(skip)
            .take(24)
            .map(|r| r.text().trim_end().to_owned())
            .collect();
        assert_eq!(snap.plain_lines(), expected);
        assert!(!snap.cursor.visible);
    }

    #[test]
    fn tail_lines_joins_soft_wrapped_lines_and_handles_zero_max() {
        let mut vt = AvtEmulator::new(6, 3, 20);
        vt.feed_bytes(b"abcdefghijklmn\r\n   \r\nnext");
        assert_eq!(vt.tail_lines(0), Vec::<String>::new());
        assert_eq!(vt.tail_lines(1), vec!["next"]);
        assert_eq!(vt.tail_lines(5), vec!["abcdefghijklmn", "next"]);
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

    #[test]
    fn minimal_and_zero_dimensions_and_max_scroll_offset_never_panic() {
        let mut vt = AvtEmulator::new(0, 0, 0);
        vt.feed_bytes(b"hello\r\nworld\r\n");
        let s0 = vt.snapshot(usize::MAX);
        assert_eq!((s0.cols, s0.rows), (1, 1));
        assert_eq!(s0.cells.len(), 1);

        vt.resize(1, 1);
        vt.feed_bytes(b"abcdef");
        let s1 = vt.snapshot(0);
        assert_eq!(s1.cells.len(), 1);
        let s2 = vt.snapshot(usize::MAX);
        assert_eq!(s2.cells.len(), 1);

        vt.resize(0, 10);
        let s3 = vt.snapshot(0);
        assert_eq!((s3.cols, s3.rows), (1, 10));
        assert_eq!(s3.cells.len(), 10);

        vt.resize(10, 0);
        let s4 = vt.snapshot(usize::MAX);
        assert_eq!((s4.cols, s4.rows), (10, 1));
        assert_eq!(s4.cells.len(), 10);
    }

    #[test]
    fn combining_marks_cjk_reflow_and_incomplete_trailing_utf8_do_not_corrupt() {
        let mut vt = AvtEmulator::new(8, 4, 16);
        // CJK wide chars wrap cleanly without panic and reflow when widened.
        vt.feed_bytes("中文テストabc".as_bytes());
        assert!(!vt.screen_text_lines()[0].is_empty());
        vt.resize(20, 4);
        assert!(vt.screen_text_lines()[0].contains("中文テスト"));

        // Combining mark and truncated UTF-8 tail bytes never panic.
        let mut vt2 = AvtEmulator::new(20, 3, 16);
        vt2.feed_bytes("cafe\u{0301} ".as_bytes());
        vt2.feed_bytes(&[0xE2, 0x9C]); // incomplete UTF-8 sequence (2 of 3 bytes)
        let lines = vt2.screen_text_lines();
        assert!(lines[0].contains("caf"));
    }
}

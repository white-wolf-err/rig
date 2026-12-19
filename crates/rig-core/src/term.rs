/// Terminal cell color decoupled from any concrete VT crate (`avt` stays inside `rig-exec`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TermColor {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// Compact SGR attribute bitset for rendered VT cells.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TermCellAttrs(u8);

impl TermCellAttrs {
    pub const BOLD: u8 = 1 << 0;
    pub const FAINT: u8 = 1 << 1;
    pub const ITALIC: u8 = 1 << 2;
    pub const UNDERLINE: u8 = 1 << 3;
    pub const STRIKETHROUGH: u8 = 1 << 4;
    pub const BLINK: u8 = 1 << 5;
    pub const INVERSE: u8 = 1 << 6;

    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    #[must_use]
    pub const fn contains(self, flag: u8) -> bool {
        (self.0 & flag) != 0
    }
}

/// Single rendered cell inside an immutable `TermSnapshot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermCell {
    pub ch: char,
    pub width: u8,
    pub fg: TermColor,
    pub bg: TermColor,
    pub attrs: TermCellAttrs,
}

impl Default for TermCell {
    fn default() -> Self {
        Self {
            ch: ' ',
            width: 1,
            fg: TermColor::Default,
            bg: TermColor::Default,
            attrs: TermCellAttrs::empty(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TermCursor {
    pub col: u16,
    pub row: u16,
    pub visible: bool,
}

/// Immutable viewport snapshot published by `rig-exec` via `watch` channel (<=60 fps).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TermSnapshot {
    pub cols: u16,
    pub rows: u16,
    pub cells: Vec<TermCell>,
    pub cursor: TermCursor,
    pub scrollback_len: usize,
    pub scroll_offset: usize,
    pub dirty_gen: u64,
}

impl TermSnapshot {
    #[must_use]
    pub fn empty(cols: u16, rows: u16) -> Self {
        let count = usize::from(cols) * usize::from(rows);
        Self {
            cols,
            rows,
            cells: vec![TermCell::default(); count],
            cursor: TermCursor::default(),
            scrollback_len: 0,
            scroll_offset: 0,
            dirty_gen: 0,
        }
    }

    #[must_use]
    pub fn row_cells(&self, row: u16) -> &[TermCell] {
        let cols = usize::from(self.cols);
        let r = usize::from(row);
        let start = r.saturating_mul(cols);
        let end = start.saturating_add(cols).min(self.cells.len());
        if start >= self.cells.len() {
            &[]
        } else {
            &self.cells[start..end]
        }
    }

    #[must_use]
    pub fn plain_lines(&self) -> Vec<String> {
        let mut lines = Vec::with_capacity(usize::from(self.rows));
        for r in 0..self.rows {
            let mut line = String::new();
            for cell in self.row_cells(r) {
                if cell.width > 0 {
                    line.push(cell.ch);
                }
            }
            while line.ends_with(' ') {
                line.pop();
            }
            lines.push(line);
        }
        lines
    }
}

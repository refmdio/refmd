//! GFM pipe table parsing, cell-level editing, and Markdown serialization.

use super::units::is_table_delimiter;

/// Column text alignment in a GFM pipe table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableAlign {
    None,
    Left,
    Center,
    Right,
}

/// Structured representation of a GFM pipe table for cell-level inline editing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedTable {
    pub headers: Vec<String>,
    pub alignments: Vec<TableAlign>,
    pub rows: Vec<Vec<String>>,
}

impl ParsedTable {
    pub fn col_count(&self) -> usize {
        self.headers.len()
    }

    /// Total editable rows including the header row (`row == 0`).
    pub fn row_count(&self) -> usize {
        1 + self.rows.len()
    }

    pub fn cell(&self, row: usize, col: usize) -> &str {
        if row == 0 {
            self.headers.get(col).map_or("", String::as_str)
        } else {
            self.rows
                .get(row - 1)
                .and_then(|r| r.get(col))
                .map_or("", String::as_str)
        }
    }

    pub fn set_cell(&mut self, row: usize, col: usize, value: String) {
        if col >= self.headers.len() {
            return;
        }
        if row == 0 {
            self.headers[col] = value;
        } else if let Some(r) = self.rows.get_mut(row - 1) {
            if r.len() < self.headers.len() {
                r.resize(self.headers.len(), String::new());
            }
            r[col] = value;
        }
    }

    pub fn add_row(&mut self, after_row: Option<usize>) -> usize {
        let blank = vec![String::new(); self.headers.len()];
        match after_row {
            Some(row) if row < self.rows.len() => {
                self.rows.insert(row, blank);
                row + 1
            }
            _ => {
                self.rows.push(blank);
                self.rows.len()
            }
        }
    }

    /// Inserts a blank body row at `body_index` (`0` = first body row).
    /// Returns the new 1-based table row index.
    pub fn insert_row(&mut self, body_index: usize) -> usize {
        let idx = body_index.min(self.rows.len());
        self.rows
            .insert(idx, vec![String::new(); self.headers.len()]);
        idx + 1
    }

    /// Moves a body row (`1..row_count`) from `from_row` to `to_row`.
    pub fn move_row(&mut self, from_row: usize, to_row: usize) -> bool {
        if from_row == 0
            || to_row == 0
            || from_row > self.rows.len()
            || to_row > self.rows.len()
            || from_row == to_row
        {
            return false;
        }
        let row = self.rows.remove(from_row - 1);
        self.rows.insert(to_row - 1, row);
        true
    }

    /// Deletes a body row (`row >= 1`). Returns `false` if `row == 0` (header)
    /// or out of bounds.
    pub fn delete_row(&mut self, row: usize) -> bool {
        if row == 0 || row > self.rows.len() {
            return false;
        }
        self.rows.remove(row - 1);
        true
    }

    pub fn add_col(&mut self) -> usize {
        self.insert_col(self.headers.len())
    }

    /// Inserts a blank column at `at_col`.
    pub fn insert_col(&mut self, at_col: usize) -> usize {
        let idx = at_col.min(self.headers.len());
        self.headers.insert(idx, String::new());
        self.alignments.insert(idx, TableAlign::None);
        for row in &mut self.rows {
            if row.len() < idx {
                row.resize(idx, String::new());
            }
            row.insert(idx, String::new());
        }
        idx
    }

    /// Moves column `from_col` to `to_col`, keeping headers, alignments, and
    /// all body rows in sync.
    pub fn move_col(&mut self, from_col: usize, to_col: usize) -> bool {
        let cols = self.headers.len();
        if from_col >= cols || to_col >= cols || from_col == to_col {
            return false;
        }
        let h = self.headers.remove(from_col);
        self.headers.insert(to_col, h);
        if self.alignments.len() < cols {
            self.alignments.resize(cols, TableAlign::None);
        }
        let a = self.alignments.remove(from_col);
        self.alignments.insert(to_col, a);
        for row in &mut self.rows {
            if row.len() < cols {
                row.resize(cols, String::new());
            }
            let c = row.remove(from_col);
            row.insert(to_col, c);
        }
        true
    }

    /// Deletes column `col` when the table has at least 2 columns.
    pub fn delete_col(&mut self, col: usize) -> bool {
        if self.headers.len() <= 1 || col >= self.headers.len() {
            return false;
        }
        self.headers.remove(col);
        if col < self.alignments.len() {
            self.alignments.remove(col);
        }
        for row in &mut self.rows {
            if col < row.len() {
                row.remove(col);
            }
        }
        true
    }

    pub fn set_align(&mut self, col: usize, align: TableAlign) {
        if let Some(slot) = self.alignments.get_mut(col) {
            *slot = align;
        }
    }

    /// Serializes the table back into clean GFM pipe-table Markdown.
    pub fn to_markdown(&self) -> String {
        let cols = self.headers.len().max(1);
        let format_row = |cells: &[String]| -> String {
            let mut out = String::from("|");
            for c in 0..cols {
                let raw = cells.get(c).map_or("", String::as_str);
                let escaped = escape_table_cell(raw);
                out.push(' ');
                out.push_str(&escaped);
                out.push_str(" |");
            }
            out
        };
        let mut lines = Vec::with_capacity(2 + self.rows.len());
        lines.push(format_row(&self.headers));
        let mut delim = String::from("|");
        for c in 0..cols {
            let token = match self.alignments.get(c).copied().unwrap_or(TableAlign::None) {
                TableAlign::None => "---",
                TableAlign::Left => ":---",
                TableAlign::Center => ":---:",
                TableAlign::Right => "---:",
            };
            delim.push(' ');
            delim.push_str(token);
            delim.push_str(" |");
        }
        lines.push(delim);
        for row in &self.rows {
            lines.push(format_row(row));
        }
        lines.join("\n")
    }
}

fn escape_table_cell(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\n' => out.push_str("<br>"),
            '\r' => {}
            '\\' => {
                out.push('\\');
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '|' => out.push_str("\\|"),
            _ => out.push(ch),
        }
    }
    out
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = if inner.ends_with('|') && !inner.ends_with("\\|") {
        &inner[..inner.len() - 1]
    } else {
        inner
    };
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'|') {
            chars.next();
            current.push('|');
        } else if ch == '|' {
            cells.push(current.trim().to_owned());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    cells.push(current.trim().to_owned());
    cells
}

fn parse_table_align(cell: &str) -> TableAlign {
    let t = cell.trim();
    let left = t.starts_with(':');
    let right = t.ends_with(':');
    match (left, right) {
        (true, true) => TableAlign::Center,
        (true, false) => TableAlign::Left,
        (false, true) => TableAlign::Right,
        (false, false) => TableAlign::None,
    }
}

/// Parses a GFM pipe table from its raw Markdown source.
pub fn parse_gfm_table(source: &str) -> Option<ParsedTable> {
    let lines: Vec<&str> = source.lines().collect();
    if lines.len() < 2 || !lines[0].contains('|') || !is_table_delimiter(lines[1]) {
        return None;
    }
    let mut headers = split_table_row(lines[0]);
    let delim_cells = split_table_row(lines[1]);
    let mut alignments: Vec<TableAlign> = delim_cells
        .iter()
        .map(|cell| parse_table_align(cell))
        .collect();
    let mut rows: Vec<Vec<String>> = lines[2..].iter().map(|l| split_table_row(l)).collect();

    let cols = headers
        .len()
        .max(alignments.len())
        .max(rows.iter().map(Vec::len).max().unwrap_or(0))
        .max(1);
    headers.resize(cols, String::new());
    alignments.resize(cols, TableAlign::None);
    for row in &mut rows {
        row.resize(cols, String::new());
    }
    Some(ParsedTable {
        headers,
        alignments,
        rows,
    })
}

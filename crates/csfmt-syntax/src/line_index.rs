use crate::TextRange;

/// 0-indexed `(line, col)` position within a source file (where `col` is a byte offset from the
/// start of the line).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LineCol {
    /// 0-indexed line number.
    pub line: usize,
    /// 0-indexed byte column within the line.
    pub col: usize,
}

impl LineCol {
    pub const fn new(line: usize, col: usize) -> Self {
        Self { line, col }
    }

    /// Converts this 0-indexed position to a 1-indexed `(line, col)` tuple.
    pub const fn to_one_based(self) -> (usize, usize) {
        (self.line + 1, self.col + 1)
    }
}

/// Precomputed index of line start byte offsets enabling O(log N) bidirectional mapping
/// between byte offsets and `(line, col)` coordinates (0-indexed and 1-indexed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineIndex {
    line_starts: Vec<usize>,
    len: usize,
}

impl LineIndex {
    /// Builds a `LineIndex` for `source`, treating `\r\n`, `\n`, and `\r` as line breaks.
    pub fn new(source: &str) -> Self {
        let bytes = source.as_bytes();
        let mut line_starts = vec![0];
        let mut i = 0;

        while i < bytes.len() {
            match bytes[i] {
                b'\r' => {
                    if bytes.get(i + 1) == Some(&b'\n') {
                        i += 2;
                    } else {
                        i += 1;
                    }
                    line_starts.push(i);
                }
                b'\n' => {
                    i += 1;
                    line_starts.push(i);
                }
                _ => i += 1,
            }
        }

        Self {
            line_starts,
            len: bytes.len(),
        }
    }

    /// Returns the total number of lines in the indexed source (at least 1).
    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// Returns the raw slice of line start byte offsets.
    pub fn line_starts(&self) -> &[usize] {
        &self.line_starts
    }

    /// Returns the total byte length of the indexed source.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if the indexed source is empty.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Maps a byte offset to a 0-indexed `LineCol` in O(log N).
    /// Offsets past the end of the source are clamped to `self.len()`.
    pub fn line_col(&self, byte_offset: usize) -> LineCol {
        let offset = byte_offset.min(self.len);
        let idx = self.line_starts.partition_point(|&start| start <= offset);
        let line = idx.saturating_sub(1);
        let col = offset - self.line_starts[line];
        LineCol { line, col }
    }

    /// Maps a byte offset to a 1-indexed `(line, col)` pair in O(log N).
    pub fn line_col_one_based(&self, byte_offset: usize) -> (usize, usize) {
        self.line_col(byte_offset).to_one_based()
    }

    /// Maps a 0-indexed `(line, col)` coordinate to a byte offset.
    /// Returns `None` if `line` is out of range or `col` exceeds the line's byte length.
    pub fn offset(&self, line: usize, col: usize) -> Option<usize> {
        let range = self.line_range(line)?;
        let candidate = range.start.checked_add(col)?;
        if candidate <= range.end {
            Some(candidate)
        } else {
            None
        }
    }

    /// Maps a 1-indexed `(line, col)` coordinate to a byte offset.
    /// Returns `None` if `line == 0`, `col == 0`, or the coordinate is out of range.
    pub fn offset_one_based(&self, line: usize, col: usize) -> Option<usize> {
        if line == 0 || col == 0 {
            return None;
        }
        self.offset(line - 1, col - 1)
    }

    /// Returns the half-open byte range `[start, end)` of the given 0-indexed line
    /// (including its trailing newline, if any).
    pub fn line_range(&self, line: usize) -> Option<TextRange> {
        let start = *self.line_starts.get(line)?;
        let end = self.line_starts.get(line + 1).copied().unwrap_or(self.len);
        Some(TextRange::new(start, end))
    }
}

//! Source files and the mapping from byte offsets back to line and column.
//!
//! Everything downstream of the lexer works in byte offsets. Line and column
//! are computed only when a diagnostic is rendered, so the common path never
//! pays for them.

use crate::span::Span;

/// Handle to a file inside a [`SourceMap`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct FileId(u32);

impl FileId {
    /// The file's position in the [`SourceMap`] that handed it out.
    pub fn index(&self) -> u32 {
        self.0
    }
}

/// A one based line and column pair, suitable for showing to a person.
///
/// The column counts characters rather than bytes, so an underline lines up
/// under non-ASCII text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Location {
    pub line: u32,
    pub column: u32,
}

/// A single source file, with a precomputed index of where each line starts.
pub struct SourceFile {
    name: String,
    text: String,
    line_starts: Vec<u32>,
}

impl SourceFile {
    fn new(name: String, text: String) -> Self {
        let mut line_starts = vec![0u32];
        for (offset, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                line_starts.push(offset as u32 + 1);
            }
        }
        Self {
            name,
            text,
            line_starts,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn line_count(&self) -> u32 {
        self.line_starts.len() as u32
    }

    /// Resolves a byte offset to a one based line and column.
    ///
    /// Offsets past the end of the file clamp to the last position, so a
    /// diagnostic about unexpected end of input still renders somewhere sane.
    pub fn location(&self, offset: u32) -> Location {
        let offset = offset.min(self.text.len() as u32);
        let line_index = match self.line_starts.binary_search(&offset) {
            Ok(exact) => exact,
            Err(next) => next - 1,
        };
        let line_start = self.line_starts[line_index] as usize;
        // A byte order mark is not part of the program, and the lexer starts
        // after it. Counting it as a column would move every diagnostic on the
        // first line one column to the right.
        let content_start = if line_index == 0 && self.text.starts_with('\u{FEFF}') {
            line_start + '\u{FEFF}'.len_utf8()
        } else {
            line_start
        };
        let offset = offset as usize;
        let column = if offset <= content_start {
            1
        } else {
            self.text[content_start..offset].chars().count() as u32 + 1
        };
        Location {
            line: line_index as u32 + 1,
            column,
        }
    }

    /// The text of a one based line, without its trailing newline.
    pub fn line_text(&self, line: u32) -> &str {
        if line == 0 || line > self.line_count() {
            return "";
        }
        let mut start = self.line_starts[line as usize - 1] as usize;
        if line == 1 && self.text.starts_with('\u{FEFF}') {
            start += '\u{FEFF}'.len_utf8();
        }
        let end = self
            .line_starts
            .get(line as usize)
            .map(|&next| next as usize)
            .unwrap_or(self.text.len());
        self.text[start..end].trim_end_matches(['\n', '\r'])
    }

    pub fn slice(&self, span: Span) -> &str {
        let end = (span.end as usize).min(self.text.len());
        let start = (span.start as usize).min(end);
        &self.text[start..end]
    }
}

/// Owns every file the compiler has seen.
#[derive(Default)]
pub struct SourceMap {
    files: Vec<SourceFile>,
}

impl SourceMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, name: impl Into<String>, text: impl Into<String>) -> FileId {
        let id = FileId(self.files.len() as u32);
        self.files.push(SourceFile::new(name.into(), text.into()));
        id
    }

    /// # Panics
    ///
    /// Panics if the id came from a different `SourceMap`, which is a bug
    /// rather than a recoverable condition.
    pub fn file(&self, id: FileId) -> &SourceFile {
        &self.files[id.0 as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::SourceMap;

    fn map(text: &str) -> (SourceMap, super::FileId) {
        let mut map = SourceMap::new();
        let id = map.add("test.deed", text);
        (map, id)
    }

    #[test]
    fn locations_are_one_based() {
        let (map, id) = map("abc\ndef\n");
        let file = map.file(id);
        assert_eq!(file.location(0), super::Location { line: 1, column: 1 });
        assert_eq!(file.location(2), super::Location { line: 1, column: 3 });
        assert_eq!(file.location(4), super::Location { line: 2, column: 1 });
    }

    #[test]
    fn newline_belongs_to_the_line_it_ends() {
        let (map, id) = map("ab\ncd");
        let file = map.file(id);
        assert_eq!(file.location(2), super::Location { line: 1, column: 3 });
        assert_eq!(file.location(3), super::Location { line: 2, column: 1 });
    }

    #[test]
    fn columns_count_characters_not_bytes() {
        let (map, id) = map("çğü x");
        let file = map.file(id);
        let offset = "çğü ".len() as u32;
        assert_eq!(
            file.location(offset),
            super::Location { line: 1, column: 5 }
        );
    }

    #[test]
    fn a_byte_order_mark_is_not_part_of_the_first_line() {
        let text = "\u{FEFF}module @\n";
        let (map, id) = map(text);
        let file = map.file(id);
        let at = text.find('@').unwrap() as u32;
        assert_eq!(file.location(at), super::Location { line: 1, column: 8 });
        assert_eq!(file.location(0), super::Location { line: 1, column: 1 });
        assert_eq!(file.location(1), super::Location { line: 1, column: 1 });
        assert_eq!(file.line_text(1), "module @");
    }

    #[test]
    fn offsets_past_the_end_clamp() {
        let (map, id) = map("ab");
        let file = map.file(id);
        assert_eq!(file.location(999), super::Location { line: 1, column: 3 });
    }

    #[test]
    fn line_text_drops_the_newline() {
        let (map, id) = map("first\r\nsecond\n");
        let file = map.file(id);
        assert_eq!(file.line_text(1), "first");
        assert_eq!(file.line_text(2), "second");
        assert_eq!(file.line_text(99), "");
    }

    #[test]
    fn the_last_line_is_still_a_line() {
        // `line > line_count` rejects past-the-end. `>=` would also reject the
        // final line itself. A file with no trailing newline still has that
        // last line, and renderers ask for it by number.
        let (map, id) = map("only");
        let file = map.file(id);
        assert_eq!(file.line_count(), 1);
        assert_eq!(file.line_text(1), "only");
        assert_eq!(file.line_text(2), "");
    }

    #[test]
    fn file_ids_are_the_order_files_were_added() {
        let mut map = SourceMap::new();
        let first = map.add("a.deed", "");
        let second = map.add("b.deed", "");
        assert_eq!(first.index(), 0);
        assert_eq!(second.index(), 1);
        // The id is what `file` looks up by, so swapping either number hands
        // back the other source.
        assert_eq!(map.file(first).name(), "a.deed");
        assert_eq!(map.file(second).name(), "b.deed");
    }
}

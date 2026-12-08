use std::fmt;
use std::ops::Range;

use crate::Error;
use crate::piece_tree::{Chunks, Tree};

/// counts every change to a buffer. goes up on edit, undo and redo, never down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Revision(u64);

impl Revision {
    pub const fn get(self) -> u64 {
        self.0
    }

    pub(crate) const fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// read-only text at one revision. cloning is cheap, later edits to the
/// buffer never touch it, so it can go to another thread.
///
/// lines split on `\n` only. a `\r` before it is ordinary text here; line
/// ending policy belongs to whoever loads and saves the file.
#[derive(Clone, Debug, Default)]
pub struct TextSnapshot {
    pub(crate) tree: Tree,
    pub(crate) revision: Revision,
}

impl TextSnapshot {
    pub fn revision(&self) -> Revision {
        self.revision
    }

    /// length in bytes.
    pub fn len(&self) -> usize {
        self.tree.summary().bytes
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// lines, always at least one. text ending in `\n` has an empty last line.
    pub fn line_count(&self) -> usize {
        self.tree.summary().newlines + 1
    }

    pub fn is_char_boundary(&self, offset: usize) -> bool {
        offset <= self.len() && self.tree.is_char_boundary(offset)
    }

    /// text chunks over `range`, in order, without copying.
    ///
    /// # Errors
    ///
    /// `range` is inverted, past the end or splits a char.
    pub fn chunks(&self, range: Range<usize>) -> Result<Chunks<'_>, Error> {
        self.check_range(&range)?;
        Ok(self.tree.chunks(range))
    }

    /// text chunks from `offset` to the end, without copying. a parser can
    /// pull from this and stop whenever it likes.
    ///
    /// # Errors
    ///
    /// `offset` is past the end or splits a char.
    pub fn chunks_at(&self, offset: usize) -> Result<Chunks<'_>, Error> {
        self.chunks(offset..self.len())
    }

    /// the bytes of the one piece that holds `offset`, from `offset` on.
    /// empty at the end. for parsers that ask for text by byte position;
    /// unlike the other readers `offset` may sit inside a char. call again
    /// at `offset + chunk.len()` for the next one.
    ///
    /// # Errors
    ///
    /// `offset` is past the end.
    pub fn chunk_at(&self, offset: usize) -> Result<&[u8], Error> {
        if offset > self.len() {
            return Err(Error::OutOfBounds {
                offset,
                len: self.len(),
            });
        }
        Ok(self.tree.chunk_at(offset))
    }

    /// bytes from `offset` to the end.
    ///
    /// # Errors
    ///
    /// `offset` is past the end or splits a char.
    pub fn bytes_at(&self, offset: usize) -> Result<Bytes<'_>, Error> {
        Ok(Bytes {
            chunks: self.chunks_at(offset)?,
            current: [].iter(),
        })
    }

    /// chars from `offset` to the end.
    ///
    /// # Errors
    ///
    /// `offset` is past the end or splits a char.
    pub fn chars_at(&self, offset: usize) -> Result<Chars<'_>, Error> {
        Ok(Chars {
            chunks: self.chunks_at(offset)?,
            current: "".chars(),
        })
    }

    /// copies `range` out.
    ///
    /// # Errors
    ///
    /// same as [`TextSnapshot::chunks`].
    pub fn slice(&self, range: Range<usize>) -> Result<String, Error> {
        let mut out = String::with_capacity(range.len());
        out.extend(self.chunks(range)?);
        Ok(out)
    }

    /// every line, first to last, with the byte it starts at and its text
    /// without the `\n`: one walk over the text, no lookup per line. a text
    /// ending in `\n` ends with an empty line, as [`TextSnapshot::line_count`]
    /// counts it.
    pub fn lines(&self) -> Lines<'_> {
        Lines {
            chunks: self.tree.chunks(0..self.len()),
            rest: "",
            at: 0,
            done: false,
        }
    }

    /// line holding `offset`, from 0.
    ///
    /// # Errors
    ///
    /// `offset` is past the end.
    pub fn line_of(&self, offset: usize) -> Result<usize, Error> {
        self.check_offset(offset)?;
        Ok(self.tree.line_of(offset))
    }

    /// byte where `line` starts.
    ///
    /// # Errors
    ///
    /// `line` is past the last line.
    pub fn line_start(&self, line: usize) -> Result<usize, Error> {
        self.check_line(line)?;
        Ok(self.tree.line_start(line))
    }

    /// bytes of `line` without its `\n`.
    ///
    /// # Errors
    ///
    /// `line` is past the last line.
    pub fn line_range(&self, line: usize) -> Result<Range<usize>, Error> {
        let start = self.line_start(line)?;
        let end = if line + 1 < self.line_count() {
            self.tree.line_start(line + 1) - 1
        } else {
            self.len()
        };
        Ok(start..end)
    }

    pub(crate) fn check_offset(&self, offset: usize) -> Result<(), Error> {
        if offset > self.len() {
            return Err(Error::OutOfBounds {
                offset,
                len: self.len(),
            });
        }
        if !self.tree.is_char_boundary(offset) {
            return Err(Error::NotCharBoundary { offset });
        }
        Ok(())
    }

    pub(crate) fn check_range(&self, range: &Range<usize>) -> Result<(), Error> {
        if range.start > range.end {
            return Err(Error::Inverted {
                start: range.start,
                end: range.end,
            });
        }
        self.check_offset(range.start)?;
        self.check_offset(range.end)
    }

    pub(crate) fn check_line(&self, line: usize) -> Result<(), Error> {
        if line >= self.line_count() {
            return Err(Error::LineOutOfBounds {
                line,
                lines: self.line_count(),
            });
        }
        Ok(())
    }
}

/// the lines of a snapshot; see [`TextSnapshot::lines`].
pub struct Lines<'a> {
    chunks: Chunks<'a>,
    rest: &'a str,
    at: usize,
    done: bool,
}

impl Iterator for Lines<'_> {
    type Item = (usize, String);

    fn next(&mut self) -> Option<(usize, String)> {
        if self.done {
            return None;
        }
        let start = self.at;
        let mut line = String::new();
        loop {
            if self.rest.is_empty() {
                match self.chunks.next() {
                    Some(chunk) => self.rest = chunk,
                    None => {
                        self.done = true;
                        return Some((start, line));
                    }
                }
            }
            match self.rest.find('\n') {
                Some(i) => {
                    line.push_str(&self.rest[..i]);
                    self.rest = &self.rest[i + 1..];
                    self.at += i + 1;
                    return Some((start, line));
                }
                None => {
                    line.push_str(self.rest);
                    self.at += self.rest.len();
                    self.rest = "";
                }
            }
        }
    }
}

/// bytes of a snapshot from an offset; see [`TextSnapshot::bytes_at`].
pub struct Bytes<'a> {
    chunks: Chunks<'a>,
    current: std::slice::Iter<'a, u8>,
}

impl Iterator for Bytes<'_> {
    type Item = u8;

    fn next(&mut self) -> Option<u8> {
        loop {
            if let Some(&b) = self.current.next() {
                return Some(b);
            }
            self.current = self.chunks.next()?.as_bytes().iter();
        }
    }
}

/// chars of a snapshot from an offset; see [`TextSnapshot::chars_at`].
pub struct Chars<'a> {
    chunks: Chunks<'a>,
    current: std::str::Chars<'a>,
}

impl Iterator for Chars<'_> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        loop {
            if let Some(c) = self.current.next() {
                return Some(c);
            }
            self.current = self.chunks.next()?.chars();
        }
    }
}

/// the whole text in one string, sized once.
impl From<&TextSnapshot> for String {
    fn from(text: &TextSnapshot) -> String {
        let mut out = String::with_capacity(text.len());
        out.extend(text.tree.chunks(0..text.len()));
        out
    }
}

impl fmt::Display for TextSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.tree
            .chunks(0..self.len())
            .try_for_each(|chunk| f.write_str(chunk))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TextBuffer;

    fn snap(text: &str) -> TextSnapshot {
        TextSnapshot {
            tree: Tree::from_text(text),
            revision: Revision::default(),
        }
    }

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n.max(1) as u64) as usize
        }
    }

    /// a buffer chopped up by random edits, and the plain string it matches.
    fn scrambled(seed: u64) -> (TextBuffer, String) {
        const BITS: [&str; 6] = ["x", "\n", "가", "😀", "é\r\n", "word "];
        let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D));
        let mut model = "seed text\n".repeat(200);
        let mut buffer = TextBuffer::from_text(&model);
        for _ in 0..400 {
            let mut start = rng.below(model.len() + 1);
            while !model.is_char_boundary(start) {
                start -= 1;
            }
            let mut end = (start + rng.below(40)).min(model.len());
            while !model.is_char_boundary(end) {
                end -= 1;
            }
            let text: String = (0..rng.below(4)).map(|_| BITS[rng.below(6)]).collect();
            model.replace_range(start..end, &text);
            buffer.replace(start..end, &text).unwrap();
        }
        (buffer, model)
    }

    #[test]
    fn readers_from_an_offset_match_string() {
        for seed in 1..=6u64 {
            let (buffer, model) = scrambled(seed);
            let snap = buffer.snapshot();
            let mut rng = Rng(seed * 77 + 1);
            for _ in 0..60 {
                let at = rng.below(model.len() + 1);
                if model.is_char_boundary(at) {
                    let chunks: String = snap.chunks_at(at).unwrap().collect();
                    assert_eq!(chunks, model[at..]);
                    assert!(snap.chunks_at(at).unwrap().all(|c| !c.is_empty()));
                    assert!(snap.bytes_at(at).unwrap().eq(model[at..].bytes()));
                    assert!(snap.chars_at(at).unwrap().eq(model[at..].chars()));
                } else {
                    assert!(matches!(
                        snap.chunks_at(at),
                        Err(Error::NotCharBoundary { .. })
                    ));
                    assert!(snap.bytes_at(at).is_err());
                    assert!(snap.chars_at(at).is_err());
                }
                // raw chunks walk the whole tail from any byte, mid char too
                let mut got = Vec::new();
                let mut pos = at;
                loop {
                    let chunk = snap.chunk_at(pos).unwrap();
                    if chunk.is_empty() {
                        break;
                    }
                    got.extend_from_slice(chunk);
                    pos += chunk.len();
                }
                assert_eq!(got, model.as_bytes()[at..]);
            }
            assert!(snap.chunk_at(model.len()).unwrap().is_empty());
            assert_eq!(
                snap.chunk_at(model.len() + 1),
                Err(Error::OutOfBounds {
                    offset: model.len() + 1,
                    len: model.len()
                })
            );
        }
    }

    #[test]
    fn readers_on_empty_text() {
        let s = snap("");
        assert_eq!(s.chunks_at(0).unwrap().count(), 0);
        assert_eq!(s.bytes_at(0).unwrap().count(), 0);
        assert_eq!(s.chars_at(0).unwrap().count(), 0);
        assert!(s.chunk_at(0).unwrap().is_empty());
        assert!(s.chunks_at(1).is_err());
    }

    #[test]
    fn lines_match_line_ranges() {
        for text in ["", "a", "a\n", "\n\n", "one\ntwo\r\nthree", "가\n나다\n"] {
            let s = snap(text);
            let walked: Vec<(usize, String)> = s.lines().collect();
            assert_eq!(walked.len(), s.line_count(), "{text:?}");
            for (line, (start, got)) in walked.iter().enumerate() {
                let range = s.line_range(line).unwrap();
                assert_eq!(*start, range.start, "{text:?} line {line}");
                assert_eq!(got, &s.slice(range).unwrap(), "{text:?} line {line}");
            }
            assert_eq!(String::from(&s), text);
        }
        // lines that run across many pieces
        let big: String = (0..3000)
            .map(|i| format!("line {i} {}\n", "x".repeat(i % 97)))
            .collect();
        let s = snap(&big);
        assert_eq!(s.lines().count(), s.line_count());
        let (start, last_full) = s.lines().nth(2999).unwrap();
        assert_eq!(start, s.line_start(2999).unwrap());
        assert_eq!(last_full, s.slice(s.line_range(2999).unwrap()).unwrap());
        assert_eq!(String::from(&s), big);
    }

    #[test]
    fn lines_of_small_text() {
        let s = snap("ab\n\ncd");
        assert_eq!(s.line_count(), 3);
        assert_eq!(s.line_range(0), Ok(0..2));
        assert_eq!(s.line_range(1), Ok(3..3));
        assert_eq!(s.line_range(2), Ok(4..6));
        assert_eq!(s.line_of(3), Ok(1));
        assert_eq!(s.line_of(6), Ok(2));
        assert_eq!(
            s.line_range(3),
            Err(Error::LineOutOfBounds { line: 3, lines: 3 })
        );
    }

    #[test]
    fn empty_text_has_one_line() {
        let s = snap("");
        assert_eq!(s.line_count(), 1);
        assert_eq!(s.line_range(0), Ok(0..0));
        assert_eq!(s.to_string(), "");
    }

    #[test]
    fn trailing_newline_gives_empty_last_line() {
        let s = snap("Hello world\n");
        assert_eq!(s.line_count(), 2);
        assert_eq!(s.line_range(1), Ok(12..12));
    }

    #[test]
    fn slices_refuse_split_chars() {
        let s = snap("가나다");
        assert_eq!(s.slice(3..6).as_deref(), Ok("나"));
        assert_eq!(s.slice(1..6), Err(Error::NotCharBoundary { offset: 1 }));
        let inverted = Range { start: 6, end: 3 };
        assert_eq!(s.slice(inverted), Err(Error::Inverted { start: 6, end: 3 }));
        assert_eq!(
            s.slice(0..10),
            Err(Error::OutOfBounds { offset: 10, len: 9 })
        );
    }
}

use std::borrow::Cow;
use std::fmt;
use std::ops::Range;

use crate::Error;
use crate::piece_tree::{Chunks, ChunksRev, MemoryUsage, Seen, Tree};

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

    /// approximate heap bytes this snapshot holds: text, piece records and
    /// tree nodes. a source shared by many pieces counts once. what other
    /// snapshots or the buffer share with it still counts here in full; for
    /// the real total over several, use [`MemoryUsage::of`].
    pub fn memory(&self) -> MemoryUsage {
        MemoryUsage::of([self])
    }

    /// lines from `line` to the last, like [`TextSnapshot::lines`] but
    /// starting anywhere. no walk from the top: it costs one tree lookup.
    ///
    /// # Errors
    ///
    /// `line` is past the last line.
    pub fn lines_at(&self, line: usize) -> Result<Lines<'_>, Error> {
        let start = self.line_start(line)?;
        Ok(Lines {
            chunks: self.tree.chunks(start..self.len()),
            rest: "",
            at: start,
            done: false,
        })
    }

    /// lines from `line` up to the first, going backwards, with the byte each
    /// starts at and its text without the `\n`. one tree lookup to start.
    ///
    /// # Errors
    ///
    /// `line` is past the last line.
    pub fn lines_rev_from(&self, line: usize) -> Result<LinesRev<'_>, Error> {
        let end = self.line_range(line)?.end;
        Ok(LinesRev {
            chunks: self.tree.chunks_rev(end),
            rest: "",
            end,
            done: false,
        })
    }

    /// length in bytes of the longest line, without its `\n`. a `\r` before
    /// it counts. kept as a total in every tree node, so reading it is
    /// constant time and an edit pays only for the path it touches.
    pub fn longest_line(&self) -> usize {
        self.tree.summary().longest_line()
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

    /// bytes of `line` without its terminator: no `\n`, and no `\r` before
    /// that `\n`. a `\r` that does not end a line, like one at the end of the
    /// last line, stays.
    ///
    /// # Errors
    ///
    /// `line` is past the last line.
    pub fn line_content_range(&self, line: usize) -> Result<Range<usize>, Error> {
        let mut range = self.line_range(line)?;
        if self.line_terminator(line)? == Some(LineEnding::Crlf) {
            range.end -= 1;
        }
        Ok(range)
    }

    /// how `line` ends: `None` for the last line, which has no terminator.
    ///
    /// # Errors
    ///
    /// `line` is past the last line.
    pub fn line_terminator(&self, line: usize) -> Result<Option<LineEnding>, Error> {
        let range = self.line_range(line)?;
        if range.end == self.len() {
            return Ok(None);
        }
        let cr =
            range.end > range.start && self.tree.chunk_at(range.end - 1).first() == Some(&b'\r');
        Ok(Some(if cr { LineEnding::Crlf } else { LineEnding::Lf }))
    }

    /// counts the line endings in the text, one pass.
    pub fn line_endings(&self) -> LineEndings {
        let mut counts = LineEndings::default();
        let mut after_cr = false;
        for chunk in self.tree.chunks(0..self.len()) {
            for &b in chunk.as_bytes() {
                match b {
                    b'\n' if after_cr => {
                        counts.cr -= 1;
                        counts.crlf += 1;
                    }
                    b'\n' => counts.lf += 1,
                    b'\r' => counts.cr += 1,
                    _ => {}
                }
                after_cr = b == b'\r';
            }
        }
        counts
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

/// a line terminator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
}

impl LineEnding {
    pub const fn as_str(self) -> &'static str {
        match self {
            LineEnding::Lf => "\n",
            LineEnding::Crlf => "\r\n",
        }
    }
}

/// how many of each line ending a text has; see
/// [`TextSnapshot::line_endings`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LineEndings {
    /// `\n` with no `\r` before it.
    pub lf: usize,
    /// `\r\n` pairs.
    pub crlf: usize,
    /// `\r` not followed by `\n`. not a line break here.
    pub cr: usize,
}

impl LineEndings {
    /// the ending most lines use. a tie goes to `Lf`. none when the text has
    /// no line break.
    pub fn dominant(&self) -> Option<LineEnding> {
        match (self.lf, self.crlf) {
            (0, 0) => None,
            (lf, crlf) if crlf > lf => Some(LineEnding::Crlf),
            _ => Some(LineEnding::Lf),
        }
    }

    /// both `\n` and `\r\n` show up.
    pub fn is_mixed(&self) -> bool {
        self.lf > 0 && self.crlf > 0
    }
}

/// the lines of a snapshot; see [`TextSnapshot::lines`].
pub struct Lines<'a> {
    chunks: Chunks<'a>,
    rest: &'a str,
    at: usize,
    done: bool,
}

impl<'a> Iterator for Lines<'a> {
    type Item = (usize, Cow<'a, str>);

    fn next(&mut self) -> Option<(usize, Cow<'a, str>)> {
        if self.done {
            return None;
        }
        let start = self.at;
        // borrowed while the line sits inside one piece
        let mut line: Cow<'a, str> = Cow::Borrowed("");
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
            let rest = self.rest;
            match rest.find('\n') {
                Some(i) => {
                    self.rest = &rest[i + 1..];
                    self.at += i + 1;
                    push_str(&mut line, &rest[..i]);
                    return Some((start, line));
                }
                None => {
                    push_str(&mut line, rest);
                    self.at += rest.len();
                    self.rest = "";
                }
            }
        }
    }
}

/// appends without copying while `line` is still empty.
fn push_str<'a>(line: &mut Cow<'a, str>, text: &'a str) {
    if line.is_empty() {
        *line = Cow::Borrowed(text);
    } else {
        line.to_mut().push_str(text);
    }
}

impl MemoryUsage {
    /// bytes held by all of `snapshots` together. every node and every text
    /// source is counted once, however many snapshots share it.
    pub fn of<'a>(snapshots: impl IntoIterator<Item = &'a TextSnapshot>) -> MemoryUsage {
        let mut seen = Seen::default();
        let mut usage = MemoryUsage::default();
        for snapshot in snapshots {
            snapshot.tree.count_memory(&mut seen, &mut usage);
        }
        usage
    }
}

/// the lines of a snapshot going up; see [`TextSnapshot::lines_rev_from`].
pub struct LinesRev<'a> {
    chunks: ChunksRev<'a>,
    rest: &'a str,
    /// byte just past `rest`.
    end: usize,
    done: bool,
}

impl<'a> Iterator for LinesRev<'a> {
    type Item = (usize, Cow<'a, str>);

    fn next(&mut self) -> Option<(usize, Cow<'a, str>)> {
        if self.done {
            return None;
        }
        // pieces of the line found so far, last piece first
        let mut tail: Vec<&'a str> = Vec::new();
        loop {
            if self.rest.is_empty() {
                match self.chunks.next() {
                    Some(chunk) => self.rest = chunk,
                    None => {
                        self.done = true;
                        return Some((self.end, join_rev("", tail)));
                    }
                }
            }
            let rest = self.rest;
            match rest.rfind('\n') {
                Some(i) => {
                    let head = &rest[i + 1..];
                    let start = self.end - head.len();
                    self.rest = &rest[..i];
                    self.end = start - 1;
                    return Some((start, join_rev(head, tail)));
                }
                None => {
                    self.end -= rest.len();
                    tail.push(rest);
                    self.rest = "";
                }
            }
        }
    }
}

/// `head` followed by `tail` back to front. borrowed when it is one piece.
fn join_rev<'a>(head: &'a str, mut tail: Vec<&'a str>) -> Cow<'a, str> {
    match (head.is_empty(), tail.len()) {
        (true, 0) => Cow::Borrowed(""),
        (true, 1) => Cow::Borrowed(tail[0]),
        (false, 0) => Cow::Borrowed(head),
        _ => {
            tail.reverse();
            let mut line =
                String::with_capacity(head.len() + tail.iter().map(|t| t.len()).sum::<usize>());
            line.push_str(head);
            line.extend(tail);
            Cow::Owned(line)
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
        scrambled_from(seed, &["x", "\n", "가", "😀", "é\r\n", "word "])
    }

    fn scrambled_from(seed: u64, bits: &[&str]) -> (TextBuffer, String) {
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
            let text: String = (0..rng.below(4))
                .map(|_| bits[rng.below(bits.len())])
                .collect();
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
    fn line_endings_match_string() {
        let bits = ["\r", "\n", "\r\n", "ab", "가", "\r\r"];
        for seed in 1..=8u64 {
            let (buffer, model) = scrambled_from(seed, &bits);
            let snap = buffer.snapshot();
            let counts = snap.line_endings();
            let crlf = model.matches("\r\n").count();
            assert_eq!(counts.crlf, crlf, "seed {seed}");
            assert_eq!(counts.lf, model.matches('\n').count() - crlf);
            assert_eq!(counts.cr, model.matches('\r').count() - crlf);
            assert_eq!(counts.is_mixed(), counts.lf > 0 && counts.crlf > 0);
            let lines: Vec<&str> = model.split('\n').collect();
            assert_eq!(lines.len(), snap.line_count());
            for (i, raw) in lines.iter().enumerate() {
                let last = i + 1 == lines.len();
                let want = if last {
                    raw
                } else {
                    raw.strip_suffix('\r').unwrap_or(raw)
                };
                let got = snap.slice(snap.line_content_range(i).unwrap()).unwrap();
                assert_eq!(got, *want, "seed {seed} line {i}");
                let term = match (last, raw.ends_with('\r')) {
                    (true, _) => None,
                    (false, true) => Some(LineEnding::Crlf),
                    (false, false) => Some(LineEnding::Lf),
                };
                assert_eq!(snap.line_terminator(i).unwrap(), term);
            }
            assert!(snap.line_content_range(lines.len()).is_err());
        }
    }

    #[test]
    fn dominant_ending() {
        let counts = |t: &str| snap(t).line_endings();
        assert_eq!(counts("abc").dominant(), None);
        assert_eq!(counts("a\nb\n").dominant(), Some(LineEnding::Lf));
        assert_eq!(counts("a\r\nb\r\nc\n").dominant(), Some(LineEnding::Crlf));
        assert_eq!(counts("a\r\nb\n").dominant(), Some(LineEnding::Lf));
        assert!(counts("a\r\nb\n").is_mixed());
        assert_eq!(counts("a\rb").cr, 1);
        assert_eq!(counts("a\rb").dominant(), None);
        assert_eq!(LineEnding::Crlf.as_str(), "\r\n");
        // a pair split across pieces still counts as one
        let mut buffer = TextBuffer::from_text("a\r");
        buffer.insert(2, "\n").unwrap();
        let c = buffer.snapshot().line_endings();
        assert_eq!((c.lf, c.crlf, c.cr), (0, 1, 0));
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
            let walked: Vec<(usize, Cow<str>)> = s.lines().collect();
            assert_eq!(walked.len(), s.line_count(), "{text:?}");
            for (line, (start, got)) in walked.iter().enumerate() {
                let range = s.line_range(line).unwrap();
                assert_eq!(*start, range.start, "{text:?} line {line}");
                assert_eq!(
                    got.as_ref(),
                    s.slice(range).unwrap(),
                    "{text:?} line {line}"
                );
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
        assert_eq!(
            last_full.as_ref(),
            s.slice(s.line_range(2999).unwrap()).unwrap()
        );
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

    /// a ~200 MB text, ~3M lines.
    fn huge() -> String {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut text = String::with_capacity(210_000_000);
        let mut n = 0u64;
        while text.len() < 200_000_000 {
            let width = 20 + rng.below(90);
            text.push_str(&format!("{n:08} "));
            for _ in 0..width {
                text.push((b'a' + rng.below(26) as u8) as char);
            }
            text.push('\n');
            n += 1;
        }
        text
    }

    #[test]
    #[ignore = "timing, run with --release --ignored --nocapture"]
    fn time_lines_on_a_huge_text() {
        let text = huge();
        let started = std::time::Instant::now();
        let s = snap(&text);
        println!("build {:?}, {} lines", started.elapsed(), s.line_count());
        let started = std::time::Instant::now();
        let (mut count, mut bytes) = (0usize, 0usize);
        for (_, line) in s.lines() {
            count += 1;
            bytes += line.len();
        }
        println!("walk {count} lines, {bytes} bytes: {:?}", started.elapsed());
    }

    #[test]
    fn lines_from_any_line_match_string() {
        let big: String = (0..4000)
            .map(|i| format!("line {i} {}\n", "x".repeat(i % 211)))
            .collect();
        let mut cases: Vec<(TextSnapshot, String)> = vec![(snap(&big), big.clone())];
        for seed in 1..=6u64 {
            let (buffer, model) = scrambled_from(seed, &["x", "\n", "\n\n", "가", "ab\n", "😀"]);
            cases.push((buffer.snapshot(), model));
        }
        for (case, (s, model)) in cases.iter().enumerate() {
            let want: Vec<(usize, &str)> = model
                .split('\n')
                .scan(0, |at, line| {
                    let start = *at;
                    *at += line.len() + 1;
                    Some((start, line))
                })
                .collect();
            assert_eq!(want.len(), s.line_count());
            let mut rng = Rng(case as u64 * 31 + 5);
            for _ in 0..40 {
                let line = rng.below(want.len());
                let down: Vec<(usize, Cow<str>)> = s.lines_at(line).unwrap().collect();
                assert_eq!(down.len(), want.len() - line, "case {case} line {line}");
                for ((gs, gl), (ws, wl)) in down.iter().zip(&want[line..]) {
                    assert_eq!((*gs, gl.as_ref()), (*ws, *wl), "case {case}");
                }
                let up: Vec<(usize, Cow<str>)> = s.lines_rev_from(line).unwrap().collect();
                assert_eq!(up.len(), line + 1, "case {case} line {line}");
                for ((gs, gl), (ws, wl)) in up.iter().zip(want[..=line].iter().rev()) {
                    assert_eq!((*gs, gl.as_ref()), (*ws, *wl), "case {case}");
                }
            }
            let last = want.len();
            assert_eq!(
                s.lines_at(last).err(),
                Some(Error::LineOutOfBounds {
                    line: last,
                    lines: last
                })
            );
            assert!(s.lines_rev_from(last).is_err());
            assert!(s.lines_rev_from(last - 1).unwrap().count() == last);
        }
    }

    #[test]
    fn lines_at_borrow_inside_a_piece() {
        let s = snap("one\ntwo\nthree");
        assert!(
            s.lines_at(1)
                .unwrap()
                .all(|(_, l)| matches!(l, Cow::Borrowed(_)))
        );
        assert!(
            s.lines_rev_from(2)
                .unwrap()
                .all(|(_, l)| matches!(l, Cow::Borrowed(_)))
        );
    }

    #[test]
    #[ignore = "timing, run with --release --ignored --nocapture"]
    fn time_lines_from_the_middle_of_a_huge_text() {
        let text = huge();
        let s = snap(&text);
        let mid = s.line_count() / 2;
        let started = std::time::Instant::now();
        let mut sum = 0;
        for i in 0..1000 {
            let line = (mid + i * 997) % s.line_count();
            sum += s
                .lines_at(line)
                .unwrap()
                .take(50)
                .map(|(_, l)| l.len())
                .sum::<usize>();
            sum += s
                .lines_rev_from(line)
                .unwrap()
                .take(50)
                .map(|(_, l)| l.len())
                .sum::<usize>();
        }
        println!(
            "1000 viewports up and down: {:?} ({sum})",
            started.elapsed()
        );
    }

    fn longest_in(model: &str) -> usize {
        model.split('\n').map(str::len).max().unwrap_or(0)
    }

    #[test]
    fn longest_line_follows_random_edits() {
        let bits = [
            "x",
            "\n",
            "\n\n",
            "가",
            "abcdefgh",
            "😀",
            "\r\n",
            "yyyyyyyyyyyyyyyyyyyy",
        ];
        for seed in 1..=8u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut model = "seed text\n".repeat(300);
            let mut buffer = TextBuffer::from_text(&model);
            assert_eq!(buffer.snapshot().longest_line(), longest_in(&model));
            for step in 0..600 {
                let mut start = rng.below(model.len() + 1);
                while !model.is_char_boundary(start) {
                    start -= 1;
                }
                let mut end =
                    (start + rng.below(if step % 50 == 49 { 900 } else { 30 })).min(model.len());
                while !model.is_char_boundary(end) {
                    end -= 1;
                }
                let text: String = (0..rng.below(5))
                    .map(|_| bits[rng.below(bits.len())])
                    .collect();
                model.replace_range(start..end, &text);
                buffer.replace(start..end, &text).unwrap();
                assert_eq!(
                    buffer.snapshot().longest_line(),
                    longest_in(&model),
                    "seed {seed} step {step}"
                );
            }
            let end = buffer.snapshot().len();
            buffer.replace(0..end, "").unwrap();
            assert_eq!(buffer.snapshot().longest_line(), 0);
            while buffer.undo().is_some() {}
            assert_eq!(
                buffer.snapshot().longest_line(),
                longest_in("seed text\n".repeat(300).as_str())
            );
        }
    }

    #[test]
    fn longest_line_edges() {
        assert_eq!(snap("").longest_line(), 0);
        assert_eq!(snap("abc").longest_line(), 3);
        assert_eq!(snap("a\nabcd").longest_line(), 4);
        assert_eq!(snap("abcd\na\n").longest_line(), 4);
        assert_eq!(snap("a\nabcd\nb").longest_line(), 4);
        // a line cut over many pieces
        let long = "z".repeat(5000);
        assert_eq!(snap(&format!("a\n{long}\nb")).longest_line(), 5000);
        assert_eq!(snap(&long).longest_line(), 5000);
    }

    #[test]
    #[ignore = "timing, run with --release --ignored --nocapture"]
    fn time_longest_line_on_a_huge_text() {
        let text = huge();
        let mut buffer = TextBuffer::from_text(&text);
        let started = std::time::Instant::now();
        let n = buffer.snapshot().longest_line();
        println!("longest {n}: {:?}", started.elapsed());
        let started = std::time::Instant::now();
        for i in 0..1000 {
            buffer.replace(i * 1000..i * 1000, "x").unwrap();
        }
        println!("1000 edits: {:?}", started.elapsed());
    }

    #[test]
    fn memory_counts_shared_parts_once() {
        let text = "some text\n".repeat(50_000);
        let buffer = TextBuffer::from_text(&text);
        let a = buffer.snapshot();
        let b = buffer.snapshot();
        let one = a.memory();
        // one source, so text is the source and nothing more
        assert_eq!(one.text, text.len() + 16);
        assert!(one.pieces > 0 && one.nodes > 0);
        assert_eq!(MemoryUsage::of([&a, &b]), one);
        assert_eq!(one.total(), one.text + one.pieces + one.nodes);
        assert_eq!(snap("").memory().text, 0);

        // an edit copies one path and one small source, the rest is shared
        let mut edited = TextBuffer::from_text(&text);
        let before = edited.snapshot();
        edited.replace(5..5, "typed").unwrap();
        let after = edited.snapshot();
        let both = MemoryUsage::of([&before, &after]);
        let apart = before.memory().total() + after.memory().total();
        assert!(both.total() < apart);
        assert!(both.text < before.memory().text + 2 * (16 + 64));
        assert!(both.total() > before.memory().total());
    }

    #[test]
    #[ignore = "timing, run with --release --ignored --nocapture"]
    fn time_memory_on_a_huge_text() {
        let text = huge();
        let s = snap(&text);
        let started = std::time::Instant::now();
        let m = s.memory();
        println!(
            "memory {m:?} for {} bytes: {:?}",
            s.len(),
            started.elapsed()
        );
    }
}

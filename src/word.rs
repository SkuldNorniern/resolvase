//! word motion on a snapshot. text splits into runs: words, punctuation,
//! blanks and line breaks. words follow UAX 29, so Korean words stay whole and
//! Han chars go one by one, but `.` `'` `:` and friends between letters end a
//! word the way an editor expects (`foo.bar` is three runs).

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::{Error, TextSnapshot};

/// most bytes read on each side of an offset. a longer line is cut there.
const WINDOW: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Word,
    Punct,
    Blank,
    Break,
}

#[derive(Clone, Copy, Debug)]
struct Run {
    start: usize,
    end: usize,
    class: Class,
}

/// chars that UAX 29 keeps inside a word but an editor does not.
fn is_mid_punct(c: char) -> bool {
    matches!(
        c,
        '.' | '\''
            | '\u{2019}'
            | ':'
            | ','
            | ';'
            | '\u{B7}'
            | '\u{2027}'
            | '\u{2024}'
            | '\u{FF07}'
            | '\u{FF0E}'
            | '\u{FF1A}'
            | '\u{FF0C}'
            | '\u{FF1B}'
    )
}

fn class_of(c: char) -> Class {
    if c == '\n' || c == '\r' {
        Class::Break
    } else if c.is_whitespace() {
        Class::Blank
    } else if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Punct
    }
}

/// cuts `text` into runs. `base` is the byte offset of `text` in the document.
fn runs(text: &str, base: usize) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    let mut push = |start: usize, end: usize, class: Class| {
        if let Some(last) = out.last_mut()
            && last.class == class
            && last.end == start
            && matches!(class, Class::Punct | Class::Blank)
        {
            last.end = end;
            return;
        }
        out.push(Run { start, end, class });
    };
    for (at, seg) in text.split_word_bound_indices() {
        // lines end at \n only, so a \r on its own is just a blank
        let first = if seg == "\r" {
            Class::Blank
        } else {
            seg.chars().next().map_or(Class::Punct, class_of)
        };
        if first != Class::Word {
            push(base + at, base + at + seg.len(), first);
            continue;
        }
        // a word segment, cut where a mid-word punctuation char sits
        let mut from = at;
        for (i, c) in seg.char_indices() {
            if is_mid_punct(c) {
                if from < at + i {
                    push(base + from, base + at + i, Class::Word);
                }
                push(base + at + i, base + at + i + c.len_utf8(), Class::Punct);
                from = at + i + c.len_utf8();
            }
        }
        if from < at + seg.len() {
            push(base + from, base + at + seg.len(), Class::Word);
        }
    }
    out
}

impl TextSnapshot {
    /// runs of the line holding `offset`, with its `\n`, cut to a window
    /// around `offset`.
    fn runs_near(&self, offset: usize) -> Result<Vec<Run>, Error> {
        let line = self.line_of(offset)?;
        let range = self.line_range(line)?;
        let mut start = range.start.max(offset.saturating_sub(WINDOW));
        while !self.is_char_boundary(start) {
            start += 1;
        }
        let mut end = (range.end + usize::from(range.end < self.len())).min(offset + WINDOW);
        while !self.is_char_boundary(end) {
            end -= 1;
        }
        let end = end.max(start);
        Ok(runs(&self.slice(start..end)?, start))
    }

    /// first word after the break that ends at `at`, blanks skipped.
    fn after_break(&self, at: usize) -> Result<usize, Error> {
        if at >= self.len() {
            return Ok(self.len());
        }
        let runs = self.runs_near(at)?;
        let mut i = 0;
        while runs.get(i).is_some_and(|r| r.class == Class::Blank) {
            i += 1;
        }
        Ok(runs
            .get(i)
            .map_or_else(|| runs.last().map_or(at, |r| r.end), |r| r.start))
    }

    /// start of the next word after `offset`. a word is a run of letters
    /// and digits, or a run of punctuation. blanks are skipped. a line end is a
    /// stop: from the middle of a line the motion ends at the line end if no
    /// word comes first, and from a line end it goes to the first word on the
    /// next line, or to the next line start if that line is empty. at the end
    /// of the text it stays.
    ///
    /// # Errors
    ///
    /// `offset` is past the end or splits a char.
    pub fn next_word_start(&self, offset: usize) -> Result<usize, Error> {
        self.check_offset(offset)?;
        if offset == self.len() {
            return Ok(offset);
        }
        let runs = self.runs_near(offset)?;
        let Some(i) = runs
            .iter()
            .position(|r| r.start <= offset && offset < r.end)
        else {
            return Ok(runs.last().map_or(offset, |r| r.end.max(offset)));
        };
        let here = runs[i];
        if here.class == Class::Break {
            return self.after_break(here.end);
        }
        let mut j = i;
        if here.class != Class::Blank {
            j += 1;
        }
        if runs.get(j).is_some_and(|r| r.class == Class::Blank) {
            j += 1;
        }
        Ok(runs.get(j).map_or(runs[runs.len() - 1].end, |r| r.start))
    }

    /// start of the word before `offset`, the mirror of
    /// [`TextSnapshot::next_word_start`]: blanks are skipped, a line start
    /// goes to the last word of the line above, or to the start of that line
    /// if it is empty. at the start of the text it stays.
    ///
    /// # Errors
    ///
    /// `offset` is past the end or splits a char.
    pub fn prev_word_start(&self, offset: usize) -> Result<usize, Error> {
        self.check_offset(offset)?;
        if offset == 0 {
            return Ok(0);
        }
        let line = self.line_of(offset)?;
        let mut p = offset;
        if self.line_start(line)? == offset {
            // step back over the break; `\r\n` is one
            p -= 1;
            if p > 0 && self.tree.chunk_at(p - 1).first() == Some(&b'\r') {
                p -= 1;
            }
            if self.line_start(self.line_of(p)?)? == p {
                return Ok(p);
            }
        }
        let runs = self.runs_near(p)?;
        let Some(mut i) = runs.iter().position(|r| r.start < p && p <= r.end) else {
            return Ok(runs.first().map_or(p, |r| r.start));
        };
        if runs[i].class == Class::Blank {
            if i == 0 {
                return Ok(runs[0].start);
            }
            i -= 1;
        }
        Ok(runs[i].start)
    }

    /// the word, punctuation or blank run at `offset`. a word wins when
    /// `offset` sits between it and something else, so a cursor right after
    /// `foo` finds `foo`. an empty range comes back only on an empty line
    /// or empty text.
    ///
    /// # Errors
    ///
    /// `offset` is past the end or splits a char.
    pub fn word_range_at(&self, offset: usize) -> Result<Range<usize>, Error> {
        self.check_offset(offset)?;
        let runs = self.runs_near(offset)?;
        let cur = runs
            .iter()
            .find(|r| r.start <= offset && offset < r.end)
            .copied();
        let prev = runs
            .iter()
            .find(|r| r.start < offset && offset == r.end)
            .copied();
        let pick = match (cur, prev) {
            (Some(c), _) if c.class == Class::Word => Some(c),
            (_, Some(p)) if p.class == Class::Word => Some(p),
            (Some(c), _) if c.class != Class::Break => Some(c),
            (_, Some(p)) => Some(p),
            _ => None,
        };
        Ok(pick.map_or(offset..offset, |r| r.start..r.end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TextBuffer;

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n.max(1) as u64) as usize
        }
    }

    fn boundary(text: &str, mut at: usize) -> usize {
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    }

    /// the same rules read straight off the runs of the whole string.
    fn model_next(text: &str, offset: usize) -> usize {
        if offset == text.len() {
            return offset;
        }
        let rs = runs(text, 0);
        let i = rs
            .iter()
            .position(|r| r.start <= offset && offset < r.end)
            .unwrap();
        let skip_blank = |mut j: usize| {
            while rs.get(j).is_some_and(|r| r.class == Class::Blank) {
                j += 1;
            }
            j
        };
        let r = rs[i];
        match r.class {
            Class::Break => match rs.get(i + 1) {
                None => text.len(),
                Some(n) if n.class == Class::Break => n.start,
                Some(_) => rs.get(skip_blank(i + 1)).map_or(text.len(), |n| n.start),
            },
            Class::Blank => rs.get(i + 1).map_or(text.len(), |n| n.start),
            _ => {
                let j = if rs.get(i + 1).is_some_and(|n| n.class == Class::Blank) {
                    i + 2
                } else {
                    i + 1
                };
                rs.get(j).map_or(text.len(), |n| n.start)
            }
        }
    }

    fn model_prev(text: &str, offset: usize) -> usize {
        if offset == 0 {
            return 0;
        }
        let rs = runs(text, 0);
        let mut i = rs
            .iter()
            .position(|r| r.start < offset && offset <= r.end)
            .unwrap();
        if rs[i].class == Class::Break && rs[i].end == offset {
            // at a line start, go above it
            if i == 0 || rs[i - 1].class == Class::Break {
                return rs[i].start;
            }
            i -= 1;
        }
        if rs[i].class == Class::Blank {
            if i == 0 || rs[i - 1].class == Class::Break {
                return rs[i].start;
            }
            i -= 1;
        }
        rs[i].start
    }

    #[test]
    fn motions_match_run_model() {
        const BITS: [&str; 14] = [
            "foo",
            " ",
            "  ",
            "\n",
            "\r\n",
            ".",
            "->",
            "_x1",
            "안녕하세요",
            "세계",
            "漢字",
            "を",
            "'s",
            "\t",
        ];
        for seed in 1..=8u64 {
            let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D));
            let mut model = String::new();
            let mut buffer = TextBuffer::new();
            for _ in 0..200 {
                let text: String = (0..rng.below(4) + 1).map(|_| BITS[rng.below(14)]).collect();
                let at = boundary(&model, rng.below(model.len() + 1));
                model.insert_str(at, &text);
                buffer.replace(at..at, &text).unwrap();
            }
            let snap = buffer.snapshot();
            for offset in (0..=model.len()).filter(|&i| model.is_char_boundary(i)) {
                let next = snap.next_word_start(offset).unwrap();
                assert_eq!(
                    next,
                    model_next(&model, offset),
                    "seed {seed} next {offset} {:?}",
                    model.get(offset.saturating_sub(4)..(offset + 8).min(model.len()))
                );
                assert!(next >= offset && model.is_char_boundary(next));
                let prev = snap.prev_word_start(offset).unwrap();
                assert_eq!(
                    prev,
                    model_prev(&model, offset),
                    "seed {seed} prev {offset} {:?}",
                    &model[boundary(&model, offset.saturating_sub(14))..offset]
                );
                assert!(prev <= offset && model.is_char_boundary(prev));
                let range = snap.word_range_at(offset).unwrap();
                assert!(range.start <= offset && offset <= range.end);
                assert!(model.is_char_boundary(range.start) && model.is_char_boundary(range.end));
            }
        }
    }

    fn walk_next(text: &str) -> Vec<usize> {
        let snap = TextBuffer::from_text(text).snapshot();
        let mut at = 0;
        let mut out = vec![0];
        while at < text.len() {
            at = snap.next_word_start(at).unwrap();
            out.push(at);
        }
        out
    }

    #[test]
    fn editor_like_stops() {
        assert_eq!(walk_next("foo.bar  baz"), [0, 3, 4, 9, 12]);
        assert_eq!(walk_next("a->b"), [0, 1, 3, 4]);
        assert_eq!(walk_next("don't"), [0, 3, 4, 5]);
        assert_eq!(walk_next("ab\n  cd\n\nef"), [0, 2, 5, 7, 8, 9, 11]);
    }

    #[test]
    fn korean_and_cjk() {
        let text = "안녕하세요 세계 漢字";
        let snap = TextBuffer::from_text(text).snapshot();
        assert_eq!(snap.next_word_start(0), Ok(16));
        assert_eq!(snap.word_range_at(3), Ok(0..15));
        let han = text.find('漢').unwrap();
        assert_eq!(snap.word_range_at(han), Ok(han..han + 3));
        assert_eq!(snap.prev_word_start(15), Ok(0));
    }

    #[test]
    fn word_range_prefers_words() {
        let snap = TextBuffer::from_text("foo bar.").snapshot();
        assert_eq!(snap.word_range_at(3), Ok(0..3));
        assert_eq!(snap.word_range_at(4), Ok(4..7));
        assert_eq!(snap.word_range_at(7), Ok(4..7));
        assert_eq!(snap.word_range_at(8), Ok(7..8));
        let empty = TextBuffer::new().snapshot();
        assert_eq!(empty.word_range_at(0), Ok(0..0));
        assert_eq!(empty.next_word_start(0), Ok(0));
        assert_eq!(empty.prev_word_start(0), Ok(0));
    }

    #[test]
    fn bad_offsets_are_errors() {
        let snap = TextBuffer::from_text("가a").snapshot();
        let mid = Err(Error::NotCharBoundary { offset: 1 });
        assert_eq!(snap.next_word_start(1), mid);
        assert_eq!(snap.prev_word_start(1), mid);
        assert_eq!(
            snap.word_range_at(1),
            Err(Error::NotCharBoundary { offset: 1 })
        );
        assert_eq!(
            snap.next_word_start(9),
            Err(Error::OutOfBounds { offset: 9, len: 4 })
        );
    }

    #[test]
    fn long_line_is_cut_at_the_window() {
        let text = "x".repeat(5000);
        let snap = TextBuffer::from_text(&text).snapshot();
        let next = snap.next_word_start(2500).unwrap();
        assert!(next > 2500 && next <= 2500 + WINDOW);
        let prev = snap.prev_word_start(2500).unwrap();
        assert!((2500 - WINDOW..2500).contains(&prev));
    }
}

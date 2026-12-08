//! literal search over a snapshot. runs over the chunks, so a match can
//! cross piece edges and nothing builds one big string.

use std::collections::VecDeque;
use std::ops::Range;

use crate::{Error, TextSnapshot};

/// how letters compare.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaseMode {
    #[default]
    Sensitive,
    /// `a`-`z` match `A`-`Z`. other chars compare exactly.
    AsciiInsensitive,
    /// chars compare after `char::to_lowercase`, one char at a time. a match
    /// always starts and ends on a char of the text, never inside one that
    /// folds to several chars.
    UnicodeInsensitive,
}

fn failure<T: PartialEq>(pat: &[T]) -> Vec<usize> {
    let mut fail = vec![0; pat.len()];
    let mut k = 0;
    for i in 1..pat.len() {
        while k > 0 && pat[i] != pat[k] {
            k = fail[k - 1];
        }
        if pat[i] == pat[k] {
            k += 1;
        }
        fail[i] = k;
    }
    fail
}

/// a needle with its failure table. byte matches are exact, and since both
/// sides are valid UTF-8 they always start and end on char boundaries.
/// `reverse` matches a reversed needle against the text read backwards.
enum Matcher {
    Bytes {
        bytes: Vec<u8>,
        fail: Vec<usize>,
        fold: bool,
        reverse: bool,
    },
    Folded {
        chars: Vec<char>,
        fail: Vec<usize>,
        reverse: bool,
    },
}

/// one folded char with the original char it came from, in scan order.
struct Token {
    ch: char,
    lo: usize,
    hi: usize,
    /// first folded char of its original char.
    begin: bool,
    /// last folded char of its original char.
    end: bool,
}

fn tokens(c: char, lo: usize, reverse: bool) -> impl Iterator<Item = Token> {
    let mut folded = ['\0'; 3];
    let mut n = 0;
    for f in c.to_lowercase().take(3) {
        folded[n] = f;
        n += 1;
    }
    let hi = lo + c.len_utf8();
    (0..n).map(move |i| {
        let k = if reverse { n - 1 - i } else { i };
        Token {
            ch: folded[k],
            lo,
            hi,
            begin: i == 0,
            end: i == n - 1,
        }
    })
}

impl Matcher {
    fn new(needle: &str, case: CaseMode, reverse: bool) -> Self {
        if case == CaseMode::UnicodeInsensitive {
            let mut chars: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
            if reverse {
                chars.reverse();
            }
            let fail = failure(&chars);
            return Self::Folded {
                chars,
                fail,
                reverse,
            };
        }
        let fold = case == CaseMode::AsciiInsensitive;
        let mut bytes = needle.as_bytes().to_vec();
        if fold {
            bytes.make_ascii_lowercase();
        }
        if reverse {
            bytes.reverse();
        }
        let fail = failure(&bytes);
        Self::Bytes {
            bytes,
            fail,
            fold,
            reverse,
        }
    }

    /// calls `hit` for each non-overlapping match in `range`, in scan order
    /// (leftmost first, or rightmost first when reversed), until it returns
    /// false.
    fn scan(
        &self,
        text: &TextSnapshot,
        range: Range<usize>,
        hit: impl FnMut(Range<usize>) -> bool,
    ) {
        match self {
            Self::Bytes {
                bytes,
                fail,
                fold,
                reverse,
            } => scan_bytes(text, range, bytes, fail, *fold, *reverse, hit),
            Self::Folded {
                chars,
                fail,
                reverse,
            } => scan_folded(text, range, chars, fail, *reverse, hit),
        }
    }
}

fn scan_bytes(
    text: &TextSnapshot,
    range: Range<usize>,
    pat: &[u8],
    fail: &[usize],
    fold: bool,
    reverse: bool,
    mut hit: impl FnMut(Range<usize>) -> bool,
) {
    let mut state = 0;
    let step = |state: &mut usize, raw: u8| -> bool {
        let b = if fold { raw.to_ascii_lowercase() } else { raw };
        while *state > 0 && b != pat[*state] {
            *state = fail[*state - 1];
        }
        if b == pat[*state] {
            *state += 1;
        }
        *state == pat.len()
    };
    if reverse {
        let chunks: Vec<&str> = text.tree.chunks(range.clone()).collect();
        let mut pos = range.end;
        for chunk in chunks.iter().rev() {
            for &raw in chunk.as_bytes().iter().rev() {
                pos -= 1;
                if step(&mut state, raw) {
                    state = 0;
                    if !hit(pos..pos + pat.len()) {
                        return;
                    }
                }
            }
        }
    } else {
        let mut pos = range.start;
        for chunk in text.tree.chunks(range) {
            for &raw in chunk.as_bytes() {
                pos += 1;
                if step(&mut state, raw) {
                    state = 0;
                    if !hit(pos - pat.len()..pos) {
                        return;
                    }
                }
            }
        }
    }
}

fn scan_folded(
    text: &TextSnapshot,
    range: Range<usize>,
    pat: &[char],
    fail: &[usize],
    reverse: bool,
    mut hit: impl FnMut(Range<usize>) -> bool,
) {
    // the last `pat.len()` tokens as (lo, hi, begin)
    let mut recent: VecDeque<(usize, usize, bool)> = VecDeque::with_capacity(pat.len());
    let mut state = 0;
    let mut step = |t: Token| -> Option<Range<usize>> {
        if recent.len() == pat.len() {
            recent.pop_front();
        }
        recent.push_back((t.lo, t.hi, t.begin));
        while state > 0 && t.ch != pat[state] {
            state = fail[state - 1];
        }
        if t.ch == pat[state] {
            state += 1;
        }
        if state < pat.len() {
            return None;
        }
        let first = recent[0];
        if first.2 && t.end {
            state = 0;
            recent.clear();
            return Some(if reverse {
                t.lo..first.1
            } else {
                first.0..t.hi
            });
        }
        // folded chars matched but not whole originals: keep looking
        state = fail[state - 1];
        None
    };
    if reverse {
        let chunks: Vec<&str> = text.tree.chunks(range.clone()).collect();
        let mut end = range.end;
        for chunk in chunks.iter().rev() {
            let base = end - chunk.len();
            end = base;
            for (i, c) in chunk.char_indices().rev() {
                for t in tokens(c, base + i, true) {
                    if let Some(r) = step(t)
                        && !hit(r)
                    {
                        return;
                    }
                }
            }
        }
    } else {
        let mut base = range.start;
        for chunk in text.tree.chunks(range) {
            for (i, c) in chunk.char_indices() {
                for t in tokens(c, base + i, false) {
                    if let Some(r) = step(t)
                        && !hit(r)
                    {
                        return;
                    }
                }
            }
            base += chunk.len();
        }
    }
}

impl TextSnapshot {
    /// first match of `needle` at or after `from`. an empty needle never
    /// matches.
    ///
    /// # Errors
    ///
    /// `from` is past the end or splits a char.
    pub fn find_next(
        &self,
        from: usize,
        needle: &str,
        case: CaseMode,
    ) -> Result<Option<Range<usize>>, Error> {
        self.check_offset(from)?;
        if needle.is_empty() {
            return Ok(None);
        }
        let mut found = None;
        Matcher::new(needle, case, false).scan(self, from..self.len(), |r| {
            found = Some(r);
            false
        });
        Ok(found)
    }

    /// last match of `needle` that ends at or before `before`. when matches
    /// overlap, the one that starts last wins. an empty needle never matches.
    ///
    /// # Errors
    ///
    /// `before` is past the end or splits a char.
    pub fn find_prev(
        &self,
        before: usize,
        needle: &str,
        case: CaseMode,
    ) -> Result<Option<Range<usize>>, Error> {
        self.check_offset(before)?;
        if needle.is_empty() {
            return Ok(None);
        }
        let mut found = None;
        Matcher::new(needle, case, true).scan(self, 0..before, |r| {
            found = Some(r);
            false
        });
        Ok(found)
    }

    /// matches of `needle` inside `range`, in order, not overlapping, at most
    /// `limit` of them. an empty needle never matches.
    ///
    /// # Errors
    ///
    /// `range` is inverted, past the end or splits a char.
    pub fn find_all(
        &self,
        range: Range<usize>,
        needle: &str,
        case: CaseMode,
        limit: usize,
    ) -> Result<Vec<Range<usize>>, Error> {
        self.check_range(&range)?;
        let mut found = Vec::new();
        if needle.is_empty() || limit == 0 {
            return Ok(found);
        }
        Matcher::new(needle, case, false).scan(self, range, |r| {
            found.push(r);
            found.len() < limit
        });
        Ok(found)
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

    /// a buffer chopped into many small pieces by random edits.
    fn scrambled(rng: &mut Rng) -> (TextBuffer, String) {
        const BITS: [&str; 7] = ["a", "A", "b", "aa", "가", "\n", "ab"];
        let mut model = "abAB aab\n".repeat(150);
        let mut buffer = TextBuffer::from_text(&model);
        for _ in 0..300 {
            let start = boundary(&model, rng.below(model.len() + 1));
            let end = boundary(&model, (start + rng.below(20)).min(model.len()));
            let text: String = (0..rng.below(4)).map(|_| BITS[rng.below(7)]).collect();
            model.replace_range(start..end, &text);
            buffer.replace(start..end, &text).unwrap();
        }
        (buffer, model)
    }

    fn expect(
        model: &str,
        range: Range<usize>,
        needle: &str,
        fold: bool,
        limit: usize,
    ) -> Vec<Range<usize>> {
        let (hay, pat) = if fold {
            (model.to_ascii_lowercase(), needle.to_ascii_lowercase())
        } else {
            (model.to_string(), needle.to_string())
        };
        hay[range.clone()]
            .match_indices(pat.as_str())
            .map(|(i, m)| range.start + i..range.start + i + m.len())
            .take(limit)
            .collect()
    }

    #[test]
    fn matches_string_across_pieces() {
        const NEEDLES: [&str; 8] = ["a", "aa", "ab", "AB", "aab\nab", "가a", "b\na", "abAB aab"];
        for seed in 1..=6u64 {
            let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D));
            let (buffer, model) = scrambled(&mut rng);
            let snap = buffer.snapshot();
            for needle in NEEDLES {
                for case in [CaseMode::Sensitive, CaseMode::AsciiInsensitive] {
                    let fold = case == CaseMode::AsciiInsensitive;
                    let start = boundary(&model, rng.below(model.len() + 1));
                    let end = boundary(&model, start + rng.below(model.len() - start + 1));
                    let limit = [1, 5, usize::MAX][rng.below(3)];
                    assert_eq!(
                        snap.find_all(start..end, needle, case, limit).unwrap(),
                        expect(&model, start..end, needle, fold, limit),
                        "seed {seed} {needle:?} {start}..{end}"
                    );
                    let all = snap
                        .find_all(0..model.len(), needle, case, usize::MAX)
                        .unwrap();
                    assert_eq!(
                        all,
                        expect(&model, 0..model.len(), needle, fold, usize::MAX)
                    );
                    // next from a spot is the first match that starts there or later
                    let from = boundary(&model, rng.below(model.len() + 1));
                    let want = expect(&model, from..model.len(), needle, fold, 1).pop();
                    assert_eq!(snap.find_next(from, needle, case).unwrap(), want);
                    // prev from a spot is the last match that ends there or earlier
                    let before = boundary(&model, rng.below(model.len() + 1));
                    let want = last_start(&model[..before], needle, fold);
                    assert_eq!(snap.find_prev(before, needle, case).unwrap(), want);
                }
            }
        }
    }

    /// rightmost match of `needle`, overlapping ones included.
    fn last_start(text: &str, needle: &str, fold: bool) -> Option<Range<usize>> {
        let (hay, pat) = if fold {
            (text.to_ascii_lowercase(), needle.to_ascii_lowercase())
        } else {
            (text.to_string(), needle.to_string())
        };
        hay.rfind(pat.as_str()).map(|i| i..i + pat.len())
    }

    fn folded(text: &str) -> Vec<char> {
        text.chars().flat_map(char::to_lowercase).collect()
    }

    /// every char-aligned range whose folded chars equal the needle's, by
    /// start.
    fn brute(text: &str, needle: &str) -> Vec<Range<usize>> {
        let want = folded(needle);
        let mut out = Vec::new();
        for s in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
            for e in (s..=text.len()).filter(|&i| text.is_char_boundary(i)) {
                let got = folded(&text[s..e]);
                if got.len() > want.len() {
                    break;
                }
                if got == want {
                    out.push(s..e);
                    break;
                }
            }
        }
        out
    }

    #[test]
    fn unicode_fold_matches_brute_force() {
        const BITS: [&str; 12] = [
            "i", "İ", "I", "k", "K", "\u{212A}", "ß", "Σ", "σ", "ς", "가", "é",
        ];
        const NEEDLES: [&str; 9] = [
            "i", "i\u{307}", "\u{307}", "k", "ΣΣ", "σς", "ÉK", "iI", "가",
        ];
        for seed in 1..=8u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let mut model = "iİIkK ßΣσς가É é\n".repeat(6);
            let mut buffer = TextBuffer::from_text(&model);
            for _ in 0..120 {
                let start = boundary(&model, rng.below(model.len() + 1));
                let end = boundary(&model, (start + rng.below(12)).min(model.len()));
                let text: String = (0..rng.below(4)).map(|_| BITS[rng.below(12)]).collect();
                model.replace_range(start..end, &text);
                buffer.replace(start..end, &text).unwrap();
            }
            let snap = buffer.snapshot();
            let case = CaseMode::UnicodeInsensitive;
            for needle in NEEDLES {
                let start = boundary(&model, rng.below(model.len() + 1));
                let end = boundary(&model, start + rng.below(model.len() - start + 1));
                let mut want = Vec::new();
                let mut last = 0;
                for r in brute(&model[start..end], needle) {
                    if r.start >= last {
                        last = r.end;
                        want.push(start + r.start..start + r.end);
                    }
                }
                assert_eq!(
                    snap.find_all(start..end, needle, case, usize::MAX).unwrap(),
                    want,
                    "seed {seed} {needle:?} {start}..{end}"
                );
                let all = brute(&model, needle);
                let from = boundary(&model, rng.below(model.len() + 1));
                let next = all.iter().find(|r| r.start >= from).cloned();
                assert_eq!(snap.find_next(from, needle, case).unwrap(), next);
                let prev = all.iter().rev().find(|r| r.end <= from).cloned();
                assert_eq!(snap.find_prev(from, needle, case).unwrap(), prev);
            }
        }
    }

    #[test]
    fn unicode_fold_keeps_whole_chars() {
        let snap = TextBuffer::from_text("xİy").snapshot();
        let case = CaseMode::UnicodeInsensitive;
        // İ folds to i + combining dot; half of it is not a match
        assert_eq!(snap.find_next(0, "i", case), Ok(None));
        assert_eq!(snap.find_next(0, "\u{307}", case), Ok(None));
        assert_eq!(snap.find_next(0, "i\u{307}", case), Ok(Some(1..3)));
        let kelvin = TextBuffer::from_text("a\u{212A}b").snapshot();
        assert_eq!(kelvin.find_next(0, "K", case), Ok(Some(1..4)));
        assert_eq!(kelvin.find_prev(5, "k", case), Ok(Some(1..4)));
        // ascii mode leaves it alone
        let ascii = CaseMode::AsciiInsensitive;
        assert_eq!(kelvin.find_next(0, "k", ascii), Ok(None));
    }

    #[test]
    fn prev_edges() {
        let snap = TextBuffer::from_text("abab").snapshot();
        let case = CaseMode::Sensitive;
        assert_eq!(snap.find_prev(4, "ab", case), Ok(Some(2..4)));
        assert_eq!(snap.find_prev(3, "ab", case), Ok(Some(0..2)));
        assert_eq!(snap.find_prev(1, "ab", case), Ok(None));
        assert_eq!(snap.find_prev(4, "", case), Ok(None));
        assert_eq!(
            snap.find_prev(5, "a", case),
            Err(Error::OutOfBounds { offset: 5, len: 4 })
        );
        let wide = TextBuffer::from_text("가나").snapshot();
        assert_eq!(
            wide.find_prev(1, "가", case),
            Err(Error::NotCharBoundary { offset: 1 })
        );
    }
    #[test]
    fn overlapping_candidates_take_leftmost() {
        let snap = TextBuffer::from_text("aaaaa").snapshot();
        let got = snap.find_all(0..5, "aa", CaseMode::Sensitive, 10).unwrap();
        assert_eq!(got, vec![0..2, 2..4]);
        let got = snap
            .find_all(0..5, "AA", CaseMode::AsciiInsensitive, 1)
            .unwrap();
        assert_eq!(got, vec![0..2]);
        assert!(
            snap.find_all(0..5, "AA", CaseMode::Sensitive, 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn ascii_fold_leaves_other_letters_exact() {
        let snap = TextBuffer::from_text("É é Ab").snapshot();
        let fold = CaseMode::AsciiInsensitive;
        assert_eq!(snap.find_next(0, "é", fold).unwrap(), Some(3..5));
        assert_eq!(snap.find_next(0, "aB", fold).unwrap(), Some(6..8));
    }

    #[test]
    fn empty_needle_and_bad_ranges() {
        let snap = TextBuffer::from_text("가나").snapshot();
        let case = CaseMode::Sensitive;
        assert_eq!(snap.find_next(0, "", case), Ok(None));
        assert!(snap.find_all(0..6, "", case, 9).unwrap().is_empty());
        assert!(snap.find_all(0..6, "가", case, 0).unwrap().is_empty());
        assert_eq!(
            snap.find_next(1, "나", case),
            Err(Error::NotCharBoundary { offset: 1 })
        );
        assert_eq!(
            snap.find_next(7, "나", case),
            Err(Error::OutOfBounds { offset: 7, len: 6 })
        );
        let inverted = Range { start: 3, end: 0 };
        assert!(snap.find_all(inverted, "a", case, 1).is_err());
        let hit = snap.find_all(3..6, "나", case, 9).unwrap();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0], 3..6);
        // a needle longer than the text, and empty text
        assert_eq!(snap.find_next(0, "가나다", case), Ok(None));
        let empty = TextBuffer::new().snapshot();
        assert_eq!(empty.find_next(0, "a", case), Ok(None));
    }

    /// run with `cargo test --release -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn time_search_on_big_text() {
        let text = "the quick brown fox jumps over the lazy dog
"
        .repeat(500_000);
        let snap = TextBuffer::from_text(&text).snapshot();
        let start = std::time::Instant::now();
        let all = snap
            .find_all(
                0..snap.len(),
                "lazy",
                CaseMode::AsciiInsensitive,
                usize::MAX,
            )
            .unwrap();
        println!(
            "{} bytes, {} hits, {:?}",
            snap.len(),
            all.len(),
            start.elapsed()
        );
        assert_eq!(all.len(), 500_000);
    }
}

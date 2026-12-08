//! literal search over a snapshot. runs over the chunks, so a match can
//! cross piece edges and nothing builds one big string.

use std::ops::Range;

use crate::{Error, TextSnapshot};

/// how letters compare.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaseMode {
    #[default]
    Sensitive,
    /// `a`-`z` match `A`-`Z`. other chars compare exactly.
    AsciiInsensitive,
}

/// a needle with its failure table. matches are byte exact, and since both
/// sides are valid UTF-8 they always start and end on char boundaries.
struct Needle {
    bytes: Vec<u8>,
    fail: Vec<usize>,
    fold: bool,
}

impl Needle {
    fn new(needle: &str, case: CaseMode) -> Self {
        let fold = case == CaseMode::AsciiInsensitive;
        let mut bytes = needle.as_bytes().to_vec();
        if fold {
            bytes.make_ascii_lowercase();
        }
        let mut fail = vec![0; bytes.len()];
        let mut k = 0;
        for i in 1..bytes.len() {
            while k > 0 && bytes[i] != bytes[k] {
                k = fail[k - 1];
            }
            if bytes[i] == bytes[k] {
                k += 1;
            }
            fail[i] = k;
        }
        Self { bytes, fail, fold }
    }

    /// calls `hit` for each non-overlapping match in `range`, leftmost
    /// first, until it returns false.
    fn scan(
        &self,
        text: &TextSnapshot,
        range: Range<usize>,
        mut hit: impl FnMut(Range<usize>) -> bool,
    ) {
        let mut state = 0;
        let mut pos = range.start;
        for chunk in text.tree.chunks(range.clone()) {
            for &raw in chunk.as_bytes() {
                let b = if self.fold {
                    raw.to_ascii_lowercase()
                } else {
                    raw
                };
                while state > 0 && b != self.bytes[state] {
                    state = self.fail[state - 1];
                }
                if b == self.bytes[state] {
                    state += 1;
                }
                pos += 1;
                if state == self.bytes.len() {
                    state = 0;
                    if !hit(pos - self.bytes.len()..pos) {
                        return;
                    }
                }
            }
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
        Needle::new(needle, case).scan(self, from..self.len(), |r| {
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
        Needle::new(needle, case).scan(self, range, |r| {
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
                }
            }
        }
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

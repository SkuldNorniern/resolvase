//! many anchors kept sorted and moved through a change set together.

use crate::edit::{Anchor, Bias, ChangeSet};

fn key(a: &Anchor) -> (usize, bool) {
    (a.offset, a.bias == Bias::Right)
}

/// anchors sorted by offset, left bias before right at one offset. made for
/// thousands of them, like diagnostics or bookmarks.
///
/// [`AnchorSet::map`] gives the same result as mapping each anchor alone
/// with [`ChangeSet::map_anchor`]. a set from one transaction (ranges that
/// do not overlap) is walked in one pass, `O(anchors + changes)` plus a
/// binary search for each anchor that lands on a change edge. any other set,
/// like an undo of several edits, moves every anchor through every change.
///
/// mapping can reorder anchors that had different biases, so the set sorts
/// itself again, which also means index `i` before a map is not index `i`
/// after it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnchorSet {
    anchors: Vec<Anchor>,
}

impl AnchorSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// sorts `anchors` into a set.
    pub fn from_anchors(mut anchors: Vec<Anchor>) -> Self {
        anchors.sort_by_key(key);
        Self { anchors }
    }

    pub fn len(&self) -> usize {
        self.anchors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.anchors.is_empty()
    }

    /// the anchors in order.
    pub fn as_slice(&self) -> &[Anchor] {
        &self.anchors
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Anchor> {
        self.anchors.iter()
    }

    /// adds an anchor, after equal ones.
    pub fn insert(&mut self, anchor: Anchor) {
        let at = self.anchors.partition_point(|a| key(a) <= key(&anchor));
        self.anchors.insert(at, anchor);
    }

    /// keeps the anchors `keep` says yes to.
    pub fn retain(&mut self, keep: impl FnMut(&Anchor) -> bool) {
        self.anchors.retain(keep);
    }

    pub fn clear(&mut self) {
        self.anchors.clear();
    }

    /// moves every anchor through `set`.
    pub fn map(&mut self, set: &ChangeSet) {
        let changes = set.changes();
        if changes.is_empty() || self.anchors.is_empty() {
            return;
        }
        let one_pass = changes
            .windows(2)
            .all(|w| w[1].range.end <= w[0].range.start);
        if one_pass {
            self.map_disjoint(set);
        } else {
            for change in changes {
                for a in &mut self.anchors {
                    a.offset = change.map(a.offset, a.bias);
                }
            }
        }
        if !self.anchors.is_sorted_by_key(key) {
            self.anchors.sort_by_key(key);
        }
    }

    /// changes come last-first and do not overlap, so every range is also a
    /// range in the old text. an anchor meets the highest change that
    /// starts at or before it, and after that only changes it touches.
    fn map_disjoint(&mut self, set: &ChangeSet) {
        let changes = set.changes();
        let k = changes.len();
        // ascending: starts, ends, inserted lengths, and running size change
        let at = |i: usize| &changes[k - 1 - i];
        let mut shift = Vec::with_capacity(k + 1);
        shift.push(0isize);
        for i in 0..k {
            let c = at(i);
            let last = shift[i];
            shift.push(last + c.inserted.len() as isize - c.range.len() as isize);
        }
        let starts: Vec<usize> = (0..k).map(|i| at(i).range.start).collect();
        let mut cursor = 0;
        for a in &mut self.anchors {
            while cursor < k && starts[cursor] <= a.offset {
                cursor += 1;
            }
            let mut limit = cursor;
            let mut q = a.offset;
            while limit > 0 {
                let j = limit - 1;
                let c = at(j);
                if q > c.range.end {
                    q = (q as isize + shift[j + 1]) as usize;
                    break;
                }
                q = c.map(q, a.bias);
                // later steps look at lower changes only
                limit = starts[..j].partition_point(|&s| s <= q);
            }
            a.offset = q;
        }
    }
}

impl<'a> IntoIterator for &'a AnchorSet {
    type Item = &'a Anchor;
    type IntoIter = std::slice::Iter<'a, Anchor>;

    fn into_iter(self) -> Self::IntoIter {
        self.anchors.iter()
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

    /// same anchors mapped one at a time, then sorted.
    fn alone(anchors: &[Anchor], set: &ChangeSet) -> Vec<Anchor> {
        let mut out = anchors.to_vec();
        out.iter_mut().for_each(|a| set.map_anchor(a));
        out.sort_by_key(key);
        out
    }

    #[test]
    fn set_equals_mapping_each_anchor_alone() {
        const BITS: [&str; 5] = ["x", "\n", "가", "ab", "word "];
        for seed in 1..=10u64 {
            let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D));
            let mut model = "some seed text\n".repeat(12);
            let mut buffer = TextBuffer::from_text(&model);
            let mut set = AnchorSet::new();
            for _ in 0..300 {
                let at = boundary(&model, rng.below(model.len() + 1));
                let bias = if rng.below(2) == 0 {
                    Bias::Left
                } else {
                    Bias::Right
                };
                set.insert(Anchor::new(at, bias));
            }
            for step in 0..400 {
                let change = match rng.below(8) {
                    0 => buffer.undo(),
                    1 => buffer.redo(),
                    _ => {
                        // few distinct spots, so edits touch and inserts collide
                        let pool: Vec<usize> = (0..5)
                            .map(|_| boundary(&model, rng.below(model.len() + 1)))
                            .collect();
                        let mut cuts: Vec<usize> = (0..2 * (1 + rng.below(4)))
                            .map(|_| pool[rng.below(5)])
                            .collect();
                        cuts.sort_unstable();
                        let mut tx = buffer.transaction().join(rng.below(3) == 0);
                        for pair in cuts.chunks(2) {
                            let text: String = (0..rng.below(3))
                                .map(|_| BITS[rng.below(BITS.len())])
                                .collect();
                            tx = tx.replace(pair[0]..pair[1], text);
                        }
                        tx.commit().ok()
                    }
                };
                let Some(change) = change else { continue };
                let want = alone(set.as_slice(), &change);
                set.map(&change);
                assert_eq!(set.as_slice(), want.as_slice(), "seed {seed} step {step}");
                assert!(set.as_slice().is_sorted_by_key(key));
                model = buffer.text().to_string();
                assert!(set.iter().all(|a| a.offset <= model.len()));
            }
        }
    }

    #[test]
    fn a_big_set_maps_through_a_wide_transaction() {
        let text = "0123456789".repeat(1000);
        let mut buffer = TextBuffer::from_text(&text);
        let anchors: Vec<Anchor> = (0..text.len())
            .step_by(3)
            .map(|i| Anchor::new(i, if i % 2 == 0 { Bias::Left } else { Bias::Right }))
            .collect();
        let mut set = AnchorSet::from_anchors(anchors.clone());
        let mut tx = buffer.transaction();
        for i in (0..text.len()).step_by(50) {
            tx = tx.replace(i..i + (i % 7), "ab".repeat(i % 3));
        }
        let change = tx.commit().unwrap();
        let want = alone(&anchors, &change);
        set.map(&change);
        assert_eq!(set.as_slice(), want.as_slice());
    }

    #[test]
    fn anchors_with_different_bias_swap_places() {
        // "abcdef" -> "aZZZf": the right anchor lands after the left one
        let mut buffer = TextBuffer::from_text("abcdef");
        let mut set = AnchorSet::from_anchors(vec![
            Anchor::new(2, Bias::Right),
            Anchor::new(3, Bias::Left),
        ]);
        let change = buffer.replace(1..5, "ZZZ").unwrap();
        set.map(&change);
        assert_eq!(
            set.as_slice(),
            [Anchor::new(1, Bias::Left), Anchor::new(4, Bias::Right)]
        );
    }

    #[test]
    fn insert_keeps_order_and_equal_anchors() {
        let mut set = AnchorSet::new();
        for (o, b) in [
            (5, Bias::Right),
            (2, Bias::Left),
            (5, Bias::Left),
            (2, Bias::Left),
        ] {
            set.insert(Anchor::new(o, b));
        }
        let got: Vec<(usize, Bias)> = set.iter().map(|a| (a.offset, a.bias)).collect();
        assert_eq!(
            got,
            [
                (2, Bias::Left),
                (2, Bias::Left),
                (5, Bias::Left),
                (5, Bias::Right)
            ]
        );
    }

    #[test]
    fn empty_change_set_leaves_anchors_alone() {
        let mut buffer = TextBuffer::from_text("abc");
        let mut set = AnchorSet::from_anchors(vec![Anchor::new(1, Bias::Right)]);
        let change = buffer.transaction().commit().unwrap();
        set.map(&change);
        assert_eq!(set.as_slice(), [Anchor::new(1, Bias::Right)]);
    }
}

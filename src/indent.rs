//! guesses how a file is indented from its first lines.

use std::ops::Range;

use crate::TextSnapshot;

/// most lines one guess reads, whatever the caller asks for.
const MAX_LINES: usize = 20_000;
/// most chars read from the start of one line.
const MAX_LEAD: usize = 256;
/// widest space indent that counts as one level.
const MAX_WIDTH: usize = 8;

/// how a file indents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndentStyle {
    Tabs,
    /// this many spaces per level.
    Spaces(usize),
}

/// what the start of a line says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lead {
    Blank,
    /// tab first, then anything.
    Tab,
    Spaces(usize),
    /// spaces followed by a tab. says nothing.
    Mixed,
}

fn lead(chars: impl Iterator<Item = char>) -> Lead {
    let mut spaces = 0;
    for (i, c) in chars.enumerate() {
        match c {
            // a line that is all blanks for this long says nothing
            ' ' if i >= MAX_LEAD => return Lead::Blank,
            ' ' => spaces += 1,
            '\t' if spaces == 0 => return Lead::Tab,
            '\t' => return Lead::Mixed,
            '\n' | '\r' => return Lead::Blank,
            _ => return Lead::Spaces(spaces),
        }
    }
    if spaces > 0 {
        Lead::Blank
    } else {
        Lead::Spaces(0)
    }
}

/// the guess from one lead per line, shared with the test model.
fn decide(leads: impl Iterator<Item = Lead>) -> Option<IndentStyle> {
    let (mut tabs, mut spaces) = (0usize, 0usize);
    let mut widths = [0usize; MAX_WIDTH + 1];
    let mut prev = Some(0usize);
    for l in leads {
        match l {
            Lead::Blank => continue,
            Lead::Tab => {
                tabs += 1;
                prev = None;
            }
            Lead::Mixed => prev = None,
            Lead::Spaces(n) => {
                // one space is a comment star or alignment, not a level
                if n >= 2 {
                    spaces += 1;
                }
                if let Some(p) = prev {
                    let d = n.abs_diff(p);
                    if (2..=MAX_WIDTH).contains(&d) {
                        widths[d] += 1;
                    }
                }
                prev = Some(n);
            }
        }
    }
    let total = tabs + spaces;
    let (winner, votes) = if tabs > spaces {
        (IndentStyle::Tabs, tabs)
    } else {
        (IndentStyle::Spaces(0), spaces)
    };
    // too little to go on, or too mixed
    if votes < 2 || votes * 3 < total * 2 {
        return None;
    }
    if winner == IndentStyle::Tabs {
        return Some(winner);
    }
    let best = (2..=MAX_WIDTH).fold(0, |best, w| if widths[w] > widths[best] { w } else { best });
    (best != 0 && widths[best] >= 2).then_some(IndentStyle::Spaces(best))
}

impl TextSnapshot {
    /// guesses tabs or spaces, and the width, from the first `lines` lines
    /// (at most 20000). blank lines and lines indented by one space are
    /// left out. none when there is too little indent to go on, or tabs and
    /// spaces compete.
    pub fn detect_indent(&self, lines: usize) -> Option<IndentStyle> {
        let count = lines.min(MAX_LINES).min(self.line_count());
        let leads = (0..count).map(|line| {
            let Range { start, .. } = self.line_range(line).expect("line is in range");
            lead(self.chars_at(start).expect("line start is a boundary"))
        });
        decide(leads)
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

    /// code-like text in one style: depth walks up and down, with blank lines.
    fn sample(rng: &mut Rng, unit: &str, lines: usize) -> String {
        let mut out = String::new();
        let mut depth = 0usize;
        for _ in 0..lines {
            match rng.below(6) {
                0 => out.push('\n'),
                1 => out.push_str("   \n"),
                _ => {
                    out.push_str(&unit.repeat(depth));
                    out.push_str("let x = 가;\n");
                }
            }
            depth = match rng.below(3) {
                0 => depth + 1,
                1 => depth.saturating_sub(1 + rng.below(2)),
                _ => depth,
            }
            .min(5);
        }
        out
    }

    /// pieces matter: build through edits, not one from_text.
    fn built(text: &str, rng: &mut Rng) -> TextBuffer {
        let mut buffer = TextBuffer::new();
        let mut at = 0;
        while at < text.len() {
            let mut end = (at + 1 + rng.below(40)).min(text.len());
            while !text.is_char_boundary(end) {
                end += 1;
            }
            let pos = buffer.len();
            buffer.insert(pos, &text[at..end]).unwrap();
            at = end;
        }
        buffer
    }

    #[test]
    fn finds_the_style_a_file_was_written_in() {
        for seed in 1..=10u64 {
            let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D));
            for (unit, want) in [
                ("\t", IndentStyle::Tabs),
                ("  ", IndentStyle::Spaces(2)),
                ("    ", IndentStyle::Spaces(4)),
                ("        ", IndentStyle::Spaces(8)),
            ] {
                let text = sample(&mut rng, unit, 120);
                let buffer = built(&text, &mut rng);
                assert_eq!(
                    buffer.text().detect_indent(1000),
                    Some(want),
                    "seed {seed} {unit:?}"
                );
            }
        }
    }

    #[test]
    fn comment_stars_do_not_change_a_tab_file() {
        let text = "/**\n * doc\n */\nfn a() {\n\tx;\n\t/**\n\t * doc\n\t */\n\ty;\n}\n";
        let snap = TextBuffer::from_text(text).snapshot();
        assert_eq!(snap.detect_indent(100), Some(IndentStyle::Tabs));
    }

    #[test]
    fn unsure_gives_none() {
        let cases = [
            "",
            "no indent\nat all\n",
            "a\n  b\n",
            "a\n\tb\n  c\n  d\n\te\n",
            "a\n \n  \n\n",
            "a\n \tb\n \tc\n",
        ];
        for text in cases {
            let snap = TextBuffer::from_text(text).snapshot();
            assert_eq!(snap.detect_indent(100), None, "{text:?}");
        }
    }

    #[test]
    fn only_the_first_lines_are_read() {
        let text = format!("{}{}", "x\n".repeat(50), "    y\n        z\n".repeat(25));
        let snap = TextBuffer::from_text(&text).snapshot();
        assert_eq!(snap.detect_indent(50), None);
        assert_eq!(snap.detect_indent(100), Some(IndentStyle::Spaces(4)));
        assert_eq!(snap.detect_indent(usize::MAX), Some(IndentStyle::Spaces(4)));
    }

    #[test]
    fn a_giant_blank_line_is_not_read_whole() {
        let text = format!("{}\n  a\n    b\n  c\n    d\n", " ".repeat(1_000_000));
        let snap = TextBuffer::from_text(&text).snapshot();
        assert_eq!(snap.detect_indent(10), Some(IndentStyle::Spaces(2)));
    }

    #[test]
    fn matches_a_string_model_on_messy_text() {
        const LINES: [&str; 9] = [
            "x", "  x", "    x", "\tx", "\t\tx", " x", "  \tx", "   ", "",
        ];
        for seed in 1..=30u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let n = rng.below(60);
            let text: String = (0..n)
                .map(|_| format!("{}\n", LINES[rng.below(LINES.len())]))
                .collect();
            let snap = built(&text, &mut rng).snapshot();
            let take = rng.below(70);
            assert_eq!(
                snap.detect_indent(take),
                model_cut(&text, take),
                "seed {seed}"
            );
        }
    }

    /// the same guess straight off a `String`.
    fn model_cut(text: &str, take: usize) -> Option<IndentStyle> {
        let total = text.split('\n').count();
        decide(
            text.split('\n')
                .take(take.min(total))
                .map(|l| lead(l.chars().chain("\n".chars()))),
        )
    }
}

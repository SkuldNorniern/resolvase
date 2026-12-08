//! builds a buffer from text that arrives in chunks.

use std::sync::Arc;

use crate::TextBuffer;
use crate::piece_tree::Tree;
use crate::snapshot::{Revision, TextSnapshot};

/// collects chunks of valid UTF-8 into one buffer. each chunk is kept as its
/// own shared source, so a file read in a few MiB at a time is never joined
/// into one big string. a chunk is copied once into its source, so peak use
/// is the text so far plus one chunk.
///
/// ```
/// use resolvase::TextBuilder;
///
/// let mut builder = TextBuilder::new();
/// builder.push("one\ntw");
/// builder.push("o\n");
/// let buffer = builder.finish();
/// assert_eq!(buffer.line_count(), 3);
/// ```
#[derive(Debug, Default)]
pub struct TextBuilder {
    sources: Vec<Arc<str>>,
    len: usize,
}

impl TextBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// adds the next chunk. a chunk must be whole chars; it may end mid
    /// line. an empty one is ignored.
    pub fn push(&mut self, text: impl Into<Arc<str>>) {
        let text = text.into();
        if text.is_empty() {
            return;
        }
        self.len += text.len();
        self.sources.push(text);
    }

    /// bytes pushed so far.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn finish(self) -> TextBuffer {
        TextBuffer::from_snapshot(TextSnapshot {
            tree: Tree::from_sources(self.sources),
            revision: Revision::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n.max(1) as u64) as usize
        }
    }

    #[test]
    fn random_chunk_splits_match_from_text() {
        const BITS: [&str; 7] = ["abc", "\n", "가나", "😀", "é\r\n", "x", " word "];
        for seed in 1..=12u64 {
            let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D));
            let text: String = (0..rng.below(1500))
                .map(|_| BITS[rng.below(BITS.len())])
                .collect();
            let mut builder = TextBuilder::new();
            let mut at = 0;
            while at < text.len() {
                let mut end = (at + rng.below(3000)).min(text.len());
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                builder.push(&text[at..end]);
                at = end;
            }
            assert_eq!(builder.len(), text.len());
            let built = builder.finish();
            let whole = TextBuffer::from_text(&text);
            let (a, b) = (built.text(), whole.text());
            assert_eq!(a.to_string(), text, "seed {seed}");
            assert_eq!((a.len(), a.line_count()), (b.len(), b.line_count()));
            for _ in 0..40 {
                let mut off = rng.below(text.len() + 1);
                while !text.is_char_boundary(off) {
                    off -= 1;
                }
                assert_eq!(a.line_of(off), b.line_of(off), "seed {seed} line_of {off}");
            }
            for line in 0..a.line_count() {
                assert_eq!(a.line_start(line), b.line_start(line));
            }
        }
    }

    #[test]
    fn built_buffer_edits_and_undoes() {
        let mut builder = TextBuilder::new();
        builder.push("hello ");
        builder.push(String::new());
        builder.push(String::from("world"));
        let mut buffer = builder.finish();
        buffer.replace(5..8, "").unwrap();
        assert_eq!(buffer.text().to_string(), "hellorld");
        buffer.undo().unwrap();
        assert_eq!(buffer.text().to_string(), "hello world");
    }

    #[test]
    fn nothing_pushed_is_empty_text() {
        let buffer = TextBuilder::new().finish();
        assert!(buffer.is_empty());
        assert_eq!(buffer.line_count(), 1);
    }

    /// run with `cargo test --release -- --ignored --nocapture`.
    /// memory: the text is held once, as the chunk sources, plus one chunk
    /// in flight; watch the process in a task manager while it runs.
    #[test]
    #[ignore]
    fn time_building_512_mib() {
        const CHUNK: usize = 4 << 20;
        let line = "the quick brown fox jumps over the lazy dog\n";
        let chunk: String = line.repeat(CHUNK / line.len());
        let start = std::time::Instant::now();
        let mut builder = TextBuilder::new();
        for _ in 0..128 {
            builder.push(chunk.as_str());
        }
        let pushed = start.elapsed();
        let buffer = builder.finish();
        println!(
            "{} bytes, {} lines, push {:?}, total {:?}",
            buffer.len(),
            buffer.line_count(),
            pushed,
            start.elapsed()
        );
        assert_eq!(buffer.len(), chunk.len() * 128);
    }
}

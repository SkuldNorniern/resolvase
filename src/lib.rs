//! headless text engine. text lives in a balanced piece tree, edits are
//! checked, snapshots are cheap and never change.
//!
//! ```
//! use resolvase::TextBuffer;
//!
//! let mut buffer = TextBuffer::from_text("Hello world\n");
//! buffer.replace(6..11, "Ligase")?;
//! assert_eq!(buffer.line_count(), 2);
//! buffer.undo();
//! assert_eq!(buffer.text().to_string(), "Hello world\n");
//! # Ok::<(), resolvase::Error>(())
//! ```
//!
//! offsets are UTF-8 bytes. an edit that would split a char is refused, never
//! clamped. no fonts, files or syntax in here; that belongs to the app.

mod anchor_set;
mod buffer;
mod builder;
mod edit;
mod error;
mod history;
mod indent;
mod piece_tree;
mod position;
mod search;
mod snapshot;
mod word;

pub use anchor_set::AnchorSet;
pub use buffer::{SavePoint, TextBuffer, Transaction};
pub use builder::TextBuilder;
pub use edit::{Anchor, Bias, Change, ChangeSet, Meta};
pub use error::Error;
pub use history::HistoryLimit;
pub use indent::IndentStyle;
pub use piece_tree::{Chunks, MemoryUsage};
pub use position::{Encoding, Point};
pub use search::CaseMode;
pub use snapshot::{
    Bytes, Chars, LineEnding, LineEndings, Lines, LinesRev, Revision, TextSnapshot,
};

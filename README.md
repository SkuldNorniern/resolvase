# resolvase

headless text engine. used by Ligase and Ozone.

- piece tree, balanced, so big files edit fast
- checked edits: a bad range or a split utf-8 char is an error, never clamped
- undo and redo with transactions and save points
- snapshots that never change, cheap to hand to a worker
- anchors that follow edits, revisions to drop stale work
- positions in utf-8, utf-16 or chars, lines and graphemes

```rust
use resolvase::TextBuffer;

let mut buffer = TextBuffer::from_text("Hello world\n");
buffer.replace(6..11, "Ligase")?;
buffer.undo();
assert_eq!(buffer.text().to_string(), "Hello world\n");
# Ok::<(), resolvase::Error>(())
```

no files, fonts or syntax in here. that belongs to the app.

## license

Apache-2.0

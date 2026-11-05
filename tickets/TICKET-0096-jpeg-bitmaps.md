# TICKET-0096 — Decode JPEG bitmaps, and carry only what a frame places

**Goal (quoted).** "Lowering the functions for the updated importer to handle the game in full is
exclusively authorized for autonomous mode. the goal is proving the system works with minimum the
games in the folder" — owner, 2026-11-05.

**Artifact.** `crates/swf-import/src/bitmap.rs`, `crates/swf-import/src/content.rs`,
`crates/swf-import/src/emit.rs`, `crates/swf-import/Cargo.toml`, `Cargo.lock`,
`crates/planet-client/tests/texel_draws.rs`.

**Exit test.** Every `inputs/*.swf` imports with exit 0; `generated/swf4/swf4.frame` carries four
`bitmap` blocks for the characters its four `texel` rows name; `cargo test -q -j 1 --offline -p
planet-client --test texel_draws -- --nocapture` exits 0 and prints the painted pixel count;
`python tools/port_gate.py check`, `selftest` and `python tools/health.py` exit 0.

**What was built.** `DefineBits` (6), `DefineBitsJPEG2` (21) and `DefineBitsJPEG3` (35) payloads are
decoded through `zune-jpeg`, with tag 35's zlib alpha plane applied and every refusal named
(`bitmap-jpeg-unreadable`, `bitmap-alpha-length`, `bitmap-format-unimplemented`). The frame document
carries only the bitmaps its own `texel` rows place, because carrying a whole library overflowed the
frame's 8 MiB declaration ceiling (swf4: 43 274 267 bytes refused; swf3: 19 496 397 refused).

**Evidence (2026-11-05).** All four inputs import with exit 0. swf4 now carries 4 bitmap blocks
(1348, 1353, 1358, 1362) and 336 colours. The demonstration test parses that real frame, paints the
four placements into the picture through the window's own functions and prints: `regions painted 4`,
`pixels painted 116864`, `pixels changed 116864`, `picture quads 100822`, `colours before 1`,
`colours after 62482`. swf1–3 carry no placement and no bitmap: their white field is the file's own
solid colour, and their decoded library bitmaps stay unused rather than being painted into invented
rectangles.

**Named limits.** No window was opened, so visible playability is unclaimed; the drawing is proven in
the picture and quads the GPU path consumes, not on a screen. A bitmap fill is placed by its region's
cell extent, not by the fill's own matrix.

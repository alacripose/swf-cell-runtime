# TICKET-0099 — Refuse the invented grid: no `surface` paper, no `chrome` fill

**Goal (quoted).** "dude you add the invented grid surfaces themselves are the exact thing to
refuse" — owner, 2026-11-05.

**Artifact.** `crates/swf-import/src/emit.rs`, `crates/planet-package/src/cellframe.rs`, with
`crates/swf-import/tests/frame_doc.rs`, `crates/planet-package/tests/cellframe.rs`.

**Exit test.** Every `inputs/*.swf` imports with exit 0; its frame carries no `surface` row and no
`chrome` row; `cargo test -q -j 1 --offline -p planet-package -p planet-client -p swf-import` exits 0;
`python tools/port_gate.py check`, `selftest` and `python tools/health.py` exit 0.

**What changed.** `drawing_document` no longer writes one `fill` row per content line in the
`surface` role, and `draw` no longer names `chrome` for a rectangle whose solid colour it could not
resolve — such a rectangle is not drawn and is counted as unmeasured instead. The parser's
`cellframe-empty` rule, which refused a frame that drew nothing and so made the invented paper
mandatory for every frame to parse, is removed: an empty stage is a fact about the file, and the
reader states nothing it did not read.

**Evidence (2026-11-05).** Counted on the packages this tree emits: swf1 0 `surface` / 0 `chrome` /
30 fills of `fill-0`; swf2 and swf3 the same; swf4 0 / 0 / 1033 fills of its own colours plus 4
`texel` rows. Before the change swf1, swf2 and swf3 carried 30 `surface` rows each and swf4 carried 42
`surface` rows and 70 `chrome` fills. `cargo test` for the three crates exits 0, including the
artifact test `crates/planet-client/tests/texel_draws.rs`.

**Superseded.** TICKET-0097 recorded the same removal as reverted, on the evidence that the grammar
refused a paperless frame. That observation was correct and the conclusion was wrong: the rule, not
the paper, was the defect. The rows stay readable there; this ticket is the ruling.

**Named limits.** No window was opened by the reader of this record, so the visible picture after the
change is not asserted here; the counts above are about documents, not pixels.

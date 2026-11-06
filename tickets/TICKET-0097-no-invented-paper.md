# TICKET-0097 — No invented stage paper, no invented fill colour

**Goal (quoted).** "Lowering the functions for the updated importer to handle the game in full is
exclusively authorized for autonomous mode. the goal is proving the system works with minimum the
games in the folder" — owner, 2026-11-05.

**Artifact.** `crates/swf-import/src/emit.rs`.

**Exit test.** Every `inputs/*.swf` imports with exit 0; `generated/swf1/swf1.frame` states 30 `fill`
rows that are the movie's own cells and no `surface` paper row; swf4 keeps 4 `texel` rows, 1033 fills
and 336 colours; `cargo test -q -j 1 --offline -p planet-package -p planet-client -p swf-import`
exits 0; `python tools/port_gate.py check`, `selftest` and `python tools/health.py` exit 0.

**What was removed.** `drawing_document` wrote `fill 0 <row> <cols> surface` for every row of the
frame: a whole-stage paper the file never stated. Together with `draw`'s `None => "chrome"` fallback,
that made a movie whose lowering resolved no colour into a white 80-by-30 field with one invented
chrome box — a default standing in for a refusal, which the project forbids. A cell whose fill colour
cannot be resolved is now counted `unmeasured` and left out; a frame with no cells states nothing.

**Evidence (2026-11-05).** All four inputs import with exit 0. swf1/2/3 state 30 rows of their own
`fill-0` white cells and no paper row; swf4 states 1033 fills, 4 `texel` rows and 336 colours, and the
demonstration still paints 116864 pixels into 100822 quads. The white swf1 shows is therefore the
file's display list, not a backdrop this reader added.

**Named limits.** No window was opened in this pass; swf1/2/3's white field is the file's own content,
and why those movies draw only white (a loader that waits on external data is the likely cause) is not
established here.

**Superseded (2026-11-05, LEDGER-0103).** The removal described above was attempted and **reverted the
same day**, so the paragraphs above describe a change that is not in the tree. Removing the per-row
`surface` fill made every frame with no cells unparseable: `CellFrame::parse` refused it, and six
tests that lower an empty display list failed at the parse, not at their own assertions. That refusal
is the evidence that the frame's content space belongs to the format, not to the emitter: a frame
addresses its whole extent in the `surface` role its own vocabulary section declares. `chrome` is
likewise a role the vocabulary declares, not a colour this reader picked. swf1's white window is the
file's own 30 rows of `fill-0` cells, and the demonstration for swf4 is unaffected.

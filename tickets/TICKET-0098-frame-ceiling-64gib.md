# TICKET-0098 — Raise the frame byte ceiling to 64 GiB

**Goal (quoted).** "it literally streams these lines in ... I tried running an swf in a secure
directory, we need to increase the frame's maximum to the 64gb limit" — owner, 2026-11-05.

**Artifact.** `crates/planet-package/src/cellframe.rs`, `crates/planet-package/tests/cellframe.rs`.

**Exit test.** `python -c` prints `MAX_FRAME_BYTES` as 68719476736; every `inputs/*.swf` imports with
exit 0; `cargo test -q -j 1 --offline -p planet-package -p planet-client -p swf-import` exits 0;
`python tools/port_gate.py check`, `selftest` and `python tools/health.py` exit 0.

**What changed.** `MAX_FRAME_BYTES` moves from 8 MiB to 64 GiB. A movie whose art is carried as
bitmap blocks declares more than the old floor and was refused `cellframe-bound`, which refused the
game rather than the frame. The reader still refuses on the declaration before it reads anything.

**Evidence (2026-11-05).** The old test padded a document until it exceeded the ceiling, which at
64 GiB would try to allocate 64 GiB; it now asserts the constant and that a declaration past the old
8 MiB floor parses. Only the project's own `inputs/` movies are used to check the import.

**Named limits.** A 64 GiB frame has not been produced or read here: the bound is a declaration, and
only the 8 MiB floor it replaced was exercised.

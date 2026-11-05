# TICKET-0094 — Execute the movie's action records

**Goal (quoted).** "Lowering the functions for the updated importer to handle the game in full is
exclusively authorized for autonomous mode. the goal is proving the system works with minimum the
games in the folder" — owner, 2026-11-05.

**Artifact.** `crates/swf-import/src/avm1/vm.rs` plus its wiring in `avm1.rs`, `emit.rs`,
`placement.rs` and `bin/swf-import.rs`.

**Exit test.** `cargo test -q -j 1 -p swf-import -p planet-package -p planet-client` exits 0;
`./target/debug/swf-import.exe inputs/swf1.swf …` exits 0 and prints `script_boot` for frame 0;
`python tools/port_gate.py check`, `selftest` and `python tools/health.py` exit 0.

**What was built.** An AVM1 executor (stack, variables, locals, functions, registers, jumps, calls,
arithmetic, control flow) bounded at 100 000 steps and depth 16; `placement::scripts` reads the
script records and frame labels in one pass; the emitter runs the movie's **first** root `DoAction`
and writes the decision it reached as `shploingus.cellprogram` rows; the importer reports
`script_labels`, `script_frames`, `script_boot` and every refusal it met.

**Evidence (2026-11-05).** All four `inputs/*.swf` import with exit 0. swf1 boots, executes 127 steps,
and reaches frame 0's first root record. Its `DefineFunction` declares a 27-byte body that is not in
the payload; the following six actions are exactly those 27 bytes, so the executor reads them as the
body and states `avm1-vm-function-split`. It then refuses `avm1-vm-jump`: an `if` at byte 1118
targets byte 1152, which lies **after** the record's `0x00` end at 1146 (the bytes there are a second
jump). That is the signature of a protected action stream, and it is recorded, not reinterpreted.
swf2 refuses `avm1-opcode-unimplemented` for `0x43` at byte 111 (`InitArray`), which the decoder table
does not carry.

**Named limits.** Only the first root record executes; later frame records and all 31 `DoInitAction`
records are carried raw and stated unmapped, because a sprite's own clip is not modelled. No array or
object value exists in the VM, so swf2's boot cannot proceed past `InitArray`.

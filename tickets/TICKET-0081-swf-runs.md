# TICKET-0081 — SWF games: import on drop, execute what the package carries, resolve the root

Status: `present` for the four units below. AVM1 control flow that the linear cell program cannot
state stays `not-implemented`, and is named at the end rather than implied.

## The owner's ruling (2026-11-05)

> "Admit code frames now: change §12 with a dated line and a ticket, let mount carry and the client
> execute the imported programs, and report what the script did"

> "Running from any working directory must find and report the package it actually used:
> cwd-independent resolution, an explicit root option, and the resolved paths and counts printed"

> "you are allowed to analyze the swfs in the directory to lower functionality"

`AGENTS.md` §18 records the ruling and supersedes §12's refusal without deleting §12.

## What changed

1. `crates/planet-package/src/mount.rs` — a `code` frame is admitted. Its payload is read by
   `Program::parse`, its receipt names the program and carries `windows 0`, and a payload that is not
   a program is refused with the program reader's own code (`program-header`, …) or
   `program-encoding` when it is not UTF-8.
2. `crates/planet-package/src/frame.rs` — `Refusal::Program { code, message }` carries that code.
3. `crates/planet-client/src/cell_mount.rs` — `adopt_code` mounts a code frame, keeps the program,
   deduplicates by frame digest, and continues the adoption sequence across both kinds.
4. `crates/swf-import/src/avm1.rs` — `cell_program` lowers the instructions a cell program can state
   (`play`, `stop`, `next`, `goto <frame>`) into `shploingus.cellprogram`; every other instruction is
   counted as unmapped and its raw record stays in the artifact table.
5. `crates/swf-import/src/emit.rs` — the `script/program-*.txt` artifacts are now the cell-program
   grammar, not the raw instruction dump `canonical` writes.
6. `crates/planet-client/src/script.rs` — the driver runs every program a package carries, in package
   order, each from the tick the previous one reached, with a stop that a later silent program cannot
   resume.
7. `crates/planet-client/src/root.rs` — the resolution order: `--root`, `PLANET_ROOT`, the
   executable's `target` tree, then the working directory. Pure, and tested.
8. `crates/planet-client/src/bin/window.rs` — `--root`/`--package`, a per-import directory
   `generated/<id>/`, `WindowEvent::DroppedFile` importing a dropped `.swf` through the sibling
   `swf-import` binary and swapping the whole movie in, and a report that prints the resolved root,
   package, frames and programs.
9. `crates/planet-client/src/render.rs` — `Loaded` bundles scene, frames, plan, rate, programs, router
   and score; a drop replaces every field together, and a refusal leaves the playing movie untouched.

## Exit test

```
cargo test -q -j 1 -p planet-package -p planet-client -p swf-import
./target/debug/swf-import.exe inputs/swf1.swf generated/swf1/swf1.pkg generated/swf1/mount-ledger.tsv swf1
python tools/port_gate.py check
python tools/port_gate.py selftest
python tools/health.py
```

## What is not done, by name

- **`avm1-control-flow`.** The imported movie's 37 action records use `push`, `set-variable`, `jump`,
  `if`, `call-function` and `goto-label`. The canonical cell program is linear and states none of
  them, so the 37 lowered programs carry `op end` and the timeline runs on the clock's cadence. The
  raw action records travel beside each program, and the run prints the program and operation counts,
  so the loss is stated rather than replaced by an invented playback.
- **`sprite-clock`.** A nested sprite's own timeline is not advanced by the code lane; the frame
  documents carry its placements, and the movie's root frames are what the client advances.
- **`drop-no-device`.** No audio device is opened; the score renders and counts samples
  (`Score::DEVICE`), and the window draws with wgpu but no run in this pass was looked at by eye.

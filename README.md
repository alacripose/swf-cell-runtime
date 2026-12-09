# swf-cell-runtime

This repository now holds a new SWF renderer.

The renderer is a new project, not a continuation of the legacy runtime.

The legacy SWF cell runtime is superseded.

## Legacy tree

The last legacy commit is tagged `legacy-swf-cell-runtime-final`.

## History

The old tree stays reachable in the history. The default branch no longer carries it.

## The renderer

The renderer opens an SWF file and stages the display list.

A cell rasterizer paints each frame.

It writes a PNG frame for a person to look at.

## GPU path

The GPU path records the devkit nvbridge measurements.

The cell rasterizer is the path that paints today.

## Provenance

The new project reuses code from the legacy checkout in this repository.

- The `swf-import` crate comes from `crates/swf-import` at the tag.
- The ActionScript 1 module is vendored from `crates/avm1` at the tag.
- The nvbridge record is vendored from the orchestration devkit.

## Licence

All parts use the MIT licence. See `LICENSE` and `NOTICE`.

## Build

You need a Rust toolchain. The build fetches the legacy crates from the tag.

```sh
cargo build --locked
cargo test --locked
cargo run --locked -- selftest
```

The selftest prints one row per check. A refusal exits with code 2.

## Run

The renderer does not ship game files. Put your own file on disk.

```sh
cargo run --locked -- play path/to/your.swf --out frames
```

A synthetic movie is built in. It needs no file.

```sh
cargo run --locked -- play --synthetic --out frames
```

The renderer also reads a file without painting it.

```sh
cargo run --locked -- info path/to/your.swf
```

## Test files

Two tests read a movie that a person supplies.

Set `SWF_TEST_MOVIE` to a movie path to run the display test.

Set `SWF_TEST_LOADER` to a loader path to run the script test.

## Assets

This repository carries no game assets.

It has no SWF files, images, audio, fonts or frame dumps.

The input folder is ignored.

## Sample

The synthetic movie is drawn from code. It is the only built in sample.

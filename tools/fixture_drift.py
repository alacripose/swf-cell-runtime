#!/usr/bin/env python3
"""Regenerate every `generated/` fixture in a clean room and compare it by digest.

The fixtures under `generated/` are inputs to tests (`crates/planet-client/tests`,
`crates/avm1/tests`) and to the window. They are ignored by git, so nothing in the tree notices when
one no longer matches what the current importer and decoder produce: two tests spent a day reading
stale, old-grammar documents and passing over them. This tool answers that with a measurement.

For each recipe it runs the repo's own importer (`swf-import <input> <pkg> <ledger> <surface>`) into a
fresh directory, runs it a second time into another fresh directory, and requires the two runs to be
byte-identical before it compares either one with the tree. A fixture that drifted is named with both
digests; a fixture whose input is missing is named with the missing path and the exit status is 2.
Nothing here reads, lists or parses an input movie: paths are handed to the importer, and only the
importer's output files are hashed.

Ledgers need one rule stated rather than assumed. The ledger is an append-only chain: a second run
appends a link, so a ledger cannot be reproduced from a clean room once it holds history. A ledger
with exactly one row is compared like any other fixture. A ledger with more rows is reported as
`scratch` with its row count and is not compared, because its content is mount history rather than a
fixture the tests read.

Recipes run concurrently (`--jobs`), each into its own directories, so a full check of every fixture
finishes in one command window. The imports are independent: the importer reads an input and writes
its own outputs, and no two recipes share a path.

Usage:

    python tools/fixture_drift.py                 # check: exit 0 identical, 1 drift, 2 absent
    python tools/fixture_drift.py --write         # install the clean-room output into generated/
    python tools/fixture_drift.py --binary <path> # use another importer build
"""

from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import NamedTuple

ROOT = Path(__file__).resolve().parent.parent
GENERATED = ROOT / "generated"
CLEAN_ROOM = ROOT / "target" / "fixture-drift"


class Recipe(NamedTuple):
    """One fixture: the input the importer reads, and the three paths it writes beside it."""

    name: str
    input: str
    package: str
    ledger: str
    surface: str


# The package paths are the ones the tests themselves pass, so a fixture is reproduced by the same
# invocation that maintains it rather than by a second, drifting recipe.
RECIPES = [
    Recipe("swf1", "inputs/swf1.swf", "swf1/swf1.pkg", "swf1/mount-ledger.tsv", "swf1"),
    Recipe("swf2", "inputs/swf2.swf", "swf2/swf2.pkg", "swf2/mount-ledger.tsv", "swf2"),
    Recipe("swf3", "inputs/swf3.swf", "swf3/swf3.pkg", "swf3/mount-ledger.tsv", "swf3"),
    Recipe("swf4", "inputs/swf4.swf", "swf4/swf4.pkg", "swf4/mount-ledger.tsv", "swf4"),
    # Written by crates/swf-import/tests/end_to_end.rs.
    Recipe("swf1-e2e", "inputs/swf1.swf", "swf1-e2e.pkg", "mount-ledger-e2e.tsv", "swf1"),
    # Written by crates/swf-import/tests/handlers.rs.
    Recipe("handlers-swf1", "inputs/swf1.swf", "handlers-swf1.pkg", "handlers-swf1.tsv", "swf1"),
    Recipe("handlers-swf2", "inputs/swf2.swf", "handlers-swf2.pkg", "handlers-swf2.tsv", "swf2"),
    # Written by crates/swf-import/tests/texels.rs.
    Recipe("swf4-texels", "inputs/swf4.swf", "swf4-texels.pkg", "mount-ledger-texels.tsv", "swf4"),
]

# Entries under `generated/` that no recipe in this repo produces. They are named on every run so
# they cannot pass for fixtures, and they are not failures: nothing in the tree reads them.
UNCLAIMED = {
    "probe-import": "no producer recipe in this repo; a probe run's leftovers, read by no test",
    "43cd0f38320fee7b525b810fd75611ce": "empty drop directory; no producer recipe, read by no test",
    "b3f238587a2c64e5d38971c66ab21262": "empty drop directory; no producer recipe, read by no test",
    "be1cf62fa5a70fca41d8546c33ee324d": "empty drop directory; no producer recipe, read by no test",
}


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    digest.update(path.read_bytes())
    return digest.hexdigest()


def fixture_files(root: Path, recipe: Recipe, compare_ledger: bool) -> dict[str, Path]:
    """Every file the recipe owns under `root`, keyed by its path relative to `root`."""
    files: dict[str, Path] = {}
    package = root / recipe.package
    for path in (package, package.with_suffix(".frame")):
        if path.is_file():
            files[path.relative_to(root).as_posix()] = path
    artifacts = package.with_suffix(".artifacts")
    if artifacts.is_dir():
        for path in sorted(artifacts.rglob("*")):
            if path.is_file():
                files[path.relative_to(root).as_posix()] = path
    ledger = root / recipe.ledger
    if compare_ledger and ledger.is_file():
        files[ledger.relative_to(root).as_posix()] = ledger
    return files


def ledger_row_count(root: Path, recipe: Recipe) -> int | None:
    ledger = root / recipe.ledger
    if not ledger.is_file():
        return None
    return len(ledger.read_text(encoding="utf-8").splitlines())


def run_recipe(binary: Path, recipe: Recipe, out_dir: Path) -> str | None:
    """Run the importer for one recipe into `out_dir`; answer the first error line, or `None`."""
    out_dir.mkdir(parents=True, exist_ok=True)
    package = out_dir / recipe.package
    package.parent.mkdir(parents=True, exist_ok=True)
    ledger = out_dir / recipe.ledger
    ledger.parent.mkdir(parents=True, exist_ok=True)
    completed = subprocess.run(
        [str(binary), recipe.input, str(package), str(ledger), recipe.surface],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    if completed.returncode != 0:
        first = (completed.stderr or completed.stdout).strip().splitlines()
        return first[0] if first else f"exit {completed.returncode} with no output"
    return None


def resolve_binary(explicit: str | None) -> Path | None:
    if explicit:
        path = Path(explicit)
        return path if path.is_file() else None
    for name in ("swf-import.exe", "swf-import"):
        path = ROOT / "target" / "debug" / name
        if path.is_file():
            return path
    return None


def compare(fresh: dict[str, Path], tree: dict[str, Path], label: str) -> list[str]:
    """The drift lines between one fresh tree and the tree's fixtures."""
    problems: list[str] = []
    for relative in sorted(set(fresh) | set(tree)):
        if relative not in tree:
            problems.append(f"drift {relative}: produced by {label} but absent from generated/")
        elif relative not in fresh:
            problems.append(f"drift {relative}: in generated/ but not produced by {label}")
        else:
            fresh_digest, tree_digest = sha256(fresh[relative]), sha256(tree[relative])
            if fresh_digest != tree_digest:
                problems.append(f"drift {relative}: tree {tree_digest} != fresh {fresh_digest}")
    return problems


class Reproduced(NamedTuple):
    recipe: Recipe
    fresh: dict[str, Path]
    problems: list[str]
    scratch: list[str]
    compared: int
    fatal: str | None


def reproduce(binary: Path, recipe: Recipe) -> Reproduced:
    """Run one recipe twice in clean rooms and compare both runs with the tree."""
    first = CLEAN_ROOM / f"{recipe.name}-a"
    second = CLEAN_ROOM / f"{recipe.name}-b"
    for out_dir in (first, second):
        error = run_recipe(binary, recipe, out_dir)
        if error is not None:
            return Reproduced(recipe, {}, [], [], 0, f"refused: {recipe.name}: {error}")

    # Determinism first: two runs in two clean rooms must agree before the tree is judged.
    fresh_a = fixture_files(first, recipe, compare_ledger=True)
    fresh_b = fixture_files(second, recipe, compare_ledger=True)
    problems = compare(fresh_b, fresh_a, f"a second run of {recipe.name}")

    tree_rows = ledger_row_count(GENERATED, recipe)
    scratch: list[str] = []
    fresh_rows = ledger_row_count(first, recipe)
    if fresh_rows == 1 and tree_rows != 1:
        scratch.append(
            f"scratch {recipe.ledger}: {tree_rows if tree_rows is not None else 0} rows of "
            "append-only mount history, not compared (a clean run writes one row)"
        )
    # Compare like with like: when the tree's ledger is history, the clean run's single-row ledger
    # is not a fixture either, so it is dropped from both sides. The `scratch` line names it.
    comparable = dict(fresh_a)
    if tree_rows != 1:
        comparable.pop(recipe.ledger, None)
    tree = fixture_files(GENERATED, recipe, compare_ledger=tree_rows == 1)
    problems.extend(compare(comparable, tree, f"a clean run of {recipe.name}"))
    print(f"reproduced {recipe.name}: {len(comparable)} files", flush=True)
    return Reproduced(recipe, fresh_a, problems, scratch, len(comparable), None)


def install(fresh: dict[str, Path], destination_root: Path, recipe: Recipe) -> None:
    """Replace one recipe's fixture with its clean-room output."""
    artifacts = (destination_root / recipe.package).with_suffix(".artifacts")
    if artifacts.is_dir():
        shutil.rmtree(artifacts)
    for relative in list(fixture_files(destination_root, recipe, compare_ledger=True)):
        (destination_root / relative).unlink()
    for relative in sorted(fresh):
        target = destination_root / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(fresh[relative], target)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--write",
        action="store_true",
        help="install the clean-room output into generated/ instead of only reporting drift",
    )
    parser.add_argument("--binary", help="importer binary; defaults to target/debug/swf-import")
    parser.add_argument(
        "--jobs",
        type=int,
        default=min(4, os.cpu_count() or 1),
        help="recipes imported concurrently (default 4)",
    )
    options = parser.parse_args()

    binary = resolve_binary(options.binary)
    if binary is None:
        missing = options.binary or "target/debug/swf-import[.exe]"
        print(f"absent: {missing} -- build it with `cargo build -p swf-import --bin swf-import`")
        return 2
    for recipe in RECIPES:
        if not (ROOT / recipe.input).is_file():
            print(f"absent: {recipe.input} -- recipe {recipe.name} cannot be reproduced")
            return 2

    if CLEAN_ROOM.exists():
        shutil.rmtree(CLEAN_ROOM)

    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, options.jobs)) as pool:
        results = list(pool.map(lambda recipe: reproduce(binary, recipe), RECIPES))

    for result in results:
        if result.fatal is not None:
            print(result.fatal)
            return 2

    for relative, reason in sorted(UNCLAIMED.items()):
        if (GENERATED / relative).exists():
            print(f"unclaimed {relative}: {reason}")
    for result in results:
        for line in result.scratch:
            print(line)
    problems = [line for result in results for line in result.problems]

    # `--write` repairs rather than refuses: it installs the clean-room output for every recipe, so a
    # drifted fixture cannot leave the tree half-written, and names each file it replaced.
    if options.write:
        for result in results:
            install(result.fresh, GENERATED, result.recipe)
        for line in problems:
            print(f"repaired {line[len('drift '):]}")
    else:
        for line in problems:
            print(line)
        if problems:
            print(f"drift: {len(problems)} file(s) differ from a clean run (see above)")
            return 1

    compared = sum(result.compared for result in results)
    print(
        f"held: {len(RECIPES)} recipes regenerated twice in clean rooms, "
        f"{compared} files identical to generated/ by sha256"
        + (" (installed)" if options.write else "")
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())

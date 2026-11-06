#!/usr/bin/env python3
"""port_gate -- mechanical drift gate for the SWF -> cell-package port.

Enforces the parts of patches/baselines/PATCH-0001..0006 that are decidable from
repository state alone. Anything that cannot be decided yet is printed as
NOT-ENFORCED with an owner and a blocking dependency. It is never reported as a pass.

Usage:
    python tools/port_gate.py check        # verify this repository
    python tools/port_gate.py selftest     # prove the gate refuses bad states

Exit status: 0 = every decidable check passed, 1 = at least one failed,
2 = the gate could not run (missing configuration).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from datetime import date
from pathlib import Path

PROJECT_ROOT = Path(__file__).resolve().parent.parent

BASELINE_COUNT = 6
BLOCKS = [f"H{n}" for n in range(1, 11)]
STATUS_TOKENS = ("present", "not-implemented", "blocked")
SHELL_GATE_STATES = ("held", "absent", "refused")

LEDGER_REQUIRED = (
    "id",
    "timestamp",
    "block",
    "ticket",
    "artifact",
    "exit_test",
    "evidence",
    "status",
    "shell_gate_state",
)

GOVERNANCE_FILES = (
    "AGENTS.md",
    ".gitignore",
    "docs/SWF_CELL_PACKAGE_IMPLEMENTATION_PLAN_v3.md",
    "docs/PORT-BASELINE.md",
    "docs/PACKAGE-OWNERSHIP.md",
    "docs/SCOPE-ACCOUNTING.md",
    "docs/CELL-MODEL.md",
    "docs/CELL-SCHEMA.md",
    "docs/CELL-ADDON-DECISION.md",
    "docs/CELL-MEDIA-DECISION.md",
    "docs/CELL-PROGRAM-DECISION.md",
    "docs/CELL-TRANSPORT-DECISION.md",
    "docs/RULING-INDEX.md",
    "tickets/TEMPLATE.md",
    ".github/ISSUE_TEMPLATE/ticket.md",
    ".github/pull_request_template.md",
    ".github/workflows/port-gate.yml",
    "ledger/ledger.jsonl",
    "config/output-roots.json",
    "config/format-allowlist.json",
    "config/plan-errata.json",
    "config/cell-schema.json",
    "config/cell-program.json",
    "config/cell-media.json",
    "config/cell-stream.json",
    "config/cell-addon.json",
    "config/ruling-index.json",
    "config/legacy-formats.json",
    "tools/pre-commit",
)

# Invariants the baseline patches require but this tool cannot decide from repository
# state. Reported on every run so an unenforced rule can never be mistaken for a pass.
GUARD_NOTE = "guard: not run"

NOT_ENFORCED = (
    {
        "check": "source_access_isolation",
        "patch": "PATCH-0003",
        "owner": "shell",
        "blockedBy": "filesystem/workspace AC isolation lives outside the repository",
        "note": "Git exclusion is checked; exclusion of inputs/ and shell-private/ from "
        "agent mounts and process permissions is not verifiable here.",
    },
    {
        "check": "alternate_surface_or_runtime",
        "patch": "PATCH-0005",
        "owner": "implementation agent (H9)",
        "blockedBy": "no client crate",
        "note": "Single surface identity is a code invariant; no code tree exists yet.",
    },
    {
        "check": "branch_and_pr_review",
        "patch": "PATCH-0001, PATCH-0002",
        "owner": "repository owner",
        "blockedBy": "no configured remote or review record",
        "note": "Commit-to-ticket-to-ledger references are checked; human review is not.",
    },
    {
        "check": "client_witness",
        "patch": "PATCH-0005",
        "owner": "shell/test harness",
        "blockedBy": "no client, no shell-declared tests",
        "note": "No repository-local test can witness a mounted client surface.",
    },
    {
        "check": "client_run_h9",
        "patch": "PATCH-0005",
        "owner": "user",
        "blockedBy": "manual window run",
        "note": "A human runs the client and reports what appears; H9 stays unclaimed until then.",
    },
)


# --------------------------------------------------------------------------- helpers


class GateError(RuntimeError):
    """The gate itself cannot run; this is not a repository verdict."""


def read_text(path: Path) -> str:
    return path.read_text(encoding="utf-8", errors="replace")


def git(root: Path, *args: str) -> subprocess.CompletedProcess:
    proc = subprocess.run(
        ["git", *args],
        cwd=str(root),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if proc.returncode != 0:
        raise GateError(f"git {' '.join(args)} failed in {root}: {proc.stderr.strip()}")
    return proc


def is_repo(root: Path) -> bool:
    return (root / ".git").exists()


def ticket_exists(root: Path, ticket_id: str) -> bool:
    return any((root / "tickets").glob(f"{ticket_id}-*.md")) or (
        root / "tickets" / f"{ticket_id}.md"
    ).is_file()


def ledger_ids(root: Path) -> set[str]:
    path = root / "ledger" / "ledger.jsonl"
    ids: set[str] = set()
    if not path.is_file():
        return ids
    for line in read_text(path).splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            record = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(record, dict) and isinstance(record.get("id"), str):
            ids.add(record["id"])
    return ids


def remove_tree(path: Path) -> None:
    """Remove a directory tree, clearing the read-only flag Git sets on objects (Windows)."""
    if not path.exists():
        return

    def retry(function, target, _exc) -> None:
        try:
            os.chmod(target, 0o700)
            function(target)
        except OSError:
            pass

    if sys.version_info >= (3, 12):
        shutil.rmtree(path, onexc=retry)
    else:  # pragma: no cover - older interpreters
        shutil.rmtree(path, onerror=lambda f, t, e: retry(f, t, e))


def section_after(text: str, heading_pattern: str) -> str | None:
    match = re.search(heading_pattern, text, re.M)
    if not match:
        return None
    rest = text[match.end() :]
    following = re.search(r"^### H\d+\b", rest, re.M)
    return rest[: following.start()] if following else rest


# --------------------------------------------------------------------------- checks


def check_baselines_present(root: Path) -> list[str]:
    """PATCH-0001..0006 exist, with the rule and its mechanical evidence."""
    problems: list[str] = []
    directory = root / "patches" / "baselines"
    if not directory.is_dir():
        return ["patches/baselines/ is missing"]
    names = sorted(p.name for p in directory.glob("PATCH-*.md"))
    for number in range(1, BASELINE_COUNT + 1):
        prefix = f"PATCH-{number:04d}"
        matches = [n for n in names if n.startswith(prefix)]
        if not matches:
            problems.append(f"missing baseline patch {prefix}-*.md")
        for name in matches:
            text = read_text(directory / name)
            for section in ("## Required rule", "## Mechanical evidence"):
                if section not in text:
                    problems.append(f"{name}: missing section {section!r}")
    if len(names) != BASELINE_COUNT:
        problems.append(
            f"expected {BASELINE_COUNT} baseline patches, found {len(names)}: "
            + ", ".join(names)
        )
    return problems


def check_governance_files(root: Path) -> list[str]:
    """Templates, ledger, baseline record and policy files are usable."""
    return [f"missing {rel}" for rel in GOVERNANCE_FILES if not (root / rel).is_file()]


def check_source_exclusion(root: Path) -> list[str]:
    """No movie is tracked, and the ignore rules that keep one out are present."""
    problems: list[str] = []
    ignore_file = root / ".gitignore"
    if not ignore_file.is_file():
        return [".gitignore is missing"]
    ignore_text = read_text(ignore_file)
    for rule in ("*.swf", "*.sfw", "inputs/", "shell-private/", "captures/"):
        if rule not in ignore_text:
            problems.append(f".gitignore is missing exclusion rule {rule!r}")
    if not is_repo(root):
        problems.append("not a git repository: tracked-file check cannot run")
        return problems
    for path in git(root, "ls-files", "-z").stdout.split("\0"):
        if path.lower().endswith((".swf", ".sfw")):
            problems.append(f"source movie is tracked in the index: {path}")
    return problems


def check_output_roots(root: Path) -> list[str]:
    """Every declared output destination resolves inside the project root."""
    problems: list[str] = []
    config_path = root / "config" / "output-roots.json"
    if not config_path.is_file():
        return ["config/output-roots.json is missing"]
    try:
        config = json.loads(read_text(config_path))
    except json.JSONDecodeError as exc:
        return [f"config/output-roots.json is not valid JSON: {exc}"]

    entries = config.get("outputRoots")
    if not isinstance(entries, list) or not entries:
        return ["config/output-roots.json declares no outputRoots"]

    root_real = os.path.realpath(root)
    ignore_file = root / ".gitignore"
    ignore_text = read_text(ignore_file) if ignore_file.is_file() else ""
    declared_classes: set[str] = set()

    for entry in entries:
        if not isinstance(entry, dict):
            problems.append("outputRoots entry is not an object")
            continue
        path = entry.get("path")
        klass = entry.get("class")
        access = entry.get("agentAccess")
        if not isinstance(path, str) or not path:
            problems.append("outputRoots entry is missing a path")
            continue
        if not klass or not access:
            problems.append(f"{path}: missing class or agentAccess annotation")
        else:
            declared_classes.add(klass)
        if os.path.isabs(path) or re.match(r"^[A-Za-z]:", path):
            problems.append(f"{path}: absolute output path refused")
            continue
        resolved = os.path.realpath(os.path.join(root, path))
        try:
            common = os.path.commonpath([root_real, resolved])
        except ValueError:
            problems.append(f"{path}: output path escapes the project root")
            continue
        if os.path.normcase(common) != os.path.normcase(root_real):
            problems.append(f"{path}: output path escapes the project root")
            continue
        if entry.get("gitIgnored"):
            segment = path.split("/")[0] + "/"
            if segment not in ignore_text:
                problems.append(f"{path}: declared gitIgnored but {segment!r} is not in .gitignore")

    if "shell-input" not in declared_classes:
        problems.append("no shell-input output root is declared for the supplied input")
    if "shell-private" not in declared_classes:
        problems.append("no shell-private output root is declared")
    return problems


def check_ledger_valid(root: Path) -> list[str]:
    """Ledger entries are complete, unique, ticket-linked, and agent-safe."""
    problems: list[str] = []
    path = root / "ledger" / "ledger.jsonl"
    if not path.is_file():
        return ["ledger/ledger.jsonl is missing"]
    seen: set[str] = set()
    for lineno, line in enumerate(read_text(path).splitlines(), start=1):
        line = line.strip()
        if not line:
            continue
        try:
            record = json.loads(line)
        except json.JSONDecodeError as exc:
            problems.append(f"ledger line {lineno}: invalid JSON ({exc})")
            continue
        if not isinstance(record, dict):
            problems.append(f"ledger line {lineno}: not an object")
            continue
        missing = [key for key in LEDGER_REQUIRED if key not in record]
        if missing:
            problems.append(f"ledger line {lineno}: missing {', '.join(missing)}")
        entry_id = record.get("id")
        if not isinstance(entry_id, str) or not re.fullmatch(r"LEDGER-\d{4}", entry_id):
            problems.append(f"ledger line {lineno}: id is not LEDGER-NNNN")
        elif entry_id in seen:
            problems.append(f"ledger line {lineno}: duplicate id {entry_id}")
        else:
            seen.add(entry_id)
        status = record.get("status")
        if status is not None and status not in STATUS_TOKENS:
            problems.append(
                f"ledger line {lineno}: status {status!r} is not one of {STATUS_TOKENS}"
            )
        gate_state = record.get("shell_gate_state")
        if isinstance(gate_state, str) and gate_state in SHELL_GATE_STATES:
            problems.append(
                f"ledger line {lineno}: an agent may not assign the shell gate state "
                f"{gate_state!r}"
            )
        ticket = record.get("ticket")
        if isinstance(ticket, str) and re.fullmatch(r"TICKET-\d{4}", ticket):
            if not ticket_exists(root, ticket):
                problems.append(f"ledger line {lineno}: unknown ticket {ticket}")
        block = record.get("block")
        if isinstance(block, str) and block not in BLOCKS:
            problems.append(f"ledger line {lineno}: block {block!r} is not H1..H10")
    if not seen:
        problems.append("ledger has no entries")
    return problems


def check_commit_refs(root: Path) -> list[str]:
    """Every commit resolves to an existing ticket and an existing ledger entry."""
    if not is_repo(root):
        return ["not a git repository: commit reference check cannot run"]
    problems: list[str] = []
    known_ledger = ledger_ids(root)
    log = git(root, "log", "--format=%H%x1f%s").stdout
    commits = [line for line in log.splitlines() if line.strip()]
    if not commits:
        return ["repository has no commits: the baseline commit is missing"]
    for line in commits:
        sha, _, subject = line.partition("\x1f")
        short = sha[:8]
        ticket = re.search(r"TICKET-\d{4}", subject)
        ledger = re.search(r"LEDGER-\d{4}", subject)
        if not ticket:
            problems.append(f"{short}: subject has no TICKET-NNNN reference")
        elif not ticket_exists(root, ticket.group(0)):
            problems.append(f"{short}: references unknown ticket {ticket.group(0)}")
        if not ledger:
            problems.append(f"{short}: subject has no LEDGER-NNNN reference")
        elif ledger.group(0) not in known_ledger:
            problems.append(f"{short}: references unknown ledger entry {ledger.group(0)}")
    return problems


def check_baseline_blocks(root: Path) -> list[str]:
    """Every H1..H10 block names its artifact, exit test, and refused work."""
    path = root / "docs" / "PORT-BASELINE.md"
    if not path.is_file():
        return ["docs/PORT-BASELINE.md is missing"]
    text = read_text(path)
    problems: list[str] = []
    for block in BLOCKS:
        body = section_after(text, rf"^### {block}\b.*$")
        if body is None:
            problems.append(f"{block}: missing from PORT-BASELINE.md")
            continue
        for field in ("Artifact:", "Exit test:", "Refuses:"):
            if field not in body:
                problems.append(f"{block}: missing {field}")
    return problems


def check_scope_accounting(root: Path) -> list[str]:
    """The scope accounting covers every block and no gate state is agent-assigned."""
    path = root / "docs" / "SCOPE-ACCOUNTING.md"
    if not path.is_file():
        return ["docs/SCOPE-ACCOUNTING.md is missing"]
    text = read_text(path)
    problems: list[str] = []
    rows = dict(
        re.findall(
            r"^\|\s*(H\d{1,2})\s*\|\s*(present|not-implemented|blocked)\s*\|",
            text,
            re.M,
        )
    )
    for block in BLOCKS:
        if block not in rows:
            problems.append(f"{block}: no status row in SCOPE-ACCOUNTING.md")
    if "shell gate state: unassigned" not in text.lower():
        problems.append("SCOPE-ACCOUNTING.md must record that shell gate states are unassigned")
    return problems


def check_format_magics(root: Path) -> list[str]:
    """Guard: only the authoritative package magic appears in code."""
    config_path = root / "config" / "format-allowlist.json"
    if not config_path.is_file():
        return ["config/format-allowlist.json is missing"]
    try:
        config = json.loads(read_text(config_path))
    except json.JSONDecodeError as exc:
        return [f"config/format-allowlist.json is not valid JSON: {exc}"]

    allowed = set(config.get("allowedPackageMagics", []))
    forbidden = [str(token) for token in config.get("forbiddenIdentifiers", [])]
    pattern = re.compile(str(config.get("magicPattern", r"[A-Z0-9]{2,10}PKG[0-9]{3}")))
    directories = [
        root / str(name) for name in config.get("scannedDirectories", []) if str(name)
    ]
    extensions = set(config.get("scannedExtensions", []))

    problems: list[str] = []
    scanned = 0
    for directory in directories:
        if not directory.is_dir():
            continue
        for file in directory.rglob("*"):
            if not file.is_file() or file.suffix not in extensions:
                continue
            scanned += 1
            text = read_text(file)
            rel = str(file.relative_to(root)).replace(os.sep, "/")
            for magic in pattern.findall(text):
                if magic not in allowed:
                    problems.append(f"{rel}: unowned package magic {magic!r} (second format)")
            for token in forbidden:
                if token in text:
                    problems.append(f"{rel}: forbidden alternate format identifier {token!r}")

    global GUARD_NOTE
    if scanned == 0:
        GUARD_NOTE = (
            "guard: no code tree present, 0 files scanned "
            "(NOT evidence of enforcement over code)"
        )
    else:
        GUARD_NOTE = f"guard: {scanned} code files scanned"
    return problems




ERRATUM_HEADING = re.compile(r"^> \*\*ERRATUM (E-\d+)\b", re.M)


def split_errata(text: str) -> tuple[dict[str, str], str]:
    """Return each erratum blockquote and the document with those blocks removed."""
    blocks: dict[str, str] = {}
    spans: list[tuple[int, int]] = []
    matches = list(ERRATUM_HEADING.finditer(text))
    for index, match in enumerate(matches):
        start = match.start()
        stop = matches[index + 1].start() if index + 1 < len(matches) else len(text)
        kept: list[str] = []
        consumed = 0
        for line in text[start:stop].splitlines(keepends=True):
            if not line.startswith(">"):
                break
            kept.append(line)
            consumed += len(line)
        blocks[match.group(1)] = "".join(kept)
        spans.append((start, start + consumed))
    without = text
    for start, stop in reversed(spans):
        without = without[:start] + without[stop:]
    return blocks, without


def check_plan_errata(root: Path) -> list[str]:
    """Each erratum keeps its block, its quote, its citations, and the original it supersedes."""
    manifest_path = root / "config" / "plan-errata.json"
    plan_path = root / "docs" / "SWF_CELL_PACKAGE_IMPLEMENTATION_PLAN_v3.md"
    if not manifest_path.is_file():
        return ["config/plan-errata.json is missing"]
    if not plan_path.is_file():
        return ["the plan document is missing"]
    try:
        manifest = json.loads(read_text(manifest_path))
    except json.JSONDecodeError as exc:
        return [f"config/plan-errata.json is not valid JSON: {exc}"]
    errata = manifest.get("errata")
    if not isinstance(errata, list) or not errata:
        return ["config/plan-errata.json declares no errata"]

    text = read_text(plan_path)
    blocks, without = split_errata(text)
    head = text[:4000]
    problems: list[str] = []
    for entry in errata:
        if not isinstance(entry, dict):
            problems.append("an errata entry is not an object")
            continue
        erratum = entry.get("id")
        if not isinstance(erratum, str):
            problems.append("an errata entry has no id")
            continue
        block = blocks.get(erratum)
        if block is None:
            problems.append(f"{erratum}: no '> **ERRATUM {erratum}' block in the plan")
            continue
        for label in ("**Superseded", "**Measured:**", "**Status:**"):
            if label not in block:
                problems.append(f"{erratum}: the block is missing its {label!r} part")
        for citation in entry.get("citations", []):
            if citation not in block:
                problems.append(f"{erratum}: no longer cites {citation!r}")
        for phrase in entry.get("superseded", []):
            if phrase not in block:
                problems.append(f"{erratum}: no longer quotes {phrase!r}")
            if phrase not in without:
                problems.append(
                    f"{erratum}: the original wording was removed from the plan; it must "
                    f"stay visible beside the correction ({phrase!r})"
                )
        if erratum not in head:
            problems.append(f"{erratum}: not listed in the errata index at the top of the plan")
    return problems


def sections_by_heading(text: str, pattern: str) -> dict[str, str]:
    """Split a document into the bodies of headings whose first group names them."""
    heading = re.compile(pattern, re.M)
    matches = list(heading.finditer(text))
    sections: dict[str, str] = {}
    for index, match in enumerate(matches):
        start = match.start()
        stop = matches[index + 1].start() if index + 1 < len(matches) else len(text)
        sections[match.group(1)] = text[start:stop]
    return sections


def check_cell_schema(root: Path) -> list[str]:
    """Invariants stay in the model, every schema question keeps its four parts, and no wire token."""
    manifest_path = root / "config" / "cell-schema.json"
    if not manifest_path.is_file():
        return ["config/cell-schema.json is missing"]
    try:
        manifest = json.loads(read_text(manifest_path))
    except json.JSONDecodeError as exc:
        return [f"config/cell-schema.json is not valid JSON: {exc}"]

    model_path = root / str(manifest.get("model", "docs/CELL-MODEL.md"))
    schema_path = root / str(manifest.get("schema", "docs/CELL-SCHEMA.md"))
    problems: list[str] = []
    for path in (model_path, schema_path):
        if not path.is_file():
            problems.append(f"{path.relative_to(root)} is missing")
    if problems:
        return problems

    model = read_text(model_path)
    schema = read_text(schema_path)

    for invariant in manifest.get("invariants", []):
        identifier = invariant.get("id")
        expected = invariant.get("text", "")
        if not expected or expected not in model:
            problems.append(
                f"{identifier}: the model no longer states the invariant {expected!r}"
            )
        if identifier and identifier not in schema:
            problems.append(
                f"{identifier}: the schema proposal does not account for this invariant"
            )

    questions = sections_by_heading(schema, r"^#{2,3} (Q-\d+)\b.*$")
    for question in manifest.get("questions", []):
        section = questions.get(question)
        if section is None:
            problems.append(f"{question}: no '### {question}' section in the schema proposal")
            continue
        for label in manifest.get("questionLabels", []):
            if f"**{label}:**" not in section:
                problems.append(f"{question}: missing its {label!r} part")

    marker = manifest.get("proposalMarker")
    if marker and marker.lower() not in schema.lower():
        problems.append(f"the schema document never says it is a {marker!r}")

    tokens = [str(token) for token in manifest.get("forbiddenTokens", [])]
    if tokens:
        token_pattern = re.compile(
            "|".join(
                rf"\b{re.escape(token)}\b" if token.isalnum() else re.escape(token)
                for token in tokens
            )
        )
        for path, text in ((model_path, model), (schema_path, schema)):
            found = token_pattern.search(text)
            if found:
                problems.append(
                    f"{path.relative_to(root)}: port wire token {found.group(0)!r} is not the "
                    "port's to decide"
                )

    phrases = [str(phrase).lower() for phrase in manifest.get("rasterPhrases", [])]
    exemptions = [str(word).lower() for word in manifest.get("rasterExemptions", [])]
    for path, text in ((model_path, model), (schema_path, schema)):
        for number, line in enumerate(text.splitlines(), start=1):
            lowered = line.lower()
            if not any(phrase in lowered for phrase in phrases):
                continue
            if not any(word in lowered for word in exemptions):
                problems.append(
                    f"{path.relative_to(root)}:{number}: names the family-B raster without "
                    f"rejecting it (expected one of {exemptions})"
                )
    return problems


def check_cell_program(root: Path) -> list[str]:
    """The decision keeps its four parts, labels every budget, and claims no wire format."""
    manifest_path = root / "config" / "cell-program.json"
    if not manifest_path.is_file():
        return ["config/cell-program.json is missing"]
    try:
        manifest = json.loads(read_text(manifest_path))
    except json.JSONDecodeError as exc:
        return [f"config/cell-program.json is not valid JSON: {exc}"]

    document_path = root / str(manifest.get("document", "docs/CELL-PROGRAM-DECISION.md"))
    if not document_path.is_file():
        return [f"{document_path.relative_to(root)} is missing"]
    rel = document_path.relative_to(root)
    document = read_text(document_path)
    problems: list[str] = []

    sections = sections_by_heading(document, r"^#{2,3} (P-\d+)\b.*$")
    for question in manifest.get("questions", []):
        section = sections.get(question)
        if section is None:
            problems.append(f"{question}: no '## {question}' section in the decision document")
            continue
        for label in manifest.get("questionLabels", []):
            if f"**{label}:**" not in section:
                problems.append(f"{question}: missing its {label!r} part")

    marker = manifest.get("proposalMarker")
    if marker and marker.lower() not in document.lower():
        problems.append(f"the decision document never says it is a {marker!r}")

    tokens = [str(token) for token in manifest.get("forbiddenTokens", [])]
    if tokens:
        token_pattern = re.compile(
            "|".join(
                rf"\b{re.escape(token)}\b" if token.isalnum() else re.escape(token)
                for token in tokens
            )
        )
        found = token_pattern.search(document)
        if found:
            problems.append(f"{rel}: port wire token {found.group(0)!r} is not the port's to decide")

    budget_pattern = manifest.get("budgetPattern")
    budget_labels = [str(label).lower() for label in manifest.get("budgetLabels", [])]
    if budget_pattern and budget_labels:
        figures = re.compile(budget_pattern)
        for number, line in enumerate(document.splitlines(), start=1):
            if not figures.search(line):
                continue
            if not any(label in line.lower() for label in budget_labels):
                problems.append(
                    f"{rel}:{number}: a budget is stated without a label; every figure must be "
                    f"marked as one of {budget_labels}"
                )

    for phrase in manifest.get("forbiddenBudgetFrames", []):
        if str(phrase).lower() in document.lower():
            problems.append(
                f"{rel}: a budget is framed as {str(phrase)!r}; every figure here is a proposal "
                "about the class of limit, never a constraint of the imported program"
            )
    return problems


def check_cell_media(root: Path) -> list[str]:
    """The media decision keeps its four parts and proposes no wire format."""
    manifest_path = root / "config" / "cell-media.json"
    if not manifest_path.is_file():
        return ["config/cell-media.json is missing"]
    try:
        manifest = json.loads(read_text(manifest_path))
    except json.JSONDecodeError as exc:
        return [f"config/cell-media.json is not valid JSON: {exc}"]

    document_path = root / str(manifest.get("document", "docs/CELL-MEDIA-DECISION.md"))
    if not document_path.is_file():
        return [f"{document_path.relative_to(root)} is missing"]
    rel = document_path.relative_to(root)
    document = read_text(document_path)
    problems: list[str] = []

    sections = sections_by_heading(document, r"^#{2,3} (M-\d+)\b.*$")
    for question in manifest.get("questions", []):
        section = sections.get(question)
        if section is None:
            problems.append(f"{question}: no '## {question}' section in the decision document")
            continue
        for label in manifest.get("questionLabels", []):
            if f"**{label}:**" not in section:
                problems.append(f"{question}: missing its {label!r} part")

    marker = manifest.get("proposalMarker")
    if marker and marker.lower() not in document.lower():
        problems.append(f"the decision document never says it is a {marker!r}")

    tokens = [str(token) for token in manifest.get("forbiddenTokens", [])]
    if tokens:
        token_pattern = re.compile(
            "|".join(
                rf"\b{re.escape(token)}\b" if token.isalnum() else re.escape(token)
                for token in tokens
            )
        )
        found = token_pattern.search(document)
        if found:
            problems.append(f"{rel}: port wire token {found.group(0)!r} is not the port's to decide")
    return problems


def check_cell_stream(root: Path) -> list[str]:
    """The transport decision keeps its four parts and proposes no wire format."""
    manifest_path = root / "config" / "cell-stream.json"
    if not manifest_path.is_file():
        return ["config/cell-stream.json is missing"]
    try:
        manifest = json.loads(read_text(manifest_path))
    except json.JSONDecodeError as exc:
        return [f"config/cell-stream.json is not valid JSON: {exc}"]

    document_path = root / str(manifest.get("document", "docs/CELL-TRANSPORT-DECISION.md"))
    if not document_path.is_file():
        return [f"{document_path.relative_to(root)} is missing"]
    rel = document_path.relative_to(root)
    document = read_text(document_path)
    problems: list[str] = []

    sections = sections_by_heading(document, r"^#{2,3} (T-\d+)\b.*$")
    for question in manifest.get("questions", []):
        section = sections.get(question)
        if section is None:
            problems.append(f"{question}: no '## {question}' section in the decision document")
            continue
        for label in manifest.get("questionLabels", []):
            if f"**{label}:**" not in section:
                problems.append(f"{question}: missing its {label!r} part")

    marker = manifest.get("proposalMarker")
    if marker and marker.lower() not in document.lower():
        problems.append(f"the decision document never says it is a {marker!r}")

    tokens = [str(token) for token in manifest.get("forbiddenTokens", [])]
    if tokens:
        token_pattern = re.compile(
            "|".join(
                rf"\b{re.escape(token)}\b" if token.isalnum() else re.escape(token)
                for token in tokens
            )
        )
        found = token_pattern.search(document)
        if found:
            problems.append(f"{rel}: port wire token {found.group(0)!r} is not the port's to decide")
    return problems


def check_ruling_index(root: Path) -> list[str]:
    """The index covers every source question once, with that source's owner and disposition."""
    manifest_path = root / "config" / "ruling-index.json"
    if not manifest_path.is_file():
        return ["config/ruling-index.json is missing"]
    try:
        manifest = json.loads(read_text(manifest_path))
    except json.JSONDecodeError as exc:
        return [f"config/ruling-index.json is not valid JSON: {exc}"]

    index_path = root / str(manifest.get("index", "docs/RULING-INDEX.md"))
    if not index_path.is_file():
        return [f"{index_path.relative_to(root)} is missing"]
    rel = index_path.relative_to(root)
    index = read_text(index_path)
    problems: list[str] = []

    dispositions = manifest.get("dispositions", {})
    marker = str(manifest.get("tabledMarker", "none is derivable"))

    def normalise(value: str) -> str:
        return " ".join(value.split()).rstrip(".").strip().lower()

    expected: dict[str, tuple[str, str, str]] = {}
    for source in manifest.get("sources", []):
        source_path = root / str(source)
        if not source_path.is_file():
            problems.append(f"the index names a source that is missing: {source}")
            continue
        sections = sections_by_heading(read_text(source_path), r"^#{2,3} ([QPMT]-\d+)\b.*$")
        for question, section in sections.items():
            owner_match = re.search(r"^\*\*Owner:\*\*\s*(.+)$", section, re.M)
            owner = owner_match.group(1).strip() if owner_match else ""
            if not owner:
                problems.append(f"{question} in {source} has no owner line to index")
                continue
            kind = "tabled" if marker in section else "recommended"
            expected[question] = (owner, dispositions.get(kind, kind), str(source))

    rows: dict[str, tuple[str, str, str, int]] = {}
    for number, line in enumerate(index.splitlines(), start=1):
        stripped = line.strip()
        if not stripped.startswith("|"):
            continue
        cells = [cell.strip() for cell in stripped.strip("|").split("|")]
        if not cells or not re.fullmatch(r"[QPMT]-\d+", cells[0]):
            continue
        question = cells[0]
        if len(cells) < 5:
            problems.append(
                f"{rel}:{number}: {question} needs id, subject, disposition, owner and source"
            )
            continue
        if question in rows:
            problems.append(f"{rel}:{number}: {question} is indexed more than once")
            continue
        rows[question] = (cells[2], cells[3], cells[4], number)

    for question in sorted(expected):
        source_owner, source_disposition, source_file = expected[question]
        if question not in rows:
            problems.append(f"{question}: a source carries this question and the index omits it")
            continue
        disposition, owner, listed_source, number = rows[question]
        if normalise(source_owner) not in normalise(owner):
            problems.append(
                f"{rel}:{number}: {question} owner {owner!r} does not match the source's "
                f"{source_owner!r}"
            )
        if disposition not in dispositions.values():
            problems.append(
                f"{rel}:{number}: {question} is shown as {disposition!r}; a question may only be "
                f"presented as one of {sorted(dispositions.values())}"
            )
        elif disposition != source_disposition:
            problems.append(
                f"{rel}:{number}: {question} disposition {disposition!r} contradicts the source's "
                f"{source_disposition!r}"
            )
        if listed_source != source_file:
            problems.append(
                f"{rel}:{number}: {question} cites {listed_source!r}, but the source is "
                f"{source_file!r}"
            )

    for question in sorted(set(rows) - set(expected)):
        problems.append(f"{question}: the index carries a question no source carries")

    tokens = [str(token) for token in manifest.get("forbiddenTokens", [])]
    if tokens:
        token_pattern = re.compile(
            "|".join(
                rf"\b{re.escape(token)}\b" if token.isalnum() else re.escape(token)
                for token in tokens
            )
        )
        found = token_pattern.search(index)
        if found:
            problems.append(f"{rel}: port wire token {found.group(0)!r} is not the port's to decide")
    return problems


RECORD_PATH = "artifacts/redacted-test-results/port-gate-selftest.json"


def normalise_problem(problem: str) -> str:
    """Replace throwaway fixture hashes and identities so a rerun records the same words."""
    problem = re.sub(r"sha256:[0-9a-f]{64}", "<fixture-identity>", problem)
    return re.sub(r"\b[0-9a-f]{7,64}\b", "<fixture-commit>", problem)


def fixture_identity(root: Path) -> str:
    """Digest of the inputs a selftest run exercises: stable, and blind to nothing."""
    import hashlib

    digest = hashlib.sha256()
    files: list[Path] = []
    for rel in FIXTURE_PATHS:
        target = root / rel
        if target.is_dir():
            files.extend(path for path in target.rglob("*") if path.is_file())
        elif target.is_file():
            files.append(target)
    for path in sorted(files, key=lambda item: item.relative_to(root).as_posix()):
        relative = path.relative_to(root).as_posix()
        if relative.startswith("artifacts/"):
            continue
        if "__pycache__" in relative or relative.endswith(".pyc"):
            continue
        digest.update(relative.encode("utf-8"))
        digest.update(b"\0")
        digest.update(path.read_bytes())
        digest.update(b"\0")
    return "sha256:" + digest.hexdigest()


def build_record(results: list[dict], identity: str) -> dict:
    """The evidence, as a pure function of the results and the tree they describe."""
    return {
        "tool": "tools/port_gate.py selftest",
        "fixture": {"identity": identity, "inputs": len(FIXTURE_PATHS)},
        "python": sys.version.split()[0],
        "scenarios": len(results),
        "passed": sum(1 for item in results if item["pass"]),
        "results": results,
        "exit_status": 0 if all(item["pass"] for item in results) else 1,
    }


def serialise_record(record: dict) -> str:
    return json.dumps(record, indent=2) + "\n"


def check_selftest_record(root: Path) -> list[str]:
    """The recorded evidence describes this tree and is reproducible from its own results."""
    out = root / RECORD_PATH
    if not out.is_file():
        return [f"{RECORD_PATH} is missing; run python tools/port_gate.py selftest"]
    text = read_text(out)
    try:
        record = json.loads(text)
    except json.JSONDecodeError as exc:
        return [f"{RECORD_PATH} is not valid JSON: {exc}"]

    identity = fixture_identity(root)
    recorded = (record.get("fixture") or {}).get("identity")
    if recorded != identity:
        return [
            f"{RECORD_PATH}: the record describes fixture {recorded!r}, but this tree is "
            f"{identity!r}; re-run selftest so the evidence matches what it certifies"
        ]

    results = record.get("results")
    if not isinstance(results, list):
        return [f"{RECORD_PATH}: the scenario results are missing"]
    if serialise_record(build_record(results, identity)) != text:
        return [
            f"{RECORD_PATH}: the record cannot be rebuilt from its own results, so it carries "
            "something a second run would change; the only permitted inputs are the results and "
            "the fixture identity"
        ]
    return []


LEDGER_PATH = "ledger/ledger.jsonl"


def run_git(root: Path, *args: str) -> tuple[bool, str]:
    """Run git without raising: a check must report, not crash, on bad history."""
    completed = subprocess.run(
        ["git", "-C", str(root), *args], capture_output=True, text=True
    )
    return completed.returncode == 0, completed.stdout


def check_ledger_binding(root: Path) -> list[str]:
    """Each ledger entry resolves to the one commit that carries its unit."""
    ledger_path = root / LEDGER_PATH
    if not ledger_path.is_file():
        return [f"{LEDGER_PATH} is missing"]

    entries: list[dict] = []
    for number, line in enumerate(read_text(ledger_path).splitlines(), start=1):
        if not line.strip():
            continue
        try:
            record = json.loads(line)
        except json.JSONDecodeError:
            return [f"{LEDGER_PATH}:{number}: not valid JSON, so no commit can carry it"]
        if isinstance(record, dict):
            entries.append(record)
    if not entries:
        return [f"{LEDGER_PATH}: no entries to bind"]

    ok, _ = run_git(root, "rev-parse", "--git-dir")
    if not ok:
        return ["git history is unavailable, so no entry can be bound to a commit"]

    ok, ledger_log = run_git(
        root, "log", "--reverse", "--format=commit %H", "-p", "--unified=0", "--", LEDGER_PATH
    )
    if not ok:
        return [f"git history for {LEDGER_PATH} could not be read"]

    introduced: dict[str, list[str]] = {}
    current: str | None = None
    for line in ledger_log.splitlines():
        if line.startswith("commit "):
            current = line.split()[1]
            continue
        if current is None or not line.startswith("+") or line.startswith("+++"):
            continue
        try:
            added = json.loads(line[1:])
        except json.JSONDecodeError:
            continue
        identifier = added.get("id") if isinstance(added, dict) else None
        if isinstance(identifier, str):
            introduced.setdefault(identifier, []).append(current)

    ticket_trees: dict[str, set[str]] = {}

    def ledger_number(identifier: str) -> int:
        match = re.search(r"(\d+)$", identifier)
        return int(match.group(1)) if match else -1

    bound = [identifier for identifier in introduced if identifier in {str(e.get("id")) for e in entries}]
    bound_max = max((ledger_number(identifier) for identifier in bound), default=-1)

    problems: list[str] = []
    for entry in entries:
        identifier = str(entry.get("id", ""))
        ticket = str(entry.get("ticket", ""))
        carriers = introduced.get(identifier, [])

        if not carriers:
            if ledger_number(identifier) > bound_max:
                continue  # the newest entry: the commit that adds it closes the binding
            problems.append(
                f"{identifier}: no commit in history introduces this entry, so nothing carries it"
            )
            continue
        if len(carriers) > 1:
            problems.append(
                f"{identifier}: introduced by {len(carriers)} commits; the binding must be unique"
            )
            continue

        carrier = carriers[0]
        if ticket:
            if carrier not in ticket_trees:
                ok, listing = run_git(root, "ls-tree", "-r", "--name-only", carrier, "tickets/")
                ticket_trees[carrier] = set(listing.splitlines()) if ok else set()
            if not any(
                path.startswith(f"tickets/{ticket}-") for path in ticket_trees[carrier]
            ):
                problems.append(
                    f"{identifier}: the commit that introduces it does not contain a {ticket} "
                    "ticket, so it does not carry this unit"
                )

        claimed = entry.get("unit_commit")
        if isinstance(claimed, str) and claimed:
            ok, _ = run_git(root, "cat-file", "-e", f"{claimed}^{{commit}}")
            if not ok:
                problems.append(f"{identifier}: names a commit that does not exist")
                continue
            ok, _ = run_git(root, "merge-base", "--is-ancestor", claimed, "HEAD")
            if not ok:
                problems.append(
                    f"{identifier}: names a commit that is not an ancestor of HEAD"
                )
                continue
            if claimed != carrier:
                problems.append(
                    f"{identifier}: names a commit that does not carry it; history puts this "
                    "entry in a different commit"
                )
    return problems


def mcp_patch_text(root: Path) -> str:
    """PATCH-0006 is the authority for what the MCP surface may expose."""
    for path in sorted((root / "patches" / "baselines").glob("PATCH-0006-*.md")):
        return read_text(path)
    return ""


def mcp_permitted_operations(root: Path) -> set[str]:
    return set(re.findall(r"`([a-z_]+(?:\.[a-z_]+)+)`", mcp_patch_text(root)))


def mcp_prohibited_terms(root: Path) -> list[str]:
    """The prohibited families, read from the patch's own sentence."""
    text = mcp_patch_text(root)
    match = re.search(r"Nothing else\.(.*?)The CUA Axis driver", text, re.S)
    if not match:
        return []
    terms: list[str] = []
    families = match.group(1).split("No generic tool")[0]
    for chunk in re.split(r",|\bor\b", families):
        term = re.sub(r"^no\s+", "", chunk.strip().strip("."), flags=re.I)
        term = " ".join(term.split()).lower()
        if not term or len(term) > 24 or len(term.split()) > 3:
            continue
        terms.append(term)
    return terms


def mcp_schema_paths(root: Path) -> list[Path]:
    found: list[Path] = []
    for base in ("mcp", "src/mcp"):
        directory = root / base
        if directory.is_dir():
            found.extend(path for path in sorted(directory.rglob("*")) if path.is_file())
    return found


def check_mcp_surface(root: Path) -> list[str]:
    """An MCP schema may expose only PATCH-0006's permitted operations."""
    if not mcp_patch_text(root):
        return [
            "patches/baselines/PATCH-0006-*.md is missing, so the permitted surface cannot be "
            "derived"
        ]
    permitted = mcp_permitted_operations(root)
    banned = mcp_prohibited_terms(root)
    problems: list[str] = []
    for path in mcp_schema_paths(root):
        rel = path.relative_to(root).as_posix()
        lowered = read_text(path).lower()
        for operation in sorted(set(re.findall(r"\b[a-z_]+(?:\.[a-z_]+)+\b", lowered))):
            if operation in permitted:
                continue
            problems.append(
                f"{rel}: exposes {operation!r}, which PATCH-0006 does not permit "
                f"(permitted: {', '.join(sorted(permitted))})"
            )
        for term in banned:
            if " " in term and term in lowered:
                problems.append(f"{rel}: mentions {term!r}, a family PATCH-0006 prohibits")
            elif " " not in term and re.search(rf'["\']?{re.escape(term)}["\']?\s*:', lowered):
                problems.append(
                    f"{rel}: declares a {term!r} entry, a family PATCH-0006 prohibits"
                )
    return problems


def family_a_ownership(root: Path) -> list[tuple[str, str]]:
    """The port's own layer table: layer and the single owner the record names."""
    path = root / "docs" / "PACKAGE-OWNERSHIP.md"
    if not path.is_file():
        return []
    text = read_text(path)
    section = re.search(r"^## 2\..*?(?=^## 3\.)", text, re.S | re.M)
    if not section:
        return []
    lines = section.group(0).splitlines()
    start = next(
        (
            index + 1
            for index, line in enumerate(lines)
            if line.strip().lower().startswith("| layer | owner")
        ),
        None,
    )
    if start is None:
        return []
    rows: list[tuple[str, str]] = []
    for line in lines[start:]:
        stripped = line.strip()
        if not stripped.startswith("|"):
            if rows:
                break
            continue
        cells = [cell.strip() for cell in stripped.strip("|").split("|")]
        if len(cells) < 2:
            continue
        layer = cells[0]
        if not layer or set(layer) <= {"-", ":", " "}:
            continue
        owner_match = re.match(r"`([^`]+)`", cells[1])
        owner = owner_match.group(1) if owner_match else cells[1]
        rows.append((layer, owner))
    return rows


def package_reader_code_files(root: Path) -> list[str]:
    """Tracked code that references the frame magic, so a second parser can be located."""
    ok, listing = run_git(root, "ls-files")
    if not ok:
        return []
    found: list[str] = []
    for path in listing.splitlines():
        if not (path.startswith("src/") or path.startswith("crates/")):
            continue
        try:
            text = read_text(root / path)
        except (OSError, UnicodeDecodeError):
            continue
        if "V4PKG001" in text:
            found.append(path)
    return found


def check_duplicate_reader(root: Path) -> list[str]:
    """One owner per layer, one reader, and no frame parser outside the named crate."""
    rows = family_a_ownership(root)
    if not rows:
        return [
            "docs/PACKAGE-OWNERSHIP.md names no family-A layer owner, so singularity of the reader "
            "cannot be checked"
        ]

    problems: list[str] = []
    seen: dict[str, str] = {}
    for layer, owner in rows:
        key = " ".join(layer.lower().split())
        if key in seen:
            problems.append(
                f"layer {layer!r} is owned twice ({seen[key]!r} and {owner!r}); one layer has one "
                "owner"
            )
        else:
            seen[key] = owner

    reader_layers = [
        (layer, owner)
        for layer, owner in rows
        if any(word in layer.lower() for word in ("frame", "row", "payload", "declaration"))
    ]
    owners = sorted({owner for _layer, owner in reader_layers})
    if len(owners) > 1:
        problems.append(
            f"the package reader is owned by {len(owners)} crates ({', '.join(owners)}); a second "
            "owner is a second reader"
        )

    authoritative = next(
        (owner for layer, owner in rows if "frame" in layer.lower()), ""
    )
    if not authoritative:
        problems.append("no layer owns the package frame, so the reader is unnamed")

    for path in package_reader_code_files(root):
        if authoritative and not path.startswith(f"crates/{authoritative}/") and not path.startswith(
            f"{authoritative}/"
        ):
            problems.append(
                f"{path}: parses the package frame outside the {authoritative} reader named in "
                "the ownership record"
            )
    return problems


def check_addon_parity(root: Path) -> list[str]:
    """The addon statement stays verbatim, its commitments stay stated, and no parity is claimed."""
    manifest_path = root / "config" / "cell-addon.json"
    if not manifest_path.is_file():
        return ["config/cell-addon.json is missing"]
    try:
        manifest = json.loads(read_text(manifest_path))
    except json.JSONDecodeError as exc:
        return [f"config/cell-addon.json is not valid JSON: {exc}"]

    document_path = root / str(manifest.get("document", "docs/CELL-ADDON-DECISION.md"))
    if not document_path.is_file():
        return [f"{document_path.relative_to(root)} is missing"]
    document = read_text(document_path)
    rel = document_path.relative_to(root)
    problems: list[str] = []

    statement = manifest.get("statement")
    if not isinstance(statement, str) or not statement:
        problems.append("config/cell-addon.json records no statement to check")
    elif statement not in document:
        problems.append(
            f"{rel}: the owner's statement is no longer recorded verbatim in the addon decision"
        )

    sections = sections_by_heading(document, r"^#{2,3} (A-\d+)\b.*$")
    for question in manifest.get("questions", []):
        section = sections.get(question)
        if section is None:
            problems.append(f"{question}: no '## {question}' section in the addon decision")
            continue
        for label in manifest.get("questionLabels", []):
            if f"**{label}:**" not in section:
                problems.append(f"{question}: missing its {label!r} part")

    for commitment in manifest.get("commitments", []):
        identifier = commitment.get("id") if isinstance(commitment, dict) else None
        text = commitment.get("text") if isinstance(commitment, dict) else None
        if not isinstance(text, str) or text not in document:
            problems.append(f"{identifier}: the decision no longer records {text!r}")

    marker = manifest.get("proposalMarker")
    if marker and str(marker).lower() not in document.lower():
        problems.append(f"the addon decision never says it is a {marker!r}")

    for source in manifest.get("sources", []):
        identifier = source.get("id") if isinstance(source, dict) else None
        claim = source.get("claim") if isinstance(source, dict) else None
        cites = source.get("cites") if isinstance(source, dict) else None
        if not isinstance(claim, str) or claim not in document:
            problems.append(
                f"{identifier}: the decision no longer records what {cites!r} shows"
            )

    lowered = document.lower()
    for claim in manifest.get("forbiddenClaims", []):
        if str(claim).lower() in lowered:
            problems.append(
                f"{rel}: claims {str(claim)!r}; the shell and its parity are not witnessed here"
            )
    return problems



LEGACY_ID = re.compile(r"(?<![A-Za-z0-9_.-])([a-z][a-z0-9_.-]*)/([0-9]{1,4})(?![0-9A-Za-z_])")
LEGACY_SUFFIXES = (".rs", ".py", ".mjs", ".js", ".ts", ".json")
LEGACY_SKIP = {".git", "target", "generated", "inputs", "shell-private", "captures",
              "node_modules", "artifacts", "logs", "reports"}


def legacy_code_files(root: Path):
    for path in sorted(root.rglob("*")):
        if not path.is_file() or path.suffix not in LEGACY_SUFFIXES:
            continue
        parts = set(path.relative_to(root).parts)
        if parts & LEGACY_SKIP:
            continue
        yield path


def check_legacy_formats(root: Path) -> list[str]:
    """Numeric format ids are registered legacy ids; an unregistered one is refused."""
    manifest_path = root / "config" / "legacy-formats.json"
    if not manifest_path.is_file():
        return ["config/legacy-formats.json is missing"]
    try:
        manifest = json.loads(read_text(manifest_path))
    except json.JSONDecodeError as exc:
        return [f"config/legacy-formats.json is not valid JSON: {exc}"]

    rows = manifest.get("ids")
    if not isinstance(rows, list) or not rows:
        return ["config/legacy-formats.json registers no legacy ids"]

    problems: list[str] = []
    registered: set[str] = set()
    for row in rows:
        ident = row.get("id") if isinstance(row, dict) else None
        if not isinstance(ident, str) or not ident:
            problems.append("a registry row has no id")
            continue
        registered.add(ident)
        derived = row.get("derived")
        upstream = row.get("upstream")
        if derived is not True:
            problems.append(
                f"legacy-unprovenanced: `{ident}` is registered without derived: true"
            )
        elif upstream:
            problems.append(
                f"legacy-unprovenanced: `{ident}` is derived and names an upstream key it "
                "cannot have observed"
            )

    probe = root / "config" / "legacy-formats.json"
    self_file = root / "tools" / "port_gate.py"
    seen: set[tuple[str, str]] = set()
    for path in legacy_code_files(root):
        if path in (probe, self_file):
            continue
        body = read_text(path)
        rel = str(path.relative_to(root))
        for match in LEGACY_ID.finditer(body):
            ident = f"{match.group(1)}/{match.group(2)}"
            if ident in registered or (ident, rel) in seen:
                continue
            seen.add((ident, rel))
            problems.append(f"legacy-unregistered: `{ident}` at {rel}")
    return problems


DEBUG_CONSOLE_MODULE = "crates/planet-client/src/console.rs"
DEBUG_CONSOLE_LIBRARY = "crates/planet-client/src/lib.rs"
DEBUG_CONSOLE_ENTRY = "crates/planet-client/src/bin/window.rs"
DEBUG_CONSOLE_MODULE_MARKERS = (
    "pub fn require()",
    "GetConsoleWindow",
    "AllocConsole",
    '"debug-console-absent"',
)
DEBUG_CONSOLE_ENTRY_MARKER = "console::DebugConsole::require()?"
DEBUG_CONSOLE_OPEN = "render::run_with_timeline("


def check_debug_console(root: Path) -> list[str]:
    """The game window is refused unless the debug console is held before it opens."""
    problems: list[str] = []

    module = root / DEBUG_CONSOLE_MODULE
    if not module.is_file():
        problems.append(f"{DEBUG_CONSOLE_MODULE} is missing: the debug console has no owner")
    else:
        text = read_text(module)
        for marker in DEBUG_CONSOLE_MODULE_MARKERS:
            if marker not in text:
                problems.append(
                    f"{DEBUG_CONSOLE_MODULE}: no {marker!r}; the console cannot be acquired "
                    "and its absence refused by name"
                )

    library = root / DEBUG_CONSOLE_LIBRARY
    if not library.is_file():
        problems.append(f"{DEBUG_CONSOLE_LIBRARY} is missing")
    elif "pub mod console;" not in read_text(library):
        problems.append(f"{DEBUG_CONSOLE_LIBRARY}: the console module is not part of the client")

    entry = root / DEBUG_CONSOLE_ENTRY
    if not entry.is_file():
        problems.append(f"{DEBUG_CONSOLE_ENTRY} is missing: the game has no entry point")
    else:
        text = read_text(entry)
        if DEBUG_CONSOLE_ENTRY_MARKER not in text:
            problems.append(
                f"{DEBUG_CONSOLE_ENTRY}: the game entry point does not require the debug "
                "console; opening the window without it is a refusal"
            )
        else:
            opened = text.find(DEBUG_CONSOLE_OPEN)
            if opened != -1 and text.index(DEBUG_CONSOLE_ENTRY_MARKER) > opened:
                problems.append(
                    f"{DEBUG_CONSOLE_ENTRY}: the debug console is acquired after the game "
                    "window is opened"
                )
    return problems


UNIT_KIND_FIELD = "unit_kind"
UNIT_KIND_VALUES = ("implementation", "refusal", "gate")
UNIT_KIND_REQUIRED_FROM = 92
EVIDENCE_MARKERS = (
    "port_gate.py",
    "health.py",
    "cargo ",
    "inspect",
    "swf-import",
    "pytest",
    "npm ",
    "bun ",
    "--evidence",
)
TREE_INSPECTION_ONLY = ("git status", "git log", "git diff", "git --no-pager")

AUTHORITY_DIR = "logs/authority"
AUTHORITY_SOURCES = ("user", "mission-prompter", "system", "agent")
AUTHORITY_VALUES = ("user", "none")
AUTHORITY_ROW_FIELDS = ("logged_at", "source", "authority", "verbatim", "text")
AUTHORITY_README_MARKERS = ("not the user", "verbatim")


def check_unit_kind(root: Path) -> list[str]:
    """A unit states its kind and evidences an artifact, never the state of the tree."""
    problems: list[str] = []
    path = root / LEDGER_PATH
    if not path.is_file():
        return ["ledger/ledger.jsonl is missing"]
    for lineno, line in enumerate(read_text(path).splitlines(), start=1):
        line = line.strip()
        if not line:
            continue
        try:
            record = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(record, dict):
            continue
        entry_id = record.get("id")
        match = re.fullmatch(r"LEDGER-(\d{4})", entry_id) if isinstance(entry_id, str) else None
        if match is None or int(match.group(1)) < UNIT_KIND_REQUIRED_FROM:
            continue
        kind = record.get(UNIT_KIND_FIELD)
        if kind is None:
            problems.append(
                f"unit-kind-missing: ledger line {lineno}: {entry_id} has no {UNIT_KIND_FIELD}; "
                "a unit states whether it implements, refuses, or changes the gate"
            )
        elif kind not in UNIT_KIND_VALUES:
            problems.append(
                f"unit-is-analysis: ledger line {lineno}: {entry_id} declares unit_kind {kind!r}; "
                "diagnosis and scoping are not units, they are part of the unit that changes the "
                "artifact: " + ", ".join(UNIT_KIND_VALUES)
            )
        exit_test = record.get("exit_test")
        if isinstance(exit_test, str):
            lowered = exit_test.lower()
            inspects = any(token in lowered for token in TREE_INSPECTION_ONLY)
            evidences = any(marker in lowered for marker in EVIDENCE_MARKERS)
            if inspects and not evidences:
                problems.append(
                    f"tree-inspection-as-evidence: ledger line {lineno}: {entry_id} evidences git "
                    "tree state; an exit test names an artifact check that can fail"
                )
    return problems


def check_authority_log(root: Path) -> list[str]:
    """Every inbound message is recorded with its source; only the user has the user's authority."""
    problems: list[str] = []
    directory = root / AUTHORITY_DIR
    if not directory.is_dir():
        return [
            f"authority-unlogged: {AUTHORITY_DIR} is missing; no session records who said what"
        ]
    readme = directory / "README.md"
    if not readme.is_file():
        problems.append(f"authority-unlogged: {AUTHORITY_DIR}/README.md is missing")
    else:
        text = read_text(readme)
        for marker in AUTHORITY_README_MARKERS:
            if marker not in text:
                problems.append(f"{AUTHORITY_DIR}/README.md: no {marker!r}")
    sessions = sorted(directory.glob("*.jsonl"))
    if not sessions:
        problems.append(f"authority-unlogged: {AUTHORITY_DIR} holds no session record")
    for session in sessions:
        rel = session.relative_to(root).as_posix()
        for lineno, line in enumerate(read_text(session).splitlines(), start=1):
            line = line.strip()
            if not line:
                continue
            try:
                row = json.loads(line)
            except json.JSONDecodeError as exc:
                problems.append(f"authority-row-malformed: {rel}:{lineno}: invalid JSON ({exc})")
                continue
            if not isinstance(row, dict):
                problems.append(f"authority-row-malformed: {rel}:{lineno}: not an object")
                continue
            missing = [key for key in AUTHORITY_ROW_FIELDS if key not in row]
            if missing:
                problems.append(
                    f"authority-row-malformed: {rel}:{lineno}: missing {', '.join(missing)}"
                )
                continue
            if not isinstance(row.get("verbatim"), bool):
                problems.append(
                    f"authority-row-malformed: {rel}:{lineno}: verbatim is not a boolean"
                )
            if not isinstance(row.get("text"), str) or not row["text"].strip():
                problems.append(f"authority-row-malformed: {rel}:{lineno}: no recorded text")
            source = row.get("source")
            authority = row.get("authority")
            if source not in AUTHORITY_SOURCES:
                problems.append(
                    f"authority-row-malformed: {rel}:{lineno}: source {source!r} is not one of "
                    + ", ".join(AUTHORITY_SOURCES)
                )
                continue
            if authority not in AUTHORITY_VALUES:
                problems.append(
                    f"authority-row-malformed: {rel}:{lineno}: authority {authority!r} is not one "
                    "of " + ", ".join(AUTHORITY_VALUES)
                )
                continue
            if source != "user" and authority == "user":
                problems.append(
                    f"authority-promoted: {rel}:{lineno}: source {source!r} carries authority "
                    "'user'; the mission prompter and system messages are not the user"
                )
    return problems


FIXTURE_DRIFT_TOOL = "tools/fixture_drift.py"


def check_fixture_freshness(root: Path) -> list[str]:
    """Every file under generated/ is what the importer produces today, proved by regenerating it.

    The comparison is not re-implemented here. `tools/fixture_drift.py` regenerates every recipe
    twice in two clean rooms, requires the two runs to agree, and compares the result with
    `generated/` by sha256. This check runs that tool as a subprocess and keeps its exit status and
    its own words: 1 names the drifted file with both digests, 2 means nothing was
    regenerated, so the line says no comparison was performed and repeats the tool's own
    missing-input refusal rather than reporting a verdict it did not reach.
    Nothing is parsed, reformatted or counted here, so a fixture cannot pass by matching a summary
    instead of the bytes.
    """
    generated = root / "generated"
    if not generated.is_dir():
        return []
    tool = root / FIXTURE_DRIFT_TOOL
    if not tool.is_file():
        return [f"{FIXTURE_DRIFT_TOOL} is missing; no fixture can be proved fresh"]
    completed = subprocess.run(
        [sys.executable, str(tool)],
        cwd=str(root),
        capture_output=True,
        text=True,
    )
    lines = [
        line.strip()
        for line in (completed.stdout + completed.stderr).splitlines()
        if line.strip()
    ]
    if completed.returncode == 0:
        return []
    if not lines:
        return [f"fixture_drift exited {completed.returncode} and printed nothing"]
    if completed.returncode == 2:
        # Exit 2 is not a comparison verdict: nothing was regenerated. The gate refuses rather
        # than passing, because a fixture it did not regenerate is a fixture it cannot certify.
        # The tool's own line names the missing input and the command that supplies it, and
        # "no comparison was performed" keeps this apart from a drift report.
        return [
            "fixture_unchecked, no comparison was performed: "
            f"fixture_drift exited 2: {' | '.join(lines)}"
        ]
    return [f"fixture_drift exited {completed.returncode}: {line}" for line in lines]


CHECKS = (
    ("baselines_present", check_baselines_present, "PATCH-0001"),
    ("governance_files", check_governance_files, "PATCH-0001, PATCH-0002"),
    ("source_exclusion", check_source_exclusion, "PATCH-0003"),
    ("output_roots", check_output_roots, "PATCH-0004"),
    ("fixture_freshness", check_fixture_freshness, "PATCH-0004"),
    ("format_magics", check_format_magics, "PATCH-0005"),
    ("ledger_valid", check_ledger_valid, "PATCH-0001, PATCH-0002"),
    ("commit_refs", check_commit_refs, "PATCH-0001, PATCH-0002"),
    ("baseline_blocks", check_baseline_blocks, "PATCH-0001"),
    ("scope_accounting", check_scope_accounting, "PATCH-0001"),
    ("plan_errata", check_plan_errata, "PATCH-0002"),
    ("cell_schema", check_cell_schema, "PATCH-0005"),
    ("cell_program", check_cell_program, "PATCH-0005"),
    ("cell_media", check_cell_media, "PATCH-0005"),
    ("cell_stream", check_cell_stream, "PATCH-0005"),
    ("ruling_index", check_ruling_index, "PATCH-0001, PATCH-0002"),
    ("selftest_record", check_selftest_record, "PATCH-0001"),
    ("ledger_binding", check_ledger_binding, "PATCH-0001"),
    ("mcp_surface", check_mcp_surface, "PATCH-0006"),
    ("duplicate_reader", check_duplicate_reader, "PATCH-0005"),
    ("addon_parity", check_addon_parity, "PATCH-0005"),
    ("legacy_formats", check_legacy_formats, "PATCH-0005"),
    ("debug_console", check_debug_console, "PATCH-0001"),
    ("unit_kind", check_unit_kind, "PATCH-0001"),
    ("authority_log", check_authority_log, "PATCH-0001"),
)

# --------------------------------------------------------------------------- commands


def run_checks(
    root: Path, skip: frozenset[str] = frozenset()
) -> list[tuple[str, str, list[str]]]:
    results = []
    for name, function, patch in CHECKS:
        if name in skip:
            continue
        try:
            problems = function(root)
        except GateError as exc:
            problems = [f"gate error: {exc}"]
        results.append((name, patch, problems))
    return results


def report(results: list[tuple[str, str, list[str]]], root: Path | None = None) -> int:
    failed = 0
    print(f"port_gate: {len(results)} checks against {PROJECT_ROOT}")
    for name, patch, problems in results:
        if problems:
            failed += 1
            print(f"  FAIL {name:<20} [{patch}]")
            for problem in problems:
                print(f"       - {problem}")
        else:
            print(f"  PASS {name:<20} [{patch}]")
            if name == "format_magics":
                print(f"       {GUARD_NOTE}")
            elif name == "mcp_surface" and root is not None and not mcp_schema_paths(root):
                print(
                    "       guard: no MCP schema present; the rule is decidable, the surface "
                    "is not yet written"
                )
            elif (
                name == "duplicate_reader"
                and root is not None
                and not package_reader_code_files(root)
            ):
                print("       guard: no code tree present; a second reader cannot appear yet")
            elif (
                name == "fixture_freshness"
                and root is not None
                and not (root / "generated").is_dir()
            ):
                print(
                    "       guard: no generated/ tree present; there are no fixtures to prove fresh"
                )
    print()
    print(f"NOT-ENFORCED ({len(NOT_ENFORCED)}) - required by the baselines, not decidable here:")
    for item in NOT_ENFORCED:
        print(f"  - {item['check']} [{item['patch']}]")
        print(f"      owner: {item['owner']} | blocked by: {item['blockedBy']}")
        print(f"      {item['note']}")
    print()
    if failed:
        print(f"RESULT: FAIL ({failed} of {len(results)} checks)", flush=True)
        return 1
    print(
        f"RESULT: PASS ({len(results)} checks, {len(NOT_ENFORCED)} not enforceable)",
        flush=True,
    )
    return 0


def command_check(root: Path) -> int:
    return report(run_checks(root), root)


# --------------------------------------------------------------------------- selftest

FIXTURE_PATHS = (
    "AGENTS.md",
    ".gitignore",
    ".github",
    "config",
    "docs/PACKAGE-OWNERSHIP.md",
    "docs/PORT-BASELINE.md",
    "docs/SCOPE-ACCOUNTING.md",
    "docs/CELL-MODEL.md",
    "docs/CELL-SCHEMA.md",
    "docs/CELL-ADDON-DECISION.md",
    "docs/CELL-MEDIA-DECISION.md",
    "docs/CELL-PROGRAM-DECISION.md",
    "docs/CELL-TRANSPORT-DECISION.md",
    "docs/RULING-INDEX.md",
    "docs/SWF_CELL_PACKAGE_IMPLEMENTATION_PLAN_v3.md",
    "patches",
    "tickets",
    "ledger",
    "tools",
    "logs",
    "crates/planet-client/src/lib.rs",
    "crates/planet-client/src/console.rs",
    "crates/planet-client/src/bin/window.rs",
)

FIXTURE_COMMIT = "TICKET-0001 LEDGER-0001 fixture baseline"


def write_fixture_record(fixture: Path) -> None:
    """Give the fixture a record that describes the fixture, not the checkout it came from."""
    out = fixture / RECORD_PATH
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(
        serialise_record(build_record([], fixture_identity(fixture))), encoding="utf-8"
    )


def build_fixture(project_root: Path, destination: Path) -> None:
    # **Every sweep entry starts from a clean fixture.** Three entries share one fixture name, so a
    # second build used to copy into a directory the previous entry's mutation had already edited —
    # and a mutation that deleted a document made the next entry's mutation read a file that was no
    # longer there. The fixture is rebuilt, not reused.
    if destination.exists():
        shutil.rmtree(destination, ignore_errors=True)
    destination.mkdir(parents=True, exist_ok=True)
    for rel in FIXTURE_PATHS:
        source = project_root / rel
        target = destination / rel
        if not source.exists():
            raise GateError(f"cannot build fixture: {rel} is missing from the project")
        target.parent.mkdir(parents=True, exist_ok=True)
        if source.is_dir():
            shutil.copytree(source, target)
        else:
            shutil.copy2(source, target)
    write_fixture_record(destination)
    git(destination, "init", "-q")
    git(destination, "add", "-A")
    git(
        destination,
        "-c",
        "user.name=port-gate",
        "-c",
        "user.email=port-gate@example.invalid",
        "commit",
        "-q",
        "-m",
        FIXTURE_COMMIT,
    )


def fixture_commit(root: Path, message: str, force_add: tuple[str, ...] = ()) -> None:
    git(root, "add", "-A")
    if force_add:
        git(root, "add", "-f", *force_add)
    git(
        root,
        "-c",
        "user.name=port-gate",
        "-c",
        "user.email=port-gate@example.invalid",
        "commit",
        "-q",
        "-m",
        message,
    )


def mutate_fixture_proof_removed(root: Path) -> None:
    (root / "generated").mkdir(parents=True, exist_ok=True)
    (root / "tools" / "fixture_drift.py").unlink(missing_ok=True)


def near_stale_fixture(root: Path) -> None:
    stale = root / "generated" / "swf1" / "swf1.pkg"
    stale.parent.mkdir(parents=True, exist_ok=True)
    stale.write_text("not what the importer writes\n", encoding="utf-8")


def mutate_tracked_movie(root: Path) -> None:
    movie = root / "inputs" / "selftest-placeholder.swf"
    movie.parent.mkdir(parents=True, exist_ok=True)
    movie.write_text("synthetic placeholder, not a movie\n", encoding="utf-8")
    fixture_commit(root, "TICKET-0001 LEDGER-0001 force-add a movie", force_add=("inputs",))


def mutate_output_escape(root: Path) -> None:
    path = root / "config" / "output-roots.json"
    config = json.loads(read_text(path))
    config["outputRoots"].append(
        {"path": "../outside-scratch/", "class": "redacted", "agentAccess": "read"}
    )
    path.write_text(json.dumps(config, indent=2) + "\n", encoding="utf-8")


def mutate_missing_baseline(root: Path) -> None:
    for candidate in (root / "patches" / "baselines").glob("PATCH-0004-*.md"):
        candidate.unlink()


def mutate_invalid_ledger(root: Path) -> None:
    path = root / "ledger" / "ledger.jsonl"
    entry = {
        "id": "LEDGER-0001",
        "timestamp": date.today().isoformat(),
        "block": "H1",
        "ticket": "TICKET-0001",
        "artifact": "fixture",
        "evidence": "none",
        "status": "present",
        "shell_gate_state": "unassigned",
    }
    path.write_text(json.dumps(entry) + "\n", encoding="utf-8")


def mutate_commit_without_ticket(root: Path) -> None:
    note = root / "docs" / "drift-note.md"
    note.write_text("unreferenced change\n", encoding="utf-8")
    fixture_commit(root, "scaffold tweaks")


def mutate_block_without_exit_test(root: Path) -> None:
    path = root / "docs" / "PORT-BASELINE.md"
    text = read_text(path)
    body = section_after(text, r"^### H7\b.*$") or ""
    broken = body.replace("- Exit test:", "- (removed)")
    path.write_text(text.replace(body, broken), encoding="utf-8")


def mutate_agent_gate_state(root: Path) -> None:
    path = root / "ledger" / "ledger.jsonl"
    lines = [line for line in read_text(path).splitlines() if line.strip()]
    records = [json.loads(line) for line in lines]
    records[0]["shell_gate_state"] = "held"
    path.write_text(
        "\n".join(json.dumps(record) for record in records) + "\n", encoding="utf-8"
    )


def mutate_missing_erratum(root: Path) -> None:
    path = root / "docs" / "SWF_CELL_PACKAGE_IMPLEMENTATION_PLAN_v3.md"
    chunks = read_text(path).split("\n\n")
    kept = [chunk for chunk in chunks if not chunk.lstrip().startswith("> **ERRATUM E-3")]
    if len(kept) == len(chunks):
        raise GateError("fixture: the E-3 block was not found before mutation")
    path.write_text("\n\n".join(kept), encoding="utf-8")


def mutate_erratum_original_removed(root: Path) -> None:
    path = root / "docs" / "SWF_CELL_PACKAGE_IMPLEMENTATION_PLAN_v3.md"
    phrase = (
        "`shploingus.cells/1` and `shploingus.cellframe/1` are existing cell "
        "declarations/records within the package system"
    )
    text = read_text(path)
    if phrase not in text:
        raise GateError("fixture: the superseded wording was not found before mutation")
    path.write_text(text.replace(phrase, "", 1), encoding="utf-8")


def mutate_cell_invariant_removed(root: Path) -> None:
    path = root / "docs" / "CELL-MODEL.md"
    text = read_text(path)
    phrase = "**Roles, not colours.**"
    if phrase not in text:
        raise GateError("fixture: the invariant was not found before mutation")
    path.write_text(text.replace(phrase, "**Roles.**", 1), encoding="utf-8")


def mutate_cell_wire_token(root: Path) -> None:
    path = root / "docs" / "CELL-SCHEMA.md"
    text = read_text(path)
    path.write_text(text + "\nThe row is declared as `Kind::Cell`.\n", encoding="utf-8")


def mutate_cell_raster_target(root: Path) -> None:
    path = root / "docs" / "CELL-SCHEMA.md"
    text = read_text(path)
    path.write_text(
        text + "\nThe target layout is an 8 \u00d7 16 paper/ink grid.\n", encoding="utf-8"
    )


def mutate_cell_question_unanswered(root: Path) -> None:
    path = root / "docs" / "CELL-SCHEMA.md"
    text = read_text(path)
    phrase = "**Falsifier:**"
    if phrase not in text:
        raise GateError("fixture: the falsifier label was not found before mutation")
    path.write_text(text.replace(phrase, "**Note:**", 1), encoding="utf-8")


def mutate_cell_program_owner_removed(root: Path) -> None:
    path = root / "docs" / "CELL-PROGRAM-DECISION.md"
    text = read_text(path)
    phrase = "**Owner:**"
    if phrase not in text:
        raise GateError("fixture: the owner label was not found before mutation")
    path.write_text(text.replace(phrase, "**Decided by:**", 1), encoding="utf-8")


def mutate_cell_program_wire_token(root: Path) -> None:
    path = root / "docs" / "CELL-PROGRAM-DECISION.md"
    text = read_text(path)
    path.write_text(text + "\nThe program is carried as `Kind::Program`.\n", encoding="utf-8")


def mutate_cell_program_budget_unlabelled(root: Path) -> None:
    path = root / "docs" / "CELL-PROGRAM-DECISION.md"
    text = read_text(path)
    path.write_text(
        text + "\nEach activation may execute 4096 instructions in total.\n", encoding="utf-8"
    )


def mutate_cell_program_budget_as_constraint(root: Path) -> None:
    path = root / "docs" / "CELL-PROGRAM-DECISION.md"
    text = read_text(path)
    path.write_text(
        text + "\n[proposal] This is the imported program's limit.\n", encoding="utf-8"
    )


def mutate_cell_media_owner_removed(root: Path) -> None:
    path = root / "docs" / "CELL-MEDIA-DECISION.md"
    text = read_text(path)
    phrase = "**Owner:**"
    if phrase not in text:
        raise GateError("fixture: the owner label was not found before mutation")
    path.write_text(text.replace(phrase, "**Decided by:**", 1), encoding="utf-8")


def mutate_cell_media_wire_token(root: Path) -> None:
    path = root / "docs" / "CELL-MEDIA-DECISION.md"
    text = read_text(path)
    path.write_text(text + "\nThe bitmap row is `Kind::Bitmap`.\n", encoding="utf-8")


def mutate_cell_media_question_missing(root: Path) -> None:
    path = root / "docs" / "CELL-MEDIA-DECISION.md"
    text = read_text(path)
    phrase = "## M-4 —"
    if phrase not in text:
        raise GateError("fixture: the M-4 heading was not found before mutation")
    path.write_text(text.replace(phrase, "## Bounds —", 1), encoding="utf-8")


def mutate_cell_stream_owner_removed(root: Path) -> None:
    path = root / "docs" / "CELL-TRANSPORT-DECISION.md"
    text = read_text(path)
    phrase = "**Owner:**"
    if phrase not in text:
        raise GateError("fixture: the owner label was not found before mutation")
    path.write_text(text.replace(phrase, "**Decided by:**", 1), encoding="utf-8")


def mutate_cell_stream_wire_token(root: Path) -> None:
    path = root / "docs" / "CELL-TRANSPORT-DECISION.md"
    text = read_text(path)
    path.write_text(text + "\nEach chunk is `Kind::Chunk`.\n", encoding="utf-8")


def mutate_cell_stream_question_missing(root: Path) -> None:
    path = root / "docs" / "CELL-TRANSPORT-DECISION.md"
    text = read_text(path)
    phrase = "## T-4 —"
    if phrase not in text:
        raise GateError("fixture: the T-4 heading was not found before mutation")
    path.write_text(text.replace(phrase, "## Duplicate delivery —", 1), encoding="utf-8")


def mutate_ruling_index_owner_removed(root: Path) -> None:
    path = root / "docs" / "RULING-INDEX.md"
    lines = read_text(path).splitlines()
    out = []
    hit = False
    for line in lines:
        if line.strip().startswith("| Q-6 |"):
            out.append(line.replace("project owner", ""))
            hit = True
        else:
            out.append(line)
    if not hit:
        raise GateError("fixture: the Q-6 row was not found before mutation")
    path.write_text("\n".join(out) + "\n", encoding="utf-8")


def mutate_ruling_index_id_dropped(root: Path) -> None:
    path = root / "docs" / "RULING-INDEX.md"
    lines = read_text(path).splitlines()
    out = [line for line in lines if not line.strip().startswith("| P-3 |")]
    if len(out) == len(lines):
        raise GateError("fixture: the P-3 row was not found before mutation")
    path.write_text("\n".join(out) + "\n", encoding="utf-8")


def mutate_ruling_index_extra_id(root: Path) -> None:
    path = root / "docs" / "RULING-INDEX.md"
    text = read_text(path)
    path.write_text(
        text
        + "\n| Q-9 | an invented question | recommended, awaiting ruling | format owner | "
        "docs/CELL-SCHEMA.md |\n",
        encoding="utf-8",
    )


def mutate_ruling_index_recommendation_as_ruled(root: Path) -> None:
    path = root / "docs" / "RULING-INDEX.md"
    lines = read_text(path).splitlines()
    out = []
    hit = False
    for line in lines:
        if line.strip().startswith("| P-1 |"):
            out.append(line.replace("recommended, awaiting ruling", "ruled"))
            hit = True
        else:
            out.append(line)
    if not hit:
        raise GateError("fixture: the P-1 row was not found before mutation")
    path.write_text("\n".join(out) + "\n", encoding="utf-8")


def mutate_ruling_index_wire_token(root: Path) -> None:
    path = root / "docs" / "RULING-INDEX.md"
    text = read_text(path)
    path.write_text(text + "\nThe index row is `Kind::Index` .\n", encoding="utf-8")


def mutate_record_stale_fixture(root: Path) -> None:
    path = root / "docs" / "CELL-MEDIA-DECISION.md"
    text = read_text(path)
    path.write_text(text + "\nA paragraph that changes the fixture inputs.\n", encoding="utf-8")


def mutate_record_volatile_field(root: Path) -> None:
    path = root / RECORD_PATH
    record = json.loads(read_text(path))
    record["timestamp"] = "whenever this ran"
    path.write_text(serialise_record(record), encoding="utf-8")


def mutate_ledger_binding_fabricated(root: Path) -> None:
    path = root / LEDGER_PATH
    records = [json.loads(line) for line in read_text(path).splitlines() if line.strip()]
    records[0]["unit_commit"] = "0" * 40
    path.write_text(
        "\n".join(json.dumps(record) for record in records) + "\n", encoding="utf-8"
    )


def mutate_ledger_binding_wrong_commit(root: Path) -> None:
    note = root / "docs" / "drift-note.md"
    note.write_text("a commit that carries no ledger entry\n", encoding="utf-8")
    fixture_commit(root, "TICKET-0001 LEDGER-0001 a commit without a ledger line")
    ok, listing = run_git(root, "rev-parse", "HEAD")
    later_commit = listing.strip() if ok else ""
    if not later_commit:
        raise GateError("fixture: the later commit was not found")
    path = root / LEDGER_PATH
    records = [json.loads(line) for line in read_text(path).splitlines() if line.strip()]
    if len(records) < 2:
        raise GateError("fixture: fewer than two ledger entries")
    records[1]["unit_commit"] = later_commit
    path.write_text(
        "\n".join(json.dumps(record) for record in records) + "\n", encoding="utf-8"
    )


def mutate_mcp_forbidden_operation(root: Path) -> None:
    path = root / "mcp" / "surface.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(
            {"operations": ["schema.describe", "surface.capture"]}, indent=2
        )
        + "\n",
        encoding="utf-8",
    )
    write_fixture_record(root)


def mutate_mcp_permitted_surface(root: Path) -> None:
    path = root / "mcp" / "surface.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(
            {
                "operations": [
                    "schema.describe",
                    "ticket.submit",
                    "secure_cell.get",
                    "test.list_declared",
                    "test.run_declared",
                    "test.result.get",
                ]
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    write_fixture_record(root)


def mutate_duplicate_reader_second_parser(root: Path) -> None:
    path = root / "crates" / "other-reader" / "src" / "frame.rs"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text('const MAGIC: &[u8] = b"V4PKG001";\n', encoding="utf-8")
    git(root, "add", "-A")
    write_fixture_record(root)


def mutate_duplicate_reader_permitted_parser(root: Path) -> None:
    path = root / "crates" / "planet-package" / "src" / "frame.rs"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text('const MAGIC: &[u8] = b"V4PKG001";\n', encoding="utf-8")
    git(root, "add", "-A")
    write_fixture_record(root)


def mutate_duplicate_reader_second_owner(root: Path) -> None:
    path = root / "docs" / "PACKAGE-OWNERSHIP.md"
    text = read_text(path)
    row = (
        "| Package frame | `planet-package` | `frame.rs`: `FRAME_MAGIC`, `FRAME_SCHEMA`, "
        "`FrameKind`, `Package::{encode, decode, read, write}`, `frame_digest`, `file_name`, "
        "`id_and_digest` |"
    )
    if row not in text:
        raise GateError("fixture: the package-frame row was not found before mutation")
    duplicate = "| Package frame | `planet-alt` | `frame.rs`: a second parser |"
    path.write_text(text.replace(row, row + "\n" + duplicate, 1), encoding="utf-8")
    write_fixture_record(root)


def mutate_governance_file_removed(root: Path) -> None:
    path = root / "tickets" / "TEMPLATE.md"
    if not path.is_file():
        raise GateError("fixture: tickets/TEMPLATE.md was not found before mutation")
    path.unlink()


def mutate_second_format_magic(root: Path) -> None:
    path = root / "src" / "alt_format.rs"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text('const MAGIC: &[u8] = b"SHPKG002";\n', encoding="utf-8")


def mutate_scope_block_dropped(root: Path) -> None:
    path = root / "docs" / "SCOPE-ACCOUNTING.md"
    text = read_text(path)
    pattern = re.compile(r"^(\|\s*H3\s*\|\s*)(present|not-implemented|blocked)(\s*\|)", re.M)
    if not pattern.search(text):
        raise GateError("fixture: the H3 status row was not found before mutation")
    path.write_text(pattern.sub(r"\1done\3", text, count=1), encoding="utf-8")


def _rewrite(root: Path, relative: str, old: str, new: str) -> None:
    path = root / relative
    text = read_text(path)
    if old not in text:
        raise GateError(f"fixture: {relative} does not carry {old!r} before mutation")
    path.write_text(text.replace(old, new, 1), encoding="utf-8")
    write_fixture_record(root)


def mutate_debug_console_dropped(root: Path) -> None:
    _rewrite(
        root,
        DEBUG_CONSOLE_ENTRY,
        "    let _console = planet_client::console::DebugConsole::require()?;\n",
        "",
    )


def decoy_debug_console_absent_note(root: Path) -> None:
    (root / "docs" / "debug-console.md").write_text(
        "A note recording the wording: the game entry point does not require the debug "
        "console. This file states the sentence; it does not drop the requirement.\n",
        encoding="utf-8",
    )
    write_fixture_record(root)


def near_debug_console_refusal_discarded(root: Path) -> None:
    _rewrite(
        root,
        DEBUG_CONSOLE_ENTRY,
        "planet_client::console::DebugConsole::require()?;",
        "planet_client::console::DebugConsole::require().ok();",
    )


SELFTEST_SCENARIOS = (
    ("valid_fixture", None, None),
    ("tracked_movie_refused", mutate_tracked_movie, "source_exclusion"),
    ("fixture_without_importer_refused", near_stale_fixture, "fixture_freshness"),
    ("output_escape_refused", mutate_output_escape, "output_roots"),
    ("missing_baseline_refused", mutate_missing_baseline, "baselines_present"),
    ("invalid_ledger_refused", mutate_invalid_ledger, "ledger_valid"),
    ("unticketed_commit_refused", mutate_commit_without_ticket, "commit_refs"),
    ("block_without_exit_test_refused", mutate_block_without_exit_test, "baseline_blocks"),
    ("agent_gate_state_refused", mutate_agent_gate_state, "ledger_valid"),
    ("erratum_removed_refused", mutate_missing_erratum, "plan_errata"),
    ("erratum_original_removed_refused", mutate_erratum_original_removed, "plan_errata"),
    ("cell_invariant_removed_refused", mutate_cell_invariant_removed, "cell_schema"),
    ("cell_wire_token_refused", mutate_cell_wire_token, "cell_schema"),
    ("cell_raster_target_refused", mutate_cell_raster_target, "cell_schema"),
    ("cell_question_unanswered_refused", mutate_cell_question_unanswered, "cell_schema"),
    ("cell_program_owner_removed_refused", mutate_cell_program_owner_removed, "cell_program"),
    ("cell_program_wire_token_refused", mutate_cell_program_wire_token, "cell_program"),
    ("cell_program_budget_unlabelled_refused", mutate_cell_program_budget_unlabelled, "cell_program"),
    ("cell_program_budget_as_constraint_refused", mutate_cell_program_budget_as_constraint, "cell_program"),
    ("cell_media_owner_removed_refused", mutate_cell_media_owner_removed, "cell_media"),
    ("cell_media_wire_token_refused", mutate_cell_media_wire_token, "cell_media"),
    ("cell_media_question_missing_refused", mutate_cell_media_question_missing, "cell_media"),
    ("cell_stream_owner_removed_refused", mutate_cell_stream_owner_removed, "cell_stream"),
    ("cell_stream_wire_token_refused", mutate_cell_stream_wire_token, "cell_stream"),
    ("cell_stream_question_missing_refused", mutate_cell_stream_question_missing, "cell_stream"),
    ("ruling_index_owner_removed_refused", mutate_ruling_index_owner_removed, "ruling_index"),
    ("ruling_index_id_dropped_refused", mutate_ruling_index_id_dropped, "ruling_index"),
    ("ruling_index_extra_id_refused", mutate_ruling_index_extra_id, "ruling_index"),
    ("ruling_index_recommendation_as_ruled_refused", mutate_ruling_index_recommendation_as_ruled, "ruling_index"),
    ("ruling_index_wire_token_refused", mutate_ruling_index_wire_token, "ruling_index"),
    ("selftest_record_stale_refused", mutate_record_stale_fixture, "selftest_record"),
    ("selftest_record_volatile_field_refused", mutate_record_volatile_field, "selftest_record"),
    ("ledger_binding_fabricated_refused", mutate_ledger_binding_fabricated, "ledger_binding"),
    ("ledger_binding_wrong_commit_refused", mutate_ledger_binding_wrong_commit, "ledger_binding"),
    ("mcp_surface_forbidden_operation_refused", mutate_mcp_forbidden_operation, "mcp_surface"),
    ("mcp_surface_permitted_passes", mutate_mcp_permitted_surface, None),
    ("duplicate_reader_second_parser_refused", mutate_duplicate_reader_second_parser, "duplicate_reader"),
    ("duplicate_reader_second_owner_refused", mutate_duplicate_reader_second_owner, "duplicate_reader"),
    ("duplicate_reader_permitted_parser_passes", mutate_duplicate_reader_permitted_parser, None),
    ("debug_console_dropped_refused", mutate_debug_console_dropped, "debug_console"),
)

# A fixed scenario proves the outcome; this proves the sentence. Exit 2 must never read as a
# comparison that succeeded, and it must name what is missing and how to supply it.
SELFTEST_PROBLEM_MARKERS = {
    "fixture_without_importer_refused": (
        "no comparison was performed",
        "absent: target/debug/swf-import",
        "cargo build -p swf-import --bin swf-import",
    ),
}


def mutate_addon_statement_altered(root: Path) -> None:
    manifest = json.loads(read_text(root / "config" / "cell-addon.json"))
    statement = str(manifest["statement"])
    path = root / "docs" / "CELL-ADDON-DECISION.md"
    text = read_text(path)
    if statement not in text:
        raise GateError("fixture: the recorded statement was not found before mutation")
    altered = statement.replace("parity checks itself", "parity is checked by the consumer")
    path.write_text(text.replace(statement, altered, 1), encoding="utf-8")
    write_fixture_record(root)


def mutate_addon_statement_capitalised(root: Path) -> None:
    manifest = json.loads(read_text(root / "config" / "cell-addon.json"))
    statement = str(manifest["statement"])
    path = root / "docs" / "CELL-ADDON-DECISION.md"
    text = read_text(path)
    if statement not in text:
        raise GateError("fixture: the recorded statement was not found before mutation")
    capitalised = statement[0].upper() + statement[1:]
    path.write_text(text.replace(statement, capitalised, 1), encoding="utf-8")
    write_fixture_record(root)


def mutate_legacy_unregistered(root: Path) -> None:
    path = root / "crates" / "legacy-probe" / "src" / "lib.rs"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text('const BOUND: &str = "probe.one/9";', encoding="utf-8")


def mutate_legacy_near_miss(root: Path) -> None:
    path = root / "crates" / "legacy-near" / "src" / "lib.rs"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text('const BOUND: &str = "shploingus.recipe/33";', encoding="utf-8")


# One violating mutation per enforced check, with the wording that check alone must emit. Each
# entry is run twice: enabled (the wording must come from this check and no other) and with the
# check skipped (the wording must disappear). A check with no entry here fails the suite.
def append_fixture_ledger(root: Path, **fields) -> None:
    entry = {
        "id": "LEDGER-0100",
        "timestamp": "2026-11-04",
        "block": "H1",
        "ticket": "TICKET-0001",
        "artifact": "fixture",
        "exit_test": "python tools/port_gate.py check",
        "evidence": "fixture",
        "status": "present",
        "shell_gate_state": "unassigned",
        "unit_kind": "implementation",
    }
    entry.update(fields)
    with (root / LEDGER_PATH).open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(entry) + "\n")


def mutate_unit_is_analysis(root: Path) -> None:
    append_fixture_ledger(root, unit_kind="analysis")


def near_unit_kind_missing(root: Path) -> None:
    append_fixture_ledger(root)
    path = root / LEDGER_PATH
    lines = read_text(path).splitlines()
    for index in range(len(lines) - 1, -1, -1):
        if '"LEDGER-0100"' in lines[index]:
            row = json.loads(lines[index])
            row.pop("unit_kind", None)
            lines[index] = json.dumps(row)
            break
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def append_authority_row(root: Path, **fields) -> None:
    directory = root / AUTHORITY_DIR
    directory.mkdir(parents=True, exist_ok=True)
    row = {
        "logged_at": "2026-11-04",
        "unit": "LEDGER-0100",
        "source": "user",
        "authority": "user",
        "verbatim": True,
        "text": "fixture message",
    }
    row.update(fields)
    with (directory / "fixture-session.jsonl").open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(row) + "\n")


def mutate_authority_promoted(root: Path) -> None:
    append_authority_row(root, source="mission-prompter", authority="user")


def near_authority_row_malformed(root: Path) -> None:
    append_authority_row(root, verbatim="true")


SWEEP = (
    ("baselines_present", mutate_missing_baseline, "missing baseline patch PATCH-0004-*.md"),
    ("governance_files", mutate_governance_file_removed, "missing tickets/TEMPLATE.md"),
    ("source_exclusion", mutate_tracked_movie, "source movie is tracked in the index"),
    ("output_roots", mutate_output_escape, "output path escapes the project root"),
    ("fixture_freshness", mutate_fixture_proof_removed, "no fixture can be proved fresh"),
    (
        "format_magics",
        mutate_second_format_magic,
        "unowned package magic 'SHPKG002' (second format)",
    ),
    ("ledger_valid", mutate_invalid_ledger, "missing exit_test"),
    ("commit_refs", mutate_commit_without_ticket, "subject has no TICKET-NNNN reference"),
    ("baseline_blocks", mutate_block_without_exit_test, "H7: missing Exit test:"),
    (
        "scope_accounting",
        mutate_scope_block_dropped,
        "H3: no status row in SCOPE-ACCOUNTING.md",
    ),
    (
        "plan_errata",
        mutate_erratum_original_removed,
        "the original wording was removed from the plan",
    ),
    ("cell_schema", mutate_cell_question_unanswered, "Q-1: missing its 'Falsifier' part"),
    (
        "cell_program",
        mutate_cell_program_budget_unlabelled,
        "a budget is stated without a label",
    ),
    ("cell_media", mutate_cell_media_question_missing, "M-4: no '## M-4' section"),
    ("cell_stream", mutate_cell_stream_question_missing, "T-4: no '## T-4' section"),
    (
        "ruling_index",
        mutate_ruling_index_id_dropped,
        "P-3: a source carries this question and the index omits it",
    ),
    (
        "selftest_record",
        mutate_record_volatile_field,
        "the record cannot be rebuilt from its own results",
    ),
    ("ledger_binding", mutate_ledger_binding_fabricated, "names a commit that does not exist"),
    ("mcp_surface", mutate_mcp_forbidden_operation, "exposes 'surface.capture'"),
    (
        "duplicate_reader",
        mutate_duplicate_reader_second_parser,
        "parses the package frame outside the planet-package reader",
    ),
    ("addon_parity", mutate_addon_statement_altered, "no longer recorded verbatim"),
    ("legacy_formats", mutate_legacy_unregistered, "legacy-unregistered: `probe.one/9`"),
    (
        "debug_console",
        mutate_debug_console_dropped,
        "does not require the debug console",
    ),
    ("unit_kind", mutate_unit_is_analysis, "unit-is-analysis"),
    ("authority_log", mutate_authority_promoted, "authority-promoted"),
)


# For each check, damage a different check's rule. The check under test must stay silent while its
# neighbour refuses, so a check that also fires on someone else's damage cannot pass unnoticed.
SILENCE = (
    ("baselines_present", mutate_governance_file_removed),
    ("governance_files", mutate_missing_baseline),
    ("source_exclusion", mutate_output_escape),
    ("output_roots", mutate_scope_block_dropped),
    ("fixture_freshness", mutate_missing_baseline),
    ("format_magics", mutate_duplicate_reader_second_parser),
    ("ledger_valid", mutate_commit_without_ticket),
    ("commit_refs", mutate_invalid_ledger),
    ("baseline_blocks", mutate_scope_block_dropped),
    ("scope_accounting", mutate_block_without_exit_test),
    ("plan_errata", mutate_cell_question_unanswered),
    ("cell_schema", mutate_cell_program_owner_removed),
    ("cell_program", mutate_cell_media_owner_removed),
    ("cell_media", mutate_cell_stream_owner_removed),
    ("cell_stream", mutate_cell_media_question_missing),
    ("ruling_index", mutate_missing_erratum),
    ("selftest_record", mutate_second_format_magic),
    ("ledger_binding", mutate_record_volatile_field),
    ("mcp_surface", mutate_duplicate_reader_second_parser),
    ("duplicate_reader", mutate_mcp_forbidden_operation),
    ("addon_parity", mutate_governance_file_removed),
    ("legacy_formats", mutate_addon_statement_altered),
    ("debug_console", mutate_governance_file_removed),
    ("unit_kind", mutate_invalid_ledger),
    ("authority_log", mutate_governance_file_removed),
)


# Each check's mutation leaves a visible symptom. A decoy carries that symptom on an otherwise
# conformant tree, so a check keyed on the symptom instead of its rule fires on an innocent fixture.
# Every decoy must leave the whole tree clean, so any refusal is that keying and nothing else.
def decoy_file(relative: str, text: str):
    def mutate(root: Path) -> None:
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
        write_fixture_record(root)

    return mutate


def decoy_appended(relative: str, text: str):
    def mutate(root: Path) -> None:
        path = root / relative
        path.write_text(read_text(path) + text, encoding="utf-8")
        write_fixture_record(root)

    return mutate


def decoy_truncated(relative: str):
    def mutate(root: Path) -> None:
        path = root / relative
        path.write_text("", encoding="utf-8")
        write_fixture_record(root)

    return mutate


def decoy_output_note(root: Path) -> None:
    path = root / "config" / "output-roots.json"
    config = json.loads(read_text(path))
    config["outputRoots"][0]["note"] = "C:/scratch/not-a-destination"
    path.write_text(json.dumps(config, indent=2) + "\n", encoding="utf-8")
    write_fixture_record(root)


def decoy_ledger_field(field: str, value: str):
    def mutate(root: Path) -> None:
        path = root / LEDGER_PATH
        records = [
            json.loads(line) for line in read_text(path).splitlines() if line.strip()
        ]
        records[0][field] = value
        path.write_text(
            "\n".join(json.dumps(record) for record in records) + "\n", encoding="utf-8"
        )
        write_fixture_record(root)

    return mutate


def decoy_commit_body(root: Path) -> None:
    (root / "docs" / "drift-note.md").write_text("a note\n", encoding="utf-8")
    fixture_commit(
        root,
        "TICKET-0001 LEDGER-0001 a decoy\n\nThis body mentions no ticket and no ledger.",
    )
    write_fixture_record(root)


DECOY = (
    ("debug_console", decoy_debug_console_absent_note),
    (
        "baselines_present",
        decoy_file(
            "patches/baselines/PATCH-0004.md.orig",
            "## Required rule\n\n## Mechanical evidence\n",
        ),
    ),
    ("governance_files", decoy_truncated("tickets/TEMPLATE.md")),
    (
        "source_exclusion",
        decoy_file("docs/footage.swf", "a placeholder that is never added to the index\n"),
    ),
    ("output_roots", decoy_output_note),
    (
        "fixture_freshness",
        decoy_file(
            "docs/fixture-note.md",
            "Fixtures are regenerated by tools/fixture_drift.py.\n",
        ),
    ),
    ("format_magics", decoy_file("docs/format-note.md", "Another family writes SHPKG002.\n")),
    ("ledger_valid", decoy_ledger_field("note_ref", "0" * 40)),
    ("commit_refs", decoy_commit_body),
    (
        "baseline_blocks",
        decoy_appended("docs/PORT-BASELINE.md", "\nNo field was (removed) in this revision.\n"),
    ),
    (
        "scope_accounting",
        decoy_appended("docs/SCOPE-ACCOUNTING.md", "\nThe work already done is recorded below.\n"),
    ),
    (
        "plan_errata",
        decoy_appended(
            "docs/SWF_CELL_PACKAGE_IMPLEMENTATION_PLAN_v3.md",
            "\n> **ERRATUM E-9 — an unlisted draft\n>\n> **Status:** draft, not in the manifest.\n",
        ),
    ),
    (
        "cell_schema",
        decoy_appended(
            "docs/CELL-SCHEMA.md",
            "\n**Note:** the falsifier for each question is stated above.\n",
        ),
    ),
    (
        "cell_program",
        decoy_appended(
            "docs/CELL-PROGRAM-DECISION.md", "\n**Decided by:** the format owner, per the index.\n"
        ),
    ),
    (
        "cell_media",
        decoy_appended("docs/CELL-MEDIA-DECISION.md", "\n## Bounds — an appendix\n\nNo M-number here.\n"),
    ),
    (
        "cell_stream",
        decoy_appended(
            "docs/CELL-TRANSPORT-DECISION.md", "\n## Duplicate delivery — an appendix\n\nNo T-number here.\n"
        ),
    ),
    (
        "ruling_index",
        decoy_appended(
            "docs/RULING-INDEX.md",
            "\n| X-9 | a decoy row that carries no question | recommended, awaiting ruling | "
            "format owner | docs/CELL-SCHEMA.md |\n",
        ),
    ),
    (
        "selftest_record",
        decoy_file(
            "artifacts/redacted-test-results/decoy-note.json", '{"timestamp": "never recorded"}\n'
        ),
    ),
    ("ledger_binding", decoy_ledger_field("witness", "0" * 40)),
    ("mcp_surface", decoy_file("docs/mcp-notes.md", "surface.capture is not permitted.\n")),
    ("duplicate_reader", decoy_file("docs/reader-note.md", "The frame magic is V4PKG001.\n")),
    (
        "addon_parity",
        decoy_appended(
            "docs/CELL-ADDON-DECISION.md",
            "\nWhether parity is checked by the consumer is A-3.\n",
        ),
    ),
    (
        "legacy_formats",
        decoy_file(
            "crates/legacy-decoy/src/lib.rs",
            'const BOTH: (&str, &str) = ("shploingus.recipe/9f3c2a1b", "DefineShape2/3");',
        ),
    ),
    (
        "unit_kind",
        decoy_file("docs/unit-note.md", "unit_kind: analysis was the old habit.\n"),
    ),
    (
        "authority_log",
        decoy_file(
            "logs/authority/notes.md",
            "The mission prompter is not the user; every message is recorded verbatim.\n",
        ),
    ),
)


def near_extra_baseline(root: Path) -> None:
    (root / "patches" / "baselines" / "PATCH-0007-a-seventh-baseline.md").write_text(
        "# PATCH-0007\n\n## Required rule\n\n## Mechanical evidence\n", encoding="utf-8"
    )
    write_fixture_record(root)


def near_governance_template_directory(root: Path) -> None:
    path = root / "tickets" / "TEMPLATE.md"
    path.unlink()
    path.mkdir()
    write_fixture_record(root)


def near_movie_uppercase_suffix(root: Path) -> None:
    movie = root / "docs" / "FOOTAGE.SWF"
    movie.parent.mkdir(parents=True, exist_ok=True)
    movie.write_text("synthetic placeholder, not a movie\n", encoding="utf-8")
    fixture_commit(
        root,
        "TICKET-0001 LEDGER-0001 force-add an uppercase movie",
        force_add=("docs/FOOTAGE.SWF",),
    )
    write_fixture_record(root)


def near_output_sibling_prefix(root: Path) -> None:
    path = root / "config" / "output-roots.json"
    config = json.loads(read_text(path))
    config["outputRoots"].append(
        {
            "path": f"../{root.name}-evil/scratch/",
            "class": "redacted",
            "agentAccess": "read",
        }
    )
    path.write_text(json.dumps(config, indent=2) + "\n", encoding="utf-8")
    write_fixture_record(root)


def near_magic_schema_bump(root: Path) -> None:
    path = root / "src" / "format_v2.rs"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text('const MAGIC: &[u8] = b"V4PKG002";\n', encoding="utf-8")
    write_fixture_record(root)


def near_ledger_status_whitespace(root: Path) -> None:
    path = root / LEDGER_PATH
    entry = {
        "id": "LEDGER-0024",
        "timestamp": "2026-11-02",
        "block": "H1",
        "ticket": "TICKET-0001",
        "artifact": "fixture",
        "exit_test": "fixture",
        "evidence": "none",
        "status": "present ",
        "shell_gate_state": "unassigned",
    }
    with path.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(entry) + "\n")
    write_fixture_record(root)


def near_commit_short_ticket(root: Path) -> None:
    (root / "docs" / "drift-note.md").write_text("a note\n", encoding="utf-8")
    fixture_commit(root, "TICKET-001 LEDGER-0001 a short reference")
    write_fixture_record(root)


def near_block_lowercase_field(root: Path) -> None:
    path = root / "docs" / "PORT-BASELINE.md"
    text = read_text(path)
    body = section_after(text, r"^### H5\b.*$") or ""
    broken = body.replace("- Exit test:", "- exit test:", 1)
    if broken == body:
        raise GateError("fixture: the H5 exit test was not found")
    path.write_text(text.replace(body, broken, 1), encoding="utf-8")
    write_fixture_record(root)


def near_scope_status_suffix(root: Path) -> None:
    path = root / "docs" / "SCOPE-ACCOUNTING.md"
    text = read_text(path)
    pattern = re.compile(r"^(\|\s*H3\s*\|\s*)(present|not-implemented|blocked)(\s*\|)", re.M)
    if not pattern.search(text):
        raise GateError("fixture: the H3 status row was not found")
    path.write_text(pattern.sub(r"\1present (unverified)\3", text, count=1), encoding="utf-8")
    write_fixture_record(root)


def near_erratum_citation_moved(root: Path) -> None:
    manifest = json.loads(read_text(root / "config" / "plan-errata.json"))
    citation = str(manifest["errata"][0]["citations"][0])
    path = root / "docs" / "SWF_CELL_PACKAGE_IMPLEMENTATION_PLAN_v3.md"
    text = read_text(path)
    if citation not in text:
        raise GateError("fixture: the first citation was not found")
    path.write_text(text.replace(citation, "", 1), encoding="utf-8")
    write_fixture_record(root)


def near_schema_invariant_unaccounted(root: Path) -> None:
    path = root / "docs" / "CELL-SCHEMA.md"
    text = read_text(path)
    pattern = re.compile(r"\bI-2\b")
    if not pattern.search(text):
        raise GateError("fixture: the I-2 invariant was never referenced in the schema")
    path.write_text(pattern.sub("", text), encoding="utf-8")
    write_fixture_record(root)


def near_program_label_punctuation(root: Path) -> None:
    path = root / "docs" / "CELL-PROGRAM-DECISION.md"
    text = read_text(path)
    if "**Owner:**" not in text:
        raise GateError("fixture: the owner label was not found")
    path.write_text(text.replace("**Owner:**", "**Owner** :", 1), encoding="utf-8")
    write_fixture_record(root)


def near_media_heading_depth(root: Path) -> None:
    path = root / "docs" / "CELL-MEDIA-DECISION.md"
    text = read_text(path)
    if "## M-4 —" not in text:
        raise GateError("fixture: the M-4 heading was not found")
    path.write_text(text.replace("## M-4 —", "#### M-4 —"), encoding="utf-8")
    write_fixture_record(root)


def near_stream_marker_altered(root: Path) -> None:
    manifest = json.loads(read_text(root / "config" / "cell-stream.json"))
    marker = str(manifest.get("proposalMarker", ""))
    altered = marker.replace("proposal", "proposed")
    path = root / "docs" / "CELL-TRANSPORT-DECISION.md"
    text = read_text(path)
    if altered == marker or marker not in text:
        raise GateError("fixture: the proposal marker could not be altered")
    path.write_text(text.replace(marker, altered), encoding="utf-8")
    write_fixture_record(root)


def near_ruling_index_wrong_source(root: Path) -> None:
    path = root / "docs" / "RULING-INDEX.md"
    out: list[str] = []
    hit = False
    for line in read_text(path).splitlines():
        if line.strip().startswith("| Q-3 |") and not hit:
            cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
            if len(cells) >= 5:
                sibling = (
                    "docs/CELL-MEDIA-DECISION.md"
                    if cells[4] != "docs/CELL-MEDIA-DECISION.md"
                    else "docs/CELL-PROGRAM-DECISION.md"
                )
                line = line.replace(cells[4], sibling)
                hit = True
        out.append(line)
    if not hit:
        raise GateError("fixture: the Q-3 row was not found")
    path.write_text("\n".join(out) + "\n", encoding="utf-8")
    write_fixture_record(root)


def near_record_input_count(root: Path) -> None:
    path = root / RECORD_PATH
    record = json.loads(read_text(path))
    fixture = record["fixture"]
    fixture["inputs"] = int(fixture.get("inputs", 0)) + 1
    path.write_text(serialise_record(record), encoding="utf-8")


def near_ledger_binding_abbreviated(root: Path) -> None:
    ok, head = run_git(root, "rev-parse", "HEAD")
    if not ok or not head.strip():
        raise GateError("fixture: HEAD could not be read")
    path = root / LEDGER_PATH
    records = [json.loads(line) for line in read_text(path).splitlines() if line.strip()]
    records[0]["unit_commit"] = head.strip()[:8]
    path.write_text(
        "\n".join(json.dumps(record) for record in records) + "\n", encoding="utf-8"
    )
    write_fixture_record(root)


def near_mcp_prefix_operation(root: Path) -> None:
    path = root / "mcp" / "surface.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(
            {"operations": ["schema.describe", "schema.describe.all"]}, indent=2
        )
        + "\n",
        encoding="utf-8",
    )
    write_fixture_record(root)


def near_reader_sibling_crate(root: Path) -> None:
    path = root / "crates" / "planet-package-evil" / "src" / "frame.rs"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text('const MAGIC: &[u8] = b"V4PKG001";\n', encoding="utf-8")
    git(root, "add", "-A")
    write_fixture_record(root)


# The smallest real violation of each check's rule, shaped so a wrong comparison accepts it: an
# extra baseline a count of six would not notice, a directory where a file is required, uppercase
# extensions, a sibling path sharing the root's prefix, a schema bump, a status with trailing
# whitespace, a three-digit ticket, a lowercased field label, a status with a suffix, a moved
# citation, an unaccounted invariant, a misplaced colon, a wrong heading depth, an altered marker,
# a sibling source column, a miscounted input, an abbreviated commit, a permitted-prefix operation
# and a sibling crate name. Every entry is a genuine violation that must be refused.
NEAR_MISS = (
    ("baselines_present", near_extra_baseline, "baseline patches, found 7"),
    ("governance_files", near_governance_template_directory, "missing tickets/TEMPLATE.md"),
    ("source_exclusion", near_movie_uppercase_suffix, "source movie is tracked in the index"),
    ("output_roots", near_output_sibling_prefix, "output path escapes the project root"),
    ("fixture_freshness", near_stale_fixture, "absent: target/debug/swf-import"),
    (
        "format_magics",
        near_magic_schema_bump,
        "unowned package magic 'V4PKG002' (second format)",
    ),
    ("ledger_valid", near_ledger_status_whitespace, "status 'present ' is not one of"),
    ("commit_refs", near_commit_short_ticket, "subject has no TICKET-NNNN reference"),
    ("baseline_blocks", near_block_lowercase_field, "H5: missing Exit test:"),
    (
        "scope_accounting",
        near_scope_status_suffix,
        "H3: no status row in SCOPE-ACCOUNTING.md",
    ),
    ("plan_errata", near_erratum_citation_moved, "no longer cites"),
    (
        "cell_schema",
        near_schema_invariant_unaccounted,
        "I-2: the schema proposal does not account for this invariant",
    ),
    ("cell_program", near_program_label_punctuation, "P-1: missing its 'Owner' part"),
    ("cell_media", near_media_heading_depth, "M-4: no '## M-4' section"),
    ("cell_stream", near_stream_marker_altered, "the decision document never says it is a"),
    ("ruling_index", near_ruling_index_wrong_source, "but the source is"),
    (
        "selftest_record",
        near_record_input_count,
        "cannot be rebuilt from its own results",
    ),
    ("ledger_binding", near_ledger_binding_abbreviated, "names a commit that does not carry it"),
    ("mcp_surface", near_mcp_prefix_operation, "exposes 'schema.describe.all'"),
    (
        "duplicate_reader",
        near_reader_sibling_crate,
        "parses the package frame outside the planet-package reader",
    ),
    ("addon_parity", mutate_addon_statement_capitalised, "no longer recorded verbatim"),
    (
        "legacy_formats",
        mutate_legacy_near_miss,
        "legacy-unregistered: `shploingus.recipe/33`",
    ),
    (
        "debug_console",
        near_debug_console_refusal_discarded,
        "does not require the debug console",
    ),
    ("unit_kind", near_unit_kind_missing, "unit-kind-missing"),
    ("authority_log", near_authority_row_malformed, "authority-row-malformed"),
)


SELFTEST_LOCK_WAIT_SECONDS = 30
SELFTEST_LOCK_ATTEMPTS = 7


def prepare_workspace(work: Path) -> None:
    """Clear a leftover workspace, or refuse **by name** instead of waiting for a marker.

    An interrupted run can leave the directory behind, and removal can fail while another
    process holds a file inside it. This waits a bounded time for the holder to let go, then
    refuses with a code a caller can match on: a refusal is an answer, and an absent `RESULT:`
    line must never be mistaken for a run still in progress. No record is written and no
    scenario is run when this refuses, and the refusal says exactly that.
    """
    import time

    for attempt in range(SELFTEST_LOCK_ATTEMPTS):
        if not work.exists():
            break
        remove_tree(work)
        if not work.exists():
            break
        if attempt + 1 < SELFTEST_LOCK_ATTEMPTS:
            print(
                f"  waiting for {work} to be released "
                f"({attempt + 1} of {SELFTEST_LOCK_ATTEMPTS - 1}, "
                f"up to {SELFTEST_LOCK_WAIT_SECONDS} s)",
                flush=True,
            )
            time.sleep(SELFTEST_LOCK_WAIT_SECONDS // (SELFTEST_LOCK_ATTEMPTS - 1))
    if work.exists():
        raise GateError(
            f"selftest-staging-in-use: {work} is still held; another selftest is running or an "
            "interrupted one left the directory behind. No record was written and no checks "
            "were run"
        )
    try:
        work.mkdir(parents=True)
    except OSError as exc:
        raise GateError(f"selftest-staging-unwritable: {work}: {exc}") from exc


def discard_fixture(path: Path) -> None:
    """A scenario's result is in the record by the time this runs; its tree is dead weight.

    `command_selftest` already removes the whole workspace in its `finally`, so no fixture is
    kept for post-mortem. Removing each one as its scenario ends keeps peak disk at roughly one
    fixture instead of one per scenario, which matters on a nearly full volume.
    """
    remove_tree(path)


def command_selftest(project_root: Path) -> int:
    work = project_root / "target" / "port-gate-selftest"
    try:
        prepare_workspace(work)
    except GateError as exc:
        # **A refusal prints a marker.** A run that did nothing must never look like a run still
        # in progress to a waiter: the code is matchable and the count is zero.
        print(f"REFUSED selftest_did_not_run: {exc}")
        print("RESULT: REFUSED (selftest did not run; 0 scenarios)")
        return 2

    failures: list[str] = []
    records: list[dict] = []
    print(f"port_gate selftest: fixtures under {work}", flush=True)

    try:
        for name, mutate, expected_failure in SELFTEST_SCENARIOS:
            fixture = work / name
            problems: list[str] = []
            failed: set[str] = set()
            try:
                build_fixture(project_root, fixture)
                if mutate is not None:
                    mutate(fixture)
                results = run_checks(fixture)
                failed = {check for check, _patch, errs in results if errs}
                problems = [p for _check, _patch, errs in results for p in errs]
            except GateError as exc:
                failed = {"gate_error"}
                problems = [f"gate error: {exc}"]
            ok = (not failed) if expected_failure is None else (expected_failure in failed)
            if not ok:
                if expected_failure is None:
                    failures.append(f"{name}: expected a clean fixture, failed {sorted(failed)}")
                else:
                    failures.append(
                        f"{name}: expected {expected_failure!r} to fail, failing checks "
                        f"were {sorted(failed) or 'none'}"
                    )
            unnamed = [
                marker
                for marker in SELFTEST_PROBLEM_MARKERS.get(name, ())
                if not any(marker in problem for problem in problems)
            ]
            if unnamed:
                ok = False
                failures.append(f"{name}: the refusal does not name {unnamed!r}")
            records.append(
                {
                    "scenario": name,
                    "expected_failure": expected_failure,
                    "failing_checks": sorted(failed),
                    "problems": [normalise_problem(line) for line in problems[:10]],
                    "pass": ok,
                }
            )
            verdict = "PASS" if ok else "FAIL"
            expected = expected_failure or "no failure"
            print(f"  {verdict} {name:<34} expected: {expected}")
            if expected_failure is not None or not ok:
                for problem in problems[:6]:
                    print(f"       - {problem}")
            discard_fixture(fixture)

        covered = {check for check, _mutate, _message in SWEEP}
        quiet = {check for check, _mutate in SILENCE}
        decoys = {check for check, _mutate in DECOY}
        near = {check for check, _mutate, _message in NEAR_MISS}
        unproven = [
            name
            for name, _function, _patch in CHECKS
            if name not in covered
            or name not in quiet
            or name not in decoys
            or name not in near
        ]
        records.append(
            {
                "scenario": "sweep_covers_every_check",
                "expected_failure": None,
                "failing_checks": [],
                "problems": [
                    f"no violation, silence, decoy and near-miss set proves {name} inspects its "
                    "own rule"
                    for name in unproven
                ],
                "pass": not unproven,
            }
        )
        print(
            f"  {'PASS' if not unproven else 'FAIL'} sweep_covers_every_check"
            f"{'':<15} {len(SWEEP)} violations, {len(SILENCE)} silences, "
            f"{len(DECOY)} decoys, {len(NEAR_MISS)} near misses, {len(CHECKS)} checks"
        )
        if unproven:
            failures.append(f"sweep_covers_every_check: unproven {unproven}")

        for check, mutate, expected in SWEEP:
            fixture = work / f"sweep-{check}"
            problems: list[str] = []
            failed: set[str] = set()
            ok = False
            try:
                build_fixture(project_root, fixture)
                mutate(fixture)
                enabled = run_checks(fixture)
                failed = {name for name, _patch, errs in enabled if errs}
                own = [p for name, _patch, errs in enabled if name == check for p in errs]
                fired = [p for p in own if expected in p]
                elsewhere = [
                    p
                    for name, _patch, errs in enabled
                    if name != check
                    for p in errs
                    if expected in p
                ]
                disabled = run_checks(fixture, skip=frozenset({check}))
                residual = [
                    p for _name, _patch, errs in disabled for p in errs if expected in p
                ]
                ok = bool(fired) and not elsewhere and not residual
                problems = fired[:1] or own[:2] or [f"{check} did not refuse the violation"]
                if elsewhere:
                    problems.append(
                        f"the wording came from another check, so it proves nothing about "
                        f"{check}: {elsewhere[0]}"
                    )
                if residual:
                    problems.append(
                        f"the wording survived with {check} disabled, so {check} does not own "
                        f"it: {residual[0]}"
                    )
            except GateError as exc:
                failed = {"gate_error"}
                problems = [f"gate error: {exc}"]
            if not ok:
                failures.append(f"sweep_{check}: {problems[-1]}")
            records.append(
                {
                    "scenario": f"sweep_{check}",
                    "expected_failure": check,
                    "failing_checks": sorted(failed),
                    "problems": [normalise_problem(line) for line in problems[:6]],
                    "pass": ok,
                }
            )
            print(
                f"  {'PASS' if ok else 'FAIL'} sweep_{check:<28} refused by {check}, silent "
                "when disabled"
            )
            for problem in problems[:3]:
                print(f"       - {problem}")
            discard_fixture(fixture)

        for check, mutate in SILENCE:
            fixture = work / f"silent-{check}"
            problems: list[str] = []
            failed: set[str] = set()
            broke: list[str] = []
            ok = False
            try:
                build_fixture(project_root, fixture)
                mutate(fixture)
                results = run_checks(fixture)
                failed = {name for name, _patch, errs in results if errs}
                broke = sorted(failed - {check})
                own = [p for name, _patch, errs in results if name == check for p in errs]
                ok = not own and bool(broke)
                problems = own[:2]
                if not broke:
                    problems.append(
                        f"the neighbour mutation broke nothing, so {check} staying quiet proves "
                        "nothing"
                    )
            except GateError as exc:
                problems = [f"gate error: {exc}"]
            if not ok:
                failures.append(f"silent_{check}: {problems[-1]}")
            records.append(
                {
                    "scenario": f"silent_{check}",
                    "expected_failure": None,
                    "failing_checks": sorted(failed),
                    "problems": [normalise_problem(line) for line in problems[:6]],
                    "pass": ok,
                }
            )
            print(
                f"  {'PASS' if ok else 'FAIL'} silent_{check:<27} quiet while "
                f"{', '.join(broke) if broke else 'nothing'} failed"
            )
            for problem in problems[:3]:
                print(f"       - {problem}")
            discard_fixture(fixture)

        for check, mutate in DECOY:
            fixture = work / f"decoy-{check}"
            problems: list[str] = []
            failed: set[str] = set()
            ok = False
            try:
                build_fixture(project_root, fixture)
                mutate(fixture)
                results = run_checks(fixture)
                failed = {name for name, _patch, errs in results if errs}
                own = [p for name, _patch, errs in results if name == check for p in errs]
                ok = not failed
                problems = own[:2] or [
                    f"{name} refused an innocent fixture"
                    for name in sorted(failed)
                    if name != check
                ][:2]
            except GateError as exc:
                problems = [f"gate error: {exc}"]
            if not ok:
                failures.append(f"decoy_{check}: {problems[-1]}")
            records.append(
                {
                    "scenario": f"decoy_{check}",
                    "expected_failure": None,
                    "failing_checks": sorted(failed),
                    "problems": [normalise_problem(line) for line in problems[:6]],
                    "pass": ok,
                }
            )
            print(
                f"  {'PASS' if ok else 'FAIL'} decoy_{check:<28} symptom present, rule intact, "
                f"{'silent' if ok else 'refused'}"
            )
            for problem in problems[:3]:
                print(f"       - {problem}")
            discard_fixture(fixture)

        for check, mutate, expected in NEAR_MISS:
            fixture = work / f"near-{check}"
            problems: list[str] = []
            failed: set[str] = set()
            ok = False
            try:
                build_fixture(project_root, fixture)
                mutate(fixture)
                results = run_checks(fixture)
                failed = {name for name, _patch, errs in results if errs}
                own = [p for name, _patch, errs in results if name == check for p in errs]
                fired = [p for p in own if expected in p]
                elsewhere = [
                    p
                    for name, _patch, errs in results
                    if name != check
                    for p in errs
                    if expected in p
                ]
                ok = bool(fired) and not elsewhere
                problems = fired[:1] or own[:2] or [
                    f"{check} accepted the near-miss, so its comparison is looser than its rule"
                ]
                if elsewhere:
                    problems.append(f"the wording came from another check: {elsewhere[0]}")
            except GateError as exc:
                problems = [f"gate error: {exc}"]
            if not ok:
                failures.append(f"near_{check}: {problems[-1]}")
            records.append(
                {
                    "scenario": f"near_{check}",
                    "expected_failure": check,
                    "failing_checks": sorted(failed),
                    "problems": [normalise_problem(line) for line in problems[:6]],
                    "pass": ok,
                }
            )
            print(
                f"  {'PASS' if ok else 'FAIL'} near_{check:<29} near-miss refused by {check}"
            )
            for problem in problems[:3]:
                print(f"       - {problem}")
            discard_fixture(fixture)
    finally:
        try:
            remove_tree(work)
        except OSError:
            print(f"  warning: could not fully remove {work}")

    identity = fixture_identity(project_root)
    record = build_record(records, identity)
    out = project_root / RECORD_PATH
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(serialise_record(record), encoding="utf-8")

    print()
    for failure in failures:
        print(f"  - {failure}")
    print(f"record: {out.relative_to(project_root)} (fixture {identity})", flush=True)
    if failures:
        print(f"RESULT: FAIL ({len(failures)} scenarios)", flush=True)
        return 1
    print(
        f"RESULT: PASS ({record['passed']} of {record['scenarios']} scenarios)",
        flush=True,
    )
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="port drift gate")
    parser.add_argument(
        "command",
        nargs="?",
        default="check",
        choices=("check", "selftest"),
        help="check = verify this repository, selftest = prove the gate refuses bad states",
    )
    parser.add_argument(
        "--root",
        default=str(PROJECT_ROOT),
        help="repository root to check (default: this checkout)",
    )
    args = parser.parse_args(argv)
    root = Path(args.root).resolve()
    try:
        if args.command == "selftest":
            return command_selftest(root)
        return command_check(root)
    except GateError as exc:
        print(f"port_gate: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

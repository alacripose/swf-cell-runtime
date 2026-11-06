# TICKET-0101 - Fixture freshness is proved by the gate, not remembered

**Goal (quoted).** "Make fixture freshness enforced by the repository's own gate rather than
remembered by a person." - mission brief, 2026-11-06. Recorded as a goal, not as owner words
(AGENTS section 13).

**Artifact.** `tools/port_gate.py` (the `fixture_freshness` check, the
`fixture_without_importer_refused` scenario and `SELFTEST_PROBLEM_MARKERS`), `tools/fixture_drift.py`,
the regenerated `artifacts/redacted-test-results/port-gate-selftest.json`, and the two source lines
the new check exposed (`crates/planet-package/src/texels.rs`,
`crates/planet-client/src/approximation.rs`).

**Exit test.** `python tools/fixture_drift.py` exits 0 with `held: 8 recipes regenerated twice in
clean rooms, 68 files identical to generated/ by sha256`; `python tools/port_gate.py check` exits 0
with `fixture_freshness` PASS; a one-byte append to `generated/swf2/swf2.frame` makes that command
exit 1 with `drift swf2/swf2.frame: tree <sha256> != fresh <sha256>`; `python tools/port_gate.py
selftest` exits 0 with 141 of 141 scenarios, and `fixture_without_importer_refused` records the
`no comparison was performed` line naming `target/debug/swf-import` and its build command.

**Refuses.** A gate that certifies a fixture it did not regenerate; an exit 2 read as a verdict; the
drift tool's findings parsed or reworded; a scenario proven by exit code without its wording; a
recipe or file dropped to keep the gate fast.

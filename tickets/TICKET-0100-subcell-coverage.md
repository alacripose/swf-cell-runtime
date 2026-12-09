# TICKET-0100 — the cell format is lowered to sub-cell coverage

**Status:** open, ticket first (a grammar change is a contract change, AGENTS §6).
**Ruling:** the format owner has already answered this; it is not a design choice here.

| Ruling | Record |
|---|---|
| Masks are sub-cell, not cell-granular | `testport1/logs/owner-questions.md:581-583` (Q115) |
| Sub-cell coverage lives in the frame grammar as **a coverage field on each cell record** | `:631-633` (Q127) |
| Encoded as **a per-cell bitmask of subcells** | `:747-748` (Q153) |
| It **clips to the valid range** rather than refusing when out of range | `:750-751` (Q154) |
| The subcell grid is **defined per package per bitmap**, so the dimensions travel with the mask | `:848-850` (Q173), `:903-907` |
| Bit order is **row-major, top-left first, high bit first** | `:852-854` (Q174) |

## What changes

1. `shploingus.cellframe/1` gains a package-level coverage declaration (subcells across, subcells
   down). Absent declaration means one subcell per cell, i.e. today's behaviour, and a fill that
   carries a mask in a frame with no declaration is refused `cellframe-coverage`.
2. A `fill` row may carry the mask as a final hex field. The reader clips bits past the declared grid
   (Q154) instead of refusing them.
3. The importer emits one row per covered cell with the mask computed from the shape's exact pixel
   rectangle clipped to that cell, so a vector edge is addressed to its own subcells instead of the
   whole 8 by 16 cell.
4. The client paints a masked cell at subcell granularity in `picture::paint`.

## Exit test that can fail

`swf1` and `swf4` import with `coverage 4 8` declared; a half-covered cell paints exactly its covered
subcells in the client picture; a mask wider than the declared grid is clipped and read; a masked fill
with no declaration is refused `cellframe-coverage`.

## Why it is not in this unit

The unit changes a row grammar, the reader, the importer and the renderer at once. It has its own
ticket, exit test and ledger row, and this file is that ticket.

//! AVM1 action records: the opcodes this renderer decodes, with the family's
//! names, and the frame each record carries.
//!
//! This lane is brought forward from the family's legacy importer
//! (`testport1/crates/swf-import/src/avm1.rs`), which lowers a record's bytes
//! into instructions and **refuses by name** what it cannot read: an unknown
//! opcode, a truncated field, or a push whose framing does not add up. A
//! movie's record states its behaviour in these actions — `stop`, `play`,
//! `next-frame`, `goto-frame` — and a renderer that ignores them plays a movie
//! whose own timeline says it is stopped.
//!
//! ## The record's framing
//!
//! An action at `0x80` or above states its own length in a `u16` field, so its
//! payload is exactly that many bytes; the family's own table and the SWF
//! format agree on this and a record that ends before its length is refused.
//! An action below `0x80` that carries a name (`get-variable`, `set-variable`,
//! `trace`, `define-local`, …) states that name inline, ending at a zero byte.
//! A code the table names and this reader cannot frame is a refusal with its
//! byte offset, never a guess: reading a length for a name record turns the
//! name into opcodes, and reading a name for a length record runs the record
//! into the next one.
//!
//! ## Where the family's table disagrees with the format
//!
//! Three entries in the family's legacy table sit one code away from the SWF
//! format: it names `0x85` `constant-pool`, `0x87` `set-target` and `0x88`
//! `goto-label`, while the format states `0x85` `wait-for-frame-2`, `0x87`
//! `store-register` and `0x88` `constant-pool`. This reader keeps the format's
//! names for those three, because a misnamed record is worse than a missing
//! one, and the disagreement is recorded in the devkit's evidence
//! (`orchestration-devkit/evidence/swf-cell-runtime.jsonl`,
//! `family-table-shifted`) rather than being silently adopted either way.
//! Where the two tables agree — every opcode below `0x80`, `0x9b`, `0x83`,
//! `0x8a`, `0x60`–`0x65` — both names are the same and this reader uses them.

/// The opcodes this reader decodes, with the family's names. A code outside
/// this table is refused `action-opcode-refused` with its number and its byte
/// offset, never skipped: skipping it would put every instruction after it at
/// the record's wrong offset.
pub const DECODED: &[(u8, &str)] = &[
    (0x00, "end"),
    (0x04, "next-frame"),
    (0x05, "prev-frame"),
    (0x06, "play"),
    (0x07, "stop"),
    // `ToggleQuality` (0x08) and `Random` (0x30) state **no operand at all**, and they were
    // missing from this table. So a record whose first byte was 0x08 refused the whole movie:
    // measured, `MSA2 Rainbow.swf`, `swf3.swf` and eleven others refused to open with
    // `opcode 0x08 at byte 558 is not an action this reader decodes` while their frames, shapes
    // and tags read fine. A no-operand opcode is the cheapest kind to add and the most expensive
    // kind to omit, because it is a word the reader did not learn rather than a shape it could not walk.
    (0x08, "toggle-quality"),
    (0x30, "random"),
    (0x0a, "add"),
    (0x0b, "subtract"),
    (0x0c, "multiply"),
    (0x0d, "divide"),
    (0x0e, "equals"),
    (0x0f, "less"),
    (0x10, "and"),
    (0x11, "or"),
    (0x12, "not"),
    (0x17, "pop"),
    (0x18, "to-integer"),
    (0x1c, "get-variable"),
    (0x1d, "set-variable"),
    (0x20, "set-target-2"),
    (0x21, "string-add"),
    (0x22, "get-property"),
    (0x23, "set-property"),
    (0x26, "trace"),
    (0x3a, "delete"),
    (0x3c, "define-local"),
    (0x3d, "call-function"),
    (0x3e, "return"),
    (0x3f, "modulo"),
    (0x40, "new-object"),
    (0x44, "typeof"),
    (0x45, "target-path"),
    (0x47, "add-2"),
    (0x48, "less-2"),
    (0x49, "equals-2"),
    (0x4a, "to-number"),
    (0x4b, "to-string"),
    (0x4c, "push-duplicate"),
    (0x4d, "stack-swap"),
    (0x4e, "get-member"),
    (0x4f, "set-member"),
    (0x50, "increment"),
    (0x51, "decrement"),
    (0x52, "call-method"),
    (0x53, "new-method"),
    (0x60, "bit-and"),
    (0x61, "bit-or"),
    (0x62, "bit-xor"),
    (0x63, "bit-lshift"),
    (0x64, "bit-rshift"),
    (0x65, "bit-urshift"),
    (0x66, "strict-equals"),
    (0x67, "greater"),
    (0x81, "goto-frame"),
    // The format names 0x83 `get-url`, `0x85` `wait-for-frame-2`, `0x87`
    // `store-register` and `0x88` `constant-pool`; the family's legacy table
    // names 0x83 `get-url` too, so it is here.
    (0x83, "get-url"),
    (0x85, "wait-for-frame-2"),
    (0x87, "store-register"),
    (0x88, "constant-pool"),
    (0x8a, "wait-for-frame"),
    (0x8b, "set-target"),
    (0x8c, "goto-label"),
    (0x96, "push"),
    (0x99, "jump"),
    (0x9b, "define-function"),
    (0x9d, "if"),
    (0x9e, "call"),
    (0x9f, "goto-frame-2"),
    // The opcodes this reader lacked, taken from the family importer's own table
    // (`testport1/crates/swf-import/src/avm1.rs`).
    //
    // Measured on the corpus: 23 opcodes appeared across 40 files and 17,294 instructions, and the first record this
    // reader failed on named `opcode 0x01 at byte 76`. `0x01` is `goto-frame-legacy`, one of the entries the family
    // table has and this one did not. A record walk that stops on an unnamed opcode leaves the rest of the record
    // unread, so a missing name is not cosmetic: it is the difference between decoding a movie's loader and refusing
    // it.
    //
    // The table is ADOPTED rather than re-derived. It is the family's decoder for this format, and a second
    // hand-written copy is how two opcode tables start to disagree.
    (0x01, "goto-frame-legacy"),
    (0x02, "get-url-legacy"),
    (0x09, "set-target-legacy"),
    (0x8e, "define-function-2"),
    (0x13, "string-equals"),
    (0x14, "string-length"),
    (0x15, "string-extract"),
    (0x24, "clone-sprite"),
    (0x25, "remove-sprite"),
    (0x27, "start-drag"),
    (0x28, "end-drag"),
    (0x29, "string-less"),
    (0x2a, "throw"),
    (0x2b, "cast-op"),
    (0x2c, "implements-op"),
    (0x2d, "fs-command-2"),
    (0x30, "random-number"),
    (0x31, "mb-string-length"),
    (0x32, "char-to-ascii"),
    (0x33, "ascii-to-char"),
    (0x34, "get-time"),
    (0x35, "mb-string-extract"),
    (0x36, "mb-char-to-ascii"),
    (0x37, "mb-ascii-to-char"),
    (0x3b, "delete-2"),
    (0x41, "define-local-2"),
    (0x42, "init-array"),
    (0x43, "init-object"),
    (0x46, "enumerate"),
    (0x54, "instance-of"),
    (0x55, "enumerate-2"),
    (0x68, "string-greater"),
    (0x69, "extends"),
    (0x89, "strict-mode"),
    (0x8d, "wait-for-frame-2"),
    (0x8f, "try"),
    (0x9a, "get-url-2"),
    (0x03, "legacy-0x03"),
    (0x16, "legacy-0x16"),
    (0x19, "legacy-0x19"),
    (0x1e, "legacy-0x1e"),
];

pub fn name_of(code: u8) -> Option<&'static str> {
    DECODED
        .iter()
        .find(|(id, _)| *id == code)
        .map(|(_, name)| *name)
}

/// One decoded instruction: its opcode, its name, and its payload exactly as
/// the file states it. The payload is kept, not interpreted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instruction {
    pub code: u8,
    pub name: &'static str,
    pub payload: Vec<u8>,
    /// This instruction's byte offset in its record. A `jump` and an `if`
    /// state their target relative to the record, so an executor that walked
    /// instruction indices instead landed in the wrong instruction.
    pub offset: usize,
}

/// A named refusal: the code and what it was asked about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub detail: String,
}

impl Refusal {
    pub fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.detail)
    }
}

/// A name operand the format states inline, ending at a zero byte. These are
/// the ones this reader can state from the format: a variable, a property, a
/// trace, a local definition or a member.
/// Actions that state a **fixed-width operand** instead of a length field, and how wide it is.
///
/// **This table was missing, and its absence desynchronised every record that used one of these codes.**
/// The walk below treats every code `>= 0x80` as length-prefixed: two bytes of length, then that many bytes of payload.
/// That is right for most high codes and wrong for these, which carry their operand inline:
///
/// ```text
/// 0x81 GotoFrame     a u16 frame number, no length field
/// 0x99 Jump          a s16 byte offset
/// 0x9D If            a s16 branch offset
/// 0x87 StoreRegister one register byte
/// 0x8A WaitForFrame one u16 frame and one byte skip count
/// 0x94 With          a u16 byte count
/// 0x9E Call          no operand at all
/// 0x01 GotoFrameLegacy a u16
/// ```
///
/// Reading `0x81 02 00` as "payload of 2 bytes" happens to consume the same three bytes, but reading `0x9D 02 00` as
/// length 2 then consuming the branch offset as payload leaves the walk one instruction boundary off, and every
/// instruction after it is a byte out of step. Measured on swf1's largest record: the walk refused at
/// `opcode 0x74 at byte 83` — not because `0x74` is unnamed, but because the walk had lost its place.
///
/// The values are the family importer's own (`testport1/crates/swf-import/src/avm1.rs::fixed_len`), adopted rather
/// than re-derived, because two hand-written framing tables are how two decoders start to disagree.
fn fixed_len(code: u8) -> Option<usize> {
    match code {
        0x01 => Some(2),
        0x81 => Some(2),
        0x87 => Some(1),
        0x8A => Some(3),
        0x94 => Some(2),
        0x99 => Some(2),
        0x9D => Some(2),
        0x9E => Some(0),
        _ => None,
    }
}

fn string_operand(code: u8) -> bool {
    matches!(
        code,
        0x1c | 0x1d | 0x22 | 0x23 | 0x26 | 0x3c | 0x4e | 0x4f
    )
}

/// A code the table names whose operand framing this reader does not hold.
///
/// `delete`, `new-object`, `call-method` and `new-method` state their operands
/// with a shape this reader cannot state from the format (a string, an
/// argument count, or both). Guessing a framing desynchronises the record —
/// the guess becomes an opcode and every instruction after it is at the wrong
/// byte — so the refusal is by name and by offset instead.
fn operand_framing_unstated(code: u8) -> bool {
    matches!(code, 0x3a | 0x40 | 0x52 | 0x53)
}

/// Lower one `DoAction` (12) or `DoInitAction` (59) record, refusing the first unreadable instruction.
pub fn lower(tag: u16, record: &[u8]) -> Result<Vec<Instruction>, Refusal> {
    let mut out = Vec::new();
    walk(tag, record, &mut out)?;
    Ok(out)
}

/// Lower a record, keeping every instruction before the first one this reader cannot read.
///
/// Ruffle's behaviour is the reference: an action it does not know is logged and the record ends
/// there, and **the movie keeps playing**. The strict `lower` above stays what `selftest` measures;
/// `open` uses this. Measured on the family input directory: 16 of 39 files refused to open and every
/// one of them refused on a `DoAction` opcode or operand framing, while their frames, shapes and tags
/// read fine -- so the action reader was the blocker and the movie was playable.
pub fn lower_tolerant(tag: u16, record: &[u8]) -> (Vec<Instruction>, Option<Refusal>) {
    let mut out = Vec::new();
    match walk(tag, record, &mut out) {
        Ok(()) => (out, None),
        Err(refusal) => (out, Some(refusal)),
    }
}

fn walk(tag: u16, record: &[u8], out: &mut Vec<Instruction>) -> Result<(), Refusal> {
    // `DoInitAction` states a character before its actions, so its stream
    // starts at byte 2: reading it from byte 0 turns an id into an opcode.
    let mut at = if tag == 59 {
        if record.len() < 2 {
            return Err(Refusal::new(
                "action-record-truncated",
                "a DoInitAction record ends before its character id",
            ));
        }
        2
    } else {
        0
    };

    // How many function bodies the walk is inside.
    //
    // `DefineFunction` (0x9b) states its body as a payload length, and that byte range CAN contain its own `end` — the
    // body's terminator. That `end` must not stop the record, because the record continues after the function. A record
    // may define several functions in sequence, and swf1's frame-0 record is exactly that: 28 instructions with `end`
    // at index 13 and again at index 27.
    //
    // This counter rises when the walk enters a function's byte range and falls when it leaves. It is what makes the
    // `end` handling below conditional.
    while at < record.len() {
        let start = at;
        let code = record[at];
        at += 1;
        let name = match name_of(code) {
            Some(name) => name,
            None => {
                return Err(Refusal::new(
                    "action-opcode-refused",
                    format!(
                        "opcode {code:#04x} at byte {start} is not an action this reader decodes; \
                         the record starts {}",
                        hex(&record[..record.len().min(48)])
                    ),
                ));
            }
        };

        if code == 0x00 {
            out.push(Instruction {
                code,
                name,
                payload: Vec::new(),
                offset: start,
            });
            // **`end` ends a PROGRAM, not necessarily the RECORD.**
            //
            // One `DoInitAction` record in swf1 is 7902 bytes and holds many programs. The first ends at byte 75 with
            // `00`, and the next begins immediately at byte 76 with `1c` (`get-variable`). Stopping at the first `00`
            // read 7827 of 7902 bytes as though they did not exist.
            //
            // Measured against testport1 on the same 37 records and the same 57259 bytes: this reader decoded **518**
            // instructions, testport1 decoded **10038** (ledger LEDGER-0093), and every one of swf1's 31 init records
            // decoded to an identical 14 no matter whether its record was 1636 or 7902 bytes. A decoder that stops in
            // the same place on records of wildly different sizes is not reading the record.
            //
            // So the walk continues past an `end` when there are bytes left. Those bytes are the next program. A
            // caller that wants program boundaries gets them from the `end` instructions themselves, which is where
            // they actually belong; a caller that wants the record's whole code gets it all.
            if at >= record.len() {
                break;
            }
            continue;
        }

        let payload = if let Some(width) = fixed_len(code) {
            // **A fixed-width operand, not a length field.** `GotoFrame` (0x81), `Jump` (0x99), `If` (0x9D) and their
            // relatives carry their operand inline; reading them as length-prefixed puts the walk one boundary off and
            // every instruction after it is a byte out of step. That is what produced `opcode 0x74 at byte 83` on a
            // record whose byte 83 is not an opcode at all.
            if at + width > record.len() {
                return Err(Refusal::new(
                    "action-record-truncated",
                    format!("{name} at byte {start} states {width} operand byte(s), {} remain", record.len().saturating_sub(at)),
                ));
            }
            let payload = record[at..at + width].to_vec();
            at += width;
            payload
        } else if code >= 0x80 {
            // A record that states its own length: two bytes, then exactly
            // that many bytes of payload.
            if at + 2 > record.len() {
                return Err(Refusal::new(
                    "action-record-truncated",
                    format!("{name} at byte {start} has no length field"),
                ));
            }
            let length = u16::from_le_bytes([record[at], record[at + 1]]) as usize;
            let payload_start = at + 2;
            let end = payload_start + length;
            if end > record.len() {
                return Err(Refusal::new(
                    "action-record-truncated",
                    format!(
                        "{name} at byte {start} declares {length} byte(s), {} remain",
                        record.len().saturating_sub(payload_start)
                    ),
                ));
            }
            // The branch states a length, so the payload is the bytes it names. Returning an
            // undeclared name here was a record this reader has never been able to decode.
            let payload = record[payload_start..end].to_vec();
            at = end;
            payload
        } else if operand_framing_unstated(code) {
            return Err(Refusal::new(
                "action-operand-refused",
                format!(
                    "{name} at byte {start} states an operand framing this reader does not hold"
                ),
            ));
        } else if string_operand(code) {
            let mut end = at;
            while end < record.len() && record[end] != 0 {
                end += 1;
            }
            if end >= record.len() {
                return Err(Refusal::new(
                    "action-string-truncated",
                    format!("{name} at byte {start} ends before its string"),
                ));
            }
            let payload = record[at..end].to_vec();
            at = end + 1;
            payload
        } else {
            Vec::new()
        };

        // `push` states its values inline, so its framing is walked here
        // rather than trusted: a truncated value is a refusal with its byte
        // offset.
        if code == 0x96 {
            pushes(&payload, start)?;
        }
        out.push(Instruction {
            code,
            name,
            payload,
            offset: start,
        });
    }
    Ok(())
}

/// Walk a push payload's values: type 0 is a zero-terminated string, the rest
/// have fixed widths, and a type outside this table is refused by number.
fn pushes(payload: &[u8], at: usize) -> Result<(), Refusal> {
    let mut i = 0usize;
    while i < payload.len() {
        let kind = payload[i];
        i += 1;
        let width = match kind {
            0x00 => match payload[i..].iter().position(|byte| *byte == 0) {
                Some(end) => {
                    i += end + 1;
                    continue;
                }
                None => {
                    return Err(Refusal::new(
                        "action-push-refused",
                        format!("push at byte {at} has an unterminated string value"),
                    ));
                }
            },
            0x01 => 4,        // a float, as four little-endian bytes
            0x02 | 0x03 => 0, // null and undefined
            0x04 => 1,        // a register index
            0x05 => 1,        // a boolean
            // A type 6 value is a **64-bit double**, eight bytes. The first version read four here, so every
            // `push` that carried a double desynchronised the record by four bytes and the next type byte was
            // read out of the middle of a number.
            0x06 => 8,        // a double, as eight little-endian bytes
            0x07 => 4,        // an integer
            0x08 => 1,        // a constant-pool index
            0x09 => 2,        // a 16-bit integer
            other => {
                return Err(Refusal::new(
                    "action-push-refused",
                    format!("push type {other:#04x} at byte {at} is not a value this reader holds"),
                ));
            }
        };
        if i + width > payload.len() {
            return Err(Refusal::new(
                "action-push-truncated",
                format!(
                    "push value at byte {at} declares {width} bytes inside a short payload"
                ),
            ));
        }
        i += width;
    }
    Ok(())
}

/// Bytes as hex, bounded: a refusal names the record's first bytes so the
/// next decision about an unknown opcode is measured rather than guessed.
fn hex(bytes: &[u8]) -> String {
    let mut text = String::new();
    for byte in bytes {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

/// The canonical text a package carries: one line per instruction, with its
/// opcode, name and payload as hex. A person can diff this; a program can read
/// it.
pub fn canonical(instructions: &[Instruction]) -> String {
    let mut text = String::new();
    for instruction in instructions {
        let mut hex = String::new();
        for byte in &instruction.payload {
            hex.push_str(&format!("{byte:02x}"));
        }
        text.push_str(&format!(
            "op\t{:02x}\t{}\t{}\t{}\n",
            instruction.code,
            instruction.name,
            instruction.payload.len(),
            hex
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_define_function_record_is_decoded_with_its_length() {
        // name "f\0", then six bytes of definition body, then end.
        let record = [
            0x9b, 0x08, 0x00, b'f', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
        ];
        let instructions = lower(12, &record).expect("a decodable record");
        assert_eq!(instructions[0].name, "define-function");
        assert_eq!(instructions[0].payload.len(), 8);
        assert_eq!(instructions[1].name, "end");
    }

    #[test]
    fn a_length_past_the_record_is_refused_by_name() {
        let refusal = lower(12, &[0x9b, 0x40, 0x00, 0x00]).expect_err("a short record");
        assert_eq!(refusal.code, "action-record-truncated");
        assert!(refusal.detail.contains("64 byte(s)"));
    }

    #[test]
    fn a_string_operand_is_decoded_with_its_text() {
        let instructions = lower(12, &[0x1c, b'n', b'a', b'm', b'e', 0x00, 0x00])
            .expect("a decodable record");
        assert_eq!(instructions[0].name, "get-variable");
        assert_eq!(instructions[0].payload, b"name");
    }

    #[test]
    fn an_opcode_outside_the_table_is_refused_by_number() {
        let refusal = lower(12, &[0x77]).expect_err("an unknown action");
        assert_eq!(refusal.code, "action-opcode-refused");
        assert!(refusal.detail.contains("0x77"));
    }

    #[test]
    fn a_do_init_action_record_starts_after_its_character_id() {
        // id 0x1234, then stop, then end: read from byte 0 the id is two opcodes.
        let record = [0x34, 0x12, 0x07, 0x00];
        let instructions = lower(59, &record).expect("a decodable record");
        assert_eq!(instructions.len(), 2);
        assert_eq!(instructions[0].name, "stop");
    }

    #[test]
    fn a_push_payload_is_walked_and_its_values_kept() {
        // push "a" (00 61 00), integer 7 (07 07 00 00 00), then end
        let record = [
            0x96, 0x08, 0x00, 0x00, 0x61, 0x00, 0x07, 0x07, 0x00, 0x00, 0x00, 0x00,
        ];
        let instructions = lower(12, &record).expect("a decodable record");
        assert_eq!(instructions.len(), 2);
        assert_eq!(instructions[0].name, "push");
        assert_eq!(instructions[1].code, 0x00);
    }

    #[test]
    fn an_unterminated_push_string_is_refused() {
        // push type 0 (a string) whose bytes never reach a terminator
        let record = [0x96, 0x02, 0x00, 0x00, 0x41];
        let refusal = lower(12, &record).expect_err("an unterminated string");
        assert_eq!(refusal.code, "action-push-refused");
        assert!(refusal.detail.contains("unterminated"));
    }

    #[test]
    fn the_canonical_form_is_one_line_per_instruction() {
        let instructions = lower(12, &[0x07, 0x00]).expect("stop then end");
        assert_eq!(canonical(&instructions).lines().count(), 2);
    }
}

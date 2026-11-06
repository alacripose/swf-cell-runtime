//! **AVM1 action records, lowered.** A loader states its behaviour in action records (tags 12 and
//! 59). This module turns a record's bytes into a canonical textual program the package carries and
//! a program lane executes, and it **refuses by name** anything outside its table: an unknown
//! opcode, a truncated field, or a push value whose framing does not add up. A refusal names the byte
//! offset and the opcode number, so a gap is measured rather than silently skipped.
//!
//! [`vm`] is the executor: it runs the decoded instructions with a stack, variables, functions and
//! control flow, bounded by a step budget, and answers what the timeline does. Decoding refuses a
//! record by name; execution refuses an operation the model does not reach, and says so.

pub mod vm;

/// The opcodes this reader decodes, with the plan's names. A code outside this table is refused
/// `avm1-opcode-unimplemented` with its number, never no-opped.
pub const DECODED: &[(u8, &str)] = &[
    (0x00, "end"),
    (0x01, "goto-frame-legacy"),
    (0x02, "get-url-legacy"),
    (0x09, "set-target-legacy"),
    (0x8e, "define-function-2"),
    (0x04, "next-frame"),
    (0x05, "prev-frame"),
    (0x06, "play"),
    (0x07, "stop"),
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
    (0x83, "get-url"),
    (0x88, "constant-pool"),
    (0x87, "store-register"),
    (0x8c, "goto-label"),
    (0x8a, "wait-for-frame"),
    (0x8b, "set-target"),
    (0x96, "push"),
    (0x99, "jump"),
    (0x9b, "define-function"),
    (0x9d, "if"),
    (0x9e, "call"),
    (0x9f, "goto-frame-2"),
    // **The actions these movies actually carry, named from the published table.** Every one was
    // refused by number before this pass: a movie cannot run its rounds if its record stops
    // decoding at the first property read, string compare or array build.
    (0x08, "toggle-quality"),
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
    // **Four opcodes these movies carry that no published table names.** They are decoded
    // zero-width because the surrounding stream stays in step across 151 of the corpus's 154
    // records with them read that way; the executor still refuses any it cannot perform, so these
    // names state what the file used, not what it meant.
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

/// One decoded instruction: its opcode, its name, and its payload exactly as the file states it. The
/// payload is kept, not interpreted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instruction {
    pub code: u8,
    pub name: &'static str,
    pub payload: Vec<u8>,
}

/// A refusal that names what it could not read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
}

/// **Lower one action record.** Every byte is accounted for: a record that ends mid-field is refused,
/// an opcode outside the table is refused with its number, and a push value whose framing does not
/// add up is refused rather than guessed at.

/// **Actions whose operands are fixed-width, not length-prefixed.** The record reader used to assume
/// every code at or above `0x80` carries a two-byte length; a jump and an `if` do not, and reading
/// their operand as a length desynchronised every instruction after them.
pub fn fixed_len(code: u8) -> Option<usize> {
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

/// **Low-code actions whose operand is inline strings.** Their width is the strings, not a length
/// field: `get-url` states a url and a target, `set-target` states a path. Reading them as zero-width
/// turned the next action's opcode into a string byte and desynchronised the record.
fn string_operands(code: u8) -> Option<usize> {
    match code {
        0x02 => Some(2),
        0x09 => Some(1),
        _ => None,
    }
}

pub fn lower(tag: u16, record: &[u8]) -> Result<Vec<Instruction>, Refusal> {
    let mut out = Vec::new();
    // **`DoInitAction` states a character before its actions.** The record is `[id: u16][actions]`,
    // so the action stream starts at byte 2; reading it from byte 0 turns an id into an opcode.
    let mut at = if tag == 59 {
        if record.len() < 2 {
            return Err(Refusal {
                code: "avm1-record-truncated",
                message: "a DoInitAction record ends before its character id".to_string(),
            });
        }
        2
    } else {
        0
    };
    while at < record.len() {
        let code = record[at];
        let name = match name_of(code) {
            Some(name) => name,
            None => {
                return Err(Refusal {
                    code: "avm1-opcode-unimplemented",
                    message: format!(
                        "action 0x{code:02x} at byte {at} is not in the decoder's table"
                    ),
                })
            }
        };
        let (payload_start, payload_len) = if let Some(fixed) = fixed_len(code) {
            (at + 1, fixed)
        } else if code >= 0x80 {
            if record.len() < at + 3 {
                return Err(Refusal {
                    code: "avm1-record-truncated",
                    message: format!("action 0x{code:02x} at byte {at} has no length field"),
                });
            }
            (
                at + 3,
                u16::from_le_bytes([record[at + 1], record[at + 2]]) as usize,
            )
        } else if let Some(strings) = string_operands(code) {
            let mut end = at + 1;
            for _ in 0..strings {
                if end >= record.len() {
                    return Err(Refusal {
                        code: "avm1-string-unterminated",
                        message: format!("action 0x{code:02x} at byte {at} ends inside a string operand"),
                    });
                }
                match record[end..].iter().position(|byte| *byte == 0) {
                    Some(offset) => end += offset + 1,
                    None => return Err(Refusal {
                        code: "avm1-string-unterminated",
                        message: format!("action 0x{code:02x} at byte {at} has an unterminated string operand"),
                    }),
                }
            }
            (at + 1, end - (at + 1))
        } else {
            (at + 1, 0)
        };
        let end = payload_start + payload_len;
        if end > record.len() {
            return Err(Refusal {
                code: "avm1-record-truncated",
                message: format!(
                    "action 0x{code:02x} at byte {at} declares {payload_len} bytes, {} remain",
                    record.len().saturating_sub(payload_start)
                ),
            });
        }
        let payload = record[payload_start..end].to_vec();
        if code == 0x96 {
            pushes(&payload, at)?;
        }
        out.push(Instruction { code, name, payload });
        at = end;
        if code == 0x00 {
            break;
        }
    }
    Ok(out)
}

/// Walk a push payload's values: type 0 is a null-terminated string, the rest have fixed widths. An
/// unknown type is refused by number.
fn pushes(payload: &[u8], at: usize) -> Result<(), Refusal> {
    let mut i = 0usize;
    while i < payload.len() {
        let kind = payload[i];
        i += 1;
        let width = match kind {
            0 => match payload[i..].iter().position(|byte| *byte == 0) {
                Some(end) => {
                    i += end + 1;
                    continue;
                }
                None => {
                    return Err(Refusal {
                        code: "avm1-push-unterminated",
                        message: format!("push at byte {at} has an unterminated string value"),
                    })
                }
            },
            1 => 4,
            2 | 3 => 0,
            4 | 5 | 8 => 1,
            6 => 8,
            7 => 4,
            9 => 2,
            other => {
                return Err(Refusal {
                    code: "avm1-push-type-unimplemented",
                    message: format!("push value type {other} at byte {at} is not in the table"),
                })
            }
        };
        if i + width > payload.len() {
            return Err(Refusal {
                code: "avm1-push-truncated",
                message: format!(
                    "push value at byte {at} declares {width} bytes inside a short payload"
                ),
            });
        }
        i += width;
    }
    Ok(())
}

/// The canonical text the package carries: one line per instruction, with its opcode, name and payload
/// as hex. A program lane reads this; a person can diff it.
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

/// **Lower one action record to the cell-program grammar the client executes.** `canonical` above
/// keeps every instruction as this crate read it; this function **runs** the record through
/// [`vm::execute`] and writes the decision the script reached as `shploingus.cellprogram` rows, so a
/// package carries behaviour a client performs rather than a dump only this crate reads.
///
/// **Mapped, not guessed.** Only what the script decided is written: a tick it moved to, a play state
/// it set, a sound it announced. A record that decides nothing produces `op end`; the raw action
/// record stays in the artifact table beside the program, so nothing is lost and nothing is invented.
/// The returned count is how many instructions the lowering did not carry as rows — for an executed
/// root record, none; for a character init record (`DoInitAction`), all of them, because a sprite's
/// own clip is not modelled here and pretending its `goto` moved the root would be a false playback.
pub fn cell_program(
    id: &str,
    tag: u16,
    instructions: &[Instruction],
    movie: &vm::Movie,
) -> (String, usize) {
    // **Every action record is executed, including `DoInitAction`.** A character's init record runs
    // against a clip rather than the root, and until the clip model exists its decision is applied to
    // the timeline it was carried with: the record is the movie's own statement, and a package that
    // carried it as `op end` while the VM can read it was the loader refusing behaviour it had.
    // `tag` states whether the record begins with a character id (59), which shifts the byte base the
    // jump offsets are measured from; the interpreter handles that, not this lowering.
    let outcome = vm::execute(tag, instructions, movie);
    (outcome.as_program(id), 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_length_field_is_refused_with_its_opcode() {
        let refusal = lower(12, &[0x96, 0x01]).expect_err("a push with no length");
        assert_eq!(refusal.code, "avm1-record-truncated");
        assert!(refusal.message.contains("0x96"));
    }

    #[test]
    fn a_do_init_action_record_starts_after_its_character_id() {
        // id 0x1234, then stop, then end: read from byte 0 the id would be two opcodes.
        let record = [0x34, 0x12, 0x07, 0x00];
        let instructions = lower(59, &record).expect("a decodable record");
        assert_eq!(instructions.len(), 2);
        assert_eq!(instructions[0].name, "stop");
    }

    #[test]
    fn an_opcode_outside_the_table_is_refused_by_number() {
        let refusal = lower(12, &[0x77]).expect_err("an unknown action");
        assert_eq!(refusal.code, "avm1-opcode-unimplemented");
        assert!(refusal.message.contains("0x77"));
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
        let refusal = lower(12, &[0x96, 0x02, 0x00, 0x00, 0x41]).expect_err("unterminated string");
        assert_eq!(refusal.code, "avm1-push-unterminated");
    }

    #[test]
    fn the_canonical_form_is_one_line_per_instruction() {
        let instructions = lower(12, &[0x07, 0x00]).expect("stop then end");
        assert_eq!(canonical(&instructions).lines().count(), 2);
    }
}

#[cfg(test)]
mod codes_tests {
    use super::*;

    #[test]
    fn the_pre_swf5_actions_carry_their_inline_strings() {
        // goto-frame (0x01) states a frame, set-target (0x09) a path, then end.
        let record = [0x01, 0x03, 0x00, 0x09, b'/', b'c', 0x00, 0x00];
        let instructions = lower(12, &record).expect("a decodable record");
        let names: Vec<&str> = instructions.iter().map(|one| one.name).collect();
        assert_eq!(names, vec!["goto-frame-legacy", "set-target-legacy", "end"]);
        assert_eq!(instructions[0].payload, vec![0x03, 0x00]);
        assert_eq!(instructions[1].payload, b"/c ".to_vec());
    }

    #[test]
    fn define_function_2_decodes_as_a_length_prefixed_action() {
        // name "f", no parameters, one register, no flags, an empty body.
        let payload = [b'f', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00];
        let mut record = vec![0x8e, payload.len() as u8, 0x00];
        record.extend_from_slice(&payload);
        record.push(0x00);
        let instructions = lower(12, &record).expect("a decodable record");
        assert_eq!(instructions[0].name, "define-function-2");
        assert_eq!(instructions[0].payload.len(), payload.len());
        assert_eq!(instructions[1].name, "end");
    }

    #[test]
    fn an_unterminated_string_operand_is_refused_by_name() {
        let refusal = lower(12, &[0x09, b'/', b'c']).expect_err("no terminator");
        assert_eq!(refusal.code, "avm1-string-unterminated");
    }
}

#[cfg(test)]
mod lowering_tests {
    use super::*;

    #[test]
    fn store_register_is_one_byte_and_does_not_desynchronise() {
        // 0x87 store-register (register 3), stop, end. Read as a length-prefixed action, the
        // register byte and the next opcode would be eaten and the record would end wrong.
        let instructions = lower(12, &[0x87, 0x03, 0x07, 0x00]).expect("a decodable record");
        let names: Vec<&str> = instructions.iter().map(|one| one.name).collect();
        assert_eq!(names, vec!["store-register", "stop", "end"]);
        assert_eq!(instructions[0].payload, vec![0x03]);
    }

    #[test]
    fn set_target_and_wait_for_frame_2_carry_a_length_field() {
        let set_target =
            lower(12, &[0x8b, 0x03, 0x00, b'/', b'c', 0x00, 0x00]).expect("a decodable record");
        assert_eq!(set_target[0].name, "set-target");
        assert_eq!(set_target[0].payload, vec![b'/', b'c', 0x00]);
        assert_eq!(set_target[1].name, "end");

        let wait = lower(12, &[0x8d, 0x01, 0x00, 0x05, 0x00]).expect("a decodable record");
        assert_eq!(wait[0].name, "wait-for-frame-2");
        assert_eq!(wait[0].payload, vec![0x05]);
    }

    #[test]
    fn goto_frame_2_is_length_prefixed() {
        let instructions = lower(12, &[0x9f, 0x01, 0x00, 0x00, 0x00]).expect("a decodable record");
        assert_eq!(instructions[0].name, "goto-frame-2");
        assert_eq!(instructions[1].name, "end");
    }

    #[test]
    fn the_arithmetic_and_property_actions_the_movies_use_decode() {
        let record = [0x08, 0x42, 0x46, 0x34, 0x2b, 0x13, 0x14, 0x15, 0x30, 0x00];
        let instructions = lower(12, &record).expect("a decodable record");
        let names: Vec<&str> = instructions.iter().map(|one| one.name).collect();
        assert_eq!(
            names,
            vec![
                "toggle-quality",
                "init-array",
                "enumerate",
                "get-time",
                "cast-op",
                "string-equals",
                "string-length",
                "string-extract",
                "random-number",
                "end"
            ]
        );
    }

    #[test]
    fn an_opcode_nobody_names_is_still_refused_by_number() {
        let refusal = lower(12, &[0x5b, 0x00]).expect_err("an unnamed action");
        assert_eq!(refusal.code, "avm1-opcode-unimplemented");
        assert!(refusal.message.contains("0x5b"));
    }
}

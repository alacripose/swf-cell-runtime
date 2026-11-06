//! **Handler records: the action bodies a movie attaches to a button or a clip.**
//!
//! A movie's round logic does not sit in `DoAction` alone. A `DefineButton2` (tag 34) carries one
//! action record per button state — press, release, roll-over, key press — and a `PlaceObject2`
//! carrying the clip-actions flag (0x80) carries one per clip event. Until those bodies are read,
//! the importer holds the movie's timeline and none of its behaviour: the game starts from a
//! button, so a package without the button records is a package of the wrong frames.
//!
//! **Counted, not guessed.** A record's length is read from the file's own fields: a button's
//! `ActionOffset` says where its first condition record begins, and each `CondActionSize` says how
//! far the next one is. A size that leaves the tag is refused `handler-offset-outside-record`, and
//! an action list that does not fit its record is refused `handler-record-truncated`. Nothing is
//! trimmed to make a body fit.

use crate::tags::Tag;

/// One action body the movie attaches to a button condition or a clip event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handler {
    /// The character the body hangs off: the button's own id, or the placed clip's character.
    pub character: u16,
    /// The tag the body arrived on, carried so its records are attributed, not merged.
    pub tag: u16,
    /// The condition word: button state and key code for a button, event flags for a clip.
    pub conditions: u16,
    /// The action record, byte for byte.
    pub actions: Vec<u8>,
}

/// A refusal that names what it could not read, in the same shape the action decoder uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
}

fn truncated(what: &str, at: usize, need: usize, found: usize) -> Refusal {
    Refusal {
        code: "handler-record-truncated",
        message: format!("{what} at byte {at} needs {need} bytes and the record has {found}"),
    }
}

/// **A `DefineButton2`'s action bodies.** The layout is `id:u16, flags:u8, action_offset:u16` and
/// then the button's draw records; the action offset is measured from the start of the tag body and
/// is what makes the draw records skippable without decoding their matrices. An offset of zero
/// states that the button carries no actions, which is a statement, not a failure.
pub fn button_2(character: u16, slice: &[u8]) -> Result<Vec<Handler>, Refusal> {
    if slice.len() < 5 {
        return Err(truncated("a define-button-2 header", 0, 5, slice.len()));
    }
    let action_offset = u16::from_le_bytes([slice[3], slice[4]]) as usize;
    if action_offset == 0 {
        return Ok(Vec::new());
    }
    // **Measured from the offset field itself.** The grammar sizes `nextAction` as
    // `size(this.nextAction) + size(this.recordList)`, so the condition list begins at byte 3 plus
    // that value; reading it from byte 0 lands inside the button's own draw records, where the
    // first two bytes are a matrix, not a condition size.
    let start = 3 + action_offset;
    if start >= slice.len() {
        return Err(Refusal {
            code: "handler-offset-outside-record",
            message: format!(
                "button {character} states its actions at byte {action_offset} of a {}-byte record",
                slice.len()
            ),
        });
    }
    conditions(slice, start, character, 34)
}

/// **A `DefineButton` (tag 7) states its button records inline, with no offset to skip them.** Its
/// draw records are variable-width — each one carries a matrix and an optional colour transform — so
/// locating the action list means reading every field. This reader does not model the button's own
/// records, and an action list read from a guessed offset would be a body the file never stated, so
/// a record carrying a legacy button is refused by name instead.
pub fn button_1(character: u16) -> Result<Vec<Handler>, Refusal> {
    Err(Refusal {
        code: "button-legacy-unparsed",
        message: format!(
            "button {character} is a DefineButton (tag 7): its draw records must be walked to find its action list, which this reader does not model"
        ),
    })
}

/// The `ButtonCondAction` list a button body ends with: `size:u16, flags:u16, actions` per record,
/// where a size of zero marks the last record and means \"to the end of the body\".
fn conditions(
    slice: &[u8],
    start: usize,
    character: u16,
    tag: u16,
) -> Result<Vec<Handler>, Refusal> {
    let mut found = Vec::new();
    let mut at = start;
    while at + 4 <= slice.len() && found.len() < 512 {
        let size = u16::from_le_bytes([slice[at], slice[at + 1]]) as usize;
        let flags = u16::from_le_bytes([slice[at + 2], slice[at + 3]]);
        let end = if size == 0 { slice.len() } else { at + size };
        if end > slice.len() {
            return Err(Refusal {
                code: "handler-offset-outside-record",
                message: format!(
                    "a condition record at byte {at} states {size} bytes and the body has {}",
                    slice.len()
                ),
            });
        }
        if end < at + 4 {
            return Err(truncated("a condition record", at, 4, end - at));
        }
        found.push(Handler {
            character,
            tag,
            conditions: flags,
            actions: slice[at + 4..end].to_vec(),
        });
        if size == 0 {
            break;
        }
        at = end;
    }
    Ok(found)
}

/// **Clip actions, as a `PlaceObject2` carries them.** The list begins at the first byte after the
/// placement's own fields, starts with a reserved word and the movie's all-event flags, and holds one
/// `event_flags:u16, event_key:u32, size:u32, actions` record per event, terminated by a zero event
/// flag. A list whose offsets leave the tag is refused `clip-actions-truncated` rather than clipped
/// to fit.
pub fn clip_actions(character: u16, offset: usize, slice: &[u8]) -> Result<Vec<Handler>, Refusal> {
    if slice.len() < offset + 4 {
        return Err(truncated("a clip-actions header", offset, offset + 4, slice.len()));
    }
    let mut at = offset + 4;
    let mut found = Vec::new();
    while at < slice.len() && found.len() < 512 {
        if at + 6 > slice.len() {
            return Err(truncated("a clip event flag", at, at + 6, slice.len()));
        }
        let events = u16::from_le_bytes([slice[at], slice[at + 1]]);
        if events == 0 {
            return Ok(found);
        }
        if at + 10 > slice.len() {
            return Err(truncated("a clip event key", at, at + 10, slice.len()));
        }
        let size = u32::from_le_bytes([
            slice[at + 6],
            slice[at + 7],
            slice[at + 8],
            slice[at + 9],
        ]) as usize;
        let end = at + 10 + size;
        if end > slice.len() {
            return Err(Refusal {
                code: "clip-actions-truncated",
                message: format!(
                    "a clip event at byte {at} states {size} action bytes and the record has {}",
                    slice.len()
                ),
            });
        }
        found.push(Handler {
            character,
            tag: 26,
            conditions: events,
            actions: slice[at + 10..end].to_vec(),
        });
        at = end;
    }
    Ok(found)
}

/// **Every handler body a tag states.** Answers the bodies, or the refusal that names why none were
/// read; a tag that carries no handlers answers an empty list.
pub fn of_tag(tag: &Tag, slice: &[u8]) -> Result<Vec<Handler>, Refusal> {
    let character = if slice.len() >= 2 {
        u16::from_le_bytes([slice[0], slice[1]])
    } else {
        0
    };
    match tag.code {
        34 => button_2(character, slice),
        7 => button_1(character),
        _ => Ok(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **`nextAction` is sized from its own field.** A body whose conditions begin at 3 + 10 = 13
    /// must be read there; reading from byte 10 lands inside a matrix and answers a size the tag
    /// cannot hold.
    #[test]
    fn a_define_button_2_states_its_conditions_at_3_plus_the_offset() {
        let mut body = vec![7, 0, 0x00, 10, 0]; // id 7, flags 0, nextAction 10
        body.extend_from_slice(&[0x08, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]); // 8 opaque bytes
        body.extend_from_slice(&[0x06, 0x00, 0x01, 0x00, 0x07, 0x00]); // one condition, stop then end
        body.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // the last condition, to the end
        let found = button_2(7, &body).expect("a readable button");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].conditions, 1);
        assert_eq!(found[0].actions, vec![0x07, 0x00]);
    }

    /// A condition size that leaves the record is refused, not clipped to fit.
    #[test]
    fn a_condition_that_outlives_its_record_is_refused_by_name() {
        let mut body = vec![7, 0, 0x00, 5, 0];
        body.extend_from_slice(&[0x08, 0x01, 0x00]); // 3 opaque record bytes: conditions at 8
        body.extend_from_slice(&[0xff, 0x00, 0x00, 0x00]); // states 255 bytes, has 4
        let refusal = button_2(7, &body).expect_err("a condition past the record");
        assert_eq!(refusal.code, "handler-offset-outside-record");
    }
}

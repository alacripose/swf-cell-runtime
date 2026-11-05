//! The mount receipt, in the shape `secure-shell` vendors as `surface.mount/2`: a receipt about a
//! push, carrying `surface`, `sequence`, `digest`, `state`, `windows`, `at`. No field is added to it.
//!
//! There is one path through this module and it parses the payload by the kind's own reader, so a
//! frame carrying a row or key its grammar does not define is refused before any receipt exists. No
//! lenient scan is kept beside it.
//!
//! **A `code` frame is admitted** (owner ruling, 2026-11-05, `tickets/TICKET-0081-swf-runs.md`): its
//! payload is a canonical cell program, read by [`Program::parse`], and its receipt names the program
//! and carries no windows. A code payload that is not a program is refused with the program reader's
//! own code, so a declaration or a truncated artifact is never mounted as behaviour.

use planet_shell_ledger::sha256;

use crate::frame::{frame_digest, Frame, Kind, Refusal};
use crate::program::Program;
use crate::surface::Surface;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub surface: String,
    pub sequence: u64,
    pub digest: String,
    pub state: String,
    pub windows: u32,
    pub at: u64,
}

/// Mount a frame and answer with its receipt: a declaration by its surface grammar, a code frame by
/// the program reader.
pub fn mount(
    frame: &Frame,
    surface: &str,
    sequence: u64,
    previous_sequence: u64,
    at: u64,
) -> Result<Receipt, Refusal> {
    if sequence != previous_sequence + 1 {
        return Err(Refusal::MountSequence {
            previous: previous_sequence,
            found: sequence,
        });
    }
    if frame.kind == Kind::Code {
        let text = std::str::from_utf8(&frame.payload).map_err(|error| Refusal::Program {
            code: "program-encoding",
            message: format!(
                "the code payload is not UTF-8 at byte {}: {error}",
                error.valid_up_to()
            ),
        })?;
        let program = Program::parse(text).map_err(|refusal| Refusal::Program {
            code: refusal.code(),
            message: refusal.message(),
        })?;
        if program.id != surface {
            return Err(Refusal::Program {
                code: "program-identity",
                message: format!(
                    "the caller names {surface:?} and the payload declares {:?}",
                    program.id
                ),
            });
        }
        return Ok(Receipt {
            surface: program.id,
            sequence,
            digest: sha256::hex(&frame_digest(&frame.encode())),
            state: "loaded".to_string(),
            windows: 0,
            at,
        });
    }
    let parsed = Surface::parse(&frame.payload)?;
    if parsed.id != surface {
        return Err(Refusal::SurfaceSchema {
            found: format!("surface {:?}", parsed.id),
        });
    }
    if parsed.windows.is_empty() {
        return Err(Refusal::SurfaceWindows { found: 0 });
    }
    Ok(Receipt {
        surface: parsed.id,
        sequence,
        digest: sha256::hex(&frame_digest(&frame.encode())),
        state: "loaded".to_string(),
        windows: parsed.windows.len() as u32,
        at,
    })
}

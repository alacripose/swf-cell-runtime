//! **The approximation refusal: a cell grid is never a stand-in for art.**
//!
//! A cell is eight by sixteen pixels of paper and one glyph. That is what a *text* row is, and it is
//! the whole of this client's picture lane. Where a frame states that content or animation exists - a
//! sprite with no display list, a shape with no drawn record, artwork whose fills carry a palette of
//! their own - the cell grid can only approximate it, and a viewer would see something that was never
//! in the file. The client draws the picture the file states or it names why it will not.
//!
//! **Two statements make a frame art, and both are the package's own.** An absence says content the
//! source has is not carried at all. More than one declared colour says the fills are shape art the
//! importer sampled into cells; a single-colour page is the one picture the grid represents exactly,
//! so a page is still drawn and a painting is refused.
//!
//! **The refusal is by name, and it draws nothing.** `cell-approximation` names the frame, how many
//! payloads the package states it does not carry and how many colours the frame declares. A refusal
//! that still painted the approximation would be the stand-in it exists to stop.

use planet_package::CellFrame;

/// The code a refused approximation is reported under.
pub const CODE: &str = "cell-approximation";

/// The refusal: its code and the message that names what was not approximated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub code: &'static str,
    pub message: String,
}

/// **Refuse to paint a low-resolution cell approximation.**
///
/// `Ok(())` means every mark this frame carries is cell-native - paper and glyphs, or one flat page
/// colour - so the cell grid is the picture the file states. `Err` means the frame declares art or
/// animation the grid cannot represent, and the caller draws nothing rather than a stand-in.
pub fn refuse(frame: &CellFrame) -> Result<(), Refused> {
    let art = frame.colours.len() > 1;
    if frame.absences.is_empty() && !art {
        return Ok(());
    }
    let mut why: Vec<String> = Vec::new();
    if !frame.absences.is_empty() {
        let named: Vec<String> = frame
            .absences
            .iter()
            .map(|absence| format!("{} {} ({})", absence.kind, absence.id, absence.reason))
            .collect();
        why.push(format!(
            "{} visual payload{} it does not carry: {}",
            frame.absences.len(),
            if frame.absences.len() == 1 { "" } else { "s" },
            named.join(", ")
        ));
    }
    if art {
        why.push(format!(
            "{} colours of its own, so its fills are shape art the cell grid can only approximate",
            frame.colours.len()
        ));
    }
    Err(Refused {
        code: CODE,
        message: format!(
            "frame {} states {}; a cell grid is not art, so nothing is drawn",
            frame.id,
            why.join("; and ")
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame document laid out the way a package lays one out: the streamed sections come before
    /// the format header, separated by the blank line the last section ends on, and the frame
    /// header the bindings address follows it.
    fn frame(id: &str, sections: &str, colours: &str) -> CellFrame {
        let text = format!(
            "shploingus.cellframe/1\nframe\t{id}\n\twindow\tmain\n\tcols\t42\n\trows\t18\n\torder\t10\n\trequires\tnone\n{colours}{sections}"
        );
        CellFrame::parse(&text).expect("a readable frame")
    }

    fn with_sections(id: &str, sections: &str) -> CellFrame {
        let text = format!(
            "{sections}\n\
             shploingus.cellframe/1\nframe\t{id}\n\twindow\tmain\n\tcols\t42\n\trows\t18\n\torder\t10\n\trequires\tnone\n"
        );
        CellFrame::parse(&text).expect("a readable frame")
    }

    #[test]
    fn a_frame_of_paper_and_glyphs_is_drawn_as_cells() {
        assert_eq!(refuse(&frame("MAP-0001", "", "")), Ok(()));
    }

    #[test]
    fn a_frame_whose_art_is_not_carried_is_refused_by_name() {
        let refused = refuse(&with_sections(
            "MAP-0007",
            "[absence]\nsprite\t371\tno-display-list\tcellframe::malformed-record\n",
        ))
        .expect_err("art the package states it does not carry is not approximated");
        assert_eq!(refused.code, "cell-approximation");
        assert!(refused.message.contains("MAP-0007"), "{}", refused.message);
        assert!(refused.message.contains("371"), "{}", refused.message);
        assert!(refused.message.contains("no-display-list"), "{}", refused.message);
    }
}

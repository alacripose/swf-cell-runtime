//! `DefineText` (tag 11) and `DefineText2` (tag 33): a static text block, read so it can be drawn.
//!
//! **Why this module exists.** Measured over the corpus: **22 of 41 files** carry a text tag and every one of them was
//! reported `text-not-played` — the reader saw the tag, returned early, and the characters were never parsed. That is the
//! largest single fidelity gap in the renderer, and it was invisible because the reason code was a constant string that named
//! the gap without ever saying what the tag held.
//!
//! The format is ported from `docs/ruffle-master/swf/src/read.rs:1577` (`read_define_text` / `read_text_record`), which is the
//! family's standards reference.
//!
//! **A text block is not a string.** It is one or more **records**, each stating a font, a colour, an offset, a height and a
//! run of `(glyph_index, advance)` pairs. The indices address the glyph table of the font the record names, and a glyph is
//! itself a shape — the same vocabulary `shape::parse` already decodes. So drawing text is: read the records, look up the
//! font, draw each glyph's shape at the pen position the advances move.

use crate::reader::Bits;

/// One run of glyphs drawn with one font, colour, offset and height.
#[derive(Clone, Debug, PartialEq)]
pub struct TextRecord {
    /// The font this run draws with. `None` keeps the previous record's font, which the format allows.
    pub font_id: Option<u16>,
    /// `None` keeps the previous record's colour.
    pub rgba: Option<[u8; 4]>,
    pub x_offset: Option<i32>,
    pub y_offset: Option<i32>,
    pub height: Option<u16>,
    /// `(glyph index in the font's table, horizontal advance in twips)`.
    pub glyphs: Vec<(u32, i32)>,
}

/// A static text block: where it sits, and the runs that make it up.
#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    pub id: u16,
    pub matrix: crate::geom::Matrix,
    pub records: Vec<TextRecord>,
}

/// Read a `DefineText` (11) or `DefineText2` (33) body.
///
/// Tag 11 states colours as RGB and tag 33 as RGBA; that is the only difference, which is why `version_two` is one flag rather
/// than two readers.
pub fn read(body: &[u8], version_two: bool) -> Result<Text, crate::swf::Refusal> {
    let mut bits = Bits::new(body);
    let id = bite(bits.read_u16("DefineText.id"))?;
    // The bounds are read to advance the stream. They are the block's extent, not its contents, and the glyph advances below
    // are what actually place each character — so a block whose bounds disagree with its glyphs still draws at the glyphs'
    // positions, which is what Flash does.
    let _bounds = bite(bits.read_rect("DefineText.bounds"))?;
    let matrix = bite(bits.read_matrix("DefineText.matrix"))?;
    let glyph_bits = bite(bits.read_u8("DefineText.glyph-bits"))?;
    let advance_bits = bite(bits.read_u8("DefineText.advance-bits"))?;
    // A width is read into a `u32`/`i32` below, so a field wider than that cannot be framed.
    if glyph_bits as u32 > 32 || advance_bits as u32 > 32 {
        return Err(crate::swf::Refusal::new(
            "text-bit-width-invalid",
            format!("text {id} states {glyph_bits} glyph bits and {advance_bits} advance bits; both must be 32 or fewer"),
        ));
    }

    let mut records: Vec<TextRecord> = Vec::new();
    loop {
        let flags = bite(bits.read_u8("DefineText.flags"))?;
        if flags == 0 {
            // A zero flags byte ends the record list.
            break;
        }
        // **The format reuses bit `0b1000` for two different fields, and Ruffle's own comment says so.**
        //
        // The specification names `0b1000` as "font present". Ruffle marks the same bit as also meaning "height present" and
        // leaves the note `// TODO(Herschel): font_id and height are tied together. Merge them into a struct?`
        // (`swf/src/read.rs:1642`). The order it reads them in is font, then colour, then offsets, then height — and this
        // reads the fields in that same order so the stream stays framed. Guessing a different order desynchronises every
        // record after the first.
        let font_id = if flags & 0b1000 != 0 {
            Some(bite(bits.read_u16("DefineText.font"))?)
        } else {
            None
        };
        let rgba = if flags & 0b100 != 0 {
            Some(if version_two {
                bite(bits.read_rgba("DefineText.colour"))?
            } else {
                bite(bits.read_rgb("DefineText.colour"))?
            })
        } else {
            None
        };
        let x_offset = if flags & 0b1 != 0 {
            Some(bite(bits.read_i16("DefineText.x-offset"))? as i32)
        } else {
            None
        };
        let y_offset = if flags & 0b10 != 0 {
            Some(bite(bits.read_i16("DefineText.y-offset"))? as i32)
        } else {
            None
        };
        let height = if flags & 0b1000 != 0 {
            Some(bite(bits.read_u16("DefineText.height"))?)
        } else {
            None
        };

        let count = bite(bits.read_u8("DefineText.glyph-count"))?;
        let mut glyphs = Vec::with_capacity(count as usize);
        for index in 0..count {
            let glyph = bite(bits.read_bits(glyph_bits as u32, "DefineText.glyph-index"))?;
            let advance = bite(bits.read_signed(advance_bits as u32, "DefineText.glyph-advance"))?;
            let _ = index;
            glyphs.push((glyph, advance));
        }
        records.push(TextRecord {
            font_id,
            rgba,
            x_offset,
            y_offset,
            height,
            glyphs,
        });
    }

    Ok(Text { id, matrix, records })
}

/// Turn a reader error into the movie's own refusal type.
fn bite<T>(result: Result<T, crate::reader::ReadError>) -> Result<T, crate::swf::Refusal> {
    result.map_err(|error| crate::swf::Refusal::new("text-unreadable", error.to_string()))
}

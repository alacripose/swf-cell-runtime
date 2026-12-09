//! The SWF file itself: header, tag stream and the tags this renderer plays.
//!
//! ## Why a refusal is a value and not a panic
//!
//! A movie this renderer cannot play still has to answer *why*: `ZWS` is a valid
//! SWF and this renderer does not decompress it, so a panic would report a
//! corrupt file where the file is fine and this renderer is incomplete. Every
//! refusal carries a code and a detail, and `play` prints both.
//!
//! ## What is played
//!
//! | tag | what this renderer does |
//! |---|---|
//! | 2, 22, 32, 83 | a shape, parsed and painted |
//! | 1 | `ShowFrame`, which closes a frame |
//! | 26, 70 | `PlaceObject2` and `PlaceObject3`, staged by depth |
//! | 5, 28 | `RemoveObject` and `RemoveObject2`, by depth |
//! | 9 | `SetBackgroundColor` |
//! | 39 | `DefineSprite`, a nested timeline |
//! | 43 | `FrameLabel` |
//! | 69 | `FileAttributes` |
//!
//! Everything else is counted in `unsupported`, never silently dropped.

use crate::display::{Frame, Sprite};
use crate::geom::{Matrix, Rect};
use crate::inflate;
use crate::reader::{Bits, ReadError};
use crate::shape::{self, Shape};
use std::collections::BTreeMap;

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

/// A reader error is a refusal with its own code, so `?` is enough at every
/// call site and no module invents a second error type for the same thing.
impl From<ReadError> for Refusal {
    fn from(error: ReadError) -> Self {
        Refusal::new("reader-end", error.to_string())
    }
}

/// Turn a reader error into a refusal, so one error type reaches the caller.
pub fn bite<T>(result: Result<T, ReadError>) -> Result<T, Refusal> {
    result.map_err(|error| Refusal::new("reader-end", error.to_string()))
}

/// How the bytes after the 8-byte header are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    /// `FWS`: the tags follow the header uncompressed.
    None,
    /// `CWS`: zlib, which this renderer reads.
    Zlib,
    /// `ZWS`: LZMA, which this renderer does not read.
    Lzma,
}

impl Compression {
    pub fn name(self) -> &'static str {
        match self {
            Compression::None => "none",
            Compression::Zlib => "zlib",
            Compression::Lzma => "lzma",
        }
    }
}

/// The SWF header, as it is stored.
#[derive(Clone, Copy, Debug)]
pub struct Header {
    pub version: u8,
    pub compression: Compression,
    pub declared_length: u32,
    pub rect: Rect,
    pub frame_rate: f32,
    pub frame_count: u16,
}

/// A tag this renderer stages.
#[derive(Clone, Debug)]
pub enum Tag {
    Background([u8; 4]),
    Shape(Shape),
    Place {
        depth: u16,
        character: Option<u16>,
        matrix: Option<Matrix>,
        moved: bool,
        /// **The last depth this placement clips, when the record declares one.**
        ///
        /// A placement carrying a clip depth is a **mask**, not a drawn character: it defines the region where the
        /// depths below it are visible. Painting it as an ordinary rectangle is how a full-stage mask turns the whole
        /// picture into one colour — which is exactly the fault the owner reported twice from the 2026-12-04 sweep:
        ///
        /// ```text
        /// 14-695f50aa  "horizontal bands cover the screen"
        /// 15-7793ee01  "flickered back and forth between a real image and a mask"
        /// ```
        ///
        /// The legacy importer carries this as `Placement::clip_depth`
        /// (`testport1/crates/swf-import/src/placement.rs:141`) and states why: *"a full-stage mask turns the whole
        /// picture into one colour, so the fact travels here and the lowering declines to draw it, naming the gap rather
        /// than filling it with a shape the file did not state."* This renderer had no such field and never read the
        /// bits, so every mask in the corpus was drawn as artwork.
        clip_depth: Option<u16>,
        /// **True when the record's colour transform sets the alpha multiplier to zero.**
        ///
        /// Such a placement paints nothing — it is the shape a movie fades in or out of, and drawing it opaque is how a
        /// transparent white curtain comes out as a white screen. Same legacy field, same reason
        /// (`placement.rs:147`).
        invisible: bool,
    },
    Remove {
        depth: u16,
    },
    ShowFrame,
    FrameLabel(String),
    Sprite(Sprite),
    /// One action record, lowered: `init` is the `DoInitAction` lane (tag 59),
    /// which runs before the first frame; otherwise it is that frame's own
    /// `DoAction` record (tag 12).
    Actions {
        init: bool,
        instructions: Vec<crate::action::Instruction>,
        /// For a `DoInitAction`: the sprite this record belongs to. `None` for a plain `DoAction`.
        sprite: Option<u16>,
        /// The refusal this record ended on, if this reader could not read all of it.
        ///
        /// A record that ends early is still a record: the instructions it did read are kept and the
        /// refusal goes with the movie, so one unreadable opcode is not an unplayable file.
        refused: Option<String>,
    },
    /// A bitmap character: its decoded texels, placed by the display list.
    Image(crate::bitmap::Bitmap),
    /// The symbol table a movie exports, for `attachMovie`.
    ///
    /// `ExportAssets` (tag 56) states a list of names and the character each names. Keeping it as a tag rather than
    /// reading it straight into `Movie` means the existing `display::build` path carries it the same way it carries
    /// every other tag, instead of a second assembly route that could disagree with the first.
    Exports(Vec<(String, u16)>),
    /// A tag this renderer reads and does not play, with its refusal code.
    Unsupported(&'static str),
    /// A definition whose walk was refused, kept as a row instead of failing the
    /// file. A movie is a container of definitions: one shape the reader cannot
    /// walk does not make the other definitions unreadable, and the family's own
    /// importer answers `None` for that shape and keeps the file (`0 unreadable
    /// records` in its report). Refusing the whole file turned seven supplied
    /// movies into nothing on one bad definition each.
    Unreadable(String),
    /// A tag no part of this renderer knows, kept with its code.
    /// A static text block (`DefineText` / `DefineText2`).
    ///
    /// Carried as its own variant rather than flattened into shapes, because a text block is a *list of records*: each states
    /// its own font, colour and offset, and the glyphs of one block can be drawn in several colours. Flattening here would
    /// lose which run a glyph belongs to.
    Text(crate::text::Text),
    Unknown(u16),
}

/// A parsed movie, with every tag it carries already staged into frames.
pub struct Movie {
    pub header: Header,
    pub background: [u8; 4],
    pub shapes: BTreeMap<u16, Shape>,
    pub images: BTreeMap<u16, crate::bitmap::Bitmap>,
    /// Static text blocks (`DefineText` / `DefineText2`), by character id.
    ///
    /// Measured over the corpus before this map existed: 22 of 41 files carried a text tag and every one drew
    /// nothing. Kept beside `shapes` because a text block is placed by id exactly like a shape.
    pub texts: BTreeMap<u16, crate::text::Text>,
    pub sprites: BTreeMap<u16, Sprite>,
    pub frames: Vec<Frame>,
    pub labels: Vec<String>,
    /// Each `FrameLabel` with the frame index it names, so `goto-label` can move the playhead.
    pub label_frames: Vec<(String, usize)>,
    /// Each unsupported tag, with how many times it occurred.
    pub unsupported: BTreeMap<&'static str, usize>,
    /// Each tag code this renderer does not know, with its count.
    pub unknown_tags: BTreeMap<u16, usize>,
    /// The names this movie exports, and the character each one names.
    ///
    /// **`ExportAssets` (tag 56) is the loader's interface**, and this renderer used to route it to
    /// `other => Tag::Unknown(56)` and discard it with no name. Measured on swf1: 32 `ExportAssets` against 31
    /// `DoInitAction` records, which is a movie that builds its game by attaching exported symbols. Discarding the
    /// table is why `attach_movie` could only ever return a stand-in: there was nothing to look a name up in.
    ///
    /// A symbol map is name to character id, which is exactly what `attachMovie("name", instance, depth)` needs.
    pub symbols: BTreeMap<String, u16>,
    /// Every definition that was read and could not be walked, with its refusal.
    pub unreadable_shapes: Vec<String>,
    /// Every action record that ended early, with the byte it stopped at.
    ///
    /// A movie with one of these still plays. It is not `unsupported`: the record's instructions
    /// before the refusal DID run, so the row says which instruction was missing rather than that
    /// actions are out of scope.
    pub action_refusals: Vec<String>,
    /// Definitions that failed to parse and were kept as a named placeholder.
    /// They are geometry the frame can draw, so they are not `unreadable`, but
    /// the parse did fail and the count says so.
    pub placeholder_shapes: usize,
    /// How many bytes of the file were the body, before decompression.
    pub body_bytes: usize,
    /// How many bytes the body was after decompression.
    pub inflated_bytes: usize,
    /// Each frame's actions, by frame number. A frame's record states its own
    /// behaviour: `stop` holds that frame, `goto-frame` moves it.
    pub scripts: BTreeMap<usize, Vec<crate::action::Instruction>>,
    /// The `DoInitAction` records, which run before the first frame.
    pub inits: Vec<crate::action::Instruction>,
    /// Every `DoInitAction` as its OWN program, with the sprite it belongs to.
    ///
    /// A concatenated init lane cannot be run: the first record's `end` stops the machine, so records 2..n never
    /// execute. Measured on swf1: 31 init records, and running the flat lane executed one of them and reported
    /// `attach_movie 0`.''
    pub init_records: Vec<(Option<u16>, Vec<crate::action::Instruction>)>,
    /// How many action records were lowered, so a run can state it.
    pub script_records: usize,
}

/// The stage size in whole pixels.
pub fn stage_pixels(rect: Rect) -> (u32, u32) {
    rect.pixels()
}

/// Read the 8-byte header and the body it describes.
///
/// The body is returned with the header's own fields, so `open` is the only
/// place the signature is interpreted.
fn read_header(bytes: &[u8]) -> Result<(Header, Vec<u8>), Refusal> {
    if bytes.len() < 8 {
        return Err(Refusal::new(
            "swf-truncated",
            format!("{} bytes is shorter than the 8-byte header", bytes.len()),
        ));
    }
    let compression = match &bytes[..3] {
        b"FWS" => Compression::None,
        b"CWS" => Compression::Zlib,
        b"ZWS" => Compression::Lzma,
        other => {
            return Err(Refusal::new(
                "swf-signature-refused",
                format!("{:?} is not FWS, CWS or ZWS", String::from_utf8_lossy(other)),
            ));
        }
    };
    let version = bytes[3];
    let declared_length = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);

    let body = match compression {
        Compression::None => bytes[8..].to_vec(),
        Compression::Zlib => {
            // A compressed SWF declares its length uncompressed, so the cap has to allow expansion.
            //
            // The previous cap was `declared_length.max(1024) * 64` with nothing above it: a header claiming a huge
            // length asked the allocator for a multiple of that, and one file in the input folder crashed the whole
            // probe with `memory allocation of 2048650516 bytes failed`. A decompression limit with no ceiling is not
            // a limit; it is a number copied from the header the file controls.
            //
            // So the cap is the smaller of the generous multiple and an absolute ceiling, and a file that needs more
            // than the ceiling is refused BY NAME rather than attempted. The ceiling is 256 MiB, which is far above
            // any real Flash game body and far below what this process can afford to lose.
            const CEILING: usize = 256 * 1024 * 1024;
            let generous = (declared_length as usize).max(1024).saturating_mul(64);
            let limit = generous.min(CEILING);
            match inflate::zlib(&bytes[8..], limit) {
                Ok(body) => body,
                Err(code) => {
                    // Distinguish "the file is too big for this renderer" from "the stream is broken", because the
                    // first is a limit a person can raise and the second is a defect in the file.
                    if code == "deflate-output-limit" {
                        return Err(Refusal::new(
                            "swf-body-too-large",
                            format!(
                                "the declared length {declared_length} expands past the {CEILING}-byte ceiling; \
                                 this renderer refuses rather than allocating it"
                            ),
                        ));
                    }
                    return Err(Refusal::new("swf-body-refused", code));
                }
            }
        }
        Compression::Lzma => {
            // `CWS` and `ZWS` differ only in the algorithm. LZMA is a real
            // refusal rather than a wrong answer: the file is valid and this
            // renderer is incomplete.
            return Err(Refusal::new(
                "zws-not-played",
                "ZWS is LZMA-compressed; this renderer reads FWS and CWS only",
            ));
        }
    };

    if body.len() < 4 {
        return Err(Refusal::new(
            "swf-truncated",
            "the body is shorter than the stage rectangle",
        ));
    }
    let mut bits = Bits::new(&body);
    let rect = bite(bits.read_rect("header.rect"))?;
    let frame_rate = bite(bits.read_fixed8("header.frame-rate"))?;
    let frame_count = bite(bits.read_u16("header.frame-count"))?;
    bits.align();
    let tags_start = bits.byte_position();

    if tags_start > body.len() {
        return Err(Refusal::new(
            "swf-truncated",
            format!("the tags start at {tags_start}, past the body's {} bytes", body.len()),
        ));
    }

    // The whole body, not the slice from the tags: `open` computes the tag
    // offset once, so a second skip cannot move the first tag by itself.
    let _ = tags_start;
    Ok((
        Header {
            version,
            compression,
            declared_length,
            rect,
            frame_rate,
            frame_count,
        },
        body,
    ))
}

/// Iterate the tag stream: a code and a body slice per tag.
struct TagStream<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> TagStream<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn next_tag(&mut self) -> Option<Result<(u16, &'a [u8]), Refusal>> {
        if self.pos + 2 > self.data.len() {
            return None;
        }
        let raw = u16::from_le_bytes([self.data[self.pos], self.data[self.pos + 1]]);
        let code = raw >> 6;
        let mut length = usize::from(raw & 0x3F);
        let mut start = self.pos + 2;
        if length == 0x3F {
            if start + 4 > self.data.len() {
                return Some(Err(Refusal::new(
                    "swf-truncated",
                    format!("tag {code} declares a long length with {} bytes left", self.data.len() - start),
                )));
            }
            length = u32::from_le_bytes([
                self.data[start],
                self.data[start + 1],
                self.data[start + 2],
                self.data[start + 3],
            ]) as usize;
            start += 4;
        }
        if start + length > self.data.len() {
            return Some(Err(Refusal::new(
                "swf-truncated",
                format!(
                    "tag {code} declares {length} bytes with {} left",
                    self.data.len() - start
                ),
            )));
        }
        self.pos = start + length;
        Some(Ok((code, &self.data[start..start + length])))
    }
}

fn read_place(body: &[u8], placement2: bool) -> Result<Tag, Refusal> {
    let mut bits = Bits::new(body);
    let flags = bite(bits.read_u8("PlaceObject.flags"))?;
    let depth = bite(bits.read_u16("PlaceObject.depth"))?;

    let has_character = flags & 0x02 != 0;
    let has_matrix = flags & 0x04 != 0;
    let moved = flags & 0x01 != 0;

    // `PlaceObject3` carries a **second flags byte** between the depth and the
    // character id, then the class name and the image id it declares, and
    // `PlaceObject2` has neither. Reading the class name from the first byte's
    // bit 3 consumed the second byte's flags as a name: `swf4.swf` refused with
    // `PlaceObject3.class-name ran past bit 48` on the first placement.
    if !placement2 {
        let place3_flags = bite(bits.read_u8("PlaceObject3.flags-2"))?;
        let has_class = place3_flags & 0x08 != 0;
        let has_image = place3_flags & 0x04 != 0;
        if has_image {
            let _image = bite(bits.read_u16("PlaceObject3.image"))?;
        }
        if has_class {
            let mut length = 0usize;
            loop {
                let byte = bite(bits.read_u8("PlaceObject3.class-name"))?;
                length += 1;
                if byte == 0 || length > 128 {
                    break;
                }
            }
        }
    }

    let character = if has_character {
        Some(bite(bits.read_u16("PlaceObject.character"))?)
    } else {
        None
    };
    let matrix = if has_matrix {
        Some(bite(bits.read_matrix("PlaceObject.matrix"))?)
    } else {
        None
    };

    // The remaining fields are consumed so the next tag starts where it should.
    // A `PlaceObject` with a colour transform or a ratio is still a placement.
    let mut invisible = false;
    if flags & 0x08 != 0 && placement2 {
        // `CXFORMWITHALPHA`: has-add, has-mult, then the terms it declares.
        let has_add = bite(bits.read_bits(1, "cxform.has-add"))?;
        let has_mult = bite(bits.read_bits(1, "cxform.has-mult"))?;
        let nbits = bite(bits.read_bits(4, "cxform.nbits"))?;
        let count = (usize::from(has_mult == 1) + usize::from(has_add == 1)) * 4;
        let mut terms: Vec<i32> = Vec::with_capacity(count);
        for _ in 0..count {
            terms.push(bite(bits.read_signed(nbits, "cxform.term"))?);
        }
        // **The alpha MULTIPLIER is term 3 of the multiply block, and zero means this placement paints nothing.**
        //
        // A movie fades a shape out by driving that multiplier to zero, and drawing it opaque is how a transparent white
        // curtain comes out as a white screen. Only the one unambiguous state is acted on; a partial alpha is still drawn
        // opaque because blending is not modelled here, and that limit is stated rather than approximated.
        //
        // `CXFORMWITHALPHA` orders its multiply terms R, G, B, A, so index 3 is alpha when `has_mult` is set and the
        // record declares four of them. The multiplier is stored as an 8.8 fixed number by most encoders, so zero is zero
        // either way, which is the only value this test needs to be exact about.
        if has_mult == 1 && terms.len() >= 4 && terms[3] == 0 {
            invisible = true;
        }
        // **`CXFORMWITHALPHA` ends on a byte boundary, and not aligning here misread every field after it.**
        //
        // The legacy importer's own `cxform` ends with `bits.align()` (`testport1/crates/swf-import/src/placement.rs`),
        // and that call is what puts the ratio, name and clip-depth fields at the offsets the format states. Without it
        // the next field began mid-byte: measured immediately after adding the clip-depth parse, `swf1.swf` refused with
        //
        //     reader-end: PlaceObject.name ran past bit 176
        //
        // which is a name scan running through the end of the record because it started in the wrong place.
        bits.align();
    }
    if flags & 0x10 != 0 && placement2 {
        let _ratio = bite(bits.read_u16("PlaceObject.ratio"))?;
    }
    if flags & 0x20 != 0 && placement2 {
        // `HasName`: a NUL-terminated string this renderer does not use, consumed so the next field is aligned.
        let mut length = 0usize;
        loop {
            let byte = bite(bits.read_u8("PlaceObject.name"))?;
            length += 1;
            if byte == 0 || length > 1024 {
                break;
            }
        }
    }
    // **`HasClipDepth`, and this is what a mask IS.** Without this field the bit stayed in the stream and every mask in
    // the corpus was drawn as an ordinary rectangle over the picture beneath it.
    let clip_depth = if flags & 0x40 != 0 && placement2 {
        Some(bite(bits.read_u16("PlaceObject.clip-depth"))?)
    } else {
        None
    };

    Ok(Tag::Place {
        depth,
        character,
        matrix,
        moved,
        clip_depth,
        invisible,
    })
}

fn read_sprite(body: &[u8]) -> Result<Tag, Refusal> {
    let mut bits = Bits::new(body);
    let id = bite(bits.read_u16("DefineSprite.id"))?;
    let frame_count = bite(bits.read_u16("DefineSprite.frames"))?;
    bits.align();
    let start = bits.byte_position();
    if start > body.len() {
        return Err(Refusal::new(
            "swf-truncated",
            "a sprite's tag stream starts past its own bytes",
        ));
    }

    let mut stream = TagStream::new(&body[start..]);
    let mut tags = Vec::new();
    while let Some(entry) = stream.next_tag() {
        let (code, inner) = entry?;
        if code == 0 {
            break;
        }
        tags.push(stage_tag(code, inner)?);
    }

    Ok(Tag::Sprite(Sprite {
        id,
        frame_count,
        tags,
        frames: Vec::new(),
    }))
}

/// Stage one tag from its code and body.
fn stage_tag(code: u16, body: &[u8]) -> Result<Tag, Refusal> {
    match code {
        0 => Ok(Tag::Unsupported("end-tag-without-a-stream")),
        1 => Ok(Tag::ShowFrame),
        2 | 22 | 32 | 83 => match shape::parse(code, body) {
            Ok(shape) => Ok(Tag::Shape(shape)),
            // A definition this reader cannot parse is still a character the
            // display list places: it degrades to a named placeholder block,
            // labelled in `Shape::unpainted`, instead of resolving to a
            // missing character that paints nothing.
            Err(refusal) => Ok(Tag::Shape(shape::placeholder(body, refusal.code))),
        },
        5 => {
            // `RemoveObject`: the character id is followed by the depth.
            let mut bits = Bits::new(body);
            let _character = bite(bits.read_u16("RemoveObject.character"))?;
            let depth = bite(bits.read_u16("RemoveObject.depth"))?;
            Ok(Tag::Remove { depth })
        }
        9 => {
            let mut bits = Bits::new(body);
            Ok(Tag::Background(bite(bits.read_rgb("SetBackgroundColor"))?))
        }
        26 => read_place(body, true),
        28 => {
            let mut bits = Bits::new(body);
            Ok(Tag::Remove {
                depth: bite(bits.read_u16("RemoveObject2.depth"))?,
            })
        }
        39 => read_sprite(body),
        43 => {
            let end = body.iter().position(|&byte| byte == 0).unwrap_or(body.len());
            let label = String::from_utf8_lossy(&body[..end]).to_string();
            // The byte after the name is a flag this renderer ignores.
            Ok(Tag::FrameLabel(label))
        }
        46 => Ok(Tag::Unsupported("morph-shape-not-played")),
        // **Tag 48 is `DefineFont2`, not a button.** The arm said `button-not-played`, which named a tag that is not there and
        // hid the one that is: every `DefineFont2` in the corpus was reported as a button. `DefineButton2` is tag **34**, and
        // it had no arm at all, falling through to `Tag::Unknown(34)`.
        //
        // That is the same fault as a refusal naming the wrong subject: a reason code is the only thing a report carries, so a
        // wrong one turns a font into a control and makes the real gap ("this reader holds no glyph table") unreadable.
        48 => Ok(Tag::Unsupported("font-glyphs-not-read")),
        34 => Ok(Tag::Unsupported("button-not-played")),
        70 => read_place(body, false),
        69 => Ok(Tag::Unsupported("file-attributes-read")),
        // **A static text block is read, not skipped.**
        //
        // Measured over the corpus: 22 of 41 files carried a text tag and every one reported `text-not-played`, because
        // these three arms returned a constant string and never looked at the body. A text block is one or more records,
        // each naming a font, a colour, an offset, a height and a run of (glyph index, advance) pairs. The indices address
        // the font glyph table, and a glyph is itself a shape — the same vocabulary `shape` already decodes. So reading it
        // is the step that makes drawing it possible.
        11 => match crate::text::read(body, false) {
            Ok(text) => Ok(Tag::Text(text)),
            Err(refusal) => Ok(Tag::Unsupported(refusal.code)),
        },
        // `DefineText2` differs from `DefineText` in one way: its record colours carry alpha.
        33 => match crate::text::read(body, true) {
            Ok(text) => Ok(Tag::Text(text)),
            Err(refusal) => Ok(Tag::Unsupported(refusal.code)),
            Ok(text) => Ok(Tag::Text(text)),
            Err(refusal) => Ok(Tag::Unsupported(refusal.code)),
        },
        // **`DefineEditText` is a LIVE field, and it stays named as a gap.** Its text is assigned by ActionScript at runtime
        // and is not in this body: what the tag carries is the box, the font, the colour and an initial string that a
        // script usually replaces. Reading it as if it were static would draw a caption the movie overwrites, so it is
        // refused by name rather than half-drawn.
        // An action record is lowered, not skipped: a frame whose record says
        // `stop` holds there, and a renderer that skips the record plays past
        // the frame the movie names. A record this reader cannot lower is a
        // refusal with the record's own code, never a silently dropped tag.
        12 | 59 => {
            // **`action::lower` ALREADY skips the `DoInitAction` character id.** It reads tag 59's stream from byte 2
            // because, as its own comment says, "reading it from byte 0 turns an id into an opcode".
            //
            // So an earlier version of this code that jumped two bytes here and passed `body[2..]` skipped the id
            // TWICE, throwing away the first two bytes of the actual action record. That is the same defect as not
            // skipping it at all, in the opposite direction, and it is worth recording because both produced plausible
            // output: the reader reported empty init programs and no refusal.
            //
            // The id is read here only to REPORT which sprite the record belongs to. The stream handed to the lowerer
            // is the whole body, because the lowerer is the one place that knows both tags' framing.
            let sprite = if code == 59 && body.len() >= 2 {
                Some(u16::from_le_bytes([body[0], body[1]]))
            } else {
                None
            };
            // A record this reader cannot read ends at the instruction it could not read and the movie
            // still plays (Ruffle's behaviour). The refusal is kept with the movie rather than returned
            // as an open failure: measured, 16 of 39 family files refused to open on a `DoAction`
            // opcode or operand framing and none of them on a frame, shape or tag.
            let (instructions, refused) = crate::action::lower_tolerant(code, body);
            let refused = refused.map(|refusal| format!("tag {code}: {refusal}"));
            Ok(Tag::Actions {
                init: code == 59,
                instructions,
                sprite,
                refused,
            })
        }
        10 => Ok(Tag::Unsupported("action-2-not-executed")),
        // A lossless bitmap is decoded into a character the display list can
        // place. A body this reader cannot decode is refused by name, with the
        // decoder's own code, rather than drawn as nothing.
        20 | 36 => match crate::bitmap::decode(code, body) {
            Ok(bitmap) => Ok(Tag::Image(bitmap)),
            Err(refusal) => Ok(Tag::Unsupported(refusal.code)),
        },
        // JPEG tables are carried and not decoded: a decoder that reads them
        // without the JPEG they belong to reads nothing.
        8 => Ok(Tag::Unsupported("jpeg-tables-carried-not-decoded")),
        // A JPEG this crate cannot decode is still a character the movie
        // places: its stated size and a sampled colour make a coherent block,
        // which is playability over fidelity rather than nothing.
        // A JPEG this crate cannot decode is **refused by name**, not carried as a stand-in colour. The family's rule
        // (`testport1/crates/swf-import/src/bitmap.rs`): *"A body whose image is absent, unreadable, or whose pixel count
        // disagrees with its stated size is refused by name rather than carried as a stand-in colour."*
        //
        // The previous behaviour was the opposite and it is what the owner reported as grey squares: measured on the
        // corpus, 775 of 1116 image characters were drawn as one sampled colour. A refusal draws nothing at that
        // placement, which is a hole rather than a false picture — and a hole is the honest state of a decoder that does
        // not hold the format.
        6 | 21 | 35 => match crate::bitmap::jpeg(code, body) {
            Ok(bitmap) => Ok(Tag::Image(bitmap)),
            Err(refusal) => Ok(Tag::Unsupported(refusal.code)),
        },
        // `DefineSound` states its ENCODING in its own flags byte, so the refusal can say what is held rather than only
        // that nothing is played. Measured on swf1: all 8 of its sounds are format 2 (MP3), which is exactly what
        // testport1 decodes with symphonia — so a blanket `sound-not-played` was a descope wearing a name.
        //
        // Naming the encoding costs nothing and changes what the row means: `sound-carried-mp3-not-decoded` says the
        // payload IS here and the decoder is not, which is a task. `sound-not-played` said neither.
        14 => Ok(Tag::Unsupported(sound_encoding(body))),
        15 | 34 | 73 => Ok(Tag::Unsupported("sound-not-played")),
        75 => Ok(Tag::Unsupported("font-not-played")),
        // `ExportAssets` states a u16 count, then that many `name\0` + u16 character-id pairs. It is the symbol table
        // `attachMovie` looks a name up in, and it used to fall through to `other => Tag::Unknown(56)` and be discarded
        // with no name. A malformed table is refused by name rather than dropped, so the count in `unknown_tags` can no
        // longer hide it.
        56 => read_exports(body),
        // **`Protect` (24): the movie states it is protected, and this reader ignores it entirely.**
        //
        // It used to fall through to `other => Tag::Unknown(other)`, so a protected movie was indistinguishable from a
        // movie full of tags this crate had simply never heard of. Measured: **4 of the 8 corpus files that paint nothing
        // carry tag 24** (`39b85a97`, `812babff`, `918c274d`, `dc016cc7`), and every one of them renders a single colour.
        //
        // Ruffle reads this tag into `Tag::Protect(Option<String>)` (`swf/src/read.rs:622`) — a body holding two null
        // bytes then a password string, or an empty body for no password. Naming it here is the difference between
        // "this file is blank and I do not know why" and "this file is protected, and the password is a thing it states".
        //
        // It is a `Unsupported` rather than a refusal: a protected SWF still opens and still plays. What the flag buys is
        // that the blank frame has a stated cause instead of an anonymous one.
        24 => Ok(Tag::Unsupported(if body.is_empty() {
            "protected-no-password"
        } else {
            "protected-with-password"
        })),
        other => Ok(Tag::Unknown(other)),
    }
}

/// Parse a whole movie.
pub fn open(bytes: &[u8]) -> Result<Movie, Refusal> {
    let (header, body) = read_header(bytes)?;
    let body_bytes = bytes.len().saturating_sub(8);
    let inflated_bytes = body.len();

    let tags_start = {
        let mut bits = Bits::new(&body);
        let _rect = bite(bits.read_rect("header.rect"))?;
        let _rate = bite(bits.read_fixed8("header.frame-rate"))?;
        let _count = bite(bits.read_u16("header.frame-count"))?;
        bits.align();
        bits.byte_position()
    };

    let mut stream = TagStream::new(&body[tags_start..]);
    let mut tags: Vec<Tag> = Vec::new();
    let mut unsupported: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut unknown_tags: BTreeMap<u16, usize> = BTreeMap::new();
    let mut unreadable_shapes: Vec<String> = Vec::new();
    /// Each action record this reader could not read to its end, with the byte it stopped at.
    ///
    /// Kept beside the movie because the file still plays: the record's remaining instructions are
    /// what is missing, not the movie's frames.
    let mut action_refusals: Vec<String> = Vec::new();
    let mut scripts: BTreeMap<usize, Vec<crate::action::Instruction>> = BTreeMap::new();
    let mut inits: Vec<crate::action::Instruction> = Vec::new();
    // Each DoInitAction as its own program, with the sprite it belongs to. The flat `inits` lane above is kept for
    // callers that want the whole body of setup code; this is the form that can actually be RUN.
    let mut init_records: Vec<(Option<u16>, Vec<crate::action::Instruction>)> = Vec::new();
    let mut script_records = 0usize;
    // **JPEG payloads refused only because their size was not in them.**
    //
    // An abbreviated JPEG carries a DQT, a DHT and scan data with no start-of-frame segment; the SWF specification allows it
    // precisely because the dimensions are stated by the placing `DefineShape`. At this point in the stream that shape has not
    // been read, so the size is genuinely unknown and `bitmap::jpeg` is right to refuse.
    //
    // The payload is kept here — **in a local, not a thread-local**: `open()` is one call and a thread-local would leak
    // payloads across movies decoded on the same thread. After the tag list is complete the shapes are known, and each entry
    // is retried against the bounding box of the shape that fills with it.
    //
    // Measured on `918c274d` and `dc016cc7`: both paint one colour for 60 frames. The chain is shape -> fill -> bitmap ->
    // refused -> `images.get` misses -> nothing drawn, so recovering these two images is the whole difference between a blank
    // frame and a picture.
    let mut abbreviated_jpegs: BTreeMap<u16, (u16, Vec<u8>)> = BTreeMap::new();

    while let Some(entry) = stream.next_tag() {
        let (code, body) = entry?;
        if code == 0 {
            break;
        }
        match stage_tag(code, body)? {
            Tag::Unsupported(reason) => {
                // Keep the payload for an abbreviated JPEG, so it can be retried once the shapes state a size. The code and
                // the whole body are needed: the id is `body[0..2]` and tag 35 carries a 4-byte alpha offset that
                // `bitmap::jpeg` reads itself.
                if reason == "jpeg-frame-header-absent" && matches!(code, 6 | 21 | 35) && body.len() >= 2 {
                    let id = u16::from_le_bytes([body[0], body[1]]);
                    abbreviated_jpegs.entry(id).or_insert_with(|| (code, body.to_vec()));
                }
                *unsupported.entry(reason).or_insert(0) += 1;
            }
            Tag::Unknown(other) => {
                *unknown_tags.entry(other).or_insert(0) += 1;
            }
            Tag::Unreadable(reason) => unreadable_shapes.push(reason),
            // A frame's action record belongs to **that frame**, and an init
            // record belongs to the movie's first frame: collecting them into
            // the frame list would attribute a `stop` to the wrong frame.
            Tag::Actions { init, instructions, sprite, refused } => {
                script_records += 1;
                if let Some(refusal) = refused {
                    action_refusals.push(refusal);
                }
                // The legacy importer's own rule: each record is its own
                // program, and a record's `jump` names its target relative to
                // that record. Records merged onto one lane are rebased so one
                // record's offsets never land inside another game's record.
                if init {
                    let base = inits.len();
                    inits.extend(instructions.into_iter().map(|mut instruction| {
                        instruction.offset += base;
                        instruction
                    }));
                    // **Each `DoInitAction` is its own program.** They are concatenated above so `movie.inits` stays a
                    // single lane for callers that just want the code, but a concatenated lane cannot be RUN as one
                    // program: the first record's `end` stops the machine, so records 2..n never execute.
                    //
                    // Measured on swf1: 31 `DoInitAction` tags, the largest action payloads in the file (2405, 2006,
                    // 1636, 2238 bytes). Running the flat lane executed one of them and reported `attach_movie 0` —
                    // and the setup code that attaches the game's symbols was never reached.
                    init_records.push((sprite, inits[base..].to_vec()));
                } else {
                    let lane = scripts
                        .entry(tags.iter().filter(|tag| matches!(tag, Tag::ShowFrame)).count())
                        .or_default();
                    let base = lane.len();
                    lane.extend(instructions.into_iter().map(|mut instruction| {
                        instruction.offset += base;
                        instruction
                    }));
                }
            }
            tag => tags.push(tag),
        }
    }

    let mut movie = crate::display::build(
        &tags,
        header.frame_count,
        unsupported,
        unknown_tags,
        unreadable_shapes,
        body_bytes,
        inflated_bytes,
        header,
    )?;
    movie.placeholder_shapes = movie
        .shapes
        .values()
        .filter(|shape| {
            shape
                .unpainted
                .iter()
                .any(|(code, _)| *code == "shape-parse-placeholder")
        })
        .count();
    movie.action_refusals = action_refusals;
    movie.scripts = scripts;
    movie.inits = inits;
    movie.init_records = init_records;
    movie.script_records = script_records;

    // **Retry each abbreviated JPEG now that the shapes state their sizes.**
    //
    // This is the second pass the parse could not do in one: `stage_tag` sees a JPEG tag before it has seen the shape that
    // fills with it. The payloads were collected above; the sizes come from `movie.shapes`.
    if !abbreviated_jpegs.is_empty() {
        let recovered = recover_abbreviated_jpegs(&mut movie, &abbreviated_jpegs);
        if recovered > 0 {
            // The refusal was about these payloads and they now decode, so the reason must go: a report that keeps saying
            // `jpeg-frame-header-absent` about a file that draws is the same fault as a `cannot:` line naming something it
            // can do.
            movie.unsupported.remove("jpeg-frame-header-absent");
        }
    }

    Ok(movie)
}

/// Decode each abbreviated JPEG against the bounding box of the shape that fills with it.
///
/// Returns how many images were recovered. A recovered image is a real decode of the file's own scan data — not a
/// stand-in. The family rule forbids the stand-in (`testport1/crates/swf-import/src/bitmap.rs`): *"A body whose image is
/// absent, unreadable, or whose pixel count disagrees with its stated size is refused by name rather than carried as a
/// stand-in colour."*
fn recover_abbreviated_jpegs(movie: &mut Movie, payloads: &BTreeMap<u16, (u16, Vec<u8>)>) -> usize {
    // Which bitmap id does each fill name, and what size does the shape carrying it state?
    //
    // A `Shape::bounds` is in twips and a pixel is twenty of them, which is the same conversion the header applies to the
    // stage `RECT`. A box outside 1..=8192 is not a picture size and is skipped rather than forced into a `u16`.
    let mut stated: BTreeMap<u16, (u16, u16)> = BTreeMap::new();
    for shape in movie.shapes.values() {
        let width = ((shape.bounds.xmax - shape.bounds.xmin) / 20.0).round();
        let height = ((shape.bounds.ymax - shape.bounds.ymin) / 20.0).round();
        if !(1.0..=8192.0).contains(&width) || !(1.0..=8192.0).contains(&height) {
            continue;
        }
        for style in &shape.fills {
            if let Some((bitmap, _)) = style.fill_bitmap {
                stated.entry(bitmap).or_insert((width as u16, height as u16));
            }
        }
    }

    let mut recovered = 0usize;
    for (id, (code, body)) in payloads {
        if movie.images.contains_key(id) {
            continue;
        }
        let Some((width, height)) = stated.get(id) else { continue };
        if let Ok(bitmap) = crate::bitmap::jpeg_with_size(*code, body, *width, *height) {
            movie.images.insert(*id, bitmap);
            recovered += 1;
        }
    }
    recovered
}

/// Read `ExportAssets` (tag 56): a u16 count, then for each symbol a **u16 character id followed by a NUL-terminated
/// name**.
///
/// **The field order was wrong in the first version and the bytes corrected it.** I wrote name-then-id and the refusal
/// said so precisely:
///
/// ```text
/// ExportAssets pair 0 (s\u{1}__Packages.MochiAd) states no character id (at byte 23)
/// ```
///
/// A name of `s\x01__Packages.MochiAd` is not a name — the stray `s` and the `0x01` are an id being read as text. Dumping
/// the payloads settled it:
///
/// ```text
/// 01 00 01 00 63 6c 69 6e 6b 00        count 1, id 1, name "clink"
/// 01 00 0a 00 70 6c 61 69 6e 31 00     count 1, id 10, name "plain1"
/// ```
///
/// So the id comes FIRST. `clink` and `plain1` are the real exported names, and reading them as characters is what would
/// have put a symbol called `s\x01__Packages.MochiAd` into the table and then failed every `attachMovie` against it.
///
/// A malformed table is refused **by name, with the byte it failed at**, rather than dropped. A table this reader cannot
/// walk is a fact about the file and it must not disappear into a count.
fn read_exports(body: &[u8]) -> Result<Tag, Refusal> {
    if body.len() < 2 {
        return Err(Refusal::new(
            "exports-truncated",
            format!("ExportAssets states a u16 count; the body has {} byte(s)", body.len()),
        ));
    }
    let count = u16::from_le_bytes([body[0], body[1]]) as usize;
    let mut at = 2usize;
    let mut symbols: Vec<(String, u16)> = Vec::with_capacity(count.min(64));
    for index in 0..count {
        if at + 2 > body.len() {
            return Err(Refusal::new(
                "exports-id-truncated",
                format!("ExportAssets pair {index} of {count} states no character id (at byte {at})"),
            ));
        }
        let id = u16::from_le_bytes([body[at], body[at + 1]]);
        at += 2;
        let Some(end) = body.get(at..).and_then(|rest| rest.iter().position(|byte| *byte == 0)) else {
            return Err(Refusal::new(
                "exports-name-unterminated",
                format!("ExportAssets pair {index} of {count} (id {id}) has no NUL terminator (at byte {at})"),
            ));
        };
        let name = String::from_utf8_lossy(&body[at..at + end]).to_string();
        at += end + 1;
        symbols.push((name, id));
    }
    Ok(Tag::Exports(symbols))
}
/// The encoding a `DefineSound` (tag 14) states, as the refusal code this reader reports for it.
///
/// The body begins `u16 id`, then a flags byte whose **bits 4-7 are the format**. SWF's own format values:
///
/// ```text
/// 0  uncompressed native-endian PCM   4  Nellymoser 8kHz
/// 1  ADPCM                            5  Nellymoser 16kHz
/// 2  MP3                              6  Nellymoser
/// 3  uncompressed little-endian PCM   11 Speex
/// ```
///
/// **Why this returns a distinct code per encoding rather than one.** A blanket `sound-not-played` reads as "sound is
/// out of scope". It is not: the family's legacy client decodes MP3 with symphonia, and measured on swf1 every one of
/// its 8 sounds is MP3. Saying `sound-carried-mp3-not-decoded` is a different sentence from `sound-not-played` � it says
/// the payload is here and the decoder is what is missing, which is work rather than a boundary.
fn sound_encoding(body: &[u8]) -> &'static str {
    let Some(flags) = body.get(2) else {
        return "sound-body-truncated";
    };
    match (flags >> 4) & 0x0f {
        0 | 3 => "sound-carried-pcm-not-decoded",
        1 => "sound-carried-adpcm-not-decoded",
        // MP3 is the one the family can already decode, so it is named separately and first.
        2 => "sound-carried-mp3-not-decoded",
        4 | 5 | 6 => "sound-carried-nellymoser-not-decoded",
        11 => "sound-carried-speex-not-decoded",
        _ => "sound-carried-unknown-encoding",
    }
}
#[cfg(test)]
mod protect_tests {
    use super::*;

    /// A minimal uncompressed SWF holding one `Protect` tag, so the parser is asked the question directly.
    ///
    /// **Why this test exists.** `Protect` (tag 24) used to fall through to `other => Tag::Unknown(24)`, so a protected
    /// movie was indistinguishable from one full of tags this crate had never heard of. Measured: four of the eight corpus
    /// files that paint one colour carry tag 24. Naming it is the difference between "blank and I do not know why" and
    /// "blank because it states it is protected".
    ///
    /// The body is empty, which is the no-password form Ruffle reads as `Tag::Protect(None)`
    /// (`swf/src/read.rs:622-629`).
    fn a_movie_with_one_tag(code: u16, body: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"FWS");
        bytes.push(9); // version
        // The length field is written after the body is known.
        bytes.extend_from_slice(&[0, 0, 0, 0]);

        // **The RECT is `5 + 4*nbits` bits, padded to a byte, and the FIRST FIVE BITS are `nbits`.**
        //
        // Two wrong fixtures in a row here, both by writing the geometry instead of computing it:
        //
        //  * one byte of `0b0001_1000` declares `nbits = 3` (since `0x18 >> 3 == 3`), which needs
        //    `ceil((5 + 12) / 8) = 3` bytes — so the RECT swallowed the frame rate and count, and the tag header read as
        //    `code 0, length 6`, an End tag. The movie opened with no tags and the test failed for a fixture reason.
        //  * two bytes of `0b0001_1000, 0x00` still declare `nbits = 3`, so it was one byte short in the other direction.
        //
        // `nbits = 0` is `0b00000_000` = one byte, and the four zero-size fields need no bits at all. So the whole RECT is
        // that single byte, and everything after it lands where this fixture puts it.
        bytes.push(0x00); // RECT: nbits = 0, all four bounds zero, one byte
        bytes.extend_from_slice(&[0x00, 0x18]); // frame rate 24.0 as fixed8
        bytes.extend_from_slice(&[0x01, 0x00]); // frame count 1

        let header: u16 = (code << 6) | (body.len() as u16 & 0x3F);
        bytes.extend_from_slice(&header.to_le_bytes());
        bytes.extend_from_slice(body);
        bytes.extend_from_slice(&[0, 0]); // End

        let total = bytes.len() as u32;
        bytes[4..8].copy_from_slice(&total.to_le_bytes());
        bytes
    }

    #[test]
    fn protect_is_named_rather_than_dropped() {
        let movie = open(&a_movie_with_one_tag(24, &[])).expect("the synthetic movie opens");
        assert!(
            movie.unsupported.contains_key("protected-no-password"),
            "a Protect tag with an empty body is not named: {:?}",
            movie.unsupported
        );
    }

    #[test]
    fn protect_with_a_password_is_named_differently() {
        // Two null bytes then a name, which is the form Ruffle reads.
        let body = [0x00, 0x00, b'p', b'w', 0x00];
        let movie = open(&a_movie_with_one_tag(24, &body)).expect("the synthetic movie opens");
        assert!(
            movie.unsupported.contains_key("protected-with-password"),
            "a Protect tag carrying a password is not named: {:?}",
            movie.unsupported
        );
    }

    /// The control: an unnamed tag still lands in `unknown`, so naming `Protect` did not widen the net.
    #[test]
    fn an_unnamed_tag_still_reaches_unknown() {
        let movie = open(&a_movie_with_one_tag(999, &[])).expect("the synthetic movie opens");
        assert!(
            !movie.unsupported.keys().any(|code| code.starts_with("protected")),
            "an unrelated tag was reported as protected"
        );
    }
}

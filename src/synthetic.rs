//! SWF bytes, built in code.
//!
//! A fixture file checked into the repository is a blob nobody reads, and a test
//! that needs one cannot run in a fresh clone without it. These movies are built
//! by the crate, so the selftest's input is code an auditor can read, and the
//! same bytes are what `play` writes to disk when it is asked for them.

use crate::geom::{Matrix, Point, Rect};
use crate::inflate::encode;

/// A writer for the fields SWF packs most-significant-bit first.
pub struct Writer {
    out: Vec<u8>,
    bit: u32,
    byte: u8,
}

impl Default for Writer {
    fn default() -> Self {
        Self::new()
    }
}

impl Writer {
    pub fn new() -> Self {
        Self {
            out: Vec::new(),
            bit: 0,
            byte: 0,
        }
    }

    pub fn bits(&mut self, value: u32, count: u32) {
        for index in (0..count).rev() {
            let bit = (value >> index) & 1;
            self.byte |= (bit as u8) << (7 - self.bit);
            self.bit += 1;
            if self.bit == 8 {
                self.out.push(self.byte);
                self.bit = 0;
                self.byte = 0;
            }
        }
    }

    pub fn signed(&mut self, value: i32, count: u32) {
        let mask = if count >= 32 { u32::MAX } else { (1u32 << count) - 1 };
        self.bits(value as u32 & mask, count);
    }

    pub fn align(&mut self) {
        if self.bit != 0 {
            self.out.push(self.byte);
            self.bit = 0;
            self.byte = 0;
        }
    }

    pub fn u8(&mut self, value: u8) {
        self.align();
        self.out.push(value);
    }

    pub fn u16(&mut self, value: u16) {
        self.align();
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    pub fn u32(&mut self, value: u32) {
        self.align();
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    pub fn rect(&mut self, rect: Rect) {
        let nbits = 15u32;
        self.bits(nbits, 5);
        for value in [rect.xmin, rect.xmax, rect.ymin, rect.ymax] {
            self.signed(value as i32, nbits);
        }
        self.align();
    }

    /// A matrix that only translates, which is what a `PlaceObject` needs and
    /// the only matrix the synthetic movies use.
    ///
    /// A scale of one is **omitted**, as real encoders omit it. `FIXED16` value
    /// 65536 does not fit a 17-bit two's-complement field: reading it back sign
    /// extends bit 16 and gives -65536, so a written identity becomes a
    /// reflection and every shape is painted outside the canvas.
    pub fn placement(&mut self, tx: f32, ty: f32) {
        self.bits(0, 1); // no scale, which means one
        self.bits(0, 1); // no rotate
        self.bits(17, 5);
        self.signed(tx as i32, 17);
        self.signed(ty as i32, 17);
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.align();
        self.out
    }
}

/// A `DefineShape3` body: one solid fill and a list of loops.
///
/// **The cursor is tracked here only so each `MoveTo` writes the ABSOLUTE position the format states.**
///
/// This comment used to read *"the cursor is kept across loops because shape records are deltas from the previous point
/// and a `MoveTo` does not reset it"*, and that was the wrong convention — the sentence described the fault in the reader
/// rather than the format. A `StyleChange` `MoveTo` carries an absolute point:
///
/// ```text
/// ruffle/swf/src/shapes/read.rs:263-267
/// let move_x = bits.read_sbits_twips(num_bits)?;
/// let move_y = bits.read_sbits_twips(num_bits)?;
/// Some(Point::new(move_x, move_y))
/// ```
///
/// and both of Ruffle's consumers assign it rather than adding: `cursor = *move_to` in `calculate_shape_bounds`
/// (`render/src/shape_utils.rs:76`) and `self.cursor = *move_to` in the tessellator (`:435`). Only the EDGE records carry
/// deltas.
///
/// This fixture had been writing `first.x - cursor.x`, so it encoded the additive reading and went on passing while the
/// reader accumulated — a fixture and a reader agreeing with each other and disagreeing with the format. It now writes the
/// absolute point, which is what the file states.
pub struct ShapeSink {
    writer: Writer,
    cursor: Point,
}

impl ShapeSink {
    pub fn new(id: u16, bounds: Rect, fills: &[[u8; 4]]) -> Self {
        let mut writer = Writer::new();
        writer.u16(id);
        writer.rect(bounds);

        // `FillStyleArray`: one solid style per colour.
        writer.u8(fills.len() as u8);
        for rgba in fills {
            writer.u8(0x00);
            writer.u8(rgba[0]);
            writer.u8(rgba[1]);
            writer.u8(rgba[2]);
            writer.u8(rgba[3]);
        }
        // `LineStyleArray`: none in these movies.
        writer.u8(0);

        let needed = if fills.len() <= 1 {
            1
        } else {
            (32 - (fills.len() as u32).leading_zeros()) as u32
        };
        writer.bits(needed, 4); // NumFillBits
        writer.bits(0, 4); // NumLineBits, no line style is ever named
        Self {
            writer,
            cursor: Point::default(),
        }
    }

    /// One loop: a move to the first point, then a line to each other point.
    ///
    /// The MOVE is written as the absolute position, because that is what the format states; the LINES are written as
    /// deltas, because an edge record carries a delta. Those two being different is the whole distinction that the reader
    /// got wrong for its entire life, and a fixture that writes both the same way cannot catch it.
    pub fn loop_(&mut self, fill: usize, points: &[Point]) {
        if points.is_empty() {
            return;
        }
        let first = points[0];
        self.move_to(first.x as i32, first.y as i32, fill);
        for point in &points[1..] {
            self.line_to(
                point.x as i32 - self.cursor.x as i32,
                point.y as i32 - self.cursor.y as i32,
            );
        }
    }

    pub fn move_to(&mut self, dx: i32, dy: i32, fill: usize) {
        // A style-change record: type bit zero, MoveTo and FillStyle0 flags.
        self.writer.bits(0, 1);
        self.writer.bits(0x01 | 0x02, 5);
        self.writer.bits(15, 5);
        self.writer.signed(dx, 15);
        self.writer.signed(dy, 15);
        self.writer.bits(fill as u32, 1);
        // The move SETS the cursor to the absolute point, exactly as Ruffle's consumers do (`cursor = *move_to`).
        self.cursor = Point::new(dx as f32, dy as f32);
    }

    pub fn line_to(&mut self, dx: i32, dy: i32) {
        self.writer.bits(1, 1); // an edge
        self.writer.bits(1, 1); // straight
        // **`nbits` comes BEFORE the general flag, not after.**
        //
        // The format states the width first and the presence flag second. This writer emitted them the other way
        // round, so every edge was read one nibble out of place: the reader took the `general` bit plus three bits of
        // the writer's declared width as its own width, and every delta after that came out shifted by one bit.
        //
        // Measured: the round-trip test expected a 5-point rectangle and the reader produced 3 points ending
        // `(9000, 1003)` — the first delta read as 8000,3 where the writer had written 4000,0. A delta of 4000 read as
        // 8000 is the signature of a one-bit shift, and this is the shift.
        //
        // The writer had been wrong since it was written, and the old reader agreed with it because the old reader also
        // read the flag first. Two wrong halves agreeing is why this never failed until the reader was corrected against
        // the legacy importer (`testport1/crates/swf-import/src/shape.rs:575`, `nbits` then the presence bit).
        self.writer.bits(13, 4); // declared nibble = width - 2; the format states a bias
        self.writer.bits(1, 1); // general, so both deltas follow
        self.writer.signed(dx, 15);
        self.writer.signed(dy, 15);
        self.cursor = Point::new(self.cursor.x + dx as f32, self.cursor.y + dy as f32);
    }

    pub fn curve_to(&mut self, control: (i32, i32), anchor: (i32, i32)) {
        let control_point = Point::new(self.cursor.x + control.0 as f32, self.cursor.y + control.1 as f32);
        self.writer.bits(1, 1); // an edge
        self.writer.bits(0, 1); // curved
        // One width for all four deltas: a curved edge states its control
        // delta and its anchor delta at the same width, with no second
        // `nbits` and no presence flag.
        self.writer.bits(13, 4); // declared = width - 2, the format states a bias
        self.writer.signed(control.0, 15);
        self.writer.signed(control.1, 15);
        self.writer.signed(anchor.0, 15);
        self.writer.signed(anchor.1, 15);
        self.cursor = Point::new(control_point.x + anchor.0 as f32, control_point.y + anchor.1 as f32);
    }

    pub fn finish(mut self) -> Vec<u8> {
        // The end of the shape: a style-change record with no flags.
        self.writer.bits(0, 1);
        self.writer.bits(0, 5);
        self.writer.finish()
    }
}

/// Append one tag: the 6-bit code and the 10-bit length, or the long form.
pub fn tag(code: u16, body: &[u8], out: &mut Vec<u8>) {
    if body.len() >= 0x3F {
        out.extend_from_slice(&((code << 6) | 0x3F).to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    } else {
        out.extend_from_slice(&((code << 6) | body.len() as u16).to_le_bytes());
    }
    out.extend_from_slice(body);
}

/// Assemble a whole `FWS` file from a stage and a tag list.
pub fn file(rect: Rect, frame_rate: f32, frame_count: u16, tags: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let mut head = Writer::new();
    head.rect(rect);
    head.u16((frame_rate * 256.0) as u16);
    head.u16(frame_count);
    let head = head.finish();

    let mut stream = Vec::new();
    for (code, body) in tags {
        tag(*code, body, &mut stream);
    }
    stream.extend_from_slice(&[0, 0]); // End

    let mut out = Vec::new();
    out.extend_from_slice(b"FWS");
    out.push(9); // version 9, which every version these movies use fits under
    let total = 8 + head.len() + stream.len();
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&head);
    out.extend_from_slice(&stream);
    out
}

/// The same file as `CWS`, with the body compressed by this crate's encoder.
///
/// `dynamic` chooses the dynamic-Huffman encoder, so the compressed movie is
/// also what exercises that decoder path against a real movie body rather than
/// against a string.
pub fn compress(file: &[u8], dynamic: bool) -> Vec<u8> {
    let body = &file[8..];
    let block = if dynamic {
        encode::dynamic_literals(body)
    } else {
        encode::fixed_literals(body)
    };
    let mut zlib = vec![0x78, 0x01];
    zlib.extend_from_slice(&block);
    zlib.extend_from_slice(&crate::inflate::adler32(body).to_be_bytes());

    let mut out = Vec::new();
    out.extend_from_slice(b"CWS");
    out.push(file[3]);
    // The declared length is the uncompressed one, which is what the header says
    // in a compressed file and what a reader sizes its buffer from.
    out.extend_from_slice(&file[4..8]);
    out.extend_from_slice(&zlib);
    out
}

/// A 320 by 240 stage.
pub fn stage_rect() -> Rect {
    Rect {
        xmin: 0.0,
        xmax: 6400.0,
        ymin: 0.0,
        ymax: 4800.0,
    }
}

/// The rectangle with a hole, in twips: the fill colour for `(100, 100)`, the
/// hole for `(150, 120)` and the background for `(10, 10)`.
pub fn rectangle_with_hole() -> Vec<u8> {
    let mut sink = ShapeSink::new(
        1,
        Rect {
            xmin: 1000.0,
            xmax: 5000.0,
            ymin: 1000.0,
            ymax: 4000.0,
        },
        &[[220, 60, 60, 255]],
    );
    sink.loop_(
        1,
        &[
            Point::new(1000.0, 1000.0),
            Point::new(5000.0, 1000.0),
            Point::new(5000.0, 4000.0),
            Point::new(1000.0, 4000.0),
            Point::new(1000.0, 1000.0),
        ],
    );
    sink.loop_(
        1,
        &[
            Point::new(2200.0, 1800.0),
            Point::new(2200.0, 3000.0),
            Point::new(3800.0, 3000.0),
            Point::new(3800.0, 1800.0),
            Point::new(2200.0, 1800.0),
        ],
    );
    sink.finish()
}

fn place(depth: u16, character: Option<u16>, matrix: Option<Matrix>, moved: bool) -> Vec<u8> {
    let mut writer = Writer::new();
    let mut flags = 0u8;
    if moved {
        flags |= 0x01;
    }
    if character.is_some() {
        flags |= 0x02;
    }
    if matrix.is_some() {
        flags |= 0x04;
    }
    writer.u8(flags);
    writer.u16(depth);
    if let Some(character) = character {
        writer.u16(character);
    }
    if let Some(matrix) = matrix {
        writer.placement(matrix.tx, matrix.ty);
    }
    writer.finish()
}

/// The movie `play` uses: three frames, a hole, a move and a label.
pub fn playable() -> Vec<u8> {
    file(
        stage_rect(),
        24.0,
        3,
        &movie_tags(),
    )
}

fn movie_tags() -> Vec<(u16, Vec<u8>)> {
    vec![
        (9, vec![0x10, 0x18, 0x20]),
        (32, rectangle_with_hole()),
        (43, b"intro\0\0".to_vec()),
        (
            26,
            place(1, Some(1), Some(Matrix::IDENTITY), false),
        ),
        (1, Vec::new()),
        (26, place(1, None, Some(Matrix::translate(800.0, 600.0)), true)),
        (1, Vec::new()),
        (1, Vec::new()),
    ]
}

/// The same movie as `CWS`.
/// The same movie, with **frame 0's own record stating `stop`** (ActionStop,
/// `0x07`): a renderer that plays the frame without running its record plays
/// the three frames this file declares, and the movie holds on the first.
pub fn stopping() -> Vec<u8> {
    let mut tags = movie_tags();
    let show = tags
        .iter()
        .position(|(code, body)| *code == 1 && body.is_empty())
        .expect("the movie shows a frame");
    tags.insert(show + 1, (12, vec![0x07, 0x00]));
    file(stage_rect(), 24.0, 3, &tags)
}

/// The same movie, with **frame 1's own record stating `goto-frame` 2**
/// (ActionGotoFrame2, `0x81`, then the frame index): a renderer that runs
/// the record shows frame 2 next, so 2 of the 3 declared frames play and the
/// frame between them is skipped. A renderer that records the answer and does
/// not perform it plays all 3.
pub fn jumping() -> Vec<u8> {
    let mut tags = movie_tags();
    // The record must fire on the FIRST frame, so it has to sit **before the first `ShowFrame`**: a frame's action
    // record belongs to the frame that the NEXT ShowFrame closes, so a record inserted after the first show is on
    // frame 1 and has already missed the chance to skip it.
    let first_show = tags
        .iter()
        .position(|(code, body)| *code == 1 && body.is_empty())
        .expect("the movie shows a frame");
    // `goto-frame` is opcode 0x81 and states its target as a **u16 operand in the payload**. The previous fixture
    // wrote `[0x81, 0x02, 0x00]`, which is the opcode plus two bytes: the reader treats those two bytes as a LENGTH,
    // declares 2 payload bytes and finds none, so the whole record was refused `action-record-truncated` and the
    // fixture measured nothing at all.
    //
    // An auditor found that by noticing the probe's assertion could not fail:
    //
    //   > "the `frames == 2` count holds whether the jump landed on frame 1, frame 2, or nowhere"
    //
    // Exactly right. The record never lowered, so no jump ever happened, and a frame count of 2 is what a three-frame
    // movie produces by walking.
    //
    // ## Why the target is 3 and the record is on frame 0
    //
    // A fixture only proves a jump if the recorded visit sequence differs from a walk. In a three-frame movie:
    //
    //   * a target of 1 or 2 from frame 0 lands on frame 0 or 1 — the same as advancing, so the sequence is
    //     `[0, 1, 2]` and a walk is indistinguishable from a jump;
    //   * a target of **3** (one-based, the last frame) from frame 0 lands on frame 2 and skips frame 1, so the
    //     sequence is `[0, 2]`.
    //
    // The second is the only arrangement where the sequence itself is the evidence.
    //
    //     81 02 00 03 00
    //     |  |_____|  |___|  the u16 target frame, one-based, little-endian: 3
    //     |    the u16 payload length: 2
    //     the opcode
    tags.insert(first_show, (12, vec![0x81, 0x02, 0x00, 0x03, 0x00]));
    file(stage_rect(), 24.0, 3, &tags)
}

pub fn playable_compressed(dynamic: bool) -> Vec<u8> {
    compress(&playable(), dynamic)
}

/// A movie whose shape is placed inside a sprite that advances each frame.
pub fn with_sprite() -> Vec<u8> {
    let mut sink = ShapeSink::new(
        1,
        Rect {
            xmin: 1000.0,
            xmax: 2000.0,
            ymin: 1000.0,
            ymax: 2000.0,
        },
        &[[80, 160, 220, 255]],
    );
    sink.loop_(
        1,
        &[
            Point::new(1000.0, 1000.0),
            Point::new(2000.0, 1000.0),
            Point::new(2000.0, 2000.0),
            Point::new(1000.0, 2000.0),
            Point::new(1000.0, 1000.0),
        ],
    );

    // The sprite's own tag stream, which ends with its own `End`.
    let mut sprite = Writer::new();
    sprite.u16(2); // sprite id
    sprite.u16(2); // two frames
    let mut inner = sprite.finish();
    tag(26, &place(1, Some(1), Some(Matrix::IDENTITY), false), &mut inner);
    tag(1, &[], &mut inner);
    tag(26, &place(1, None, Some(Matrix::translate(0.0, 2000.0)), true), &mut inner);
    tag(1, &[], &mut inner);
    inner.extend_from_slice(&[0, 0]);

    file(
        stage_rect(),
        12.0,
        4,
        &[
            (32, sink.finish()),
            (39, inner),
            (26, place(1, Some(2), Some(Matrix::IDENTITY), false)),
            (1, Vec::new()),
            (1, Vec::new()),
            (1, Vec::new()),
        ],
    )
}

/// A movie whose shape carries a curve, so the flattener is exercised by a real
/// shape rather than by a function called directly.
pub fn with_curve() -> Vec<u8> {
    let mut sink = ShapeSink::new(
        1,
        Rect {
            xmin: 1000.0,
            xmax: 5000.0,
            ymin: 1000.0,
            ymax: 5000.0,
        },
        &[[250, 210, 84, 255]],
    );
    sink.move_to(0, 0, 1);
    sink.curve_to((2000, 0), (2000, 2000));
    sink.curve_to((0, 2000), (-2000, 0));
    sink.line_to(-2000, 0);
    sink.line_to(0, -2000);

    file(
        stage_rect(),
        12.0,
        1,
        &[
            (9, vec![0x00, 0x00, 0x00]),
            (32, sink.finish()),
            (26, place(1, Some(1), Some(Matrix::translate(3000.0, 3000.0)), false)),
            (1, Vec::new()),
        ],
    )
}

/// A movie that carries a tag this renderer reads and does not play.
pub fn with_unsupported() -> Vec<u8> {
    // `DefineText` needs a character id and a bounds record before its text
    // records. This body is a valid prefix and no text record, which is enough
    // to prove the tag is counted rather than dropped.
    let mut text = Writer::new();
    text.u16(7);
    text.rect(Rect {
        xmin: 0.0,
        xmax: 1000.0,
        ymin: 0.0,
        ymax: 1000.0,
    });

    file(
        stage_rect(),
        12.0,
        1,
        &[
            (11, text.finish()),
            (32, rectangle_with_hole()),
            (26, place(1, Some(1), Some(Matrix::IDENTITY), false)),
            (1, Vec::new()),
        ],
    )
}

/// A `ZWS` file: the same header, a different compression.
pub fn zws() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"ZWS");
    out.push(9);
    out.extend_from_slice(&64u32.to_le_bytes());
    out.extend_from_slice(&[0u8; 48]);
    out
}

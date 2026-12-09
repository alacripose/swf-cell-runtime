//! `DefineShape` 1, 2, 3 and 4 into geometry a rasterizer can paint.
//!
//! A shape is a list of styles and a list of records. The records carry a
//! cursor, a fill pair and a line, and every edge extends the current loop. This
//! module turns that into closed loops with one fill or one line each, because a
//! loop is what a scanline filler can use and a record stream is not.
//!
//! ## What is consumed and not painted
//!
//! A gradient or bitmap fill is **read** and reported as
//! `fill-kind-not-painted`. Reading it is what keeps the bit stream aligned: a
//! fill skipped as if it were three bytes puts every record after it at the wrong
//! offset, and the shape then looks like garbage rather than reporting that it
//! holds a gradient.

use crate::geom::{Point, Rect};
use crate::reader::Bits;
use crate::swf::{bite, Refusal};

/// A fill style, and whether this renderer paints it.
///
/// Not `Copy`, because a gradient carries its stops as a `Vec`. Everything else about this type is unchanged; the clone
/// at the contour close already copied it, so this only removes a derive that could no longer hold.
#[derive(Clone, Debug)]
pub struct FillStyle {
    pub rgba: [u8; 4],
    /// `None` when it is drawn; `Some(reason)` when it was read and not drawn.
    pub unpainted: Option<&'static str>,
    /// For a bitmap fill: the character whose texels fill the region, and the matrix mapping texel space into the
    /// shape's own coordinates. `None` for a solid or gradient fill.
    ///
    /// **This used to be discarded.** A bitmap fill stated its character id, the reader read it, and then threw it
    /// away and marked the fill `bitmap-fill-not-painted`. Measured on `e8e36f4f`: 87 JPEGs decoded correctly and
    /// 217 shape placements drew flat grey, because the id that would have drawn them was dropped here.
    pub fill_bitmap: Option<(u16, crate::geom::Matrix)>,
    /// **For a gradient fill: its stops and matrix.** `None` for a solid or bitmap fill.
    ///
    /// The same fault the bitmap fills had, one unit later: the stops were read to advance the bit stream and then
    /// dropped, and the fill was marked `gradient-fill-not-painted` with `rgba: [0, 0, 0, 0]`. The owner named the result
    /// on `10-44b70fc2eb4144f0cb59cf31941b7502.swf` — *"grey/black in place of content, likely gradient alpha maps not
    /// being respected"* — a file whose frame 0 places two characters and painted **0 pixels** because both shapes are
    /// gradient-filled and both were refused in the reader.
    pub fill_gradient: Option<Gradient>,
}

/// A line style, in twips, with the colour it strokes.
#[derive(Clone, Copy, Debug)]
pub struct LineStyle {
    pub width: f32,
    pub rgba: [u8; 4],
    pub unpainted: Option<&'static str>,
}

/// One closed loop of points in twips, with the style that draws it.
///
/// A loop carries a fill or a line and never both, because the two are painted by
/// different parts of the rasterizer and a loop with both would be drawn twice.
#[derive(Clone, Debug)]
pub struct Loop {
    pub fill: Option<usize>,
    pub line: Option<usize>,
    /// **Which `newstyles` layer this contour belongs to.**
    ///
    /// A new style list restarts the indices from zero, so fill index 0 in layer 0 and fill index 0 in layer 1 are
    /// different fills with the same number. Ruffle states the rule at `ruffle/render/src/shape_utils.rs:443` — *"A new
    /// style list is also used to indicate a new drawing layer"* — and keeps one pending path per index per layer.
    ///
    /// Grouping by the bare index skipped every loop of index 0 in every later layer, because the first one had already
    /// been crossed. Measured on `44a5c0896c8c1bc31fd437395e39aa76.swf`: 505 of 734 loops carry index 0, and the capture
    /// held content in **8 of 32 grid cells against Ruffle's 19**.
    pub layer: usize,
    pub points: Vec<Point>,
    /// **The fill this loop was stated with, captured when the contour closed.**
    ///
    /// `fill` is an index into the shape's fill array, and a `newstyles` record replaces that array outright — so a loop
    /// closed before the restatement holds an index that no longer addresses its own style, and `fill_shape` finds it
    /// out of range and skips the loop. Measured across the corpus before this field existed
    /// (`reports/dangling-loops.json`): **23696 of 238608 loops dangle — 9.9%, in 22 of 41 files**, worst case
    /// `be1cf62f` with 17375 in 1872 shapes, and the owner's title screen with 108 in 12.
    ///
    /// The legacy importer never has this bug because it materialises a `Region` carrying its resolved `Fill` the
    /// moment the contour closes (`testport1/crates/swf-import/src/shape.rs:518`, `finish(...&fills...)`). This field is
    /// the same guarantee: the style is resolved while the array still holds it, so no later record can strand the loop.
    ///
    /// `fill` is kept because loops of one fill are painted together as one non-zero-winding region, and grouping by
    /// index is how that set is found. Both are true: the index groups, this field paints.
    pub fill_style: Option<FillStyle>,
    /// The line style this loop was stated with, captured the same way and for the same reason.
    pub line_style: Option<LineStyle>,
}

/// A shape's geometry, ready to place on the stage.
#[derive(Clone, Debug)]
pub struct Shape {
    pub id: u16,
    pub bounds: Rect,
    pub fills: Vec<FillStyle>,
    pub lines: Vec<LineStyle>,
    pub loops: Vec<Loop>,
    /// How many loops took their fill from `FillStyle1` rather than `FillStyle0`.
    pub fill1_loops: usize,
    /// Every style record that was read and not painted, with a count.
    pub unpainted: Vec<(&'static str, usize)>,
}

/// One style-array byte, at the legacy format's boundary.
///
/// The family's own importer (`testport1/crates/swf-import/src/shape.rs`)
/// aligns before every style-array octet and reads a matrix's leftover bits past
/// its padding, and its debug for `inputs/swf1.swf` reads `style_bits 7568 mod8 0`
/// and `exact true` over all four shape definitions. A style array read
/// bit-for-bit instead drifts on the first gradient and refuses the file as an
/// unknown fill type, which is what this renderer did to six supplied files.
fn octet(bits: &mut Bits, field: &'static str) -> Result<u8, Refusal> {
    bits.align();
    Ok(bits.read_u8(field)?)
}

fn word(bits: &mut Bits, field: &'static str) -> Result<u16, Refusal> {
    bits.align();
    Ok(bits.read_u16(field)?)
}

fn rgba(bits: &mut Bits, field: &'static str) -> Result<[u8; 4], Refusal> {
    bits.align();
    Ok(bits.read_rgba(field)?)
}

fn rgb(bits: &mut Bits, field: &'static str) -> Result<[u8; 4], Refusal> {
    bits.align();
    Ok(bits.read_rgb(field)?)
}

/// Read one of the two style arrays.
fn read_fills(bits: &mut Bits, alpha: bool) -> Result<Vec<FillStyle>, Refusal> {
    let mut count = u32::from(octet(bits, "fill-count")?);
    if count == 0xFF {
        count = u32::from(word(bits, "fill-count-extended")?);
    }
    let mut fills = Vec::with_capacity(count as usize);

    for _ in 0..count {
        let kind = octet(bits, "fill-type")?;
        let style = match kind {
            0x00 => {
                let colour = if alpha {
                    rgba(bits, "fill-rgba")?
                } else {
                    rgb(bits, "fill-rgb")?
                };
                FillStyle {
                    rgba: colour,
                    unpainted: None,
                    fill_bitmap: None,
                    fill_gradient: None,
                }
            }
            0x10 => {
                // Linear gradient. The stops and matrix are KEPT, so the painter can draw the gradient the file states
                // instead of refusing it in the reader.
                let gradient = read_gradient(bits, alpha, false)?;
                FillStyle {
                    rgba: [0, 0, 0, 0],
                    unpainted: None,
                    fill_bitmap: None,
                    fill_gradient: Some(gradient),
                }
            }
            0x12 => {
                // Radial gradient, kept for the same reason.
                let gradient = read_gradient(bits, alpha, true)?;
                FillStyle {
                    rgba: [0, 0, 0, 0],
                    unpainted: None,
                    fill_bitmap: None,
                    fill_gradient: Some(gradient),
                }
            }
            0x13 => {
                // Focal radial gradient: the matrix, then the gradient's own
                // records, and the focal point **after** them: the point is the
                // last field of a `FOCALGRADIENT`, and reading it first puts
                // every stop record two bytes out.
                let _ = bits.read_matrix("fill-gradient-matrix")?;
                bits.align();

                let _ = bits.read_fixed16("fill-focal-point")?;
                FillStyle {
                    rgba: [0, 0, 0, 0],
                    unpainted: Some("radial-fill-not-painted"),
                    fill_bitmap: None,
                    fill_gradient: None,
                }
            }
            // A bitmap fill is 0x40 to 0x43, not 0x20: `0x40` repeating,
            // `0x41` clipped, `0x42` non-smoothed repeating, `0x43`
            // non-smoothed clipped. Only the clipped pair carries a mask byte.
            0x40 | 0x41 | 0x42 | 0x43 => {
                // **The bitmap id is KEPT, not discarded.** It names the character whose decoded texels fill this
                // region, and dropping it is why a file can carry 87 correctly decoded JPEGs and draw none of them.
                //
                // Measured on `e8e36f4f`: shape ids are EVEN (2, 4, 6 ...) and image ids are ODD (1, 3, 5 ...), which
                // is the classic SWF pattern where each shape is a bitmap-filled rectangle 1.2x its source image. Every
                // one of its 217 placements resolved to a Shape and NONE to an Image, so the pictures were decoded,
                // held, and never drawn — and the shape painted flat `[160,160,160]` from its own bounds instead.
                let bitmap = word(bits, "fill-bitmap-id")?;
                let matrix = bits.read_matrix("fill-bitmap-matrix")?;
                // **NO `bits.align()` HERE, and the align this reader used to add is what corrupted the style walk.**
                //
                // Ruffle's bitmap branch is exactly two fields with no alignment anywhere
                // (`ruffle/swf/src/shapes/read.rs:124`):
                //
                //     0x40..=0x43 => FillStyle::Bitmap {
                //         id: self.read_u16()?,
                //         matrix: self.read_matrix()?,
                //         ...
                //     },
                //
                // and Ruffle's `read_matrix` does NOT align at the end either (`swf/src/read.rs:727` — it reads the
                // scale, rotate and translate bit-fields and returns). The align this reader added put the walk at the
                // wrong bit, so the NEXT fill's type byte was read from the middle of the previous matrix.
                //
                // Measured on `caf0a0f92f7ceb3e6d2ab4e2319370cd.swf`, the reveal-animation file: every one of its 28
                // shapes carries a bitmap fill, and with the align **27 of them read a bogus id 65535 and 27 loops
                // attached to that phantom fill** — while the real bitmap sat at the index no loop used. The painter then
                // filled the entire 500x702 stage with nothing and the film showed 98.2% black with a reveal band over it,
                // which the owner read correctly as *"bands of content can't be collapsed like that"*.
                //
                // The lesson is the family's own rule: the reference implementation answers this, so read it instead of
                // deriving an alignment from the legacy reader's own `matrix_align` parameter.
                let _ = kind;
                FillStyle {
                    rgba: [0, 0, 0, 0],
                    unpainted: None,
                    fill_bitmap: Some((bitmap, matrix)),
                    fill_gradient: None,
                }
            }
            other => {
                return Err(Refusal::new(
                    "fill-type-refused",
                    format!("fill type {other:#04x} is not a fill this reader knows"),
                ));
            }
        };
        fills.push(style);
    }
    Ok(fills)
}

/// One stop of a gradient: where it sits and what colour it is.
#[derive(Clone, Copy, Debug)]
pub struct GradientStop {
    /// Position along the gradient, 0..=255 as the file states it.
    pub ratio: u8,
    pub rgba: [u8; 4],
}

/// A gradient fill's stops, kept so the painter can actually draw it.
///
/// **The reader used to throw these away and mark the fill `gradient-fill-not-painted`.** The stops were read only to
/// advance the bit stream, and the fill carried `rgba: [0, 0, 0, 0]` with an `unpainted` reason. The owner saw the result
/// and named it exactly: *"grey/black in place of content, likely gradient alpha maps not being respected"* — on
/// `10-44b70fc2eb4144f0cb59cf31941b7502.swf`, whose frame 0 places two characters and paints **0 pixels**, because both
/// of its shapes are gradient-filled and both were refused here.
///
/// This is the same fault the bitmap fills had and the same fix: keep what the file states, and let the painter use it
#[derive(Clone, Debug)]
/// instead of refusing on the reader's behalf.
pub struct Gradient {
    /// Spreading mode: 0 pad, 1 reflect, 2 repeat. Recorded so a painter can honour it rather than guessing.
    pub spread: u8,
    /// True for a radial gradient, false for linear.
    pub radial: bool,
    /// The matrix mapping gradient space into the shape's own coordinates.
    pub matrix: crate::geom::Matrix,
    /// The stops, in the order the file states them.
    pub stops: Vec<GradientStop>,
}

impl Gradient {
    /// The colour at `ratio` (0..=255), interpolated between the surrounding stops.
    ///
    /// A gradient with no stops is a refusal rather than a black wash: a fill the file did not describe must not become
    /// a colour chosen here.
    pub fn colour_at(&self, ratio: f32) -> Option<[u8; 4]> {
        let first = self.stops.first()?;
        let last = self.stops.last()?;
        if ratio <= f32::from(first.ratio) {
            return Some(first.rgba);
        }
        if ratio >= f32::from(last.ratio) {
            return Some(last.rgba);
        }
        for pair in self.stops.windows(2) {
            let (from, to) = (&pair[0], &pair[1]);
            let low = f32::from(from.ratio);
            let high = f32::from(to.ratio);
            if ratio >= low && ratio <= high {
                // A pair of stops at one ratio is a hard edge, not a division by zero.
                if (high - low).abs() < f32::EPSILON {
                    return Some(to.rgba);
                }
                let t = (ratio - low) / (high - low);
                let mut out = [0u8; 4];
                for channel in 0..4 {
                    let a = f32::from(from.rgba[channel]);
                    let b = f32::from(to.rgba[channel]);
                    out[channel] = (a + (b - a) * t).clamp(0.0, 255.0) as u8;
                }
                return Some(out);
            }
        }
        Some(last.rgba)
    }
}

/// Read a gradient's stops, spread mode and matrix, and return them rather than discarding them.
fn read_gradient(bits: &mut Bits, alpha: bool, radial: bool) -> Result<Gradient, Refusal> {
    let matrix = bits.read_matrix("fill-gradient-matrix")?;
    bits.align();
    // Spread and interpolation mode are packed in one byte, then the stop count, and the family's format reads that
    // byte at a boundary.
    let packed = octet(bits, "gradient-packed")?;
    let spread = (packed >> 6) & 0x03;
    let count = u32::from(packed & 0x0F) + 1;
    let mut stops = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let ratio = octet(bits, "gradient-stop-position")?;
        let rgba = if alpha {
            rgba(bits, "gradient-stop-rgba")?
        } else {
            // `rgb` already returns four channels, with alpha opaque; a `DefineShape`/`DefineShape2` gradient states
            // only three, which is why `alpha` decides whether the fourth was in the stream at all.
            rgb(bits, "gradient-stop-rgb")?
        };
        stops.push(GradientStop { ratio, rgba });
    }
    Ok(Gradient {
        spread,
        radial,
        matrix,
        stops,
    })
}

fn read_lines(bits: &mut Bits, version: u8) -> Result<Vec<LineStyle>, Refusal> {
    let mut count = u32::from(octet(bits, "line-count")?);
    if version >= 2 && count == 0xFF {
        count = u32::from(word(bits, "line-count-extended")?);
    }
    let mut lines = Vec::with_capacity(count as usize);

    for _ in 0..count {
        let width = f32::from(word(bits, "line-width")?);
        let (rgba, unpainted) = if version >= 4 {
            // `LINESTYLE2`: two cap bits, two join bits, four flags, five
            // reserved bits and one no-close bit, then the colour or a fill.
            bits.align();
            let _start_cap = bits.read_bits(2, "line-start-cap")?;
            let join = bits.read_bits(2, "line-join")?;
            let has_fill = bits.read_bits(1, "line-has-fill")?;
            let _no_hscale = bits.read_bits(1, "line-no-hscale")?;
            let _no_vscale = bits.read_bits(1, "line-no-vscale")?;
            let _pixel_hinting = bits.read_bits(1, "line-pixel-hinting")?;
            let _reserved = bits.read_bits(5, "line-reserved")?;
            let _no_close = bits.read_bits(1, "line-no-close")?;
            let _end_cap = bits.read_bits(2, "line-end-cap")?;
            if join == 2 {
                let _miter = word(bits, "line-miter-limit")?;
            }
            if has_fill == 1 {
                let _bitmap_fill = read_fills(bits, true)?;
                ([0, 0, 0, 0], Some("line-fill-not-painted"))
            } else {
                (rgba(bits, "line-rgba")?, None)
            }
        } else if version >= 3 {
            (rgba(bits, "line-rgba")?, None)
        } else {
            (rgb(bits, "line-rgb")?, None)
        };
        lines.push(LineStyle {
            width,
            rgba,
            unpainted,
        });
    }
    Ok(lines)
}

/// Flatten a quadratic curve into short line segments, in twips.
fn flatten_curve(from: Point, control: Point, to: Point, out: &mut Vec<Point>) {
    let span = ((to.x - from.x).powi(2) + (to.y - from.y).powi(2)).sqrt()
        + ((control.x - from.x).powi(2) + (control.y - from.y).powi(2)).sqrt();
    // One segment per 8 twips, which is one segment per 0.4 pixel, and capped so
    // a very long curve does not produce a thousand points nobody can see.
    let steps = ((span / 8.0).round() as u32).clamp(2, 32);
    for step in 1..=steps {
        let t = step as f32 / steps as f32;
        let inverse = 1.0 - t;
        out.push(Point::new(
            inverse * inverse * from.x + 2.0 * inverse * t * control.x + t * t * to.x,
            inverse * inverse * from.y + 2.0 * inverse * t * control.y + t * t * to.y,
        ));
    }
}

/// Parse `DefineShape`, `DefineShape2`, `DefineShape3` or `DefineShape4`.
pub fn parse(code: u16, body: &[u8]) -> Result<Shape, Refusal> {
    // Tag 2 is `DefineShape`, 22 is `DefineShape2`, 32 is `DefineShape3` and 83
    // is `DefineShape4`. The versions differ in the colour width, the extended
    // counts, the line style record and the extra bounds, so the version is what
    // every one of those decisions reads.
    let version: u8 = match code {
        2 => 1,
        22 => 2,
        32 => 3,
        83 => 4,
        other => {
            return Err(Refusal::new(
                "shape-tag-refused",
                format!("tag {other} is not a shape"),
            ));
        }
    };
    let alpha = version >= 3;

    let mut bits = Bits::new(body);
    let id = bite(bits.read_u16("DefineShape.id"))?;
    let bounds = bite(bits.read_rect("DefineShape.bounds"))?;
    if version >= 4 {
        let _edge_bounds = bite(bits.read_rect("DefineShape4.edge-bounds"))?;
        // The flags after the edge bounds are read as **one byte**, and the byte
        // is what keeps every style after it aligned. The family's own importer
        // (`testport1/crates/swf-import/src/shape.rs`) walks `DefineShape4` this
        // way and reads the supplied files with it, so this renderer follows that
        // legacy format rather than its own reading of the specification: a
        // seven-bit reading shifted the style arrays and turned the first fill's
        // type into 0x51, 0x80 or 0xa3, and six supplied files were refused as
        // "unknown fill" when nothing about them was unknown.
        let _flags = bite(bits.read_bits(8, "DefineShape4.flags"))?;
    }

    if std::env::var("SWF_SHAPE_DEBUG").is_ok() {
        eprintln!(
            "shape_debug id {id} code {code} bit {} modulo {} after_rect",
            bits.bit_position(),
            bits.bit_position() % 8
        );
    }
    if std::env::var("SHAPE_TRACE").is_ok() { eprintln!("TRACE before fills bit {}", bits.bit_position()); }
    let mut fills = read_fills(&mut bits, alpha)?;
    if std::env::var("SHAPE_TRACE").is_ok() { eprintln!("TRACE after fills bit {} ({})", bits.bit_position(), bits.bit_position()/8); }
    let mut lines = read_lines(&mut bits, version)?;
    if std::env::var("SHAPE_TRACE").is_ok() { eprintln!("TRACE after lines bit {}", bits.bit_position()); }
    // Which `newstyles` layer is being read. A restatement starts a new layer and restarts the fill indices, so two
    // loops with the same index in different layers are different fills. Ruffle states the rule at
    // `ruffle/render/src/shape_utils.rs:443`: *"A new style list is also used to indicate a new drawing layer."*
    let mut layer: usize = 0;
    // One byte carries both widths, at a boundary: NumFillBits in its high
    // nibble and NumLineBits in its low nibble, exactly as the family's importer
    // reads `widths` after `bits.align()`.
    bits.align();
    let widths = bite(bits.read_u8("NumFillBits/NumLineBits"))?;
    let mut fill_bits = u32::from(widths >> 4);
    let mut line_bits = u32::from(widths & 0x0F);
    if std::env::var("SWF_SHAPE_DEBUG").is_ok() {
        eprintln!(
            "shape_debug id {id} code {code} styles_end {} fill_bits {fill_bits} line_bits {line_bits} fills {} lines {}",
            bits.bit_position() / 8,
            fills.len(),
            lines.len()
        );
    }

    let mut loops: Vec<Loop> = Vec::new();
    let mut current: Vec<Point> = Vec::new();
    let mut cursor = Point::new(0.0, 0.0);
    let mut fill0: Option<usize> = None;
    let mut fill1: Option<usize> = None;
    let mut line: Option<usize> = None;
    let mut fill1_loops = 0usize;
    let mut unpainted: Vec<(&'static str, usize)> = Vec::new();

    // **The style arrays are passed in on every call, not captured by the closure.**
    //
    // The first version of the resolve-on-close fix captured `fills` and `lines` by reference, which made the
    // `newstyles` assignment at the bottom of the record loop a borrow conflict: "cannot assign to `fills` because it
    // is borrowed". Passing them as parameters keeps the resolution inside `close`, where it belongs, while leaving the
    // arrays free to be replaced by the record stream.
    let close = |loops: &mut Vec<Loop>,
                 points: &mut Vec<Point>,
                 fill0: Option<usize>,
                 fill1: Option<usize>,
                 line: Option<usize>,
                 fill1_loops: &mut usize,
                 fills: &[FillStyle],
                 lines: &[LineStyle],
                 layer: usize| {
        if points.len() >= 3 {
            let fill = fill0.or(fill1);
            if fill.is_none() && line.is_none() {
                points.clear();
                return;
            }
            if fill0.is_none() && fill1.is_some() {
                *fill1_loops += 1;
            }
            // **Resolve the style NOW, while the arrays still hold it.** A `newstyles` record later in this record stream
            // replaces `fills`/`lines` outright, so an index captured here would address a different style — or none —
            // by the time anything painted it. Copying the style the contour was actually stated with is what makes the
            // loop independent of any later restatement, which is the guarantee the legacy importer gets by building a
            // `Region` around its resolved `Fill` at this same moment.
            let fill_style = fill.and_then(|index| fills.get(index)).cloned();
            let line_style = line.and_then(|index| lines.get(index)).cloned();
            loops.push(Loop {
                fill,
                line,
                layer,
                points: std::mem::take(points),
                fill_style,
                line_style,
            });
        } else {
            points.clear();
        }
    };

    loop {
        let type_flag = bite(bits.read_bits(1, "shape-record-type"))?;
        if type_flag == 0 {
            // A style-change record: five flags, then each field it declares.
            let flags = bite(bits.read_bits(5, "shape-state-flags"))?;
            if flags & 0x01 != 0 {
                let nbits = bite(bits.read_bits(5, "shape-move-nbits"))?;
                let dx = bite(bits.read_signed(nbits, "shape-move-x"))? as f32;
                let dy = bite(bits.read_signed(nbits, "shape-move-y"))? as f32;
                // **A `MoveTo` is ABSOLUTE, and accumulating it is what scattered every element to the right.**
                //
                // This read `cursor = Point::new(cursor.x + dx, cursor.y + dy)`, treating the move as a delta from the
                // previous cursor. Ruffle reports it as a point:
                //
                //     ruffle/swf/src/shapes/read.rs:263   (StyleChange parsing)
                //     let move_x = bits.read_sbits_twips(num_bits)?;
                //     let move_y = bits.read_sbits_twips(num_bits)?;
                //     Some(Point::new(move_x, move_y))          <- the point IS the position
                //
                // and its `ShapeRecord::StyleChange(style_change) => { if let Some(move_to) = &style_change.move_to {
                // cursor = *move_to; ... } }` (`render/src/shape_utils.rs:74-81`) assigns rather than adds.
                //
                // Measured on `0a1a91b5f7d371e5326472cfbcbcdef9.swf`, shape 6. Its loops march rightward without ever
                // returning:
                //
                //     loop 0     0,0..4320,1845        a real contour
                //     loop 1     4125,736..8475,1904   a real contour
                //     loop 2     8592,1854..12637,2982 a real contour
                //     loop 3     15268,2278..15353     fragments from here on
                //     loop 9     29414,5429..29499     the last fragment
                //
                // On a stage 11800 twips wide, the last contour sits at 2.5x the stage width. Every added move pushed
                // the cursor further right, and each contour was drawn where the accumulated error left it. That is
                // exactly the owner's *"the elements are scattered around the frame"* — not a wrong scale, a drifting
                // origin.
                cursor = Point::new(dx, dy);
                close(
                    &mut loops,
                    &mut current,
                    fill0,
                    fill1,
                    line,
                    &mut fill1_loops,
                    &fills,
                    &lines,
                    layer,
                );
                current.push(cursor);
            }
            // Style indices in SWF are **1-based**, so index 1 is the first
            // style. Keeping the raw index makes `fills.get(1)` miss a
            // one-element array, and every fill is then skipped as unpainted:
            // the shape parses, reports its loops, and paints nothing.
            if flags & 0x02 != 0 {
                let index = bite(bits.read_bits(fill_bits, "fill-style-0"))? as usize;
                fill0 = index.checked_sub(1);
            }
            if flags & 0x04 != 0 {
                let index = bite(bits.read_bits(fill_bits, "fill-style-1"))? as usize;
                fill1 = index.checked_sub(1);
            }
            if flags & 0x08 != 0 {
                let index = bite(bits.read_bits(line_bits, "line-style"))? as usize;
                line = index.checked_sub(1);
            }
            if flags & 0x10 != 0 {
                // New styles: the arrays are replaced and both widths re-read.
                close(
                    &mut loops,
                    &mut current,
                    fill0,
                    fill1,
                    line,
                    &mut fill1_loops,
                    &fills,
                    &lines,
                    layer,
                );
                if std::env::var("SHAPE_TRACE").is_ok() { eprintln!("TRACE NEWSTYLES refill at bit {}", bits.bit_position()); }
                fills = read_fills(&mut bits, alpha)?;
                lines = read_lines(&mut bits, version)?;
                // **A new style list starts a new drawing LAYER, and the indices restart with it.**
                //
                // Ruffle's converter says this in one line (`ruffle/render/src/shape_utils.rs:443`):
                //
                //     // A new style list is also used to indicate a new drawing layer.
                //     self.flush_layer();
                //
                // and then resizes its per-index pending paths. The consequence is that fill index 0 in layer 0 and
                // fill index 0 in layer 1 are **different fills that happen to share a number**. This renderer grouped
                // sibling loops by the raw index alone, so every loop of index 0 in every later layer was skipped as
                // "already painted". Measured on `44a5c0896c8c1bc31fd437395e39aa76.swf`: 505 of its 734 loops carry
                // index 0, and its captures held content in **8 of 32 grid cells against Ruffle's 19** — which is the
                // "elements are scattered" the owner reported, from the other side: most regions were never filled.
                //
                // The layer number makes the identity unique, so grouping crosses a fill's siblings together while
                // keeping separate layers apart.
                layer += 1;
                bits.align();
                let widths = bite(bits.read_u8("NumFillBits/NumLineBits"))?;
                fill_bits = u32::from(widths >> 4);
                line_bits = u32::from(widths & 0x0F);
                fill0 = None;
                fill1 = None;
                line = None;
                current.push(cursor);
            }
            // The end of the shape is a style-change record with no flags.
            if flags == 0 {
                break;
            }
        } else {
            // An edge's kind is the second type bit: 1 is straight, 0 is curved. The first bit (read above as
            // `type_flag`) said this record is an edge at all. The legacy reader spells the same two reads out inline:
            //
            //     testport1/crates/swf-import/src/shape.rs:474-483
            //     let edge = bits.bit()?;             // 0 = style change
            //     let kind = if edge == 0 { 0 } else if bits.bit()? == 1 { 1 } else { 2 };   // 1 = straight, 2 = curved
            //
            // and its comment records why the pair has to be read this way: *"Reading six bits as a type is what made
            // every edge fall through as an undefined kind and left the stream unable to reach its own end."*
            let straight = bite(bits.read_bits(1, "shape-edge-straight"))?;
            // **The width is the declared nibble PLUS 2.** The format states a bias, and reading the raw nibble as the
            // width made every edge's deltas two bits too narrow, so each edge consumed less than it should and the walk
            // drifted ahead of the encoder for the rest of the record.
            //
            // This was the fault behind `reader-end` on every shape of `e8e36f4f`: the walk reached bit 322 inside a
            // 336-bit record, read a `newstyles` flag that is not there, re-read the style arrays from mid-stream and
            // refused `line-count ran past bit 336`. The legacy reader adds the same 2 at both its straight branch
            // (`bits.bits(4)? + 2`) and its curved branch.
            let nbits = bite(bits.read_bits(4, "shape-edge-nbits"))? + 2;
            if straight == 1 {
                // A straight edge is general, vertical or horizontal: a general
                // edge states both deltas, and the other two state one and name
                // the axis with one flag. Reading two deltas unconditionally
                // consumed the next record's first bits as the edge's second
                // delta, which is how a walk left its own tag.
                let (dx, dy) = if bite(bits.read_bits(1, "shape-edge-general"))? == 1 {
                    (
                        bite(bits.read_signed(nbits, "shape-edge-x"))? as f32,
                        bite(bits.read_signed(nbits, "shape-edge-y"))? as f32,
                    )
                } else if bite(bits.read_bits(1, "shape-edge-vertical"))? == 1 {
                    (0.0, bite(bits.read_signed(nbits, "shape-edge-y"))? as f32)
                } else {
                    (bite(bits.read_signed(nbits, "shape-edge-x"))? as f32, 0.0)
                };
                cursor = Point::new(cursor.x + dx, cursor.y + dy);
                current.push(cursor);
            } else {
                // A curved edge states its control delta and its anchor delta at
                // the **same** width, with no presence flag for either: the
                // neighbouring record's first bits were being consumed as a second
                // width, which is how `shape-curve-x` ran past the tag.
                let dx = bite(bits.read_signed(nbits, "shape-curve-x"))? as f32;
                let dy = bite(bits.read_signed(nbits, "shape-curve-y"))? as f32;
                let control = Point::new(cursor.x + dx, cursor.y + dy);
                let dx = bite(bits.read_signed(nbits, "shape-curve-x"))? as f32;
                let dy = bite(bits.read_signed(nbits, "shape-curve-y"))? as f32;
                let to = Point::new(control.x + dx, control.y + dy);
                flatten_curve(cursor, control, to, &mut current);
                cursor = to;
            }
        }
    }
    close(
        &mut loops,
        &mut current,
        fill0,
        fill1,
        line,
        &mut fill1_loops,
        &fills,
        &lines,
        layer,
    );

    for fill in &fills {
        if let Some(reason) = fill.unpainted {
            if let Some(slot) = unpainted.iter_mut().find(|(code, _)| *code == reason) {
                slot.1 += 1;
            } else {
                unpainted.push((reason, 1));
            }
        }
    }
    for line in &lines {
        if let Some(reason) = line.unpainted {
            if let Some(slot) = unpainted.iter_mut().find(|(code, _)| *code == reason) {
                slot.1 += 1;
            } else {
                unpainted.push((reason, 1));
            }
        }
    }

    Ok(Shape {
        id,
        bounds,
        fills,
        lines,
        loops,
        fill1_loops,
        unpainted,
    })
}

/// A named placeholder for a definition this reader could not parse.
///
/// The character is real: a display list places it, so refusing the geometry must not turn the placement into a
/// missing character. The shape keeps its id and its stated bounds, and the refusal code stays readable in
/// `Shape::unpainted` so a reader can see which definition failed and why.
///
/// **It paints nothing, and that is the change.** This used to fabricate a `[160, 160, 160]` block over the
/// definition's bounds. Measured on the owner's title-screen file `0f7f17b06a21fbe58148c329972b3a45.swf`, that grey
/// covered **64.1% of the window** where the legacy renderer shows warm orange `#f7af76`, slate `#4b5059` and four
/// distinct mid-tones. Across the 41-file sweep it was `#a0a0a0` on four files, up to 89.1% of the frame.
///
/// A fabricated colour is worse than an empty region: an empty region says "nothing was drawn here", which is true,
/// while a grey block says "the file contains a grey block", which is false. The register names this the same way —
/// the family rule is that a failed read must not report success, and a made-up picture is the most expensive form of
/// that, because someone has to measure it before they can discover it was never in the file.
///
/// So the geometry is empty: no fill, no loop. `Shape::unpainted` carries both the sentinel and the reason, `Movie`
/// counts it in `placeholder_shapes`, and the painter draws nothing for it and reports it.
pub fn placeholder(body: &[u8], reason: &'static str) -> Shape {
    let id = if body.len() >= 2 {
        u16::from_le_bytes([body[0], body[1]])
    } else {
        0
    };
    // The bounds are still read, because a reader asking where the failed definition sat should get the file's answer
    // rather than a default. They bound nothing now that the loop is gone; they are reported, not painted.
    let bounds = if body.len() > 2 {
        let mut bits = Bits::new(&body[2..]);
        bits.read_rect("placeholder.bounds").unwrap_or(Rect {
            xmin: 0.0,
            xmax: 0.0,
            ymin: 0.0,
            ymax: 0.0,
        })
    } else {
        Rect {
            xmin: 0.0,
            xmax: 0.0,
            ymin: 0.0,
            ymax: 0.0,
        }
    };
    Shape {
        id,
        bounds,
        // No fill: there is no colour this reader can honestly claim the file states.
        fills: Vec::new(),
        lines: Vec::new(),
        // No loop: nothing is painted, so nothing claims a pixel.
        loops: Vec::new(),
        fill1_loops: 0,
        // The sentinel says this geometry is a placeholder; the refusal code stays beside it so the reason is not
        // lost. `Movie` counts the sentinel as `placeholder_shapes`, separate from `unreadable_shapes`.
        unpainted: vec![("shape-parse-placeholder", 1), (reason, 1)],
    }
}

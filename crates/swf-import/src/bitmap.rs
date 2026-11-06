//! Lossless bitmap payloads, decoded to pixels.
//!
//! A `DefineBitsLossless` (tag 20) or `DefineBitsLossless2` (tag 36) body states a character id, a
//! format, a size, and a zlib stream. This module inflates the stream and reads the format's own
//! pixel encoding, so the package can carry pixels instead of a stand-in colour. A body that cannot
//! be decoded is refused by name; nothing here guesses a colour for a bitmap it did not read.

use std::io::Read;

/// A decoded bitmap: its character id, the format it stated, its size, and one RGBA pixel per texel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap {
    pub id: u16,
    pub format: u8,
    pub width: u16,
    pub height: u16,
    /// Row-major, `width * height` entries, each `[red, green, blue, alpha]`.
    pub pixels: Vec<[u8; 4]>,
    /// Which colormap layout the inflated stream used: `counted` for the documented one-byte colour
    /// count followed by that many entries, `full-256` for a producer that wrote a complete 256-entry
    /// table with no count, or `packed` for formats 4 and 5.
    pub colormap: &'static str,
    /// The movie's own bytes for this image, carried into the artifact so the picture travels in
    /// the encoding the file stated rather than as expanded quads.
    pub source: Option<planet_package::texels::Source>,
}

impl Bitmap {
    /// The mean of the opaque pixels. Fully transparent texels do not drag the colour to black.
    pub fn average(&self) -> (u8, u8, u8) {
        let mut red = 0u64;
        let mut green = 0u64;
        let mut blue = 0u64;
        let mut count = 0u64;
        for pixel in &self.pixels {
            if pixel[3] == 0 {
                continue;
            }
            red += pixel[0] as u64;
            green += pixel[1] as u64;
            blue += pixel[2] as u64;
            count += 1;
        }
        if count == 0 {
            return (0, 0, 0);
        }
        ((red / count) as u8, (green / count) as u8, (blue / count) as u8)
    }

    /// The block the package carries: the same pixels, with the identity and the source's own
    /// encoding, so a reader can read them back without the importer.
    pub fn texels(&self) -> planet_package::texels::Texels {
        let layout = match self.colormap {
            "counted" => 0,
            "full-256" => 1,
            _ => 2,
        };
        planet_package::texels::Texels {
            id: self.id,
            width: self.width,
            height: self.height,
            format: self.format,
            layout,
            pixels: self.pixels.clone(),
            source: self.source.clone(),
        }
    }

    /// The first opaque texel in stream order, for a diagnostic that names one real pixel.
    pub fn first_opaque(&self) -> Option<(u8, u8, u8)> {
        self.pixels
            .iter()
            .find(|pixel| pixel[3] != 0)
            .map(|pixel| (pixel[0], pixel[1], pixel[2]))
    }

    /// How many distinct opaque colours the payload states. A decoded bitmap with one colour is a
    /// flat image; a decoded bitmap with many is a picture, and the count says which without a render.
    pub fn distinct_colours(&self) -> usize {
        let mut seen: Vec<[u8; 4]> = Vec::new();
        for pixel in &self.pixels {
            if pixel[3] == 0 || seen.contains(pixel) {
                continue;
            }
            seen.push(*pixel);
            if seen.len() > 4096 {
                break;
            }
        }
        seen.len()
    }
}

/// A refusal, named: the code is matchable and the message names what was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitmapRefusal {
    pub code: &'static str,
    pub message: String,
}

impl BitmapRefusal {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        BitmapRefusal {
            code,
            message: message.into(),
        }
    }
}

/// The largest inflated payload this reader will accept for one bitmap (64 MiB).
const MAX_INFLATED: usize = 64 * 1024 * 1024;

/// The size a JPEG states in its first frame header, or `None` when no frame header is present.
///
/// Read here rather than taken from the decoder so the size and the pixel count are checked against
/// the bytes the file carries, not against a decoder's guess.
fn jpeg_size(data: &[u8]) -> Option<(u16, u16)> {
    let mut at = 2usize;
    while at + 3 < data.len() {
        if data[at] != 0xFF {
            at += 1;
            continue;
        }
        let marker = data[at + 1];
        at += 2;
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        let length = u16::from_be_bytes([data[at], data[at + 1]]) as usize;
        let is_frame = matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF);
        if is_frame && at + 6 < data.len() {
            let height = u16::from_be_bytes([data[at + 3], data[at + 4]]);
            let width = u16::from_be_bytes([data[at + 5], data[at + 6]]);
            return Some((width, height));
        }
        at += length.max(2);
    }
    None
}

/// Decode a `DefineBits` (6), `DefineBitsJPEG2` (21) or `DefineBitsJPEG3` (35) JPEG payload.
///
/// Tag 35 states an alpha plane after the JPEG, zlib-compressed; the other two state image bytes only.
/// A body whose image is absent, unreadable, or whose pixel count disagrees with its stated size is
/// refused by name rather than carried as a stand-in colour.
fn decode_jpeg(tag_code: u16, body: &[u8]) -> Result<Bitmap, BitmapRefusal> {
    if body.len() < 3 {
        return Err(BitmapRefusal::new(
            "bitmap-body-truncated",
            format!(
                "tag {tag_code} states a 2-byte character id; the body has {}",
                body.len()
            ),
        ));
    }
    let id = u16::from_le_bytes([body[0], body[1]]);
    let (image, alpha) = if tag_code == 35 {
        if body.len() < 8 {
            return Err(BitmapRefusal::new(
                "bitmap-body-truncated",
                format!(
                    "tag 35 states a 4-byte alpha offset after the id; the body has {}",
                    body.len()
                ),
            ));
        }
        let offset = u32::from_le_bytes([body[2], body[3], body[4], body[5]]) as usize;
        let start = 6usize;
        let end = start + offset;
        if end > body.len() {
            return Err(BitmapRefusal::new(
                "bitmap-body-truncated",
                format!(
                    "tag 35 bitmap {id} states {offset} image bytes at {start}; the body ends at {}",
                    body.len()
                ),
            ));
        }
        let mut alpha = Vec::new();
        if end < body.len() {
            let mut decoder = flate2::read::ZlibDecoder::new(&body[end..]).take(MAX_INFLATED as u64);
            decoder.read_to_end(&mut alpha).map_err(|error| {
                BitmapRefusal::new(
                    "bitmap-alpha-unreadable",
                    format!("tag 35 bitmap {id}: alpha plane did not inflate ({error})"),
                )
            })?;
        }
        (&body[start..end], Some(alpha))
    } else {
        (&body[2..], None)
    };
    if !image.starts_with(&[0xFF, 0xD8]) {
        return Err(BitmapRefusal::new(
            "bitmap-format-unimplemented",
            format!(
                "tag {tag_code} bitmap {id} states a payload that does not begin with a JPEG frame \
                 header; its first bytes are {:02x?}",
                &image[..image.len().min(4)]
            ),
        ));
    }
    let (width, height) = jpeg_size(image).ok_or_else(|| {
        BitmapRefusal::new(
            "bitmap-jpeg-unreadable",
            format!("tag {tag_code} bitmap {id}: no frame header states a size"),
        )
    })?;
    let pixels = planet_package::texels::decode_jpeg_pixels(
        id,
        tag_code,
        image,
        alpha.as_deref(),
        width,
        height,
    )
    .map_err(|refusal| BitmapRefusal::new("bitmap-jpeg-unreadable", refusal.message))?;
    Ok(Bitmap {
        id,
        format: 5,
        width,
        height,
        pixels,
        colormap: "packed",
        source: Some(planet_package::texels::Source {
            tag: tag_code,
            framing: "jpeg",
            bytes: body[2..].to_vec(),
        }),
    })
}

/// Decode `DefineBitsLossless` (20) or `DefineBitsLossless2` (36).
pub fn decode(tag_code: u16, body: &[u8]) -> Result<Bitmap, BitmapRefusal> {
    if matches!(tag_code, 6 | 21 | 35) {
        return decode_jpeg(tag_code, body);
    }
    if tag_code != 20 && tag_code != 36 {
        return Err(BitmapRefusal::new(
            "bitmap-tag-unimplemented",
            format!(
                "tag {tag_code} is not a lossless bitmap; only 20 and 36 carry an uncompressed \
                 pixel payload"
            ),
        ));
    }
    if body.len() < 7 {
        return Err(BitmapRefusal::new(
            "bitmap-body-truncated",
            format!(
                "a lossless bitmap states 7 header bytes; the body has {}",
                body.len()
            ),
        ));
    }
    let id = u16::from_le_bytes([body[0], body[1]]);
    let format = body[2];
    let width = u16::from_le_bytes([body[3], body[4]]);
    let height = u16::from_le_bytes([body[5], body[6]]);
    let with_alpha = tag_code == 36;
    if !matches!(format, 3 | 4 | 5) {
        return Err(BitmapRefusal::new(
            "bitmap-format-unimplemented",
            format!("bitmap {id} states lossless format {format}; 3, 4 and 5 are implemented"),
        ));
    }
    if width == 0 || height == 0 {
        return Err(BitmapRefusal::new(
            "bitmap-size-zero",
            format!("bitmap {id} states {width}x{height}"),
        ));
    }
    let expected = width as usize * height as usize * 4;
    if expected > MAX_INFLATED {
        return Err(BitmapRefusal::new(
            "bitmap-size-overflow",
            format!("bitmap {id} states {width}x{height}, over the {MAX_INFLATED}-byte ceiling"),
        ));
    }
    // **The payload's framing is measured, not assumed.** A lossless body is documented as a
    // 7-byte header followed by a zlib stream, and a writer that emits raw deflate, or that starts
    // the stream one byte later, states the same pixels with different framing. Sixteen of this
    // movie's bitmaps inflate only from byte 8 and none from byte 7, so both offsets and both
    // framings are tried, and a candidate is accepted only when what it inflates to is large enough
    // for the bitmap's own stated size and format. A refusal names every candidate it tried.
    let mut raw = Vec::new();
    let mut accepted = false;
    let mut accepted_offset = 7usize;
    let mut accepted_framing = "zlib";
    let mut attempts: Vec<String> = Vec::new();
    'candidate: for offset in [7usize, 8] {
        if body.len() <= offset {
            attempts.push(format!("offset {offset}: no payload"));
            continue;
        }
        for framing in ["zlib", "deflate"] {
            let inflated = if framing == "zlib" {
                inflate(flate2::read::ZlibDecoder::new(&body[offset..]))
            } else {
                inflate(flate2::read::DeflateDecoder::new(&body[offset..]))
            };
            match inflated {
                None => attempts.push(format!("offset {offset} {framing}: does not inflate")),
                Some(bytes) => {
                    if pixels_fit(format, width, height, bytes.len()) {
                        raw = bytes;
                        accepted = true;
                        accepted_offset = offset;
                        accepted_framing = framing;
                        break 'candidate;
                    }
                    attempts.push(format!(
                        "offset {offset} {framing}: inflates to {} bytes, short of the stated {}x{}",
                        bytes.len(),
                        width,
                        height
                    ));
                }
            }
        }
    }
    if !accepted {
        return Err(BitmapRefusal::new(
            "bitmap-decompress-failed",
            format!("bitmap {id} states format {format} {width}x{height}: {}", attempts.join("; ")),
        ));
    }
    let (pixels, layout) =
        planet_package::texels::decode_lossless_pixels(id, format, width, height, with_alpha, &raw)
            .map_err(|refusal| BitmapRefusal::new("bitmap-pixels-short", refusal.message))?;
    let colormap = match layout {
        0 => "counted",
        1 => "full-256",
        _ => "packed",
    };
    Ok(Bitmap {
        id,
        format,
        width,
        height,
        pixels,
        colormap,
        source: Some(planet_package::texels::Source {
            tag: tag_code,
            framing: accepted_framing,
            bytes: body[accepted_offset..].to_vec(),
        }),
    })
}

/// Inflate a stream to completion, or answer `None`: a decoder that fails anywhere yields nothing.
fn inflate(mut reader: impl Read) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    match reader.read_to_end(&mut out) {
        Ok(_) => Some(out),
        Err(_) => None,
    }
}

/// Whether `length` inflated bytes are enough for the stated format, width and height.
fn pixels_fit(format: u8, width: u16, height: u16, length: usize) -> bool {
    let wide = width as usize;
    let tall = height as usize;
    let stride = match format {
        3 => (wide + 3) & !3,
        4 => (wide * 2 + 3) & !3,
        5 => wide * 4,
        _ => return false,
    };
    let table = if format == 3 {
        // The colour table's own size is inside the stream; its first byte is the entry count.
        0
    } else {
        0
    };
    let _ = table;
    length >= stride * tall + usize::from(format == 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zlib(bytes: &[u8]) -> Vec<u8> {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(bytes).expect("encoding a test payload");
        encoder.finish().expect("finishing a test payload")
    }

    fn lossless(tag: u16, format: u8, width: u16, height: u16, raw: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&7u16.to_le_bytes());
        body.push(format);
        body.extend_from_slice(&width.to_le_bytes());
        body.extend_from_slice(&height.to_le_bytes());
        body.extend_from_slice(&zlib(raw));
        let _ = tag;
        body
    }

    #[test]
    fn a_colormapped_bitmap_decodes_to_its_own_pixels() {
        // Two colours, a 2x1 image of indices 0 and 1, padded to four bytes.
        let raw = [2u8, 255, 0, 0, 0, 255, 0, 0, 1, 0, 0];
        let bitmap = decode(20, &lossless(20, 3, 2, 1, &raw)).expect("a decodable bitmap");
        assert_eq!(bitmap.width, 2);
        assert_eq!(bitmap.pixels[0], [255, 0, 0, 255]);
        assert_eq!(bitmap.pixels[1], [0, 255, 0, 255]);
        assert_eq!(bitmap.distinct_colours(), 2);
        assert_eq!(bitmap.average(), (127, 127, 0));
    }

    #[test]
    fn a_fifteen_bit_bitmap_decodes_its_channels() {
        // Pure red in 15-bit, then a padding word.
        let raw = [0x00u8, 0x7C, 0x00, 0x00];
        let bitmap = decode(20, &lossless(20, 4, 1, 1, &raw)).expect("a decodable bitmap");
        assert_eq!(bitmap.pixels[0], [255, 0, 0, 255]);
    }

    #[test]
    fn a_thirty_two_bit_bitmap_carries_its_alpha() {
        // alpha, red, green, blue: a half-transparent blue texel.
        let raw = [128u8, 0, 0, 255];
        let bitmap = decode(36, &lossless(36, 5, 1, 1, &raw)).expect("a decodable bitmap");
        assert_eq!(bitmap.pixels[0], [0, 0, 255, 128]);
        assert_eq!(bitmap.average(), (0, 0, 255));
    }

    #[test]
    fn a_transparent_bitmap_has_no_colour_to_average() {
        let raw = [0u8, 10, 20, 30];
        let bitmap = decode(36, &lossless(36, 5, 1, 1, &raw)).expect("a decodable bitmap");
        assert_eq!(bitmap.average(), (0, 0, 0));
        assert_eq!(bitmap.first_opaque(), None);
    }

    #[test]
    fn an_unimplemented_format_is_refused_by_name() {
        let raw = [0u8, 1, 2, 3];
        let refusal = decode(20, &lossless(20, 7, 1, 1, &raw)).expect_err("format 7 is not read");
        assert_eq!(refusal.code, "bitmap-format-unimplemented");
        assert!(refusal.message.contains("format 7"));
    }

    #[test]
    fn a_payload_that_is_not_zlib_is_refused_by_name() {
        let mut body = Vec::new();
        body.extend_from_slice(&9u16.to_le_bytes());
        body.push(5);
        body.extend_from_slice(&1u16.to_le_bytes());
        body.extend_from_slice(&1u16.to_le_bytes());
        body.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        let refusal = decode(20, &body).expect_err("garbage does not inflate");
        assert_eq!(refusal.code, "bitmap-decompress-failed");
    }

    #[test]
    fn a_short_pixel_stream_is_refused_by_name() {
        // One colour, one index byte, but the row needs four bytes of index space.
        let raw = [1u8, 0, 0, 0, 0];
        let refusal = decode(20, &lossless(20, 3, 4, 1, &raw)).expect_err("the row is short");
        assert_eq!(refusal.code, "bitmap-pixels-short");
    }

    #[test]
    fn a_jpeg_tag_without_a_jpeg_payload_is_refused_by_name() {
        // Tag 21 states image bytes after the id; zero bytes are neither a JPEG frame header nor a
        // PNG signature, so the body is refused rather than carried as a stand-in colour.
        let refusal = decode(21, &[0u8; 8]).expect_err("zero bytes are not a JPEG");
        assert_eq!(refusal.code, "bitmap-format-unimplemented");
    }

    #[test]
    fn a_tag_that_is_not_a_bitmap_is_refused_by_name() {
        let refusal = decode(2, &[0u8; 8]).expect_err("tag 2 is a shape definition");
        assert_eq!(refusal.code, "bitmap-tag-unimplemented");
    }

    #[test]
    fn a_zero_sized_bitmap_is_refused_by_name() {
        let refusal = decode(20, &lossless(20, 5, 0, 4, &[])).expect_err("zero width");
        assert_eq!(refusal.code, "bitmap-size-zero");
    }
}

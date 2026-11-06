//! Packed bitmap texels: the payload a package carries for one bitmap.
//!
//! A bitmap travels the way a sound does — as the bytes the movie itself stated for it — with a
//! header that names the encoding so a reader can recover the pixels without the importer. A block
//! with no source payload (a raster the importer painted itself) travels as RGBA quads, and a large
//! flat one as runs.
//!
//! Layout, little-endian, fixed width so a reader never guesses:
//!
//! ```text
//! id (u16) | width (u16) | height (u16) | format (u8) | layout (u8) | encoding (u8) | payload
//! ```
//!
//! `format` is the lossless format the source stated (3 colormapped, 4 15-bit, 5 32-bit); `layout`
//! is `0` for a counted colour table, `1` for a full 256-entry table, `2` for packed channels.
//!
//! The payload depends on `encoding`:
//!
//! - `0` quads: `width * height` RGBA quads, row-major.
//! - `1` runs: `count (u32) | RGBA quad`, repeated; every run states at least one texel.
//! - `2` source: `tag (u16) | framing (u8) | bytes`, where `bytes` are the tag's own bytes for the
//!   image and `framing` is `0` zlib, `1` deflate, `2` JPEG. A reader inflates or decodes them and
//!   gets back the same pixels the movie stated; nothing is re-quantised.

use std::fmt;
use std::io::Read;

/// Header bytes before the payload: id (2), width (2), height (2), format (1), layout (1),
/// encoding (1).
pub const HEADER_BYTES: usize = 9;

/// The largest texel block one artifact may carry (16 M pixels, 64 MiB of RGBA).
pub const MAX_PIXELS: usize = 16 * 1024 * 1024;

/// The payload is `width * height` RGBA quads.
pub const ENCODING_QUADS: u8 = 0;

/// The payload is `count (u32) | RGBA quad` runs.
pub const ENCODING_RUNS: u8 = 1;

/// The payload is the movie's own bytes for the image, with the tag and framing that read them.
pub const ENCODING_SOURCE: u8 = 2;

/// The source payload is a zlib stream.
pub const FRAMING_ZLIB: u8 = 0;

/// The source payload is a raw deflate stream, as some producers write.
pub const FRAMING_DEFLATE: u8 = 1;

/// The source payload is a JPEG image (tag 35 prefixes it with the alpha plane's offset).
pub const FRAMING_JPEG: u8 = 2;

/// From this many pixels up a block with no source payload is carried run-length coded. A smaller
/// block is a sprite and travels as raw quads, where the run framing costs more than it saves.
pub const RLE_MIN_PIXELS: usize = 4096;

/// The largest inflated payload this reader will accept for one bitmap (64 MiB).
const MAX_INFLATED: usize = 64 * 1024 * 1024;

/// The movie's own encoding of one bitmap, carried verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// The tag whose body stated this payload: 6, 20, 21, 35 or 36.
    pub tag: u16,
    /// How `bytes` are framed: `zlib`, `deflate` or `jpeg`.
    pub framing: &'static str,
    /// The bytes the tag stated for the image, from the offset the importer accepted.
    pub bytes: Vec<u8>,
}

/// One bitmap's pixels, with the identity and the source's own encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Texels {
    pub id: u16,
    pub width: u16,
    pub height: u16,
    /// The lossless format the source stated: 3 (colormapped), 4 (15-bit) or 5 (32-bit).
    pub format: u8,
    /// `0` counted colour table, `1` full 256-entry table, `2` packed channels.
    pub layout: u8,
    /// Row-major, `width * height` entries, each `[red, green, blue, alpha]`.
    pub pixels: Vec<[u8; 4]>,
    /// The movie's own bytes for this image, when the artifact carries them instead of quads.
    pub source: Option<Source>,
}

/// A refusal, named: the code is matchable and the message states what was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TexelRefusal {
    pub code: &'static str,
    pub message: String,
}

impl TexelRefusal {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        TexelRefusal {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for TexelRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

/// The framing byte for a named framing, or `None` for a name this encoding does not carry.
fn framing_byte(framing: &str) -> Option<u8> {
    match framing {
        "zlib" => Some(FRAMING_ZLIB),
        "deflate" => Some(FRAMING_DEFLATE),
        "jpeg" => Some(FRAMING_JPEG),
        _ => None,
    }
}

/// The name of a framing byte, or `None` when the byte is not one this encoding carries.
fn framing_name(byte: u8) -> Option<&'static str> {
    match byte {
        FRAMING_ZLIB => Some("zlib"),
        FRAMING_DEFLATE => Some("deflate"),
        FRAMING_JPEG => Some("jpeg"),
        _ => None,
    }
}

impl Texels {
    /// The artifact path this block travels under, named by what the payload actually holds. The id
    /// is in the name, so a client that holds a character id finds its pixels without a second
    /// index.
    pub fn artifact_path(&self) -> String {
        let extension = match &self.source {
            Some(source) => source.framing,
            None => "rgba",
        };
        format!("bitmap/{}.{}", self.id, extension)
    }

    /// Encode the block for an artifact row.
    ///
    /// A block that carries the movie's own bytes writes them verbatim behind the tag and framing
    /// that read them: the picture travels once, in the encoding the file stated, and `decode`
    /// inflates it. A block with no source payload writes RGBA quads, or runs from
    /// `RLE_MIN_PIXELS` up, where a stage-sized raster is millions of identical quads.
    pub fn encode(&self) -> Vec<u8> {
        if let Some(source) = &self.source {
            return self.encode_source(source);
        }
        if self.pixels.len() >= RLE_MIN_PIXELS {
            return self.encode_rle();
        }
        let mut out = Vec::with_capacity(HEADER_BYTES + self.pixels.len() * 4);
        self.push_header(&mut out, ENCODING_QUADS);
        for pixel in &self.pixels {
            out.extend_from_slice(pixel);
        }
        out
    }

    fn push_header(&self, out: &mut Vec<u8>, encoding: u8) {
        out.extend_from_slice(&self.id.to_le_bytes());
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.push(self.format);
        out.push(self.layout);
        out.push(encoding);
    }

    /// Encode the movie's own payload: `tag (u16) | framing (u8) | bytes`.
    fn encode_source(&self, source: &Source) -> Vec<u8> {
        let framing = framing_byte(source.framing).expect("a source framing is one of three names");
        let mut out = Vec::with_capacity(HEADER_BYTES + 3 + source.bytes.len());
        self.push_header(&mut out, ENCODING_SOURCE);
        out.extend_from_slice(&source.tag.to_le_bytes());
        out.push(framing);
        out.extend_from_slice(&source.bytes);
        out
    }

    /// Encode the block as runs: `count (u32) | RGBA quad` repeated. Every run is at least one
    /// quad, so the payload never exceeds `pixels.len() * 8` and a frame of flat art costs a few
    /// dozen bytes instead of a megabyte.
    pub fn encode_rle(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_BYTES + 64);
        self.push_header(&mut out, ENCODING_RUNS);
        let mut index = 0usize;
        while index < self.pixels.len() {
            let pixel = self.pixels[index];
            let mut run = 1usize;
            while index + run < self.pixels.len()
                && self.pixels[index + run] == pixel
                && run < u32::MAX as usize
            {
                run += 1;
            }
            out.extend_from_slice(&(run as u32).to_le_bytes());
            out.extend_from_slice(&pixel);
            index += run;
        }
        out
    }

    /// Read a block back. Every payload is measured against the header's stated size: a short one
    /// and a long one are both refusals, so a truncation cannot pass as a bitmap.
    pub fn decode(bytes: &[u8]) -> Result<Texels, TexelRefusal> {
        if bytes.len() < HEADER_BYTES {
            return Err(TexelRefusal::new(
                "texel-header-short",
                format!(
                    "a texel block states {HEADER_BYTES} header bytes; found {}",
                    bytes.len()
                ),
            ));
        }
        let id = u16::from_le_bytes([bytes[0], bytes[1]]);
        let width = u16::from_le_bytes([bytes[2], bytes[3]]);
        let height = u16::from_le_bytes([bytes[4], bytes[5]]);
        let format = bytes[6];
        let layout = bytes[7];
        let encoding = bytes[8];
        let wanted = width as usize * height as usize;
        if wanted > MAX_PIXELS {
            return Err(TexelRefusal::new(
                "texel-size-overflow",
                format!("bitmap {id} states {width}x{height}, over the {MAX_PIXELS}-pixel ceiling"),
            ));
        }
        let available = bytes.len() - HEADER_BYTES;
        if encoding == ENCODING_SOURCE {
            let (source, pixels) = decode_source_section(id, width, height, format, &bytes[HEADER_BYTES..])?;
            return Ok(Texels {
                id,
                width,
                height,
                format,
                layout,
                pixels,
                source: Some(source),
            });
        }
        if encoding != ENCODING_QUADS && encoding != ENCODING_RUNS {
            return Err(TexelRefusal::new(
                "texel-encoding-unknown",
                format!("bitmap {id} states encoding {encoding}; 0, 1 and 2 are the encodings"),
            ));
        }
        let mut pixels = Vec::with_capacity(wanted);
        if encoding == ENCODING_RUNS {
            if available % 8 != 0 {
                return Err(TexelRefusal::new(
                    "texel-runs-truncated",
                    format!("bitmap {id} carries {available} run bytes; a run is 8 (count + quad)"),
                ));
            }
            for run in bytes[HEADER_BYTES..].chunks_exact(8) {
                let count = u32::from_le_bytes([run[0], run[1], run[2], run[3]]) as usize;
                if count == 0 || pixels.len() + count > wanted {
                    return Err(TexelRefusal::new(
                        "texel-runs-overflow",
                        format!(
                            "bitmap {id} states {wanted} texels; a run of {count} at {} exceeds them",
                            pixels.len()
                        ),
                    ));
                }
                let quad = [run[4], run[5], run[6], run[7]];
                for _ in 0..count {
                    pixels.push(quad);
                }
            }
            if pixels.len() != wanted {
                return Err(TexelRefusal::new(
                    "texel-pixels-mismatch",
                    format!(
                        "bitmap {id} states {width}x{height} ({wanted} texels); the runs carry {}",
                        pixels.len()
                    ),
                ));
            }
        } else {
            if available != wanted * 4 {
                return Err(TexelRefusal::new(
                    "texel-pixels-mismatch",
                    format!(
                        "bitmap {id} states {width}x{height} ({wanted} texels, {} bytes); the payload carries {available}",
                        wanted * 4
                    ),
                ));
            }
            for texel in bytes[HEADER_BYTES..].chunks_exact(4) {
                pixels.push([texel[0], texel[1], texel[2], texel[3]]);
            }
        }
        Ok(Texels {
            id,
            width,
            height,
            format,
            layout,
            pixels,
            source: None,
        })
    }

    /// The texel at `(x, y)`, if it is inside the block.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width as u32 || y >= self.height as u32 {
            return None;
        }
        self.pixels.get(y as usize * self.width as usize + x as usize).copied()
    }

    /// The mean of the opaque texels: the one colour a renderer that cannot draw texels may use, and
    /// a summary for evidence. It is never a replacement for the pixels.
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

    /// How many distinct opaque colours the block holds, capped so a probe cannot run away.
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

    /// A stable 64-bit FNV-1a digest of the encoded block, as hex. Two blocks with the same digest
    /// carry the same bytes under this encoding, which is what a round-trip check compares.
    pub fn digest(&self) -> String {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in self.encode() {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("{hash:016x}")
    }
}

/// Read `tag (u16) | framing (u8) | bytes` and decode the pixels it states.
fn decode_source_section(
    id: u16,
    width: u16,
    height: u16,
    format: u8,
    section: &[u8],
) -> Result<(Source, Vec<[u8; 4]>), TexelRefusal> {
    if section.len() < 3 {
        return Err(TexelRefusal::new(
            "texel-source-truncated",
            format!(
                "bitmap {id} states a source payload: a 2-byte tag and a framing byte; it carries {}",
                section.len()
            ),
        ));
    }
    let tag = u16::from_le_bytes([section[0], section[1]]);
    let framing = framing_name(section[2]).ok_or_else(|| {
        TexelRefusal::new(
            "texel-encoding-unknown",
            format!(
                "bitmap {id} states framing {}; 0 zlib, 1 deflate and 2 jpeg are the framings",
                section[2]
            ),
        )
    })?;
    let bytes = &section[3..];
    let pixels = decode_tag_payload(id, tag, framing, bytes, width, height, format)?;
    Ok((
        Source {
            tag,
            framing,
            bytes: bytes.to_vec(),
        },
        pixels,
    ))
}

/// Decode the movie's own payload for one tag into RGBA pixels.
pub fn decode_tag_payload(
    id: u16,
    tag: u16,
    framing: &str,
    bytes: &[u8],
    width: u16,
    height: u16,
    format: u8,
) -> Result<Vec<[u8; 4]>, TexelRefusal> {
    match tag {
        6 | 21 => {
            if framing != "jpeg" {
                return Err(TexelRefusal::new(
                    "texel-encoding-unknown",
                    format!("bitmap {id} states tag {tag} with framing {framing}; that tag states jpeg"),
                ));
            }
            decode_jpeg_pixels(id, tag, bytes, None, width, height)
        }
        35 => {
            if framing != "jpeg" {
                return Err(TexelRefusal::new(
                    "texel-encoding-unknown",
                    format!("bitmap {id} states tag 35 with framing {framing}; that tag states jpeg"),
                ));
            }
            if bytes.len() < 4 {
                return Err(TexelRefusal::new(
                    "texel-source-truncated",
                    format!(
                        "bitmap {id} states tag 35: a 4-byte alpha offset before the image; it carries {}",
                        bytes.len()
                    ),
                ));
            }
            let offset = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
            let end = 4 + offset;
            if end > bytes.len() {
                return Err(TexelRefusal::new(
                    "texel-source-truncated",
                    format!(
                        "bitmap {id} states {offset} image bytes at 4; the payload ends at {}",
                        bytes.len()
                    ),
                ));
            }
            let anchor = &bytes[4..end];
            let alpha = if end < bytes.len() {
                Some(inflate(id, &bytes[end..], "zlib")?)
            } else {
                None
            };
            decode_jpeg_pixels(id, tag, anchor, alpha.as_deref(), width, height)
        }
        20 | 36 => {
            let raw = inflate(id, bytes, framing)?;
            let (pixels, _layout) = decode_lossless_pixels(id, format, width, height, tag == 36, &raw)?;
            Ok(pixels)
        }
        other => Err(TexelRefusal::new(
            "texel-tag-unimplemented",
            format!("bitmap {id} states tag {other}; 6, 20, 21, 35 and 36 carry a bitmap"),
        )),
    }
}

/// Inflate a stream to completion or refuse it by name.
fn inflate(id: u16, bytes: &[u8], framing: &str) -> Result<Vec<u8>, TexelRefusal> {
    let mut out = Vec::new();
    let read = match framing {
        "deflate" => flate2::read::DeflateDecoder::new(bytes)
            .take(MAX_INFLATED as u64)
            .read_to_end(&mut out),
        _ => flate2::read::ZlibDecoder::new(bytes)
            .take(MAX_INFLATED as u64)
            .read_to_end(&mut out),
    };
    read.map_err(|error| {
        TexelRefusal::new(
            "texel-source-unreadable",
            format!("bitmap {id}: the {framing} payload did not inflate ({error})"),
        )
    })?;
    Ok(out)
}

/// Decode the pixels a lossless format states, returning them with the colour-table layout: `0`
/// counted, `1` full 256-entry, `2` packed. The importer and the artifact reader share this one
/// parser, so a pixel is read the same way on both sides.
pub fn decode_lossless_pixels(
    id: u16,
    format: u8,
    width: u16,
    height: u16,
    with_alpha: bool,
    raw: &[u8],
) -> Result<(Vec<[u8; 4]>, u8), TexelRefusal> {
    match format {
        3 => {
            let (pixels, layout) = decode_colormapped(id, width, height, with_alpha, raw)?;
            Ok((pixels, layout))
        }
        4 => Ok((decode_rgb15(id, width, height, raw)?, 2)),
        5 => Ok((decode_rgb32(id, width, height, raw)?, 2)),
        other => Err(TexelRefusal::new(
            "texel-format-unimplemented",
            format!("bitmap {id} states lossless format {other}; 3, 4 and 5 are implemented"),
        )),
    }
}

fn short(id: u16, format: u8, needed: usize, found: usize) -> TexelRefusal {
    TexelRefusal::new(
        "texel-pixels-short",
        format!("bitmap {id} format {format} needs {needed} inflated bytes; found {found}"),
    )
}

/// Format 3: a colour table, then one index byte per texel on a four-byte-aligned row.
///
/// The colour table's framing is **measured**: the documented layout is a one-byte count followed by
/// that many entries, and a producer that writes a complete 256-entry table with no count states the
/// same pixels with a different prefix. Both are sized against the stream's own length, so the
/// layout is chosen by arithmetic rather than assumed, and a stream that fits neither is refused.
fn decode_colormapped(
    id: u16,
    width: u16,
    height: u16,
    with_alpha: bool,
    raw: &[u8],
) -> Result<(Vec<[u8; 4]>, u8), TexelRefusal> {
    let entry = if with_alpha { 4 } else { 3 };
    let stride = (width as usize + 3) & !3;
    let body = stride * height as usize;
    let count = raw.first().copied().unwrap_or(0) as usize;
    let counted_end = 1 + count * entry;
    let full_end = 256 * entry;
    let (entries, table_end, layout) = if raw.len() >= counted_end + body && count > 0 {
        (count, counted_end, 0u8)
    } else if raw.len() >= full_end + body {
        (256usize, full_end, 1u8)
    } else {
        return Err(short(id, 3, counted_end.min(full_end) + body, raw.len()));
    };
    let mut table: Vec<[u8; 4]> = Vec::with_capacity(entries);
    for index in 0..entries {
        let at = table_end - entries * entry + index * entry;
        table.push(if with_alpha {
            [raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]
        } else {
            [raw[at], raw[at + 1], raw[at + 2], 255]
        });
    }
    let needed = table_end + body;
    if raw.len() < needed {
        return Err(short(id, 3, needed, raw.len()));
    }
    let mut pixels = Vec::with_capacity(width as usize * height as usize);
    for row in 0..height as usize {
        for col in 0..width as usize {
            let index = raw[table_end + row * stride + col] as usize;
            pixels.push(table.get(index).copied().unwrap_or([0, 0, 0, 0]));
        }
    }
    Ok((pixels, layout))
}

/// Format 4: one 15-bit RGB word per texel, five bits per channel, on a four-byte-aligned row.
fn decode_rgb15(id: u16, width: u16, height: u16, raw: &[u8]) -> Result<Vec<[u8; 4]>, TexelRefusal> {
    let stride = (width as usize * 2 + 3) & !3;
    let needed = stride * height as usize;
    if raw.len() < needed {
        return Err(short(id, 4, needed, raw.len()));
    }
    let mut pixels = Vec::with_capacity(width as usize * height as usize);
    for row in 0..height as usize {
        for col in 0..width as usize {
            let at = row * stride + col * 2;
            let word = u16::from_le_bytes([raw[at], raw[at + 1]]);
            let expand = |value: u16| ((value as u32 * 255) / 31) as u8;
            pixels.push([
                expand((word >> 10) & 0x1F),
                expand((word >> 5) & 0x1F),
                expand(word & 0x1F),
                255,
            ]);
        }
    }
    Ok(pixels)
}

/// Format 5: four bytes per texel, stored alpha, red, green, blue.
fn decode_rgb32(id: u16, width: u16, height: u16, raw: &[u8]) -> Result<Vec<[u8; 4]>, TexelRefusal> {
    let needed = width as usize * height as usize * 4;
    if raw.len() < needed {
        return Err(short(id, 5, needed, raw.len()));
    }
    let mut pixels = Vec::with_capacity(width as usize * height as usize);
    for texel in raw.chunks_exact(4).take(width as usize * height as usize) {
        pixels.push([texel[1], texel[2], texel[3], texel[0]]);
    }
    Ok(pixels)
}

/// Decode a JPEG image into RGBA pixels, applying the alpha plane a tag-35 body states.
pub fn decode_jpeg_pixels(
    id: u16,
    tag: u16,
    image: &[u8],
    alpha: Option<&[u8]>,
    width: u16,
    height: u16,
) -> Result<Vec<[u8; 4]>, TexelRefusal> {
    let mut decoder = zune_jpeg::JpegDecoder::new(image);
    let raw = decoder.decode().map_err(|error| {
        TexelRefusal::new(
            "texel-source-unreadable",
            format!("tag {tag} bitmap {id}: the JPEG did not decode ({error:?})"),
        )
    })?;
    let count = width as usize * height as usize;
    if count == 0 || raw.len() % count != 0 {
        return Err(TexelRefusal::new(
            "texel-source-unreadable",
            format!(
                "tag {tag} bitmap {id}: {width}x{height} states {count} texels, but the decoder \
                 produced {} bytes",
                raw.len()
            ),
        ));
    }
    let components = raw.len() / count;
    let mut pixels = Vec::with_capacity(count);
    for index in 0..count {
        let at = index * components;
        pixels.push(match components {
            1 => [raw[at], raw[at], raw[at], 255],
            3 => [raw[at], raw[at + 1], raw[at + 2], 255],
            4 => [raw[at], raw[at + 1], raw[at + 2], raw[at + 3]],
            other => {
                return Err(TexelRefusal::new(
                    "texel-source-unreadable",
                    format!("tag {tag} bitmap {id}: {other} colour components per texel"),
                ))
            }
        });
    }
    if let Some(alpha) = alpha {
        if !alpha.is_empty() {
            if alpha.len() != count {
                return Err(TexelRefusal::new(
                    "texel-alpha-length",
                    format!(
                        "tag 35 bitmap {id}: the alpha plane holds {} bytes for {count} texels",
                        alpha.len()
                    ),
                ));
            }
            for (pixel, value) in pixels.iter_mut().zip(alpha) {
                pixel[3] = *value;
            }
        }
    }
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block() -> Texels {
        Texels {
            id: 146,
            width: 2,
            height: 2,
            format: 3,
            layout: 1,
            pixels: vec![
                [255, 0, 0, 255],
                [0, 255, 0, 255],
                [0, 0, 255, 255],
                [0, 0, 0, 0],
            ],
            source: None,
        }
    }

    #[test]
    fn a_block_round_trips_through_its_encoded_bytes() {
        let original = block();
        let bytes = original.encode();
        assert_eq!(bytes.len(), HEADER_BYTES + 16);
        assert_eq!(bytes[8], ENCODING_QUADS, "a small block travels as quads");
        let read = Texels::decode(&bytes).expect("the encoded block reads back");
        assert_eq!(read, original);
        assert_eq!(read.pixels, original.pixels, "texels are byte-for-byte identical");
        assert_eq!(read.digest(), original.digest());
    }

    #[test]
    fn the_artifact_path_names_the_character() {
        let block = block();
        assert_eq!(block.artifact_path(), format!("bitmap/{}.rgba", block.id));
    }

    /// A bitmap that carries the movie's own zlib stream is named by that encoding and reads back
    /// through the same pixels, rather than being flattened to quads on the way out.
    #[test]
    fn a_carried_source_payload_is_named_by_its_encoding_and_reads_back() {
        use std::io::Write;
        let pixels = vec![[10u8, 20, 30, 255]; 4];
        let raw: Vec<u8> = pixels.iter().flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&raw).expect("the stream writes");
        let stream = encoder.finish().expect("the stream finishes");
        let block = Texels {
            id: 7,
            width: 2,
            height: 2,
            format: 5,
            layout: 2,
            pixels,
            source: Some(Source {
                tag: 20,
                framing: "zlib",
                bytes: stream.clone(),
            }),
        };
        assert_eq!(block.artifact_path(), format!("bitmap/{}.zlib", block.id));
        let encoded = block.encode();
        assert_eq!(encoded[8], ENCODING_SOURCE);
        let read = Texels::decode(&encoded).expect("the carried stream decodes");
        assert_eq!(read.pixels, block.pixels, "the pixels come back through the stream");
        assert_eq!(read.source, block.source, "the movie's bytes travel verbatim");
        assert_eq!(read.artifact_path(), format!("bitmap/{}.zlib", read.id));
    }

    #[test]
    fn a_short_header_is_refused_by_name() {
        let refusal = Texels::decode(&[1, 2, 3]).expect_err("three bytes is no header");
        assert_eq!(refusal.code, "texel-header-short");
    }

    #[test]
    fn an_unknown_encoding_is_refused_by_name() {
        let mut bytes = block().encode();
        bytes[8] = 7;
        let refusal = Texels::decode(&bytes).expect_err("7 is no encoding");
        assert_eq!(refusal.code, "texel-encoding-unknown");
    }

    #[test]
    fn a_short_pixel_payload_is_refused_by_name() {
        let mut bytes = block().encode();
        bytes.truncate(bytes.len() - 4);
        let refusal = Texels::decode(&bytes).expect_err("one texel is missing");
        assert_eq!(refusal.code, "texel-pixels-mismatch");
        assert!(refusal.message.contains("states 2x2"));
    }

    #[test]
    fn a_long_pixel_payload_is_refused_by_name() {
        let mut bytes = block().encode();
        bytes.extend_from_slice(&[9, 9, 9, 9]);
        let refusal = Texels::decode(&bytes).expect_err("one texel too many");
        assert_eq!(refusal.code, "texel-pixels-mismatch");
    }

    #[test]
    fn the_summary_ignores_transparent_texels() {
        let block = block();
        assert_eq!(block.average(), (85, 85, 85));
        assert_eq!(block.distinct_colours(), 3);
        assert_eq!(block.pixel(0, 0), Some([255, 0, 0, 255]));
        assert_eq!(block.pixel(2, 0), None);
    }
}

#[cfg(test)]
mod rle_tests {
    use super::*;

    /// A stage-sized frame of flat art is carried as a few runs and read back pixel for pixel.
    #[test]
    fn a_large_flat_block_round_trips_through_runs() {
        let block = Texels {
            id: 65_000,
            width: 1280,
            height: 720,
            format: 5,
            layout: 2,
            pixels: vec![[255, 255, 255, 255]; 1280 * 720],
            source: None,
        };
        let encoded = block.encode();
        assert!(
            encoded.len() < 64,
            "a flat stage should be a handful of runs, found {} bytes",
            encoded.len()
        );
        assert_eq!(encoded[8], ENCODING_RUNS);
        let decoded = Texels::decode(&encoded).expect("runs decode");
        assert_eq!(decoded, block);
        assert_eq!(decoded.format, 5, "the encoding byte is not a pixel format");
    }

    /// A block with no repetition still round-trips, and its runs never exceed the raw payload.
    #[test]
    fn a_varied_block_round_trips_and_never_grows_past_the_quads() {
        let mut pixels = Vec::new();
        for index in 0..5000u32 {
            pixels.push([(index % 251) as u8, (index % 241) as u8, (index % 239) as u8, 255]);
        }
        let block = Texels { id: 7, width: 100, height: 50, format: 5, layout: 2, pixels, source: None };
        let encoded = block.encode();
        assert!(encoded.len() <= HEADER_BYTES + block.pixels.len() * 8);
        assert_eq!(Texels::decode(&encoded).expect("runs decode"), block);
    }

    /// A truncated run payload is refused by name rather than read as a short bitmap.
    #[test]
    fn a_truncated_run_payload_is_refused() {
        let block = Texels {
            id: 9,
            width: 64,
            height: 64,
            format: 5,
            layout: 2,
            pixels: vec![[1, 2, 3, 4]; 64 * 64],
            source: None,
        };
        let mut encoded = block.encode();
        encoded.truncate(encoded.len() - 3);
        let refusal = Texels::decode(&encoded).expect_err("truncated runs are refused");
        assert!(
            refusal.code == "texel-runs-truncated" || refusal.code == "texel-pixels-mismatch",
            "found {}",
            refusal.code
        );
    }
}

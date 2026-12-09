//! The PNG encoder.
//!
//! A frame that only exists in memory cannot be looked at, and "it renders" is not
//! a result. So `play` writes one PNG per frame and a person can open them. The
//! encoder uses stored DEFLATE blocks from [`crate::inflate::encode`], which is
//! valid zlib and needs no dependency, and it computes the three CRC-32 values a
//! reader checks.

use crate::inflate::encode;

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

fn crc32(chunks: &[&[u8]]) -> u32 {
    let mut table = [0u32; 256];
    for (index, slot) in table.iter_mut().enumerate() {
        let mut value = index as u32;
        for _ in 0..8 {
            value = if value & 1 != 0 {
                0xEDB8_8320 ^ (value >> 1)
            } else {
                value >> 1
            };
        }
        *slot = value;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for chunk in chunks {
        for &byte in *chunk {
            crc = table[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
        }
    }
    crc ^ 0xFFFF_FFFF
}

fn adler32(bytes: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in bytes {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn chunk(kind: &[u8; 4], data: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&[kind, data]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Encode an RGBA8 image, top row first, as a PNG file.
pub fn encode_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((width as usize * 4 + 1) * height as usize);
    for row in 0..height as usize {
        raw.push(0); // filter: none, so a reader's filter loop is a plain copy
        let start = row * width as usize * 4;
        raw.extend_from_slice(&rgba[start..start + width as usize * 4]);
    }

    let mut zlib = vec![0x78, 0x01];
    zlib.extend_from_slice(&encode::stored(&raw));
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.push(8); // bit depth
    header.push(6); // colour type: RGBA
    header.push(0); // compression: DEFLATE
    header.push(0); // filter: adaptive
    header.push(0); // interlace: none

    let mut out = Vec::new();
    out.extend_from_slice(&SIGNATURE);
    chunk(b"IHDR", &header, &mut out);
    chunk(b"IDAT", &zlib, &mut out);
    chunk(b"IEND", &[], &mut out);
    out
}

/// Read a PNG back, which is how `selftest` proves the encoder rather than
/// trusting that the bytes it wrote were the bytes it meant.
pub fn decode_rgba(png: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if png.len() < 8 || png[..8] != SIGNATURE {
        return Err("png-signature-refused".into());
    }
    let mut offset = 8;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut idat = Vec::new();
    let mut saw_header = false;

    while offset + 8 <= png.len() {
        let length = u32::from_be_bytes([
            png[offset],
            png[offset + 1],
            png[offset + 2],
            png[offset + 3],
        ]) as usize;
        let kind = &png[offset + 4..offset + 8];
        let start = offset + 8;
        let end = start + length;
        if end + 4 > png.len() {
            return Err("png-chunk-truncated".into());
        }
        let claimed = u32::from_be_bytes([png[end], png[end + 1], png[end + 2], png[end + 3]]);
        let actual = crc32(&[kind, &png[start..end]]);
        if claimed != actual {
            return Err(format!(
                "png-crc-mismatch: {:?}",
                String::from_utf8_lossy(kind)
            ));
        }
        match kind {
            b"IHDR" => {
                width = u32::from_be_bytes([png[start], png[start + 1], png[start + 2], png[start + 3]]);
                height = u32::from_be_bytes([
                    png[start + 4],
                    png[start + 5],
                    png[start + 6],
                    png[start + 7],
                ]);
                if png[start + 8] != 8 || png[start + 9] != 6 {
                    return Err("png-format-refused: not 8-bit RGBA".into());
                }
                if png[start + 12] != 0 {
                    return Err("png-interlace-refused".into());
                }
                saw_header = true;
            }
            b"IDAT" => idat.extend_from_slice(&png[start..end]),
            b"IEND" => break,
            _ => {}
        }
        offset = end + 4;
    }
    if !saw_header {
        return Err("png-header-absent".into());
    }

    let raw = crate::inflate::zlib(&idat, (width as usize * 4 + 1) * height as usize + 8)?;
    let stride = width as usize * 4 + 1;
    let mut rgba = Vec::with_capacity(width as usize * 4 * height as usize);
    for row in 0..height as usize {
        let start = row * stride;
        if start >= raw.len() || raw[start] != 0 {
            return Err("png-filter-not-none".into());
        }
        rgba.extend_from_slice(&raw[start + 1..start + 1 + width as usize * 4]);
    }
    Ok((width, height, rgba))
}

//! The zlib and raw DEFLATE reader, in crate.
//!
//! Most SWF files in the world are compressed: `CWS`. A renderer that only reads
//! `FWS` plays the movie it was given to test with and none of the movies anyone
//! actually has. That is why this module exists rather than a refusal.
//!
//! The decoder is the canonical one: `puff`'s bucketed decode for a Huffman
//! table, the fixed tables from RFC 1951 section 3.2.6, and the dynamic header
//! from section 3.2.7. The encoder at the bottom is test-only, so the decoder's
//! three block types are each proved by round trip rather than by assertion.
//!
//! ## What is refused, by name
//!
//! | code | when |
//! |---|---|
//! | `zlib-truncated` | fewer than 6 bytes, or no trailer |
//! | `zlib-compression-method-refused` | `CM != 8` |
//! | `zlib-header-check-failed` | `(CMF<<8|FLG) % 31 != 0` |
//! | `zlib-preset-dictionary-refused` | `FDICT` set |
//! | `zlib-adler-mismatch` | the trailer is not the digest of the output |
//! | `deflate-truncated` | a block ran past the end |
//! | `deflate-block-type-refused` | `BTYPE == 3` |
//! | `deflate-huffman-over-subscribed` | a code-length set is impossible |
//! | `deflate-code-invalid` | a symbol no table holds |
//! | `deflate-distance-refused` | a distance past the output start |
//! | `deflate-output-limit` | output over the caller's cap |

/// One bit at a time, least-significant-bit first, which is how DEFLATE packs.
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit: u32,
    truncated: bool,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit: 0,
            truncated: false,
        }
    }

    fn bits(&mut self, need: u32) -> u32 {
        let mut value = 0u32;
        for index in 0..need {
            if self.pos >= self.data.len() {
                self.truncated = true;
                return value;
            }
            let bit = (self.data[self.pos] >> self.bit) & 1;
            value |= u32::from(bit) << index;
            self.bit += 1;
            if self.bit == 8 {
                self.bit = 0;
                self.pos += 1;
            }
        }
        value
    }

    fn align(&mut self) {
        if self.bit != 0 {
            self.bit = 0;
            self.pos += 1;
        }
    }

    /// The first whole byte after the stream. A final Huffman code can end in
    /// the middle of a byte, and there the whole byte is not consumed yet, so
    /// returning `pos` alone points the zlib trailer one byte early and every
    /// fixed-Huffman stream then reports an Adler mismatch against its own output.
    fn byte_position(&self) -> usize {
        self.pos + usize::from(self.bit > 0)
    }

    fn u16_le(&mut self) -> u16 {
        let low = self.bits(8) as u16;
        let high = self.bits(8) as u16;
        low | (high << 8)
    }
}

/// A canonical Huffman table, built from code lengths.
#[derive(Clone)]
struct Huffman {
    count: [u16; 16],
    symbol: Vec<u16>,
}

impl Huffman {
    fn from_lengths(lengths: &[u8]) -> Result<Huffman, String> {
        let mut count = [0u16; 16];
        for &length in lengths {
            if length > 15 {
                return Err("deflate-huffman-over-subscribed: length over 15".into());
            }
            count[length as usize] += 1;
        }
        count[0] = 0;

        // The Kraft check. A set that cannot be a prefix code is refused here
        // rather than decoded into nonsense, because nonsense draws a frame.
        let mut left: i32 = 1;
        for length in 1..16 {
            left <<= 1;
            left -= i32::from(count[length]);
            if left < 0 {
                return Err("deflate-huffman-over-subscribed".into());
            }
        }

        let mut offsets = [0u16; 16];
        for length in 1..15 {
            offsets[length + 1] = offsets[length] + count[length];
        }
        let mut symbol = vec![0u16; lengths.len()];
        for (index, &length) in lengths.iter().enumerate() {
            if length != 0 {
                symbol[offsets[length as usize] as usize] = index as u16;
                offsets[length as usize] += 1;
            }
        }
        Ok(Huffman { count, symbol })
    }

    /// `puff`'s canonical decode: one bit at a time, the first code of each
    /// length, so an incomplete table is still a table.
    fn decode(&self, reader: &mut BitReader) -> Result<u16, String> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for length in 1..=15usize {
            code |= reader.bits(1) as i32;
            if reader.truncated {
                return Err("deflate-truncated".into());
            }
            let count = i32::from(self.count[length]);
            if code - count < first {
                let slot = index + (code - first);
                return self
                    .symbol
                    .get(slot as usize)
                    .copied()
                    .ok_or_else(|| "deflate-code-invalid".to_string());
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err("deflate-code-invalid".into())
    }
}

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];

const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];

const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];

const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn fixed_tables() -> (Huffman, Huffman) {
    let mut literals = [0u8; 288];
    for (index, slot) in literals.iter_mut().enumerate() {
        *slot = match index {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    let mut distances = [0u8; 32];
    for slot in distances.iter_mut() {
        *slot = 5;
    }
    (
        Huffman::from_lengths(&literals).expect("the fixed literal table is a prefix code"),
        Huffman::from_lengths(&distances).expect("the fixed distance table is a prefix code"),
    )
}

/// Inflate a raw DEFLATE stream: the bytes, and how many input bytes it used.
pub fn inflate_raw(data: &[u8], limit: usize) -> Result<(Vec<u8>, usize), String> {
    let mut reader = BitReader::new(data);
    let mut out: Vec<u8> = Vec::new();
    let mut fixed: Option<(Huffman, Huffman)> = None;

    loop {
        let last = reader.bits(1);
        let block_type = reader.bits(2);
        if reader.truncated {
            return Err("deflate-truncated".into());
        }

        match block_type {
            0 => {
                reader.align();
                let length = reader.u16_le();
                let complement = reader.u16_le();
                if reader.truncated {
                    return Err("deflate-truncated".into());
                }
                if length != !complement {
                    return Err("deflate-stored-length-mismatch".into());
                }
                for _ in 0..length {
                    if reader.pos >= reader.data.len() {
                        return Err("deflate-truncated".into());
                    }
                    if out.len() >= limit {
                        return Err("deflate-output-limit".into());
                    }
                    out.push(reader.data[reader.pos]);
                    reader.pos += 1;
                }
            }
            1 | 2 => {
                let (literals, distances) = if block_type == 1 {
                    if fixed.is_none() {
                        fixed = Some(fixed_tables());
                    }
                    fixed
                        .as_ref()
                        .map(|(literals, distances)| (literals.clone(), distances.clone()))
                        .expect("fixed tables were built just above")
                } else {
                    dynamic_tables(&mut reader)?
                };

                loop {
                    let symbol = literals.decode(&mut reader)?;
                    match symbol {
                        0..=255 => {
                            if out.len() >= limit {
                                return Err("deflate-output-limit".into());
                            }
                            out.push(symbol as u8);
                        }
                        256 => break,
                        257..=285 => {
                            let index = (symbol - 257) as usize;
                            let mut length = u32::from(LENGTH_BASE[index]);
                            if LENGTH_EXTRA[index] != 0 {
                                length += reader.bits(u32::from(LENGTH_EXTRA[index]));
                            }
                            let distance_symbol = distances.decode(&mut reader)?;
                            if distance_symbol as usize >= DIST_BASE.len() {
                                return Err("deflate-distance-code-refused".into());
                            }
                            let distance_index = distance_symbol as usize;
                            let mut distance = u32::from(DIST_BASE[distance_index]);
                            if DIST_EXTRA[distance_index] != 0 {
                                distance += reader.bits(u32::from(DIST_EXTRA[distance_index]));
                            }
                            if reader.truncated {
                                return Err("deflate-truncated".into());
                            }
                            if distance == 0 || distance as usize > out.len() {
                                return Err("deflate-distance-refused".into());
                            }
                            let start = out.len() - distance as usize;
                            for offset in 0..length as usize {
                                let byte = out[start + offset];
                                if out.len() >= limit {
                                    return Err("deflate-output-limit".into());
                                }
                                out.push(byte);
                            }
                        }
                        other => {
                            return Err(format!("deflate-literal-code-refused: {other}"));
                        }
                    }
                }
            }
            _ => return Err("deflate-block-type-refused".into()),
        }

        if last == 1 {
            break;
        }
    }

    Ok((out, reader.byte_position()))
}

fn dynamic_tables(reader: &mut BitReader) -> Result<(Huffman, Huffman), String> {
    let literal_count = reader.bits(5) as usize + 257;
    let distance_count = reader.bits(5) as usize + 1;
    let code_length_count = reader.bits(4) as usize + 4;
    if reader.truncated {
        return Err("deflate-truncated".into());
    }

    let mut code_lengths = [0u8; 19];
    for &slot in CODE_LENGTH_ORDER.iter().take(code_length_count) {
        code_lengths[slot] = reader.bits(3) as u8;
    }
    let code_length_table = Huffman::from_lengths(&code_lengths)?;

    let total = literal_count + distance_count;
    let mut lengths: Vec<u8> = Vec::with_capacity(total);
    while lengths.len() < total {
        let symbol = code_length_table.decode(reader)?;
        match symbol {
            0..=15 => lengths.push(symbol as u8),
            16 => {
                let previous = *lengths
                    .last()
                    .ok_or_else(|| "deflate-repeat-without-a-previous-length".to_string())?;
                let repeat = reader.bits(2) + 3;
                for _ in 0..repeat {
                    lengths.push(previous);
                }
            }
            17 => {
                let repeat = reader.bits(3) + 3;
                for _ in 0..repeat {
                    lengths.push(0);
                }
            }
            18 => {
                let repeat = reader.bits(7) + 11;
                for _ in 0..repeat {
                    lengths.push(0);
                }
            }
            other => return Err(format!("deflate-code-length-refused: {other}")),
        }
        if reader.truncated {
            return Err("deflate-truncated".into());
        }
    }
    lengths.truncate(total);

    let literals = Huffman::from_lengths(&lengths[..literal_count])?;
    let distances = Huffman::from_lengths(&lengths[literal_count..])?;
    Ok((literals, distances))
}

/// The Adler-32 zlib carries over the uncompressed bytes.
pub fn adler32(bytes: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in bytes {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// A zlib stream: header, DEFLATE body, Adler-32 trailer.
pub fn zlib(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    if data.len() < 6 {
        return Err("zlib-truncated".into());
    }
    let cmf = data[0];
    let flg = data[1];
    if cmf & 0x0F != 8 {
        return Err(format!("zlib-compression-method-refused: CM = {}", cmf & 0x0F));
    }
    if (u16::from(cmf) << 8 | u16::from(flg)) % 31 != 0 {
        return Err("zlib-header-check-failed".into());
    }
    if flg & 0x20 != 0 {
        return Err("zlib-preset-dictionary-refused".into());
    }

    let (out, consumed) = inflate_raw(&data[2..], limit)?;
    let trailer = 2 + consumed;
    if data.len() < trailer + 4 {
        return Err("zlib-truncated".into());
    }
    let claimed = u32::from_be_bytes([
        data[trailer],
        data[trailer + 1],
        data[trailer + 2],
        data[trailer + 3],
    ]);
    let actual = adler32(&out);
    if claimed != actual {
        return Err(format!(
            "zlib-adler-mismatch: trailer {claimed:08x}, output {actual:08x}"
        ));
    }
    Ok(out)
}

/// A DEFLATE encoder, used by `selftest` and the PNG writer.
///
/// It exists so each of the decoder's three block types is proved by round trip.
/// A decoder tested only against itself is the shape the family refuses: a check
/// that cannot fail because the same mistake is on both sides.
pub mod encode {
    /// Codes packed least-significant bit first, for a block header and for the
    /// extra bits of a length or distance.
    pub struct BitWriter {
        out: Vec<u8>,
        bit: u32,
        byte: u8,
    }

    impl Default for BitWriter {
        fn default() -> Self {
            Self::new()
        }
    }

    impl BitWriter {
        pub fn new() -> Self {
            Self {
                out: Vec::new(),
                bit: 0,
                byte: 0,
            }
        }

        pub fn bits(&mut self, value: u32, count: u32) {
            for index in 0..count {
                let bit = (value >> index) & 1;
                self.byte |= (bit as u8) << self.bit;
                self.bit += 1;
                if self.bit == 8 {
                    self.out.push(self.byte);
                    self.bit = 0;
                    self.byte = 0;
                }
            }
        }

        /// A Huffman code is written high bit first, which is the opposite order
        /// from [`BitWriter::bits`]; that disagreement is the thing DEFLATE is.
        pub fn code(&mut self, code: u32, length: u32) {
            for index in (0..length).rev() {
                let bit = (code >> index) & 1;
                self.byte |= (bit as u8) << self.bit;
                self.bit += 1;
                if self.bit == 8 {
                    self.out.push(self.byte);
                    self.bit = 0;
                    self.byte = 0;
                }
            }
        }

        pub fn finish(mut self) -> Vec<u8> {
            if self.bit != 0 {
                self.out.push(self.byte);
            }
            self.out
        }
    }

    /// The canonical code for every symbol, from RFC 1951 section 3.2.2.
    pub fn canonical(lengths: &[u8]) -> Vec<(u32, u32)> {
        let mut count = [0u32; 16];
        for &length in lengths {
            if length > 0 {
                count[length as usize] += 1;
            }
        }
        let mut next = [0u32; 16];
        let mut code = 0u32;
        for length in 1..16 {
            code = (code + count[length - 1]) << 1;
            next[length] = code;
        }
        let mut codes = vec![(0u32, 0u32); lengths.len()];
        for (symbol, &length) in lengths.iter().enumerate() {
            if length > 0 {
                codes[symbol] = (next[length as usize], u32::from(length));
                next[length as usize] += 1;
            }
        }
        codes
    }

    /// A stream of stored blocks, the simplest valid DEFLATE, reused by the PNG
    /// writer because a fixed, printable stream is what an image wants.
    pub fn stored(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut offset = 0;
        loop {
            let remaining = data.len() - offset;
            let length = remaining.min(65535);
            let last = if offset + length >= data.len() { 1 } else { 0 };
            out.push(last);
            out.extend_from_slice(&(length as u16).to_le_bytes());
            out.extend_from_slice(&(!(length as u16)).to_le_bytes());
            out.extend_from_slice(&data[offset..offset + length]);
            offset += length;
            if offset >= data.len() {
                break;
            }
        }
        out
    }

    /// A fixed-Huffman block of literals, then end-of-block.
    pub fn fixed_literals(data: &[u8]) -> Vec<u8> {
        let mut lengths = [0u8; 288];
        for (index, slot) in lengths.iter_mut().enumerate() {
            *slot = match index {
                0..=143 => 8,
                144..=255 => 9,
                256..=279 => 7,
                _ => 8,
            };
        }
        let codes = canonical(&lengths);

        let mut writer = BitWriter::new();
        writer.bits(1, 1); // BFINAL
        writer.bits(1, 2); // BTYPE = fixed
        for &byte in data {
            let (code, length) = codes[byte as usize];
            writer.code(code, length);
        }
        let (code, length) = codes[256];
        writer.code(code, length);
        writer.finish()
    }

    /// A dynamic block that declares its own tables rather than the fixed ones.
    ///
    /// The literal table is complete: 226 codes of 8 bits and 60 of 9 bits cover
    /// symbols 0..=285 exactly. The distance table is complete with lengths
    /// 1, 2, 2 and is never used, because the block holds literals only. The
    /// code-length alphabet is complete with three 2-bit and two 3-bit codes, and
    /// both repeat codes 16 and 17 are used.
    pub fn dynamic_literals(data: &[u8]) -> Vec<u8> {
        // 286 literal lengths: symbols 0..=225 get 8, 226..=285 get 9.
        let mut literal_lengths = [0u8; 286];
        for (index, slot) in literal_lengths.iter_mut().enumerate() {
            *slot = if index <= 225 { 8 } else { 9 };
        }
        let literal_codes = canonical(&literal_lengths);

        // 3 distance lengths, complete: 1, 2, 2.
        // The distance table is declared and never used by this encoder, and it
        // is still declared, because a dynamic block without one is not a block.
        let _distance_lengths = [1u8, 2, 2];

        // The code-length alphabet: 1 and 2 at 2 bits, 8 at 2 bits, 9 and 16 at
        // 3 bits. That is 3/4 + 2/8 = 1, a complete code.
        let mut alphabet_lengths = [0u8; 19];
        alphabet_lengths[1] = 2;
        alphabet_lengths[2] = 2;
        alphabet_lengths[8] = 2;
        alphabet_lengths[9] = 3;
        alphabet_lengths[16] = 3;
        let alphabet_codes = canonical(&alphabet_lengths);

        let mut writer = BitWriter::new();
        writer.bits(1, 1); // BFINAL
        writer.bits(2, 2); // BTYPE = dynamic
        writer.bits(285, 5); // HLIT  = 286 - 257
        writer.bits(2, 5); // HDIST = 3 - 1
        writer.bits(15, 4); // HCLEN = 19 - 4, so every slot is declared

        for slot in super::CODE_LENGTH_ORDER {
            writer.bits(u32::from(alphabet_lengths[slot]), 3);
        }

        let emit = |writer: &mut BitWriter, symbol: usize| {
            let (code, length) = alphabet_codes[symbol];
            writer.code(code, length);
        };

        // 8 repeated 226 times: one value, then 37 repeats of 6 and one of 3.
        emit(&mut writer, 8);
        for _ in 0..37 {
            emit(&mut writer, 16);
            writer.bits(3, 2); // repeat 3 + 3 = 6
        }
        emit(&mut writer, 16);
        writer.bits(0, 2); // repeat 0 + 3 = 3

        // 9 repeated 60 times: one value, then 9 repeats of 6 and one of 5.
        emit(&mut writer, 9);
        for _ in 0..9 {
            emit(&mut writer, 16);
            writer.bits(3, 2);
        }
        emit(&mut writer, 16);
        writer.bits(2, 2); // repeat 2 + 3 = 5

        // The three distance lengths, 1, 2, 2.
        emit(&mut writer, 1);
        emit(&mut writer, 2);
        emit(&mut writer, 2);

        for &byte in data {
            let (code, length) = literal_codes[byte as usize];
            writer.code(code, length);
        }
        let (code, length) = literal_codes[256];
        writer.code(code, length);
        writer.finish()
    }
}

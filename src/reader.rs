//! The SWF bit reader.
//!
//! SWF packs bit fields most-significant-bit first inside each byte, and packs
//! the bytes themselves little-endian when a field is wider than 8 bits. Those
//! two orders disagree, which is why this is one module instead of a byte slice
//! and a shift at every call site.

use crate::geom::{Matrix, Point, Rect};

/// Why a read stopped. Every variant names what was being read, because a reader
/// that answers `None` tells a caller nothing about which field ran off the end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// The field ran past the end of the buffer.
    End { field: &'static str, bit: usize },
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::End { field, bit } => {
                write!(formatter, "reader-end: {field} ran past bit {bit}")
            }
        }
    }
}

/// A cursor over bytes, addressed in bits.
pub struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    pub fn bit_position(&self) -> usize {
        self.bit
    }

    /// The first whole byte at or after the cursor, which is where the next tag
    /// header starts after a `RECT` or a shape record has ended.
    pub fn byte_position(&self) -> usize {
        (self.bit + 7) / 8
    }

    pub fn at_end(&self) -> bool {
        self.bit >= self.data.len() * 8
    }

    pub fn remaining_bytes(&self) -> usize {
        self.data.len().saturating_sub(self.byte_position())
    }

    pub fn align(&mut self) {
        self.bit = (self.bit + 7) & !7;
    }


    /// `count` bits, most-significant-bit first, exactly as SWF stores a field.
    pub fn read_bits(&mut self, count: u32, field: &'static str) -> Result<u32, ReadError> {
        let mut value = 0u32;
        for _ in 0..count {
            if self.bit >= self.data.len() * 8 {
                return Err(ReadError::End {
                    field,
                    bit: self.bit,
                });
            }
            let byte = self.data[self.bit / 8];
            let bit = (byte >> (7 - (self.bit % 8))) & 1;
            value = (value << 1) | u32::from(bit);
            self.bit += 1;
        }
        Ok(value)
    }

    /// A two's-complement field of `count` bits.
    pub fn read_signed(&mut self, count: u32, field: &'static str) -> Result<i32, ReadError> {
        if count == 0 {
            return Ok(0);
        }
        let raw = self.read_bits(count, field)?;
        // A 31-bit field is the widest a shape record can declare, and its
        // sign extension was computed with the top bit already outside `i32`:
        // `2^31` casts to `i32::MIN`, so the subtraction overflowed and the
        // reader panicked on a supplied file rather than refusing it. The
        // subtraction is done in `i64` and cast once.
        if count < 32 && raw & (1 << (count - 1)) != 0 {
            Ok((raw as i64 - (1i64 << count)) as i32)
        } else {
            Ok(raw as i32)
        }
    }

    pub fn read_u8(&mut self, field: &'static str) -> Result<u8, ReadError> {
        Ok(self.read_bits(8, field)? as u8)
    }

    /// `UI16` is stored **little-endian**, while every bit field above is
    /// most-significant-bit first. Reading 16 bits in one call returns the
    /// byte-swapped value, so a shape id of 1 and a depth of 1 both come back
    /// as 256, and every placement then names a character that is not there.
    pub fn read_u16(&mut self, field: &'static str) -> Result<u16, ReadError> {
        let low = self.read_u8(field)?;
        let high = self.read_u8(field)?;
        Ok(u16::from_le_bytes([low, high]))
    }

    /// A signed 16-bit little-endian field.
    ///
    /// `DefineText`'s record offsets are signed: a run of glyphs may be placed to the left of or above its block origin, and
    /// reading them unsigned would put every such run on the wrong side of the origin.
    pub fn read_i16(&mut self, field: &'static str) -> Result<i16, ReadError> {
        Ok(self.read_u16(field)? as i16)
    }

    pub fn read_u32(&mut self, field: &'static str) -> Result<u32, ReadError> {
        let bytes = [
            self.read_u8(field)?,
            self.read_u8(field)?,
            self.read_u8(field)?,
            self.read_u8(field)?,
        ];
        Ok(u32::from_le_bytes(bytes))
    }

    /// `FIXED8`: 8 integer bits, 8 fractional bits.
    pub fn read_fixed8(&mut self, field: &'static str) -> Result<f32, ReadError> {
        Ok(f32::from(self.read_u16(field)?) / 256.0)
    }

    /// `FIXED16`: 16 integer bits, 16 fractional bits.
    pub fn read_fixed16(&mut self, field: &'static str) -> Result<f32, ReadError> {
        Ok(f32::from(self.read_u16(field)?) / 65536.0)
    }

    pub fn read_rect(&mut self, field: &'static str) -> Result<Rect, ReadError> {
        let nbits = self.read_bits(5, field)?;
        let xmin = self.read_signed(nbits, field)? as f32;
        let xmax = self.read_signed(nbits, field)? as f32;
        let ymin = self.read_signed(nbits, field)? as f32;
        let ymax = self.read_signed(nbits, field)? as f32;
        self.align();
        Ok(Rect {
            xmin,
            xmax,
            ymin,
            ymax,
        })
    }

    /// The `MATRIX` record a `PlaceObject` carries.
    pub fn read_matrix(&mut self, field: &'static str) -> Result<Matrix, ReadError> {
        let mut matrix = Matrix::IDENTITY;
        if self.read_bits(1, field)? == 1 {
            let nbits = self.read_bits(5, field)?;
            matrix.a = self.read_signed(nbits, field)? as f32 / 65536.0;
            matrix.d = self.read_signed(nbits, field)? as f32 / 65536.0;
        }
        if self.read_bits(1, field)? == 1 {
            let nbits = self.read_bits(5, field)?;
            matrix.b = self.read_signed(nbits, field)? as f32 / 65536.0;
            matrix.c = self.read_signed(nbits, field)? as f32 / 65536.0;
        }
        let nbits = self.read_bits(5, field)?;
        matrix.tx = self.read_signed(nbits, field)? as f32;
        matrix.ty = self.read_signed(nbits, field)? as f32;
        // **A MATRIX ENDS BYTE-ALIGNED, and this align is correct.**
        //
        // I removed it once, reading Ruffle's `read_matrix` (`ruffle/swf/src/read.rs:727-747`) as "it does not align",
        // because the function body ends at `Ok(m)` with no align call. That reading was wrong, and the reference says so
        // one function away: Ruffle's matrices are read through `bits()`, which returns a `DropGuard` whose drop records
        // *"Copy back the new (byte-aligned) reader position"* (`swf/src/read.rs`, `fn bits`). The alignment happens in
        // the guard, not in `read_matrix`, so its absence from that body proves nothing.
        //
        // Removing it was measured and it BROKE the reader: `the_supplied_loaders_scripts_are_lowered_and_played` failed
        // with `reader-end: PlaceObject.name ran past bit 152`, which is a name scan running off the end of the record
        // because the fields before it started mid-byte. 29 of 30 tests passed and one refused, and that one refusal is
        // the whole answer: the align belongs here.
        //
        // Recorded rather than quietly reverted, because "the reference does not call align" was a plausible misreading of
        // a real reference and the next session would make it again.
        self.align();
        Ok(matrix)
    }

    /// An `RGB` record, opaque.
    pub fn read_rgb(&mut self, field: &'static str) -> Result<[u8; 4], ReadError> {
        let red = self.read_u8(field)?;
        let green = self.read_u8(field)?;
        let blue = self.read_u8(field)?;
        Ok([red, green, blue, 0xFF])
    }

    /// An `RGBA` record.
    pub fn read_rgba(&mut self, field: &'static str) -> Result<[u8; 4], ReadError> {
        let red = self.read_u8(field)?;
        let green = self.read_u8(field)?;
        let blue = self.read_u8(field)?;
        let alpha = self.read_u8(field)?;
        Ok([red, green, blue, alpha])
    }

    /// One `MATRIX` from a caller that already knows the stride, used by tests.
    pub fn skip_bits(&mut self, count: u32) {
        self.bit = (self.bit + count as usize).min(self.data.len() * 8);
    }

    /// Read a quadratic curve's control and anchor as twips deltas.
    pub fn read_point_delta(&mut self, nbits: u32, field: &'static str) -> Result<Point, ReadError> {
        let dx = self.read_signed(nbits, field)? as f32;
        let dy = self.read_signed(nbits, field)? as f32;
        Ok(Point::new(dx, dy))
    }
}

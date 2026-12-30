//! The range and the number of bits of a video stream, from the sequence parameter set (SPS) of H.264 or HEVC in the
//! header of an MP4 file. The cameras write no box (`colr`) with the range.

/// What the SPS tells about the samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Samples {
    /// The values go from 0 to 255, not from 16 to 235.
    pub full_range: bool,
    pub ten_bits: bool,
    /// The primaries, the transfer and the matrix, as numbers of H.273. 2: not known.
    pub colour: [u8; 3],
}

/// The colour is not known.
pub(crate) const NO_COLOUR: [u8; 3] = [2; 3];

/// Reads the body of the box `avcC` or `hvcC` (`kind`). `None` if there is no SPS that this module can read.
pub(crate) fn samples(kind: &[u8; 4], body: &[u8]) -> Option<Samples> {
    match kind {
        // 5 bytes, the number of the SPS in the low 5 bits, then the length and the data of each one
        b"avcC" => avc(&mut Bits::new(unit(body, 6)?.get(1..)?)),
        b"hvcC" => {
            // 22 bytes, the number of arrays, then for each one its type (6 bits), the number of its units, and the units
            let mut at = 23;
            for _ in 0..*body.get(22)? {
                let kind = body.get(at)? & 0x3f;
                let count = u16::from_be_bytes(body.get(at + 1..at + 3)?.try_into().ok()?);
                at += 3;
                for _ in 0..count {
                    let data = unit(body, at)?;
                    if kind == 33 {
                        return hevc(&mut Bits::new(data.get(2..)?));
                    }
                    at += 2 + data.len();
                }
            }
            None
        }
        _ => None,
    }
}

/// The data after a length of 2 bytes.
fn unit(body: &[u8], at: usize) -> Option<&[u8]> {
    let length = u16::from_be_bytes(body.get(at..at + 2)?.try_into().ok()?);
    body.get(at + 2..at + 2 + usize::from(length))
}

struct Bits {
    data: Vec<u8>,
    at: usize,
}

impl Bits {
    /// Removes the byte 3 that an encoder puts after two zeros.
    fn new(unit: &[u8]) -> Self {
        let mut data: Vec<u8> = Vec::with_capacity(unit.len());
        let mut zeros = 0;
        for &byte in unit {
            if zeros >= 2 && byte == 3 {
                zeros = 0;
                continue;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            data.push(byte);
        }
        Bits { data, at: 0 }
    }

    fn skip(&mut self, count: usize) -> Option<()> {
        self.at = self.at.saturating_add(count);
        (self.at <= 8 * self.data.len()).then_some(())
    }

    fn flag(&mut self) -> Option<bool> {
        let byte = self.data.get(self.at / 8)?;
        let bit = byte >> (7 - self.at % 8) & 1;
        self.at += 1;
        Some(bit == 1)
    }

    fn number(&mut self, bits: u32) -> Option<u32> {
        (0..bits).try_fold(0, |value, _| Some(value << 1 | u32::from(self.flag()?)))
    }

    /// An Exp-Golomb number, `ue(v)`. `se(v)` has the same length.
    fn golomb(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1 << zeros) - 1 + self.number(zeros)?)
    }

    fn golombs(&mut self, count: u32) -> Option<()> {
        (0..count).try_for_each(|_| self.golomb().map(|_| ()))
    }

    /// The start of the video usability information, which is the same in the two formats: the range and the colour. Without
    /// the range, it is not full.
    fn range_and_colour(&mut self) -> Option<(bool, [u8; 3])> {
        if !self.flag()? {
            return Some((false, NO_COLOUR));
        }
        // The shape of a pixel: 255 has its width and height.
        if self.flag()? && self.number(8)? == 255 {
            self.skip(32)?;
        }
        if self.flag()? {
            self.skip(1)?;
        }
        if !self.flag()? {
            return Some((false, NO_COLOUR));
        }
        self.skip(3)?;
        let full_range = self.flag()?;
        let mut colour = NO_COLOUR;
        if self.flag()? {
            for part in &mut colour {
                *part = self.number(8)? as u8;
            }
        }
        Some((full_range, colour))
    }
}

fn avc(bits: &mut Bits) -> Option<Samples> {
    let profile = bits.number(8)?;
    bits.skip(16)?;
    bits.golomb()?;
    let mut depth = 0;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        let chroma = bits.golomb()?;
        if chroma == 3 {
            bits.skip(1)?;
        }
        depth = bits.golomb()?;
        bits.golomb()?;
        bits.skip(1)?;
        if bits.flag()? {
            for list in 0..if chroma == 3 { 12 } else { 8 } {
                if bits.flag()? {
                    scaling_list(bits, if list < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    bits.golomb()?;
    match bits.golomb()? {
        0 => bits.golombs(1)?,
        1 => {
            bits.skip(1)?;
            bits.golombs(2)?;
            let count = bits.golomb()?;
            bits.golombs(count)?;
        }
        _ => {}
    }
    bits.golomb()?;
    bits.skip(1)?;
    bits.golombs(2)?;
    // Only full frames, else one more flag. Then a flag, and the cut of the picture.
    if !bits.flag()? {
        bits.skip(1)?;
    }
    bits.skip(1)?;
    if bits.flag()? {
        bits.golombs(4)?;
    }
    let (full_range, colour) = bits.range_and_colour()?;
    Some(Samples {
        full_range,
        ten_bits: depth == 2,
        colour,
    })
}

/// A scaling list of H.264 ends at the first value 0.
fn scaling_list(bits: &mut Bits, size: usize) -> Option<()> {
    let mut last = 8i32;
    for _ in 0..size {
        let code = bits.golomb()?;
        // se(v): 1, -1, 2, -2 ...
        let change = (code.div_ceil(2) as i32) * if code % 2 == 1 { 1 } else { -1 };
        last = last.wrapping_add(change).rem_euclid(256);
        if last == 0 {
            break;
        }
    }
    Some(())
}

fn hevc(bits: &mut Bits) -> Option<Samples> {
    bits.skip(4)?;
    let layers = bits.number(3)?;
    // The profile and the level (96 bits), then those of each layer.
    bits.skip(1 + 96)?;
    let mut more = 0;
    for _ in 0..layers {
        more += if bits.flag()? { 88 } else { 0 };
        more += if bits.flag()? { 8 } else { 0 };
    }
    if layers > 0 {
        bits.skip(2 * (8 - layers as usize))?;
    }
    bits.skip(more)?;
    bits.golomb()?;
    if bits.golomb()? == 3 {
        bits.skip(1)?;
    }
    bits.golombs(2)?;
    if bits.flag()? {
        bits.golombs(4)?;
    }
    let depth = bits.golomb()?;
    bits.golomb()?;
    let order_bits = (bits.golomb()? as usize).saturating_add(4);
    let first = if bits.flag()? { 0 } else { layers };
    bits.golombs(3 * (layers + 1 - first))?;
    bits.golombs(6)?;
    if bits.flag()? && bits.flag()? {
        for size in 0..4 {
            for _ in 0..if size == 3 { 2 } else { 6 } {
                if !bits.flag()? {
                    bits.golombs(1)?;
                } else {
                    bits.golombs(u32::from(size > 1) + 64.min(1 << (4 + 2 * size)))?;
                }
            }
        }
    }
    bits.skip(2)?;
    if bits.flag()? {
        bits.skip(8)?;
        bits.golombs(2)?;
        bits.skip(1)?;
    }
    for set in 0..bits.golomb()? {
        // shortcut: no set that depends on the one before (no camera file and no x265 file has it). Add it if one does.
        if set > 0 && bits.flag()? {
            return None;
        }
        for _ in 0..bits.golomb()?.checked_add(bits.golomb()?)? {
            bits.golomb()?;
            bits.skip(1)?;
        }
    }
    if bits.flag()? {
        for _ in 0..bits.golomb()? {
            bits.skip(order_bits.saturating_add(1))?;
        }
    }
    bits.skip(2)?;
    let (full_range, colour) = bits.range_and_colour()?;
    Some(Samples {
        full_range,
        ten_bits: depth == 2,
        colour,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_scaling_list_does_not_stop_the_program() {
        // Exp-Golomb codes: the value 1, then 2^32 - 3, which is the change i32::MAX.
        let code = |bits: &mut String, value: u64| {
            let digits = format!("{:b}", value + 1);
            bits.push_str(&"0".repeat(digits.len() - 1));
            bits.push_str(&digits);
        };
        let mut text = String::new();
        code(&mut text, 1);
        code(&mut text, (1 << 32) - 3);
        text.push_str(&"1".repeat(40));
        let bytes: Vec<u8> = (text.as_bytes().chunks(8))
            .map(|byte| (byte.iter()).fold(0, |all, bit| all << 1 | (bit - b'0')))
            .collect();
        let mut bits = Bits { data: bytes, at: 0 };
        assert!(scaling_list(&mut bits, 16).is_some());
    }
}

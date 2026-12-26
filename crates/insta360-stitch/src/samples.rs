//! How the bytes of a video frame hold its samples: 8 bits (yuv420p) or 10 bits (yuv420p10le), full range.

pub(crate) trait Samples {
    /// The bytes of one sample.
    const BYTES: usize;
    /// The largest sample.
    const MAX: f32;
    /// The chroma sample of a grey pixel.
    const GREY: f32;
    /// The steps of 8 bits in one step of these samples.
    const STEP: f32 = 255.0 / Self::MAX;

    /// Sample `i` of `plane`.
    fn read(plane: &[u8], i: usize) -> u16;
    /// Sets sample `i` of `plane`.
    fn write(plane: &mut [u8], i: usize, value: u16);

    #[inline(always)]
    fn get(plane: &[u8], i: usize) -> f32 {
        f32::from(Self::read(plane, i))
    }

    /// Sets sample `i` of `plane` to the step that is nearest to `value`.
    #[inline(always)]
    fn put(plane: &mut [u8], i: usize, value: f32) {
        Self::write(plane, i, (value + 0.5).min(Self::MAX) as u16);
    }
}

/// yuv420p: one byte for each sample.
pub(crate) struct EightBits;

impl Samples for EightBits {
    const BYTES: usize = 1;
    const MAX: f32 = 255.0;
    const GREY: f32 = 128.0;
    #[inline(always)]
    fn read(plane: &[u8], i: usize) -> u16 {
        plane[i].into()
    }
    #[inline(always)]
    fn write(plane: &mut [u8], i: usize, value: u16) {
        plane[i] = value as u8;
    }
}

/// yuv420p10le: two bytes for each sample, the low byte first.
pub(crate) struct TenBits;

impl TenBits {
    /// The upper 8 bits of sample `i` of `plane`.
    #[inline(always)]
    pub(crate) fn upper(plane: &[u8], i: usize) -> u8 {
        (Self::read(plane, i) >> 2) as u8
    }
}

impl Samples for TenBits {
    const BYTES: usize = 2;
    const MAX: f32 = 1023.0;
    const GREY: f32 = 512.0;
    #[inline(always)]
    fn read(plane: &[u8], i: usize) -> u16 {
        let bytes = &plane[2 * i..2 * i + 2];
        // A value of more than 10 bits is an error of the caller. It must not be more than the tables hold.
        u16::from_le_bytes([bytes[0], bytes[1]]) & 1023
    }
    #[inline(always)]
    fn write(plane: &mut [u8], i: usize, value: u16) {
        plane[2 * i..2 * i + 2].copy_from_slice(&value.to_le_bytes());
    }
}

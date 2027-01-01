//! This module adds 360 video metadata to an MP4 file. Players then show the equirectangular video as a sphere.
//!
//! It adds the Google Spherical Video V2 boxes (`st3d` and `sv3d`) to the sample entry of the video track,
//! and the older V1 XML (`uuid` box) to the video track, for older players.
//! It also moves the `moov` box before the media data, as ffmpeg `-movflags +faststart` does.
//! Thus, the moved media data needs new chunk offsets in `stco` and `co64`.
//!
//! The module reads the `moov` box into memory. It copies the media data in sequence, thus a large video is not a problem.

use std::collections::BTreeMap;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{at_path, invalid, open_file, unsupported, Result};
use crate::sps::{samples, NO_COLOUR};

/// A `moov` box contains the sample tables. One hour of video needs some MB. A larger box is not real.
const MAX_MOOV_BYTES: u64 = 256 << 20;
/// A real MP4 file has some tens of boxes at one level. More boxes are an attack on the memory.
const MAX_BOXES: usize = 1 << 16;

const V1_UUID: [u8; 16] = [
    0xff, 0xcc, 0x82, 0x63, 0xf8, 0x55, 0x4a, 0x93, 0x88, 0x14, 0x58, 0x7a, 0x02, 0x52, 0x1f, 0xdd,
];
const V1_XML: &str = concat!(
    r#"<?xml version="1.0"?><rdf:SphericalVideo xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" "#,
    r#"xmlns:GSpherical="http://ns.google.com/videos/1.0/spherical/">"#,
    "<GSpherical:Spherical>true</GSpherical:Spherical><GSpherical:Stitched>true</GSpherical:Stitched>",
    "<GSpherical:StitchingSoftware>insta360-stitch</GSpherical:StitchingSoftware>",
    "<GSpherical:ProjectionType>equirectangular</GSpherical:ProjectionType>",
    "<GSpherical:StereoMode>mono</GSpherical:StereoMode><GSpherical:SourceCount>2</GSpherical:SourceCount>",
    "</rdf:SphericalVideo>"
);

/// A box: the start, the full size and the header size, from the start of a buffer or a file.
#[derive(Debug, Clone, Copy)]
struct Item {
    start: u64,
    size: u64,
    header: u64,
    kind: [u8; 4],
}

impl Item {
    fn end(&self) -> u64 {
        self.start + self.size
    }
}

fn make_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend(((8 + body.len()) as u32).to_be_bytes());
    out.extend(kind);
    out.extend(body);
    out
}

fn full_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    make_box(kind, &[&[0, 0, 0, 0][..], body].concat())
}

/// The V2 boxes for a mono equirectangular video.
fn v2_boxes() -> Vec<u8> {
    let st3d = full_box(b"st3d", &[0]); // 0 = mono
    let svhd = full_box(b"svhd", b"insta360-stitch\0");
    let prhd = full_box(b"prhd", &[0; 12]); // yaw, pitch, roll = 0
    let equi = full_box(b"equi", &[0; 16]); // the full sphere: no bounds
    let proj = make_box(b"proj", &[prhd, equi].concat());
    let sv3d = make_box(b"sv3d", &[svhd, proj].concat());
    [st3d, sv3d].concat()
}

fn v1_box() -> Vec<u8> {
    make_box(b"uuid", &[&V1_UUID[..], V1_XML.as_bytes()].concat())
}

/// Reads the box header at `at`, in a buffer that ends at `end`.
fn item_at(buffer: &[u8], at: usize, end: usize) -> Result<Item> {
    if at + 8 > end {
        return unsupported("truncated MP4 box");
    }
    let size32 = u32::from_be_bytes(buffer[at..at + 4].try_into().unwrap());
    let kind: [u8; 4] = buffer[at + 4..at + 8].try_into().unwrap();
    let (size, header) = match size32 {
        0 => ((end - at) as u64, 8),
        1 => {
            if at + 16 > end {
                return unsupported("truncated MP4 box");
            }
            (
                u64::from_be_bytes(buffer[at + 8..at + 16].try_into().unwrap()),
                16,
            )
        }
        size => (u64::from(size), 8),
    };
    if size < header || size > (end - at) as u64 {
        return unsupported("invalid MP4 box size");
    }
    Ok(Item {
        start: at as u64,
        size,
        header,
        kind,
    })
}

/// Gives the child boxes of the box `parent`. `skip` is the number of bytes between the header and the first child.
fn children(buffer: &[u8], parent: &Item, skip: u64) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    let mut at = (parent.start + parent.header + skip) as usize;
    let end = parent.end() as usize;
    while at + 8 <= end {
        if items.len() == MAX_BOXES {
            return unsupported("too many MP4 boxes");
        }
        let item = item_at(buffer, at, end)?;
        at = item.end() as usize;
        items.push(item);
    }
    Ok(items)
}

fn child(buffer: &[u8], parent: &Item, skip: u64, kind: &[u8; 4]) -> Result<Option<Item>> {
    Ok(children(buffer, parent, skip)?
        .into_iter()
        .find(|item| &item.kind == kind))
}

/// Adds `delta` bytes to the size field of a box.
fn grow(buffer: &mut [u8], item: &Item, delta: u64) -> Result<()> {
    let at = item.start as usize;
    if item.header == 16 {
        let size = item.size + delta;
        buffer[at + 8..at + 16].copy_from_slice(&size.to_be_bytes());
    } else {
        let Ok(size) = u32::try_from(item.size + delta) else {
            return unsupported("an MP4 box becomes too large");
        };
        buffer[at..at + 4].copy_from_slice(&size.to_be_bytes());
    }
    Ok(())
}

/// The box path from `moov` to the sample entry of a track.
struct TrackPath {
    trak: Item,
    boxes: Vec<Item>, // moov, trak, mdia, minf, stbl, stsd, sample entry
}

/// The boxes of the video track number `track` (0 is the first video track).
fn video_path(moov: &[u8], track: usize) -> Result<Option<TrackPath>> {
    track_path(moov, b"vide", track)
}

/// The boxes of the track number `track` of those with the handler `handler`.
fn track_path(moov: &[u8], handler: &[u8; 4], mut track: usize) -> Result<Option<TrackPath>> {
    let root = item_at(moov, 0, moov.len())?;
    for trak in children(moov, &root, 0)?
        .into_iter()
        .filter(|item| &item.kind == b"trak")
    {
        let Some(mdia) = child(moov, &trak, 0, b"mdia")? else {
            continue;
        };
        let Some(hdlr) = child(moov, &mdia, 0, b"hdlr")? else {
            continue;
        };
        // hdlr: version and flags (4), pre_defined (4), handler type (4)
        let at = (hdlr.start + hdlr.header + 8) as usize;
        if hdlr.size < hdlr.header + 12 || &moov[at..at + 4] != handler {
            continue;
        }
        let path = (|| -> Result<Option<Vec<Item>>> {
            let Some(minf) = child(moov, &mdia, 0, b"minf")? else {
                return Ok(None);
            };
            let Some(stbl) = child(moov, &minf, 0, b"stbl")? else {
                return Ok(None);
            };
            let Some(stsd) = child(moov, &stbl, 0, b"stsd")? else {
                return Ok(None);
            };
            // stsd: version and flags (4), entry count (4), then the sample entries
            let Some(entry) = children(moov, &stsd, 8)?.into_iter().next() else {
                return Ok(None);
            };
            Ok(Some(vec![root, trak, mdia, minf, stbl, stsd, entry]))
        })()?;
        match path {
            Some(boxes) if track == 0 => return Ok(Some(TrackPath { trak, boxes })),
            Some(_) => track -= 1,
            None => {}
        }
    }
    Ok(None)
}

/// Inserts `data` at `at` and adds its length to the sizes of `ancestors`.
fn insert(moov: &mut Vec<u8>, ancestors: &[Item], at: usize, data: &[u8]) -> Result<()> {
    for item in ancestors {
        grow(moov, item, data.len() as u64)?;
    }
    moov.splice(at..at, data.iter().copied());
    Ok(())
}

/// Adds the V2 boxes to the video sample entry and the V1 box to the video track.
/// It gives `false` if the moov already has 360 metadata.
fn add_metadata(moov: &mut Vec<u8>) -> Result<bool> {
    let Some(path) = video_path(moov, 0)? else {
        return unsupported("the MP4 file has no video track");
    };
    let entry = *path.boxes.last().unwrap();
    // A visual sample entry has 78 bytes of fields before its child boxes.
    if entry.size < entry.header + 78 {
        return unsupported("the video sample entry is too short");
    }
    // Some files have 4 or more zero bytes after the last child box, and a reader stops at them: the new boxes go before
    // them, not at the end of the entry.
    let items: Vec<Item> = children(moov, &entry, 78)?
        .into_iter()
        .take_while(|item| moov[item.start as usize..][..4] != [0; 4])
        .collect();
    if items.iter().any(|item| &item.kind == b"sv3d") {
        return Ok(false);
    }
    let end = items
        .last()
        .map_or(entry.start + entry.header + 78, Item::end);
    insert(moov, &path.boxes, end as usize, &v2_boxes())?;
    // The video track is now larger: read the path again, then add the V1 box at the end of the track.
    let path = video_path(moov, 0)?.unwrap();
    let has_v1 = children(moov, &path.trak, 0)?.iter().any(|item| {
        let at = (item.start + item.header) as usize;
        &item.kind == b"uuid" && item.size >= item.header + 16 && moov[at..at + 16] == V1_UUID
    });
    if !has_v1 {
        insert(moov, &path.boxes[..2], path.trak.end() as usize, &v1_box())?;
    }
    Ok(true)
}

/// Changes each chunk offset in `stco` and `co64` with `map`.
fn move_chunk_offsets(moov: &mut [u8], map: impl Fn(u64) -> Result<u64>) -> Result<()> {
    let root = item_at(moov, 0, moov.len())?;
    let mut tables = Vec::new();
    for trak in children(moov, &root, 0)?
        .into_iter()
        .filter(|item| &item.kind == b"trak")
    {
        let stbl = (|| -> Result<Option<Item>> {
            let Some(mdia) = child(moov, &trak, 0, b"mdia")? else {
                return Ok(None);
            };
            let Some(minf) = child(moov, &mdia, 0, b"minf")? else {
                return Ok(None);
            };
            child(moov, &minf, 0, b"stbl")
        })()?;
        if let Some(stbl) = stbl {
            tables.extend(
                children(moov, &stbl, 0)?
                    .into_iter()
                    .filter(|item| matches!(&item.kind, b"stco" | b"co64")),
            );
        }
    }
    for table in tables {
        let wide = &table.kind == b"co64";
        // version and flags (4), entry count (4), then the offsets
        if table.size < table.header + 8 {
            return unsupported("truncated MP4 chunk offset table");
        }
        let at = (table.start + table.header + 4) as usize;
        let count = u32::from_be_bytes(moov[at..at + 4].try_into().unwrap()) as usize;
        let width = if wide { 8 } else { 4 };
        if (count * width) as u64 > table.size - table.header - 8 {
            return unsupported("truncated MP4 chunk offset table");
        }
        for i in 0..count {
            let p = at + 4 + i * width;
            if wide {
                let offset = u64::from_be_bytes(moov[p..p + 8].try_into().unwrap());
                moov[p..p + 8].copy_from_slice(&map(offset)?.to_be_bytes());
            } else {
                let offset = u64::from(u32::from_be_bytes(moov[p..p + 4].try_into().unwrap()));
                let Ok(moved) = u32::try_from(map(offset)?) else {
                    return unsupported("a chunk offset becomes larger than 4 GB");
                };
                moov[p..p + 4].copy_from_slice(&moved.to_be_bytes());
            }
        }
    }
    Ok(())
}

/// The boxes of the file, up to the first box of the type `last` (`None`: all). The bytes after that box can be other
/// data, for example a raw trailer.
fn top_level<R: Read + Seek>(input: &mut R, last: Option<&[u8; 4]>) -> Result<Vec<Item>> {
    let size = input.seek(SeekFrom::End(0))?;
    let mut items = Vec::new();
    let mut at = 0u64;
    while at + 8 <= size {
        input.seek(SeekFrom::Start(at))?;
        let mut head = [0u8; 16];
        input.read_exact(&mut head[..8])?;
        let size32 = u32::from_be_bytes(head[..4].try_into().unwrap());
        let kind: [u8; 4] = head[4..8].try_into().unwrap();
        let (box_size, header) = match size32 {
            0 => (size - at, 8),
            1 => {
                input.read_exact(&mut head[8..16])?;
                (u64::from_be_bytes(head[8..16].try_into().unwrap()), 16)
            }
            box_size => (u64::from(box_size), 8),
        };
        if box_size < header || box_size > size - at {
            return unsupported("invalid MP4 box size");
        }
        if items.len() == MAX_BOXES {
            return unsupported("too many MP4 boxes");
        }
        items.push(Item {
            start: at,
            size: box_size,
            header,
            kind,
        });
        if last == Some(&kind) {
            break;
        }
        at += box_size;
    }
    Ok(items)
}

/// More samples than 1 day at 120 fps are not a real recording.
const MAX_SAMPLES: u64 = 120 * 86_400;

/// The largest number of frames in a video file of `size` bytes. The header of a small file can give millions of frames,
/// and each one needs memory. A real frame has far more bytes.
pub(crate) fn max_samples(size: u64) -> u64 {
    MAX_SAMPLES.min(1000 + size / 64)
}

/// The decode time (s) of each sample of a video track of an MP4 file, from its `mdhd` and `stts` boxes. `track`: 0 is
/// the first video track; a .insv file has one for each lens. A frame that the camera did not write shows as a longer
/// step. `None` if the file has no such video track with these boxes. The function reads only the `moov` box.
pub fn video_sample_times<R: Read + Seek>(input: &mut R, track: usize) -> Result<Option<Vec<f64>>> {
    let Some((moov, path)) = video_track(input, track)? else {
        return Ok(None);
    };
    let (mdia, stbl) = (&path.boxes[2], &path.boxes[4]);
    let (Some(mdhd), Some(stts)) = (
        child(&moov, mdia, 0, b"mdhd")?,
        child(&moov, stbl, 0, b"stts")?,
    ) else {
        return Ok(None);
    };
    let body = |item: &Item| &moov[(item.start + item.header) as usize..item.end() as usize];
    // mdhd: version and flags (4), then the times of creation and change (2 x 4, or 2 x 8 for version 1).
    let mdhd = body(&mdhd);
    let scale_at = if mdhd.first() == Some(&1) { 20 } else { 12 };
    let Some(scale) = u32_at(mdhd, scale_at).filter(|&s| s > 0) else {
        return unsupported("invalid MP4 mdhd box");
    };
    // stts: version and flags (4), entry count (4), then (sample count, duration) for each entry.
    let stts = body(&stts);
    let entries = u32_at(stts, 4).unwrap_or(0) as usize;
    let steps: Option<Vec<(u32, u32)>> = (0..entries)
        .map(|i| Some((u32_at(stts, 8 + 8 * i)?, u32_at(stts, 12 + 8 * i)?)))
        .collect();
    let Some(steps) = steps else {
        return unsupported("invalid MP4 stts box");
    };
    let most = max_samples(input.seek(SeekFrom::End(0))?);
    if steps.iter().map(|&(n, _)| u64::from(n)).sum::<u64>() > most {
        return unsupported("too many MP4 samples");
    }
    let mut times = Vec::new();
    let mut ticks = 0u64;
    for (count, delta) in steps {
        for _ in 0..count {
            times.push(ticks as f64 / f64::from(scale));
            ticks += u64::from(delta);
        }
    }
    Ok(Some(times))
}

/// The key frames of a video track of an MP4 file: their sample numbers from 0, in order, from its `stss` box. `track` is
/// as in [`video_sample_times`]. A decoder can start at a key frame at once. `None` if the file has no such video track
/// or no `stss` box: then each sample is a key frame.
pub fn video_key_samples<R: Read + Seek>(
    input: &mut R,
    track: usize,
) -> Result<Option<Vec<usize>>> {
    let Some((moov, path)) = video_track(input, track)? else {
        return Ok(None);
    };
    let Some(stss) = child(&moov, &path.boxes[4], 0, b"stss")? else {
        return Ok(None);
    };
    // version and flags (4), entry count (4), then the sample numbers from 1
    let stss = &moov[(stss.start + stss.header) as usize..stss.end() as usize];
    let count = u32_at(stss, 4).unwrap_or(0) as usize;
    let samples: Option<Vec<usize>> = (0..count)
        .map(|i| (u32_at(stss, 8 + 4 * i)? as usize).checked_sub(1))
        .collect();
    match samples {
        Some(samples) if samples.is_sorted() => Ok(Some(samples)),
        _ => unsupported("invalid MP4 stss box"),
    }
}

/// The lens streams of a video of the camera, from the header of its file. See [`lens_streams`].
#[derive(Clone, Debug, PartialEq)]
pub struct LensStreams {
    /// The width of the picture of one lens in the file.
    pub size: usize,
    /// The height of the picture of one lens: less than `size` for a Bullet Time clip (see [`crate::band_offset`]).
    pub height: usize,
    /// One stream has the two lenses side by side, lens 0 on the left: a small copy, or a recording of the ONE X with 50
    /// frames/s. Else each lens has its own stream.
    pub side_by_side: bool,
    /// The frame rate as a fraction, for example 30000 and 1001. A slow-motion clip has that of the camera.
    pub rate: [u32; 2],
    /// The number of frames that the two lenses have.
    pub frame_count: usize,
    /// The values go from 0 to 255. Else they go from 16 to 235: change them before the stitch.
    pub full_range: bool,
    /// The samples have 10 bits, not 8.
    pub ten_bits: bool,
    /// The primaries, the transfer and the matrix of the colours, as numbers of H.273: 1 is BT.709, and 2 is not known.
    pub colour: [u8; 3],
    /// The time (s) of the first picture. It is 0 for a file of the camera, but a program that cut the file can leave a
    /// time with only sound before it.
    pub start_s: f64,
}

impl LensStreams {
    /// The frame rate as a number.
    pub fn fps(&self) -> f64 {
        f64::from(self.rate[0]) / f64::from(self.rate[1])
    }

    /// Tells if the lens pictures are those of a small copy (.lrv). The lenses of a small copy are 832 pixels wide, those of
    /// a recording 1472 or more.
    pub fn is_small_copy(&self) -> bool {
        self.side_by_side && self.size < 1024
    }
}

/// Reads the size, the frame rate and the number of frames of the lens streams from the header of the video file `input`.
/// `second_lens`: the file with lens 1, when each lens has its own file.
pub fn lens_streams<R: Read + Seek>(
    input: &mut R,
    second_lens: Option<&mut R>,
) -> Result<LensStreams> {
    let mut streams = video_streams(input)?;
    if let (1, Some(file)) = (streams.len(), second_lens) {
        streams.extend(video_streams(file)?.into_iter().next());
    }
    let Some(first) = streams.first() else {
        return unsupported("the file has no video");
    };
    let mut lenses = first.clone();
    match streams.get(1) {
        Some(second) if (second.size, second.height) == (first.size, first.height) => {
            lenses.frame_count = first.frame_count.min(second.frame_count);
        }
        None if first.size == 2 * first.height => {
            lenses.size = first.height;
            lenses.side_by_side = true;
        }
        None => return unsupported("the file has the picture of only one lens"),
        Some(_) => return unsupported("the pictures of the two lenses do not have the same size"),
    }
    if lenses.height > lenses.size || lenses.frame_count == 0 {
        return unsupported("the file does not have the video of a 360 camera");
    }
    Ok(lenses)
}

/// Where the sound of a file is, in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SoundSpan {
    /// The start of the sound after the start of the file.
    pub start_s: f64,
    pub seconds: f64,
    /// The time of the start of the file.
    pub file_start_s: f64,
}

/// Reads where the first sound stream of the file is. `None` without sound.
pub fn sound_span<R: Read + Seek>(input: &mut R) -> Result<Option<SoundSpan>> {
    let Some(moov) = read_moov(input)? else {
        return Ok(None);
    };
    let Some(path) = track_path(&moov, b"soun", 0)? else {
        return Ok(None);
    };
    let (Some(mdhd), Some(stts)) = (
        child(&moov, &path.boxes[2], 0, b"mdhd")?,
        child(&moov, &path.boxes[4], 0, b"stts")?,
    ) else {
        return Ok(None);
    };
    let units: u64 = time_steps(body(&moov, &stts))
        .map(|(count, step)| u64::from(count) * u64::from(step))
        .fold(0, u64::saturating_add);
    let Some(scale) = time_scale(body(&moov, &mdhd)).filter(|_| units > 0) else {
        return Ok(None);
    };
    let clock = movie_clock(&moov)?;
    let (start_s, cut) = track_edits(&moov, clock, &path.trak)?;
    let file_start_s = file_start(&moov, clock)?;
    Ok(Some(SoundSpan {
        start_s: start_s - file_start_s,
        seconds: units.saturating_sub(cut) as f64 / f64::from(scale),
        file_start_s,
    }))
}

fn body<'a>(moov: &'a [u8], item: &Item) -> &'a [u8] {
    &moov[(item.start + item.header) as usize..item.end() as usize]
}

/// The ticks for each second, from the body of `mdhd` or `mvhd`.
fn time_scale(header: &[u8]) -> Option<u32> {
    let at = if header.first() == Some(&1) { 20 } else { 12 };
    u32_at(header, at).filter(|&scale| scale > 0)
}

/// The entries of the body of `stts`: a number of samples, and the ticks of each one.
fn time_steps(stts: &[u8]) -> impl Iterator<Item = (u32, u32)> + '_ {
    let entries = stts.get(8..).unwrap_or_default().as_chunks::<8>().0.iter();
    entries.filter_map(|entry| Some((u32_at(entry, 0)?, u32_at(entry, 4)?)))
}

/// The ticks for each second of the times in the edits of all tracks.
fn movie_clock(moov: &[u8]) -> Result<Option<u32>> {
    let mvhd = child(moov, &item_at(moov, 0, moov.len())?, 0, b"mvhd")?;
    Ok(mvhd.and_then(|mvhd| time_scale(body(moov, &mvhd))))
}

/// The edits of a track: the wait before it (s, an edit with the media time -1), and the ticks that they cut from its
/// start (the first samples of an AAC encoder are not sound). `clock`: see [`movie_clock`].
fn track_edits(moov: &[u8], clock: Option<u32>, trak: &Item) -> Result<(f64, u64)> {
    let (Some(edts), Some(scale)) = (child(moov, trak, 0, b"edts")?, clock) else {
        return Ok((0.0, 0));
    };
    let edits = child(moov, &edts, 0, b"elst")?.and_then(|edits| {
        let edits = body(moov, &edits);
        let count = u32_at(edits, 4)?;
        let wide = edits.first() == Some(&1);
        // The duration and the media time of an edit
        let edit = |n: usize| {
            let field = |at: usize| Some((u32_at(edits, at)?, u32_at(edits, at + 4)?));
            let join = |(high, low): (u32, u32)| u64::from(high) << 32 | u64::from(low);
            match wide {
                true => Some((join(field(8 + 20 * n)?), join(field(16 + 20 * n)?) as i64)),
                false => {
                    let (duration, time) = field(8 + 12 * n)?;
                    Some((u64::from(duration), i64::from(time as i32)))
                }
            }
        };
        let (duration, time) = edit(0)?;
        match time == -1 && count > 1 {
            true => Some((duration as f64 / f64::from(scale), edit(1)?.1)),
            false => Some((0.0, time)),
        }
    });
    let (wait, cut) = edits.unwrap_or((0.0, 0));
    Ok((wait, cut.max(0) as u64))
}

/// The start of the first track (s).
fn file_start(moov: &[u8], clock: Option<u32>) -> Result<f64> {
    let root = item_at(moov, 0, moov.len())?;
    let mut first = f64::INFINITY;
    for trak in children(moov, &root, 0)? {
        if &trak.kind == b"trak" {
            first = first.min(track_edits(moov, clock, &trak)?.0);
        }
    }
    Ok(first)
}

/// The frame rates of cameras and editors, without their part 1000/1001.
const RATES: [u32; 12] = [15, 24, 25, 30, 48, 50, 60, 90, 100, 120, 200, 240];

/// The frame rate of a clock of `scale` ticks/s. `steps`: the number of frames for each length (ticks). A missing frame
/// makes one longer step, thus the rate is that of the most frequent step. A coarse clock rounds: 30 frames/s with 1000
/// ticks/s have steps of 33 and 34. An MKV file has whole ms, also after a copy to a finer clock. Then the mean of the
/// steps gives the rate.
fn frame_rate(scale: u32, steps: &BTreeMap<u32, u64>) -> Option<[u32; 2]> {
    let (&step, _) = steps.iter().max_by_key(|&(_, count)| count)?;
    let round = (scale / 1000).max(1);
    let near = || steps.range(step.saturating_sub(round)..=step.saturating_add(round));
    let ticks: f64 = near().map(|(&step, &n)| f64::from(step) * n as f64).sum();
    let count: u64 = near().map(|(_, &n)| n).sum();
    let mean = ticks / count as f64;
    // Each part of the video between two other steps can have this error.
    let parts = 1 + steps.values().sum::<u64>() - count;
    let most = f64::from(round) * parts as f64 / count as f64;
    let known = (RATES.iter())
        .flat_map(|&rate| [[rate, 1], [rate * 1000, 1001]])
        .map(|rate| {
            let step = f64::from(scale) * f64::from(rate[1]) / f64::from(rate[0]);
            ((step - mean).abs(), rate)
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .filter(|&(error, _)| near().count() > 1 && error <= most);
    let (mut divisor, mut rest) = (scale, step);
    while rest > 0 {
        (divisor, rest) = (rest, divisor % rest);
    }
    let exact = [scale / divisor, step / divisor];
    (step > 0).then(|| known.map_or(exact, |(_, rate)| rate))
}

/// The first two video streams of the file, each as the stream of one lens.
fn video_streams<R: Read + Seek>(input: &mut R) -> Result<Vec<LensStreams>> {
    let most = max_samples(input.seek(SeekFrom::End(0))?);
    let Some(moov) = read_moov(input)? else {
        return Ok(Vec::new());
    };
    let clock = movie_clock(&moov)?;
    let first_start = file_start(&moov, clock)?;
    let mut streams = Vec::new();
    for n in 0..2 {
        let Some(path) = video_path(&moov, n)? else {
            break;
        };
        let (mdia, stbl, entry) = (&path.boxes[2], &path.boxes[4], &path.boxes[6]);
        // A visual sample entry: the size is at 24. Its fields have 78 bytes, then come its boxes.
        let Some(size) = u32_at(body(&moov, entry), 24).filter(|_| entry.size >= entry.header + 78)
        else {
            return unsupported("the video sample entry is too short");
        };
        let (Some(mdhd), Some(stts)) = (
            child(&moov, mdia, 0, b"mdhd")?,
            child(&moov, stbl, 0, b"stts")?,
        ) else {
            return unsupported("a video track of the MP4 file has no times");
        };
        let Some(scale) = time_scale(body(&moov, &mdhd)) else {
            return unsupported("invalid MP4 mdhd box");
        };
        let times = || time_steps(body(&moov, &stts)).filter(|&(count, _)| count > 0);
        let frames: u64 = times().map(|(count, _)| u64::from(count)).sum();
        // Before the map: it has an element for each different step.
        if frames > most {
            return unsupported("too many MP4 samples");
        }
        let mut steps = BTreeMap::<u32, u64>::new();
        for (count, step) in times() {
            *steps.entry(step).or_default() += u64::from(count);
        }
        let Some(rate) = frame_rate(scale, &steps) else {
            return unsupported("invalid MP4 stts box");
        };
        let known = (children(&moov, entry, 78)?.iter())
            .find_map(|item| samples(&item.kind, body(&moov, item)));
        streams.push(LensStreams {
            size: (size >> 16) as usize,
            height: (size & 0xffff) as usize,
            side_by_side: false,
            rate,
            frame_count: frames as usize,
            // All cameras except the X6 record full range.
            full_range: known.is_none_or(|samples| samples.full_range),
            ten_bits: known.is_some_and(|samples| samples.ten_bits),
            colour: known.map_or(NO_COLOUR, |samples| samples.colour),
            start_s: track_edits(&moov, clock, &path.trak)?.0 - first_start,
        });
    }
    Ok(streams)
}

/// The positions of the video tracks (`trak` boxes) in an MP4 file, in order.
///
/// Most players show only the first video track, thus only one lens. For the other one, write `free` over the 4 bytes
/// at the position + 4 of the first track, in a copy of the file: then a player does not see that track.
pub fn video_tracks<R: Read + Seek>(input: &mut R) -> Result<Vec<u64>> {
    let Some(moov) = read_moov(input)? else {
        return Ok(Vec::new());
    };
    let start = top_level(input, Some(b"moov"))?
        .last()
        .map_or(0, |moov| moov.start);
    let mut tracks = Vec::new();
    while let Some(path) = video_path(&moov, tracks.len())? {
        tracks.push(start + path.trak.start);
    }
    Ok(tracks)
}

/// The `moov` box of an MP4 file, and the path to a video track in it.
fn video_track<R: Read + Seek>(
    input: &mut R,
    track: usize,
) -> Result<Option<(Vec<u8>, TrackPath)>> {
    let Some(moov) = read_moov(input)? else {
        return Ok(None);
    };
    Ok(video_path(&moov, track)?.map(|path| (moov, path)))
}

fn read_moov<R: Read + Seek>(input: &mut R) -> Result<Option<Vec<u8>>> {
    let items = top_level(input, Some(b"moov"))?;
    let Some(moov_item) = items.last().filter(|i| &i.kind == b"moov") else {
        return Ok(None);
    };
    if moov_item.size > MAX_MOOV_BYTES {
        return unsupported("the MP4 moov box is too large");
    }
    input.seek(SeekFrom::Start(moov_item.start))?;
    let mut moov = vec![0u8; moov_item.size as usize];
    input.read_exact(&mut moov)?;
    Ok(Some(moov))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at + 4)?;
    Some(u32::from_be_bytes(bytes.try_into().unwrap()))
}

/// Copies the MP4 file `input` to `output` and adds the 360 video metadata.
/// The output has `ftyp`, then `moov`, then the other boxes, thus a player can start before the full download.
/// If the input already has the metadata, the function only puts `moov` first.
/// It refuses a fragmented MP4 file, because it does not move the data offsets in the fragments. It also refuses a file
/// a little smaller than 4 GB with 32-bit data offsets: the offsets become too large when `moov` moves to the start.
pub fn write_spherical_mp4<R: Read + Seek, W: Write>(input: &mut R, output: &mut W) -> Result<()> {
    let items = top_level(input, None)?;
    let (Some(ftyp), true) = (
        items.first().copied(),
        items.first().is_some_and(|item| &item.kind == b"ftyp"),
    ) else {
        return unsupported("the file is not an MP4 file (no ftyp box first)");
    };
    let mut moovs = items.iter().filter(|item| &item.kind == b"moov");
    let (Some(&moov_item), None) = (moovs.next(), moovs.next()) else {
        return unsupported("the MP4 file must have exactly one moov box");
    };
    if moov_item.size > MAX_MOOV_BYTES {
        return unsupported("the MP4 moov box is too large");
    }
    input.seek(SeekFrom::Start(moov_item.start))?;
    let mut moov = vec![0u8; moov_item.size as usize];
    input.read_exact(&mut moov)?;
    // A fragmented file has more data offsets in its fragments. This module does not move them.
    let fragmented = children(&moov, &item_at(&moov, 0, moov.len())?, 0)?
        .iter()
        .any(|item| &item.kind == b"mvex");
    if fragmented || items.iter().any(|item| &item.kind == b"moof") {
        return unsupported("fragmented MP4 files are not supported");
    }
    add_metadata(&mut moov)?;
    // A moov with size 0 runs to the end of the file. Write its real size, because it is not the last box now.
    let root = item_at(&moov, 0, moov.len())?;
    grow(&mut moov, &root, 0)?;

    // The new order: ftyp, moov, then the other boxes in their old order.
    let rest: Vec<Item> = items
        .iter()
        .skip(1)
        .filter(|item| &item.kind != b"moov")
        .copied()
        .collect();
    let mut moves = Vec::new(); // (old start, old end, new start)
    let mut at = ftyp.size + moov.len() as u64;
    for item in &rest {
        moves.push((item.start, item.end(), at));
        at += item.size;
    }
    // The boxes are in file order and do not overlap: a binary search finds the box of an offset.
    move_chunk_offsets(&mut moov, |offset| {
        let box_of = moves.partition_point(|&(start, _, _)| start <= offset);
        match box_of
            .checked_sub(1)
            .map(|i| moves[i])
            .filter(|&(_, end, _)| offset < end)
        {
            Some((start, _, new_start)) => Ok(new_start + (offset - start)),
            None => unsupported("a chunk offset points outside the media data"),
        }
    })?;

    copy_range(input, output, ftyp.start, ftyp.size)?;
    output.write_all(&moov)?;
    for item in &rest {
        copy_range(input, output, item.start, item.size)?;
    }
    output.flush()?;
    Ok(())
}

/// Refuses an output path that is the input file. Creating the output would delete the input before the read.
/// A hard link to the input is not found.
pub fn check_different_files(input: &Path, output: &Path) -> Result<()> {
    let same = match (input.canonicalize(), output.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => input == output,
    };
    if same {
        return invalid("the output must be a different file than the input");
    }
    Ok(())
}

/// Copies the MP4 file at `input` to the file `output` and adds the 360 video metadata. See [`write_spherical_mp4`].
/// It writes a temporary file next to `output`, and then renames it. Thus, after an error, `output` did not change.
pub fn write_spherical_mp4_file(input: &Path, output: &Path) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    check_different_files(input, output)?;
    let mut source = BufReader::new(open_file(input)?);
    // Each call has its own temporary file. Thus, two calls with the same output do not mix their data.
    let mut part = output.as_os_str().to_owned();
    part.push(format!(
        ".{}-{}.part",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    // `create_new`: a file or a link that is already at the temporary name is not written over or followed.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .map_err(at_path("write", output))?;
    let result = (|| {
        let mut target = BufWriter::new(file);
        write_spherical_mp4(&mut source, &mut target)?;
        target
            .into_inner()
            .map_err(|e| e.into_error())?
            .sync_all()?;
        std::fs::rename(&part, output).map_err(at_path("write", output))
    })();
    if result.is_err() {
        std::fs::remove_file(&part).ok();
    }
    result
}

fn copy_range<R: Read + Seek, W: Write>(
    input: &mut R,
    output: &mut W,
    start: u64,
    size: u64,
) -> Result<()> {
    input.seek(SeekFrom::Start(start))?;
    let copied = io::copy(&mut input.by_ref().take(size), output)?;
    if copied != size {
        return Err(
            io::Error::new(io::ErrorKind::UnexpectedEof, "short read of the MP4 file").into(),
        );
    }
    Ok(())
}

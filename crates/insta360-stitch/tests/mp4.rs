use insta360_stitch::{
    check_different_files, lens_streams, video_key_samples, video_sample_times, video_tracks,
    write_spherical_mp4, write_spherical_mp4_file, Error,
};
use std::io::Cursor;

fn make_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = ((8 + body.len()) as u32).to_be_bytes().to_vec();
    out.extend(kind);
    out.extend(body);
    out
}

fn full_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    make_box(kind, &[&[0, 0, 0, 0][..], body].concat())
}

/// A track with a handler type, a sample entry and a `stco` chunk offset table.
fn track(handler: &[u8; 4], entry: &[u8; 4], offsets: &[u32]) -> Vec<u8> {
    let mut table = (offsets.len() as u32).to_be_bytes().to_vec();
    for offset in offsets {
        table.extend(offset.to_be_bytes());
    }
    track_with(handler, entry, &full_box(b"stco", &table))
}

/// A track with a handler type, a sample entry and the chunk offset table `offsets`.
fn track_with(handler: &[u8; 4], entry: &[u8; 4], offsets: &[u8]) -> Vec<u8> {
    let hdlr = full_box(b"hdlr", &[&[0; 4][..], handler, &[0; 12], b"\0"].concat());
    let sample_entry = make_box(
        entry,
        &[&[0u8; 78][..], &make_box(b"avcC", &[1, 2, 3])].concat(),
    );
    let stsd = full_box(b"stsd", &[&1u32.to_be_bytes()[..], &sample_entry].concat());
    let stbl = make_box(b"stbl", &[&stsd[..], offsets].concat());
    let mdia = make_box(b"mdia", &[hdlr, make_box(b"minf", &stbl)].concat());
    make_box(b"trak", &[full_box(b"tkhd", &[0; 8]), mdia].concat())
}

/// An MP4 file as ffmpeg writes it without faststart: ftyp, mdat, then moov.
fn mp4() -> Vec<u8> {
    let ftyp = make_box(b"ftyp", b"isom\0\0\x02\0isomiso2");
    let mdat = make_box(b"mdat", b"VIDEO-ONEAUDIO-ONEVIDEO-TWO");
    let base = (ftyp.len() + 8) as u32;
    let moov = make_box(
        b"moov",
        &[
            full_box(b"mvhd", &[0; 8]),
            track(b"vide", b"avc1", &[base, base + 18]),
            track(b"soun", b"mp4a", &[base + 9]),
        ]
        .concat(),
    );
    [ftyp, mdat, moov].concat()
}

/// The top-level box types, and the chunk offsets of all `stco` tables, in file order.
fn layout(file: &[u8]) -> (Vec<String>, Vec<u32>) {
    let mut kinds = Vec::new();
    let mut at = 0;
    while at + 8 <= file.len() {
        let size = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        kinds.push(String::from_utf8_lossy(&file[at + 4..at + 8]).into_owned());
        at += size;
    }
    let mut offsets = Vec::new();
    for at in (0..file.len() - 4).filter(|&i| &file[i..i + 4] == b"stco") {
        let count = u32::from_be_bytes(file[at + 8..at + 12].try_into().unwrap()) as usize;
        for i in 0..count {
            let p = at + 12 + i * 4;
            offsets.push(u32::from_be_bytes(file[p..p + 4].try_into().unwrap()));
        }
    }
    (kinds, offsets)
}

fn count(file: &[u8], needle: &[u8]) -> usize {
    file.windows(needle.len()).filter(|w| *w == needle).count()
}

#[test]
fn a_video_track_without_its_name_is_not_in_the_file_for_a_player() {
    let tracks = [
        track(b"vide", b"hvc1", &[8]),
        track(b"soun", b"mp4a", &[9]),
        track(b"vide", b"hvc1", &[10]),
    ];
    let mut file = make_box(b"mdat", b"two lenses");
    file.extend(make_box(b"moov", &tracks.concat()));
    let positions = video_tracks(&mut Cursor::new(&file)).unwrap();
    let want: Vec<u64> = (0..file.len() as u64 - 4)
        .filter(|&at| &file[at as usize..][..4] == b"trak")
        .map(|at| at - 4)
        .collect();
    assert_eq!(positions, [want[0], want[2]]);
    file[positions[0] as usize + 4..][..4].copy_from_slice(b"free");
    assert_eq!(video_tracks(&mut Cursor::new(&file)).unwrap(), [want[2]]);
    assert!(video_tracks(&mut Cursor::new(b"no boxes")).is_err());
    assert!(video_tracks(&mut Cursor::new(b"")).unwrap().is_empty());
}

#[test]
fn adds_360_metadata_and_moves_moov_before_the_media_data() {
    let mut out = Vec::new();
    write_spherical_mp4(&mut Cursor::new(mp4()), &mut out).unwrap();
    let (kinds, offsets) = layout(&out);
    assert_eq!(kinds, ["ftyp", "moov", "mdat"]);
    // Each chunk offset, also in the audio track, still points to its data.
    let chunks: Vec<&[u8]> = offsets
        .iter()
        .map(|&o| &out[o as usize..o as usize + 9])
        .collect();
    assert_eq!(chunks, [&b"VIDEO-ONE"[..], b"VIDEO-TWO", b"AUDIO-ONE"]);
    assert_eq!(
        (
            count(&out, b"st3d"),
            count(&out, b"sv3d"),
            count(&out, b"equi\0\0\0\0")
        ),
        (1, 1, 1)
    );
    assert_eq!(count(&out, b"GSpherical:Spherical>true"), 1);
    // The V1 fields that the Insta360 Studio export also writes.
    assert_eq!(count(&out, b"<GSpherical:StereoMode>mono<"), 1);
    assert_eq!(count(&out, b"<GSpherical:SourceCount>2<"), 1);
    // The V2 boxes are in the video sample entry, not in the audio track.
    let avc1 = out.windows(4).position(|w| w == b"avc1").unwrap();
    let mp4a = out.windows(4).position(|w| w == b"mp4a").unwrap();
    let sv3d = out.windows(4).position(|w| w == b"sv3d").unwrap();
    assert!(avc1 < sv3d && sv3d < mp4a);
    // The stereo mode of the V2 boxes is mono (0): 1 is a 3D video, top and bottom.
    let st3d = out.windows(4).position(|w| w == b"st3d").unwrap();
    assert_eq!(out[st3d + 4..st3d + 9], [0; 5]);

    // A second run does not add the metadata again.
    let mut again = Vec::new();
    write_spherical_mp4(&mut Cursor::new(out.clone()), &mut again).unwrap();
    assert_eq!(again, out);
}

#[test]
fn refuses_a_file_that_is_not_an_mp4() {
    let mut out = Vec::new();
    let result = write_spherical_mp4(
        &mut Cursor::new(b"not an mp4 file at all".to_vec()),
        &mut out,
    );
    assert!(matches!(result, Err(Error::Unsupported(_))));
}

fn rewrite(file: Vec<u8>) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    write_spherical_mp4(&mut Cursor::new(file), &mut out).map(|()| out)
}

fn ftyp() -> Vec<u8> {
    make_box(b"ftyp", b"isom\0\0\x02\0isomiso2")
}

#[test]
fn moves_64_bit_chunk_offsets_and_reads_64_bit_box_sizes() {
    // mdat with a 64-bit size field, and a co64 table.
    let ftyp = ftyp();
    let mdat = [
        &1u32.to_be_bytes()[..],
        b"mdat",
        &(16u64 + 9).to_be_bytes(),
        b"VIDEO-ONE",
    ]
    .concat();
    let offset = (ftyp.len() + 16) as u64;
    let co64 = full_box(
        b"co64",
        &[&1u32.to_be_bytes()[..], &offset.to_be_bytes()].concat(),
    );
    let moov = make_box(b"moov", &track_with(b"vide", b"avc1", &co64));
    let out = rewrite([ftyp, mdat, moov].concat()).unwrap();
    let at = out.windows(4).position(|w| w == b"co64").unwrap();
    let moved = u64::from_be_bytes(out[at + 12..at + 20].try_into().unwrap()) as usize;
    assert_eq!(&out[moved..moved + 9], b"VIDEO-ONE");
}

#[test]
fn refuses_a_64_bit_box_size_that_wraps_around() {
    // 2^64 - 24 + 24 is 0 in u64: an addition in the bound check wraps, and the parser goes back to the start.
    let ftyp = ftyp();
    let huge = 0u64.wrapping_sub(ftyp.len() as u64);
    let file = [&ftyp[..], &1u32.to_be_bytes(), b"mdat", &huge.to_be_bytes()].concat();
    assert!(matches!(rewrite(file), Err(Error::Unsupported(_))));
}

#[test]
fn refuses_malformed_boxes_inside_moov() {
    let ftyp = ftyp();
    let mdat = make_box(b"mdat", b"VIDEO-ONE");
    let base = (ftyp.len() + 8) as u32;
    // A chunk offset table that ends after its version and flags, as the last box of the moov.
    let short_table = make_box(
        b"moov",
        &[
            track(b"vide", b"avc1", &[base]),
            track_with(b"soun", b"mp4a", &full_box(b"stco", &[])),
        ]
        .concat(),
    );
    // A video sample entry without the 78 bytes of visual fields.
    let short_entry = {
        let mut moov = make_box(b"moov", &track(b"vide", b"avc1", &[base]));
        let at = moov.windows(4).position(|w| w == b"avc1").unwrap() - 4;
        let size = u32::from_be_bytes(moov[at..at + 4].try_into().unwrap()) as usize;
        moov.drain(at + 8..at + size);
        moov[at..at + 4].copy_from_slice(&8u32.to_be_bytes());
        // Make the sizes of the ancestors agree again.
        let removed = (size - 8) as u32;
        for kind in [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd"] {
            let at = moov.windows(4).position(|w| w == kind).unwrap() - 4;
            let old = u32::from_be_bytes(moov[at..at + 4].try_into().unwrap());
            moov[at..at + 4].copy_from_slice(&(old - removed).to_be_bytes());
        }
        moov
    };
    // A fragmented file: the moov has an mvex box.
    let fragmented = make_box(
        b"moov",
        &[
            track(b"vide", b"avc1", &[base]),
            make_box(b"mvex", &full_box(b"trex", &[0; 20])),
        ]
        .concat(),
    );
    for moov in [short_table, short_entry, fragmented] {
        let result = rewrite([&ftyp[..], &mdat, &moov].concat());
        assert!(matches!(result, Err(Error::Unsupported(_))), "{result:?}");
    }
}

#[test]
fn adds_only_the_v2_boxes_to_a_file_with_v1_metadata() {
    let mut out = rewrite(mp4()).unwrap();
    // Remove the V2 boxes: change their type names. The file then has only the V1 metadata.
    for kind in [&b"st3d"[..], b"sv3d"] {
        let at = out.windows(4).position(|w| w == kind).unwrap();
        out[at..at + 4].copy_from_slice(b"free");
    }
    let again = rewrite(out).unwrap();
    assert_eq!(count(&again, b"GSpherical:Spherical>true"), 1);
    assert_eq!(count(&again, b"sv3d"), 1);
}

#[test]
fn players_find_the_v2_boxes_in_a_sample_entry_that_ends_with_zero_bytes() {
    // Some writers end the list of child boxes with a 32-bit 0. 8 zero bytes look like a box with the size 0.
    for zeros in [4, 8] {
        let mut file = mp4();
        let end = file.windows(4).position(|w| w == b"avcC").unwrap() + 4 + 3;
        file.splice(end..end, vec![0; zeros]);
        // The video track is the first track, thus the first box of each type is the correct one.
        for kind in [
            b"avc1", b"stsd", b"stbl", b"minf", b"mdia", b"trak", b"moov",
        ] {
            grow(&mut file, kind, zeros as u32);
        }
        let out = rewrite(file).unwrap();
        assert_eq!(count(&out, b"sv3d"), 1, "{zeros}");
        // The second run finds the boxes: it changes nothing.
        assert!(rewrite(out.clone()).unwrap() == out, "{zeros}");
    }
}

/// Adds `bytes` to the size of the first box with this type.
fn grow(file: &mut [u8], kind: &[u8; 4], bytes: u32) {
    let at = file.windows(4).position(|w| w == kind).unwrap() - 4;
    let size = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) + bytes;
    file[at..at + 4].copy_from_slice(&size.to_be_bytes());
}

#[test]
fn writes_the_real_size_of_a_tagged_moov_with_size_zero() {
    // Make a tagged file with the order ftyp, mdat, moov. The moov has size 0 ("to the end of the file").
    let tagged = rewrite(mp4()).unwrap();
    let ftyp = ftyp();
    let moov_len =
        u32::from_be_bytes(tagged[ftyp.len()..ftyp.len() + 4].try_into().unwrap()) as usize;
    let mut moov = tagged[ftyp.len()..ftyp.len() + moov_len].to_vec();
    let mdat = &tagged[ftyp.len() + moov_len..];
    moov[..4].copy_from_slice(&[0; 4]);
    // The mdat is now before the moov: the chunk offsets go down by the moov length.
    let tables: Vec<usize> = (0..moov.len() - 4)
        .filter(|&i| &moov[i..i + 4] == b"stco")
        .collect();
    for at in tables {
        let count = u32::from_be_bytes(moov[at + 8..at + 12].try_into().unwrap()) as usize;
        for p in (0..count).map(|i| at + 12 + i * 4) {
            let offset = u32::from_be_bytes(moov[p..p + 4].try_into().unwrap()) - moov_len as u32;
            moov[p..p + 4].copy_from_slice(&offset.to_be_bytes());
        }
    }
    let out = rewrite([&ftyp[..], mdat, &moov].concat()).unwrap();
    // Read the size field first: `layout` cannot walk a box with size 0.
    let size = u32::from_be_bytes(out[ftyp.len()..ftyp.len() + 4].try_into().unwrap());
    assert_eq!(size as usize, moov_len);
    assert_eq!(out, tagged);
}

#[test]
fn the_same_file_with_a_different_path_text_is_refused() {
    let folder = std::env::temp_dir().join(format!("insta360-mp4-same-{}", std::process::id()));
    std::fs::create_dir_all(folder.join("sub")).unwrap();
    let file = folder.join("clip.mp4");
    std::fs::write(&file, b"a recording").unwrap();
    let same = folder.join("sub").join("..").join("clip.mp4");
    assert!(matches!(
        check_different_files(&file, &same),
        Err(Error::InvalidArgument(_))
    ));
    check_different_files(&file, &folder.join("other.mp4")).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn the_file_form_changes_the_output_only_after_success() {
    let folder = std::env::temp_dir().join(format!("insta360-mp4-test-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let (input, output) = (folder.join("in.mp4"), folder.join("out.mp4"));
    std::fs::write(&input, mp4()).unwrap();
    write_spherical_mp4_file(&input, &output).unwrap();
    let good = std::fs::read(&output).unwrap();
    assert_eq!(good, rewrite(mp4()).unwrap());

    // A bad input does not change the output, and no temporary file stays.
    std::fs::write(&input, b"not an mp4 file at all").unwrap();
    let result = write_spherical_mp4_file(&input, &output);
    assert!(matches!(result, Err(Error::Unsupported(_))));
    assert_eq!(std::fs::read(&output).unwrap(), good);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
    assert!(matches!(
        write_spherical_mp4_file(&output, &output),
        Err(Error::InvalidArgument(_))
    ));
    // The error of a file that cannot be opened tells which file.
    let missing = write_spherical_mp4_file(&folder.join("missing.mp4"), &output).unwrap_err();
    assert!(missing.to_string().contains("missing.mp4"), "{missing}");
    let nowhere = write_spherical_mp4_file(&output, &folder.join("no-folder/x.mp4")).unwrap_err();
    assert!(nowhere.to_string().contains("no-folder"), "{nowhere}");
    for error in [missing, nowhere] {
        assert!(matches!(error, Error::Io(e) if e.kind() == std::io::ErrorKind::NotFound));
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_file_at_the_temporary_name_is_not_written_over() {
    let folder = std::env::temp_dir().join(format!("insta360-mp4-part-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let (input, output) = (folder.join("in.mp4"), folder.join("out.mp4"));
    std::fs::write(&input, mp4()).unwrap();
    // Files at the temporary names of the next calls of this process (pid and call counter). A link to
    // another file at the same name is the dangerous case: `create_new` refuses both.
    let parts: Vec<_> = (0..64)
        .map(|n| {
            let mut part = output.as_os_str().to_owned();
            part.push(format!(".{}-{n}.part", std::process::id()));
            std::fs::write(&part, b"keep").unwrap();
            std::path::PathBuf::from(part)
        })
        .collect();
    assert!(write_spherical_mp4_file(&input, &output).is_err());
    assert!(!output.exists());
    for part in &parts {
        assert_eq!(std::fs::read(part).unwrap(), b"keep");
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

/// A file with an audio track, then a video track with the timescale `scale` (an `mdhd` of `version`: 0 has 32-bit
/// times, 1 has 64-bit times) and the `stts` entries `steps` (sample count, duration).
fn timed_mp4(version: u8, scale: u32, steps: &[(u32, u32)]) -> Vec<u8> {
    let times = if version == 1 { 16 } else { 8 };
    let mut stts = (steps.len() as u32).to_be_bytes().to_vec();
    for (count, delta) in steps {
        stts.extend(count.to_be_bytes());
        stts.extend(delta.to_be_bytes());
    }
    let mdhd = make_box(
        b"mdhd",
        &[
            &[version, 0, 0, 0][..],
            &vec![0; times],
            &scale.to_be_bytes(),
            &vec![0; times / 2 + 4],
        ]
        .concat(),
    );
    let video = track_with(b"vide", b"hvc1", &full_box(b"stts", &stts));
    // The mdhd goes first in the mdia box, before the hdlr.
    let at = video.windows(4).position(|w| w == b"mdia").unwrap() - 4;
    let mut video = [&video[..at + 8], &mdhd[..], &video[at + 8..]].concat();
    for (at, grow) in [(at, mdhd.len()), (0, mdhd.len())] {
        let size = u32::from_be_bytes(video[at..at + 4].try_into().unwrap()) + grow as u32;
        video[at..at + 4].copy_from_slice(&size.to_be_bytes());
    }
    let moov = make_box(b"moov", &[track(b"soun", b"mp4a", &[0]), video].concat());
    [make_box(b"ftyp", b"isom"), moov].concat()
}

#[test]
fn gives_the_time_of_each_video_sample_with_a_longer_step_for_a_missing_frame() {
    let expected: Vec<f64> = [0, 1001, 2002, 3003, 5005, 6006]
        .iter()
        .map(|&t| f64::from(t) / 30000.0)
        .collect();
    // The cameras write version 0.
    for version in [0, 1] {
        let file = timed_mp4(version, 30000, &[(3, 1001), (1, 2002), (2, 1001)]);
        let times = video_sample_times(&mut Cursor::new(file), 0)
            .unwrap()
            .unwrap();
        assert_eq!(times, expected, "mdhd version {version}");
    }
    // Bytes after the `moov` box that are not a box (a raw trailer).
    let mut file = timed_mp4(0, 30000, &[(2, 1001)]);
    file.extend([0, 0, 0, 3, 1, 2, 3, 4, 5]);
    let times = video_sample_times(&mut Cursor::new(file), 0)
        .unwrap()
        .unwrap();
    assert_eq!(times.len(), 2);
    // One video track: no times for a second one.
    let file = timed_mp4(0, 30000, &[(2, 1001)]);
    assert_eq!(video_sample_times(&mut Cursor::new(file), 1).unwrap(), None);
    // No video track: no times.
    assert_eq!(
        video_sample_times(&mut Cursor::new(mp4()), 0).unwrap(),
        None
    );
}

#[test]
fn a_small_file_does_not_have_the_times_of_millions_of_samples() {
    let file = timed_mp4(0, 30000, &[(1_000_000, 1001)]);
    // `err`: a failure must not print the times.
    let error = video_sample_times(&mut Cursor::new(&file), 0).err();
    let error = error.expect("no error");
    assert!(
        error.to_string().contains("too many MP4 samples"),
        "{error}"
    );
    // The same table in a file with the bytes of these samples.
    let long = [file, make_box(b"free", &vec![0; 64_000_000])].concat();
    let times = video_sample_times(&mut Cursor::new(long), 0).unwrap();
    assert_eq!(times.unwrap().len(), 1_000_000);
}

#[test]
fn gives_the_key_frames_of_a_video_track() {
    let file = |samples: &[u32]| {
        let mut stss = (samples.len() as u32).to_be_bytes().to_vec();
        stss.extend(samples.iter().flat_map(|sample| sample.to_be_bytes()));
        let video = track_with(b"vide", b"hvc1", &full_box(b"stss", &stss));
        let moov = make_box(b"moov", &[track(b"soun", b"mp4a", &[0]), video].concat());
        [make_box(b"ftyp", b"isom"), moov].concat()
    };
    let keys = |file: Vec<u8>, track| video_key_samples(&mut Cursor::new(file), track);
    assert_eq!(
        keys(file(&[1, 61, 121]), 0).unwrap(),
        Some(vec![0, 60, 120])
    );
    // No second video track, or no table: nothing.
    assert_eq!(keys(file(&[1]), 1).unwrap(), None);
    assert_eq!(keys(timed_mp4(0, 30000, &[(2, 1001)]), 0).unwrap(), None);
    // Sample numbers start at 1 and increase. The table can also be too short for its count.
    let mut short = file(&[1, 61]);
    let count = short.windows(4).position(|w| w == b"stss").unwrap() + 8;
    short[count + 3] = 200;
    for wrong in [file(&[0]), file(&[61, 1]), short] {
        assert!(matches!(keys(wrong, 0), Err(Error::Unsupported(_))));
    }
}

#[test]
fn a_header_with_many_tracks_does_not_block_the_library() {
    let empty = make_box(b"trak", &[]).repeat(30_000);
    let mvhd = full_box(b"mvhd", &[0; 96]);
    let edits = make_box(b"edts", &[]);
    let tracks = make_box(b"trak", &edits).repeat(20_000);
    let file = small_copy(30000, &[(9, 1001)]);
    let video = file.windows(4).rposition(|w| w == b"trak").unwrap() - 4;
    let video = &file[video..];
    for tracks in [empty, tracks, video.repeat(4000)] {
        let moov = make_box(b"moov", &[mvhd.clone(), tracks].concat());
        let file = [make_box(b"ftyp", b"isom"), moov].concat();
        let start = std::time::Instant::now();
        let _ = lens_streams(&mut Cursor::new(&file), None);
        assert!(start.elapsed().as_secs() < 3, "{:?}", start.elapsed());
    }
}

/// `timed_mp4` with a picture of two lenses.
fn small_copy(scale: u32, steps: &[(u32, u32)]) -> Vec<u8> {
    let mut file = timed_mp4(0, scale, steps);
    let entry = file.windows(4).position(|w| w == b"hvc1").unwrap();
    file[entry + 28..entry + 32].copy_from_slice(&[4, 0, 2, 0]);
    file
}

#[test]
fn a_file_with_more_frames_than_its_size_allows_is_refused() {
    let lens = |frames| {
        let mut file = timed_mp4(0, 30000, &[(frames, 1001)]);
        let entry = file.windows(4).position(|w| w == b"hvc1").unwrap();
        file[entry + 28..entry + 32].copy_from_slice(&[2, 0, 2, 0]);
        Cursor::new(file)
    };
    let streams = |first, second| lens_streams(&mut lens(first), Some(&mut lens(second)));
    assert_eq!(streams(9, 8).unwrap().frame_count, 8);
    // Also when only one lens has them.
    for (first, second) in [(1_000_000, 9), (9, 1_000_000)] {
        let error = streams(first, second).unwrap_err().to_string();
        assert!(error.contains("too many MP4 samples"), "{error}");
    }
    // Entries of the time table without a frame need no memory, and have no effect on the frame rate.
    let empty: Vec<(u32, u32)> = (0..1000).map(|step| (0, step)).collect();
    let file = small_copy(30000, &[empty, vec![(9, 1001)]].concat());
    let streams = lens_streams(&mut Cursor::new(file), None).unwrap();
    assert_eq!((streams.frame_count, streams.rate), (9, [30000, 1001]));
}

#[test]
fn a_coarse_clock_gives_the_real_frame_rate() {
    // The times of the frames, in whole ticks of the clock.
    let steps = |clock: f64, rate: f64, frames: usize| -> Vec<(u32, u32)> {
        let time = |n: usize| (n as f64 * clock / rate).round() as u32;
        (0..frames).map(|n| (1, time(n + 1) - time(n))).collect()
    };
    let ntsc = 30000.0 / 1001.0;
    for (scale, steps, rate) in [
        (30000, vec![(300, 1001)], [30000, 1001]),
        (1000, steps(1000.0, 30.0, 60), [30, 1]),
        (1000, steps(1000.0, 30.0, 9), [30, 1]),
        (1000, steps(1000.0, ntsc, 300), [30000, 1001]),
        (600, steps(600.0, ntsc, 300), [30000, 1001]),
        (1000, steps(1000.0, 24.0, 200), [24, 1]),
        (1000, steps(1000.0, 240.0, 200), [240, 1]),
        // A copy through an MKV file: the times are whole ms, in a finer clock.
        (
            16000,
            (steps(1000.0, ntsc, 300).iter())
                .map(|&(n, step)| (n, step * 16))
                .collect(),
            [30000, 1001],
        ),
        // A missing frame, and a short last step.
        (
            1000,
            [
                steps(1000.0, 30.0, 60),
                vec![(1, 67)],
                steps(1000.0, 30.0, 59),
                vec![(1, 3)],
            ]
            .concat(),
            [30, 1],
        ),
        // Not a standard rate: the step between most of the frames.
        (1000, vec![(100, 71), (50, 72)], [1000, 71]),
        // The clock of a camera is exact.
        (30000, vec![(200, 1001), (1, 1002)], [30000, 1001]),
        (1000, vec![(100, 40)], [25, 1]),
    ] {
        let streams = lens_streams(&mut Cursor::new(small_copy(scale, &steps)), None).unwrap();
        assert_eq!(streams.rate, rate, "{scale} {:?}", &steps[..1]);
    }
}

//! The hidden command `seam-dump`, for the training of a seam model: it writes, for frames of a video, the data
//! that `--seam-model` gives a network, as NumPy files.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use insta360_stitch::{FrameOptions, OffsetState, RecordingOptions, Stabilization};

use crate::{
    check_lens_lengths, files_of, open_recording, program, seam_model_of, Result, VideoOptions,
};

#[derive(clap::Args)]
pub struct DumpOptions {
    /// Dump each N-th frame of the time range
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u32).range(1..))]
    every: u32,
    /// Dump at most this number of frames
    #[arg(long, default_value_t = 400, value_parser = clap::value_parser!(u32).range(1..))]
    limit: u32,
    /// Also write the belts (180 x 3240) of each K-th dumped frame. 0: no belts
    #[arg(long, default_value_t = 0)]
    belts_every: u32,
    /// Also write the flows of each dumped frame: from `--seam-model`, or the DIS flow without it
    #[arg(long)]
    flows: bool,
}

/// The size of a NumPy header: the data starts at a multiple of 64 bytes.
const HEADER: usize = 128;

/// The header of a .npy file (format version 1.0) for an array of the type `descr` and `shape`, in C order.
fn npy_header(descr: &str, shape: &[usize]) -> Vec<u8> {
    let shape: String = shape.iter().map(|n| format!("{n}, ")).collect();
    let dict = format!("{{'descr': '{descr}', 'fortran_order': False, 'shape': ({shape}), }}");
    let mut header = b"\x93NUMPY\x01\x00".to_vec();
    header.extend(((HEADER - 10) as u16).to_le_bytes());
    header.extend(dict.bytes());
    assert!(
        header.len() < HEADER,
        "the shape is too long for the header"
    );
    header.resize(HEADER - 1, b' ');
    header.push(b'\n');
    header
}

/// A .npy file whose first dimension is the number of items written: the header is written at the end.
struct Npy {
    file: BufWriter<File>,
    descr: &'static str,
    /// The shape of one item.
    item: Vec<usize>,
    count: usize,
}

impl Npy {
    fn create(path: PathBuf, descr: &'static str, item: &[usize]) -> Result<Self> {
        let mut file = BufWriter::new(File::create(path)?);
        file.write_all(&[0; HEADER])?;
        Ok(Npy {
            file,
            descr,
            item: item.to_vec(),
            count: 0,
        })
    }

    /// Writes one item: its parts in sequence.
    fn push(&mut self, parts: &[&[u8]]) -> Result<()> {
        for part in parts {
            self.file.write_all(part)?;
        }
        self.count += 1;
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        let mut shape = vec![self.count];
        shape.extend(&self.item);
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&npy_header(self.descr, &shape))?;
        Ok(self.file.flush()?)
    }
}

/// Writes an array that is complete.
fn write_npy(path: PathBuf, shape: &[usize], parts: &[&[u8]]) -> Result<()> {
    let mut file = BufWriter::new(File::create(path)?);
    file.write_all(&npy_header("|u1", shape))?;
    for part in parts {
        file.write_all(part)?;
    }
    Ok(file.flush()?)
}

pub fn seam_dump(
    input: &Path,
    out: &Path,
    dump: &DumpOptions,
    options: &VideoOptions,
) -> Result<()> {
    let mut name = out
        .file_name()
        .ok_or("the output folder has no name")?
        .to_os_string();
    name.push(".tmp");
    let work = out.with_file_name(name);
    for folder in [out, &work] {
        if folder.exists() {
            return Err(format!("{} exists", folder.display()).into());
        }
    }
    let frame_options = FrameOptions {
        seam_model: seam_model_of(options.seam_model.as_deref())?,
        seam_mix: options.seam_mix,
        ..Default::default()
    };
    let recording_options = RecordingOptions {
        stabilization: Some(Stabilization::Off),
        rolling_shutter: false,
        start: options.start,
        end: options.end,
        camera_trim: false,
        bullet_time_view: false,
        dive_case: Some(options.dive_case()),
    };
    let (parts, recording) = open_recording(
        &options.ffprobe,
        &[input.to_path_buf()],
        options.second_lens.as_deref(),
        &recording_options,
    )?;
    let probe = &parts[0].probe;
    check_lens_lengths(input, probe, 0.0, options.end)?;
    if probe.lens_height != probe.lens_size || probe.side_by_side {
        return Err(format!(
            "the dump needs square lens streams, one for each lens, not {}x{}{}",
            probe.lens_size,
            probe.lens_height,
            if probe.side_by_side {
                " side by side"
            } else {
                ""
            }
        )
        .into());
    }
    // The rule of the library for the lens guard (`LensModel::new`).
    let trailer = &recording.stitcher.trailer;
    let guard = trailer.mei_calibration.is_some()
        && trailer.offset_state != OffsetState::Common
        && !trailer.has_dive_case();
    let frames = (recording.stitcher).frame_stitcher(probe.lens_size, &frame_options)?;
    let masks = frames
        .seam_dump_masks()
        .ok_or("the lens model of this file has no seam strips")?;
    let (every, limit) = (dump.every as usize, dump.limit as usize);
    // The decoder stops after the last frame that the dump can use.
    let count =
        (recording.rotations.len()).min((limit - 1).saturating_mul(every).saturating_add(1));
    let decoder = options.decoder(probe.lens_size);
    let run = &recording.decoder_args(&files_of(&parts), 0..count, &decoder)?[0];

    std::fs::create_dir_all(&work)?;
    let result = (|| -> Result<()> {
        write_npy(
            work.join("masks.npy"),
            &[2, 544, 64],
            &[&masks.network[0], &masks.network[1]],
        )?;
        let belt_shape = [2, 1080, 60];
        write_npy(
            work.join("belt_masks.npy"),
            &belt_shape,
            &[&masks.belt[0], &masks.belt[1]],
        )?;
        let mut inputs = Npy::create(work.join("inputs.npy"), "|u1", &[2, 544, 64])?;
        let mut belts = match dump.belts_every {
            0 => None,
            _ => Some(Npy::create(work.join("belts.npy"), "|u1", &[2, 3240, 180])?),
        };
        let mut flows = match dump.flows {
            true => Some(Npy::create(work.join("flows.npy"), "<f4", &[4, 1080, 60])?),
            false => None,
        };
        let mut decoder = program(&options.ffmpeg)
            .args(&run.args)
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", options.ffmpeg))?;
        let mut decoded = decoder.stdout.take().expect("the pipe of the decoder");
        let mut frame = vec![0u8; frames.input_frame_bytes()];
        let (mut dumped, mut belt_frames, mut flow_seconds) = (Vec::new(), Vec::new(), 0.0);
        let mut decoded_frames = 0;
        let read = (|| -> Result<()> {
            for index in 0..count {
                match decoded.read_exact(&mut frame) {
                    Ok(()) => {}
                    // The file has fewer frames than its header tells.
                    Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
                    Err(error) => return Err(error.into()),
                }
                decoded_frames += 1;
                if !index.is_multiple_of(every) {
                    continue;
                }
                let data = frames
                    .seam_dump(&frame, dump.flows)?
                    .ok_or("the lens model of this file has no seam strips")?;
                inputs.push(&[&data.inputs[0], &data.inputs[1]])?;
                if let Some(belts) = belts
                    .as_mut()
                    .filter(|_| dumped.len() % dump.belts_every as usize == 0)
                {
                    belts.push(&[&data.belts[0], &data.belts[1]])?;
                    belt_frames.push(recording.first + index);
                }
                if let (Some(flows), Some(planes)) = (flows.as_mut(), &data.flows) {
                    let bytes = |plane: &Vec<f32>| -> Vec<u8> {
                        plane.iter().flat_map(|v| v.to_le_bytes()).collect()
                    };
                    let planes = planes.each_ref().map(bytes);
                    flows.push(&planes.each_ref().map(|p| &p[..]))?;
                    flow_seconds += data.flow_seconds.unwrap_or(0.0);
                }
                dumped.push(recording.first + index);
            }
            Ok(())
        })();
        // The decoder can have frames left when the dump stops on an error.
        drop(decoded);
        if read.is_err() {
            decoder.kill().ok();
        }
        let status = decoder.wait()?;
        read?;
        if !status.success() {
            // As `video`: a decoder that the system stopped for lack of memory (signal 9) gives only a part
            // of the clip.
            return Err(format!("the ffmpeg decoder exited with {status}").into());
        }
        if dumped.is_empty() {
            return Err(format!("{} gave no frame ({status})", options.ffmpeg).into());
        }
        if decoded_frames < count {
            eprintln!(
                "insta360-stitch: the decoder gave {decoded_frames} of {} frames",
                count
            );
        }
        inputs.finish()?;
        if let Some(belts) = belts {
            belts.finish()?;
        }
        if let Some(flows) = flows {
            flows.finish()?;
        }
        let flow_source = match (dump.flows, &options.seam_model) {
            (false, _) => None,
            (true, Some(_)) => Some("model"),
            (true, None) => Some("dis"),
        };
        let meta = serde_json::json!({
            "clip": input.file_name().map(|n| n.to_string_lossy()),
            "lens_size": probe.lens_size,
            "fps": probe.fps,
            "frames": dumped,
            "belt_frames": belt_frames,
            "guard": guard,
            "flow_source": flow_source,
            "flow_ms": dump.flows.then_some(1000.0 * flow_seconds / dumped.len() as f64),
        });
        std::fs::write(work.join("meta.json"), serde_json::to_vec_pretty(&meta)?)?;
        Ok(std::fs::rename(&work, out)?)
    })();
    if result.is_err() {
        std::fs::remove_dir_all(&work).ok();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_npy_header_has_128_bytes_and_the_shape() {
        let header = npy_header("<f4", &[3, 4, 1080, 60]);
        assert_eq!(header.len(), 128);
        assert_eq!(&header[..10], b"\x93NUMPY\x01\x00\x76\x00");
        let text = String::from_utf8_lossy(&header[10..]);
        assert!(text.starts_with(
            "{'descr': '<f4', 'fortran_order': False, 'shape': (3, 4, 1080, 60, ), }"
        ));
        assert!(text.ends_with(" \n"));
    }
}

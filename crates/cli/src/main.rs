use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvError, SendError, Sender, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;

use clap::{Parser, Subcommand, ValueEnum};
use image::{ImageFormat, ImageReader};
use insta360_stitch::math::{apply, cross, dot, mul, norm, normalize, transpose, Mat3, IDENTITY};
#[cfg(feature = "gpu")]
use insta360_stitch::GpuStitcher;
use insta360_stitch::{
    band_offset, check_different_files, check_photo_layout, frame_times_us, gps_track,
    merge_bracket_owned, preview_rgb, read_imu_of_parts, read_preview, read_trailer,
    stitch_photo_band_with, uses_recorded_frame_times, video_sample_times,
    write_spherical_mp4_file, Defringer, DenoiseSettings, Denoiser, FrameFlow, FrameFusion,
    FrameRotation, GpuMode, Image, Imu, LensModel, PhotoSeam, Stabilization, Stitcher, Trailer,
    MAX_VIDEO_WIDTH,
};
use jpeg_encoder::{ColorType, Encoder, EncodingError};
use rayon::prelude::*;
use zune_jpeg::zune_core::{bytestream::ZCursor, options::DecoderOptions};

/// In place of `eprintln!` of std, which stops the program when nobody reads the messages (`2>&1 | head -1`).
macro_rules! eprintln {
    ($($message:tt)*) => {{
        use std::io::Write as _;
        writeln!(std::io::stderr(), $($message)*).ok();
    }};
}

mod bullet_time_cut;
use bullet_time_cut::bullet_time_cut;
#[cfg(feature = "seam-dump")]
mod seam_dump;
mod wind_filter;
use wind_filter::{CHANNELS, SAMPLE_RATE};

/// The seam model of `video --seam-model`: a network makes the seam flow, the network of the library or one from an
/// ONNX file of the user.
mod seam_model {
    pub use insta360_stitch::SeamModel;

    /// The value of `--seam-model` for the network of the library.
    pub const BUILTIN: &str = "builtin";

    pub fn open(path: &std::path::Path) -> crate::Result<SeamModel> {
        if path == std::path::Path::new(BUILTIN) {
            return Ok(SeamModel::builtin());
        }
        SeamModel::open(path)
            .map_err(|e| format!("cannot use the seam model {}: {e}", path.display()).into())
    }

    pub fn add(
        frames: insta360_stitch::FrameStitcher,
        model: SeamModel,
        mix: bool,
    ) -> crate::Result<insta360_stitch::FrameStitcher> {
        let frames = frames.with_seam_model(model)?;
        Ok(if mix { frames.with_seam_mix()? } else { frames })
    }
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Stitches Insta360 dual-fisheye photos (.insp) and videos (.insv) into equirectangular panoramas.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// The number of threads for the stitch. The default is one thread for each CPU core. Use fewer threads to keep
    /// CPU time for other services on the same computer. The seam flow and the colour fusion of a video use 1 or 2 of
    /// these threads (with 1 thread, the video uses 2). The JPEG encode of a photo uses the same threads. At most 1024
    #[arg(long, global = true, value_parser = clap::value_parser!(u16).range(1..=1024))]
    threads: Option<u16>,
    /// The use of the GPU for the photo stitch, the video stitch and the denoise, as "Image Processing Acceleration" in
    /// Insta360 Studio. `auto` uses the GPU when there is one, and the processor when the GPU cannot do the work. `off`
    /// always uses the processor
    #[arg(long, global = true, value_enum, default_value_t = GpuArg::Auto)]
    gpu: GpuArg,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
// The video command has many options. The command is parsed one time, thus a large variant costs nothing.
#[allow(clippy::large_enum_variant)]
enum Commands {
    /// Writes the GPS track of a .insv or .insp file as a GPX file, one point for each second
    Gpx {
        input: PathBuf,
        output: PathBuf,
        /// Write the positions of the camera. By default, the positions are smoothed as in Insta360 Studio
        #[arg(long)]
        raw: bool,
    },
    /// Shows the data in the trailer of a file, as JSON
    Info { file: PathBuf },
    /// Stitches a .insp photo into an equirectangular JPEG
    Photo {
        input: PathBuf,
        output: PathBuf,
        #[arg(long, default_value_t = 95, value_parser = clap::value_parser!(u8).range(1..=100))]
        quality: u8,
        /// Take the level of the horizon (which way is down) from the IMU data of this other photo, and not from
        /// the IMU data of the input. For the photos of an HDR bracket, use the first photo for all of them (as
        /// Insta360 Studio did in our test): then the exposures line up
        #[arg(long, value_name = "PHOTO")]
        level_from: Option<PathBuf>,
        /// One more photo of the same HDR bracket (repeat it for each photo). The input and these photos are merged
        /// into one photo before the stitch, as the "Merged Photo" export of Insta360 Studio. A bracket of 2 photos
        /// is not supported
        #[arg(long = "bracket", value_name = "PHOTO")]
        bracket: Vec<PathBuf>,
    },
    /// Writes the small preview that the camera stitched, as a JPEG
    Preview { input: PathBuf, output: PathBuf },
    /// Stitches a .insv video into an equirectangular MP4 with 360 video metadata. This command needs ffmpeg and ffprobe
    Video {
        /// The recording. The camera splits a long recording into more files (`..._001.insv`, `..._002.insv`): give all
        /// of them, in this order, to get one video
        #[arg(required = true)]
        input: Vec<PathBuf>,
        output: PathBuf,
        #[command(flatten)]
        options: VideoOptions,
    },
    /// For the training of a seam model: writes the data that `--seam-model` gives a network, for frames of a
    /// video, into a new folder. Of the video options, it uses the time range, the seam model and mix, the decoder and the
    /// ffmpeg programs
    #[cfg(feature = "seam-dump")]
    #[command(hide = true)]
    SeamDump {
        input: PathBuf,
        output: PathBuf,
        #[command(flatten)]
        dump: seam_dump::DumpOptions,
        #[command(flatten)]
        options: VideoOptions,
    },
}

#[derive(clap::Args)]
struct VideoOptions {
    /// The file with the second lens. The Insta360 X3, ONE X2 and ONE X write each lens into its own file: give the
    /// file with `_00_` in its name as the input. The program finds the file with `_10_` in the same folder by its name.
    /// This option is for a file with another name or in another folder
    #[arg(long, value_name = "FILE")]
    second_lens: Option<PathBuf>,
    /// The output width in pixels, a multiple of 4 from 16 to 16384. The default is two times the width of one
    /// lens stream. A width below 128 needs `--no-denoise`
    #[arg(long, value_parser = parse_width)]
    width: Option<usize>,
    /// lock: level horizon and fixed view direction (as Insta360 Studio, Direction Lock off). follow: level horizon,
    /// the view follows the smoothed heading of the camera (as Insta360 Studio, Direction Lock on). off: the
    /// orientation of the first frame for all frames. The default is lock, and follow for a TimeShift recording (as
    /// Insta360 Studio)
    #[arg(long, value_enum)]
    stabilization: Option<StabilizationArg>,
    /// For a Bullet Time clip: export it as Insta360 Studio does. A flat 16:9 view that looks along the stick (the view
    /// turns with the camera), and each frame at 29.97 fps (slow motion), without audio. `--width` sets the width of
    /// the flat video. The view has no seam flow: the stick is on the seam, and the flow pulls it into the image. Not
    /// with `--stabilization`
    #[arg(long, conflicts_with = "stabilization")]
    bullet_time_view: bool,
    /// Encode as the Insta360 Studio export does: HEVC at the bitrate of the .insv file, a key frame each second,
    /// and no B-frames. libx265 by default, `--studio-encode=hevc_nvenc` for the NVIDIA encoder of Studio.
    /// `--preset` sets the speed of libx265. Not with `--encoder` or `--crf`
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "libx265", conflicts_with_all = ["encoder", "crf"])]
    studio_encode: Option<StudioEncoder>,
    /// The ffmpeg video encoder, for example libx264, libx265, hevc_nvenc, hevc_vaapi or hevc_qsv. A hardware
    /// encoder is much faster at 8K, for example hevc_nvenc on an NVIDIA GPU (approximately 2 times faster).
    /// Give it the quality options of docs/hardware-encoding.md, else ffmpeg uses its low default bitrate.
    /// The default is libx264, and libx265 with `--ten-bit`
    #[arg(long)]
    encoder: Option<String>,
    /// Make a video with 10 bits for each sample, for example from the 10-bit recordings of the Insta360 X6. A smooth
    /// area such as the sky keeps its fine levels, which helps when you change the colours later. The stitch is slower
    /// and uses more memory. The video is H.265 (Main 10): many players cannot play H.264 with 10 bits. A hardware
    /// encoder must support 10 bits, else ffmpeg can change the video back to 8 bits. By default, the video has 8 bits,
    /// as the Insta360 Studio export
    #[arg(long)]
    ten_bit: bool,
    /// The quality for libx264 and libx265 (lower is better)
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u8).range(0..=51))]
    crf: u8,
    /// The speed preset for libx264 and libx265
    #[arg(long, default_value = "medium")]
    preset: String,
    /// One more ffmpeg output option for the encoder. Repeat it for each word, for example
    /// --encoder-arg=-b:v --encoder-arg=80M
    #[arg(long = "encoder-arg", allow_hyphen_values = true)]
    encoder_args: Vec<String>,
    /// The ffmpeg hardware decoder (-hwaccel), for example auto, vaapi, qsv, cuda or d3d11va. Use auto for a faster
    /// video: ffmpeg uses the CPU decoder when it finds no hardware decoder. `--decoder-arg` options (for example
    /// -hwaccel_device) apply to the decoder that ffmpeg selects
    #[arg(long)]
    hwaccel: Option<String>,
    /// The threads of the ffmpeg decoder for each lens stream. More threads use much more memory: at 8K,
    /// approximately 0.6 GB with 2 threads and 2 GB or more with the ffmpeg default
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u16).range(1..))]
    decoder_threads: u16,
    /// One more ffmpeg input option for the decoder. Repeat it for each word, for example
    /// --decoder-arg=-hwaccel_device --decoder-arg=/dev/dri/renderD129
    #[arg(long = "decoder-arg", allow_hyphen_values = true)]
    decoder_args: Vec<String>,
    /// Do not correct the rolling shutter. By default, each sensor row gets the rotation at its own time, as in
    /// Insta360 Studio
    #[arg(long)]
    no_rolling_shutter: bool,
    /// Do not align the two lenses at the seam with the seam flow. By default, each frame gets the DIS flow of the
    /// Insta360 photo export, as the mean of the frames t - 2 to t + 2 (Insta360 Studio uses a neural flow for
    /// videos, see `--seam-model`). Without it, the stitch is faster and uses less memory
    #[arg(long)]
    no_seam_flow: bool,
    /// Make the seam flow with a neural network, in place of the DIS flow. `builtin` is the network of this program
    /// (0.8 MB, see docs/seam-model.md). A path is an ONNX file of your own: it must have the inputs and outputs of
    /// docs/seam-model.md, which are those of the network that Insta360 Studio uses for the seam flow of a video. (For
    /// a file with the name builtin, give ./builtin.) Not with `--no-seam-flow` or `--bullet-time-view`
    #[arg(long, value_name = "FILE|builtin", conflicts_with_all = ["no_seam_flow", "bullet_time_view"])]
    seam_model: Option<PathBuf>,
    /// Mix the flow of `--seam-model` with the DIS flow. Where DIS moves more than 5 strip pixels across the seam (an
    /// object nearer than approximately 0.75 m), the flow is the DIS flow. Where DIS moves less than 3 strip pixels
    /// (farther than approximately 1.2 m), the flow is the network flow. Between the two, the flow is a mix. Each
    /// frame then also calculates the DIS flow, at the same time as the network. Only with `--seam-model`
    #[arg(long, requires = "seam_model")]
    seam_mix: bool,
    /// Do not match the colours of the two lenses at the seam. By default, each frame gets the colour fusion of the
    /// Insta360 export ("Chromatic Calibration"), calculated from that frame. Without it, the stitch is faster
    #[arg(long)]
    no_color_fusion: bool,
    /// The time of the first frame to stitch, in seconds. A frame is in the range when its time (frame number
    /// divided by the frame rate) is from `--start` to `--end`, with 1 ms of tolerance, as the Studio export of a
    /// time range. The default is the start of the video
    #[arg(long, value_parser = parse_seconds)]
    start: Option<f64>,
    /// The time of the last frame to stitch, in seconds (see `--start`). The default is the end of the video. The
    /// audio gets the same range
    #[arg(long, value_parser = parse_seconds)]
    end: Option<f64>,
    /// Do not cut the start and the end that the camera tells to cut. Some recordings give a time (for example 3 s)
    /// to remove at each end, and Insta360 Studio removes it by default. Thus, by default, the stitch does not
    /// include these frames at an end that has no `--start` or `--end`. For a Bullet Time clip, Studio cuts to the part
    /// in which the camera turns, and this option also keeps all frames of it
    #[arg(long)]
    no_camera_trim: bool,
    /// Do not filter the noise of the stitched video. By default, the CLI filters it with the block denoise, as the
    /// Insta360 Studio export does: each frame is averaged with the 3 frames before and after it, along the motion. The
    /// filter runs on the GPU when there is one, else on the processor, where it is slow at 8K. It needs approximately
    /// 7 frames of memory. As Studio, it does not filter a video that the camera chip already filtered in time
    /// (`mctf_process_type` 2)
    #[arg(long)]
    no_denoise: bool,
    /// The default. Older command lines can still give it
    #[arg(long, hide = true, conflicts_with = "no_denoise")]
    denoise: bool,
    /// The strength of the denoise, as a factor of the default (1.0). A larger factor filters more noise and changes
    /// the pixels more. Insta360 Studio filters a video with a high ISO more strongly: if you set the ISO by hand,
    /// the default grows with it (see docs/cli.md). From more than 0 up to 16. Not with `--no-denoise`
    #[arg(long, conflicts_with = "no_denoise", value_parser = parse_strength)]
    denoise_strength: Option<f32>,
    /// Remove the purple and blue fringes at bright edges (lamps, the sky between branches) with a small network of this
    /// project. As Studio, the CLI does this only for a video in which the camera asks for it (X5, X4 Air), and only
    /// while the picture has fringes. It runs on the processor (see docs/cli.md)
    #[arg(long)]
    defringe: bool,
    /// Filter the wind noise of the audio with the public DeepFilterNet3 model, and encode the audio as AAC 256
    /// kbit/s, 48 kHz. The filter is not the same as the filter of Studio (it has different model weights). Not with `--bullet-time-view` (that view has no audio)
    #[arg(long, conflicts_with = "bullet_time_view")]
    wind_filter: bool,
    /// The ffmpeg program: a name on the PATH or a path
    #[arg(long, default_value = "ffmpeg")]
    ffmpeg: String,
    /// The ffprobe program: a name on the PATH or a path
    #[arg(long, default_value = "ffprobe")]
    ffprobe: String,
}

/// The encoder of `--studio-encode`.
#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
enum StudioEncoder {
    #[value(name = "libx265")]
    Libx265,
    #[value(name = "hevc_nvenc")]
    HevcNvenc,
}

#[derive(Clone, Copy, ValueEnum)]
enum GpuArg {
    Auto,
    Off,
}

impl From<GpuArg> for GpuMode {
    fn from(value: GpuArg) -> Self {
        match value {
            GpuArg::Auto => GpuMode::Auto,
            GpuArg::Off => GpuMode::Off,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum StabilizationArg {
    Lock,
    Follow,
    Off,
}

impl From<StabilizationArg> for Stabilization {
    fn from(value: StabilizationArg) -> Self {
        match value {
            StabilizationArg::Lock => Stabilization::Lock,
            StabilizationArg::Follow => Stabilization::Follow,
            StabilizationArg::Off => Stabilization::Off,
        }
    }
}

/// The threads of the stitch (`None`: one for each core) and of the work that runs beside it for a video: the seam
/// flow and the colour fusion. With `--threads`, that work gets its threads from that number: half, 1 or 2.
fn split_threads(threads: Option<u16>, side_work: bool) -> (Option<usize>, usize) {
    match (threads.map(usize::from), side_work) {
        (Some(n), true) => {
            let flow = (n / 2).clamp(1, 2);
            (Some((n - flow).max(1)), flow)
        }
        (threads, _) => (threads, 2),
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let side_work = matches!(
        &cli.command,
        Commands::Video { options, .. } if !options.no_seam_flow || !options.no_color_fusion
    );
    let (threads, flow_threads) = split_threads(cli.threads, side_work);
    if let Some(threads) = threads {
        // The first use of the global pool is after this. Thus, this call cannot fail.
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build_global()
            .expect("the thread pool is not in use yet");
    }
    let gpu = GpuMode::from(cli.gpu);
    let result = match cli.command {
        Commands::Gpx { input, output, raw } => gpx(&input, &output, !raw),
        Commands::Info { file } => info(&file),
        Commands::Photo {
            input,
            output,
            quality,
            level_from,
            bracket,
        } => photo(
            &input,
            &output,
            quality,
            level_from.as_deref(),
            &bracket,
            gpu,
        ),
        Commands::Preview { input, output } => preview(&input, &output),
        Commands::Video {
            input,
            output,
            options,
        } => video(&input, &output, &options, flow_threads, gpu),
        #[cfg(feature = "seam-dump")]
        Commands::SeamDump {
            input,
            output,
            dump,
            options,
        } => seam_dump::seam_dump(&input, &output, &dump, &options),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("insta360-stitch: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Opens a file. The error of the system does not have the path.
fn open(path: &Path) -> Result<File> {
    File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()).into())
}

fn trailer_of(path: &Path) -> Result<Trailer> {
    read_trailer(&mut BufReader::new(open(path)?))
        .map_err(|e| format!("cannot read {}: {e}", path.display()).into())
}

/// Refuses a file that the library cannot stitch. The commands call this before they look at the pictures: another
/// camera can have other pictures, and an error about them does not tell the cause.
fn check_supported(path: &Path, stitcher: &Stitcher) -> Result<()> {
    match stitcher.unsupported_reason() {
        Some(why) => Err(format!("cannot stitch {}: {why}", path.display()).into()),
        None => Ok(()),
    }
}

fn gpx(input: &Path, output: &Path, smooth: bool) -> Result<()> {
    check_output(input, output)?;
    let trailer = trailer_of(input)?;
    let fixes = trailer.gps.ok_or("the file has no GPS data")?;
    let track = gps_track(&fixes, trailer.gps_start_ms, smooth);
    // As Studio, which writes no GPX file then.
    if track.is_empty() {
        return Err("the file has no GPS position after the start of the recording".into());
    }
    let gpx = insta360_stitch::gpx(&track)?;
    write_atomically(output, |out| Ok(out.write_all(gpx.as_bytes())?))
}

fn info(path: &Path) -> Result<()> {
    let stitcher = Stitcher::new(trailer_of(path)?);
    let trailer = &stitcher.trailer;
    let [width, height] = trailer.calibration_frame();
    let json = serde_json::json!({
        "stitchable": stitcher.unsupported_reason().is_none(),
        "reason": stitcher.unsupported_reason(),
        "camera": trailer.camera,
        "lensType": trailer.lens_type(),
        "offsetState": u64::from(trailer.offset_state),
        "subMediaType": trailer.sub_media_type.map(u64::from),
        "iso": trailer.iso,
        "calibration": { "width": width, "height": height },
        "localTime": trailer.local_time,
        "firstFrameUs": trailer.first_frame_us,
        "imuSamples": trailer.imu.as_ref().map_or(0, |imu| imu.len()),
        "flickerSpansMs": trailer.flicker_spans_ms(),
        "highlightsMs": trailer.highlights_ms(),
        "preview": trailer.preview_size().map(|(width, height)| serde_json::json!({ "width": width, "height": height })),
    });
    writeln!(
        std::io::stdout(),
        "{}",
        serde_json::to_string_pretty(&json)?
    )
    .map_err(|e| format!("cannot write the JSON: {e}").into())
}

/// The number of output rows that the CLI stitches at one time on the processor.
const BAND_ROWS: usize = 64;
/// The number of output rows of a band on the GPU. Each band waits for the GPU: on a Mali GPU (Pixel 7), bands of 64
/// rows made the stitch of a 72 MP photo 1.3 s slower.
#[cfg(feature = "gpu")]
const GPU_BAND_ROWS: usize = 256;

/// The RGB rows that the JPEG encoder reads. The encoder reads the rows in sequence.
/// For a photo, a second thread stitches one band of rows at a time while the encoder writes the band before it.
/// Thus, the CLI does not keep the full output in memory.
enum Rows<'a> {
    Plain {
        rgb: &'a [u8],
        width: usize,
        height: usize,
    },
    Stitched {
        width: usize,
        height: usize,
        /// The rows of the stitched bands in sequence, or the stitch error.
        bands: Receiver<insta360_stitch::Result<Vec<u8>>>,
        /// Gives the used band buffers back to the stitch thread.
        used: Sender<Vec<u8>>,
    },
}

impl<'a> Rows<'a> {
    fn size(&self) -> (usize, usize) {
        match self {
            Rows::Plain { width, height, .. } | Rows::Stitched { width, height, .. } => {
                (*width, *height)
            }
        }
    }

    /// Starts a thread in `scope` that stitches the RGB photo `source` on the processor in bands of BAND_ROWS
    /// rows, and gives the rows of these bands. The thread stops after the last band, after an error, or when the
    /// rows are dropped.
    fn stitched<'scope>(
        scope: &'scope std::thread::Scope<'scope, 'a>,
        source: Image<'a>,
        model: &'a LensModel,
        seam: &'a PhotoSeam,
    ) -> Self {
        Rows::bands(
            scope,
            source.width,
            source.height,
            BAND_ROWS,
            move |first, band| stitch_photo_band_with(&source, model, seam, first, band),
        )
    }

    /// As [`Rows::stitched`], with `stitch(first_row, band)` for each band of `band_rows` rows of a `width` x `height`
    /// RGB photo.
    fn bands<'scope>(
        scope: &'scope std::thread::Scope<'scope, 'a>,
        width: usize,
        height: usize,
        band_rows: usize,
        mut stitch: impl FnMut(usize, &mut [u8]) -> insta360_stitch::Result<()> + Send + 'scope,
    ) -> Self {
        // One band in the channel, one band in the encoder and one band in the stitch: the stitch and the encode
        // run at the same time.
        let (send, bands) = sync_channel(1);
        let (used, free) = channel::<Vec<u8>>();
        scope.spawn(move || {
            let row_len = width * 3;
            for first in (0..height).step_by(band_rows) {
                let mut band = free.try_recv().unwrap_or_default();
                band.resize(band_rows.min(height - first) * row_len, 0);
                let result = stitch(first, &mut band);
                let failed = result.is_err();
                if send.send(result.map(|()| band)).is_err() || failed {
                    return;
                }
            }
        });
        Rows::Stitched {
            width,
            height,
            bands,
            used,
        }
    }

    /// Gives the rows to `write`, one band after the other. It stops at the first error.
    fn for_each_band(self, mut write: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        match self {
            Rows::Plain { rgb, .. } => write(rgb),
            Rows::Stitched { bands, used, .. } => {
                for band in bands {
                    let band = band?;
                    write(&band)?;
                    used.send(band).ok();
                }
                Ok(())
            }
        }
    }
}

/// Writes a JPEG with an XMP GPano packet. Other viewers then open it as a 360 panorama.
/// `exif` is the EXIF segment of the source photo (capture time, GPS), without its marker and length.
/// The JPEG goes to a temporary file first. Thus, a stop during the encode does not leave a part of a JPEG at
/// `output`.
fn write_panorama_jpeg(
    output: &Path,
    rows: Rows,
    quality: u8,
    exif: Option<Vec<u8>>,
) -> Result<()> {
    let (width, height) = rows.size();
    if width == 0 || height == 0 {
        return Err("the image has no pixels".into());
    }
    if width > usize::from(u16::MAX) || height > usize::from(u16::MAX) {
        return Err(format!(
            "a JPEG cannot be larger than 65535 pixels, the image is {width}x{height}"
        )
        .into());
    }
    write_atomically(output, |out| encode_panorama(out, rows, quality, exif))
}

/// Encodes the JPEG of `write_panorama_jpeg` to `out`. Each row of blocks (8 or 16 pixel rows) is a stripe that starts
/// again after a restart marker, thus all threads encode stripes at the same time. The picture is the same as from one
/// encode of the full image.
fn encode_panorama(
    mut out: impl Write,
    rows: Rows,
    quality: u8,
    exif: Option<Vec<u8>>,
) -> Result<()> {
    let (width, height) = rows.size();
    let xmp = format!(
        concat!(
            "http://ns.adobe.com/xap/1.0/\0",
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">"#,
            r#"<rdf:Description rdf:about="" xmlns:GPano="http://ns.google.com/photos/1.0/panorama/" "#,
            r#"GPano:ProjectionType="equirectangular" GPano:UsePanoramaViewer="True" "#,
            r#"GPano:FullPanoWidthPixels="{w}" GPano:FullPanoHeightPixels="{h}" "#,
            r#"GPano:CroppedAreaImageWidthPixels="{w}" GPano:CroppedAreaImageHeightPixels="{h}" "#,
            r#"GPano:CroppedAreaLeftPixels="0" GPano:CroppedAreaTopPixels="0" "#,
            // The initial view of the Insta360 Studio export.
            r#"GPano:InitialViewVerticalFOVDegrees="95" GPano:InitialHorizontalFOVDegrees="100" "#,
            r#"GPano:StitchingSoftware="insta360-stitch"/></rdf:RDF></x:xmpmeta>"#
        ),
        w = width,
        h = height
    );
    let stripe_rows = 8 * block_size(quality);
    let encode = |rgb: &[u8], segments: Vec<Vec<u8>>| {
        let mut jpeg = Vec::new();
        let mut encoder = Encoder::new(&mut jpeg, quality);
        for segment in segments {
            encoder.add_app_segment(1, segment)?;
        }
        // One restart interval is one stripe.
        encoder.set_restart_interval(width.div_ceil(stripe_rows) as u16);
        let rows = rgb.len() / (width * 3);
        encoder.encode(rgb, width as u16, rows as u16, ColorType::Rgb)?;
        Ok::<_, EncodingError>(jpeg)
    };
    // The header comes from a small image. It has all that is before the data of the first stripe.
    let segments = exif.into_iter().chain([xmp.into_bytes()]).collect();
    let mut header = encode(&vec![0; width * 3], segments)?;
    let (frame, data) = frame_and_data(&header);
    header[frame + 5..][..2].copy_from_slice(&(height as u16).to_be_bytes());
    out.write_all(&header[..data])?;
    let mut stripes = 0;
    rows.for_each_band(|band| {
        let encoded = band
            .par_chunks(stripe_rows * width * 3)
            .map(|rgb| encode(rgb, Vec::new()))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for jpeg in encoded {
            if stripes > 0 {
                out.write_all(&[0xff, 0xd0 + ((stripes - 1) % 8) as u8])?;
            }
            // Without the end-of-image marker.
            out.write_all(&jpeg[frame_and_data(&jpeg).1..jpeg.len() - 2])?;
            stripes += 1;
        }
        Ok(())
    })?;
    if stripes != height.div_ceil(stripe_rows) {
        return Err("the stitch stopped before the end".into());
    }
    Ok(out.write_all(&[0xff, 0xd9])?)
}

/// The number of 8-pixel blocks on each side of a block group: jpeg-encoder halves the colours below quality 90.
fn block_size(quality: u8) -> usize {
    if quality < 90 {
        2
    } else {
        1
    }
}

/// The position of the frame segment (SOF0, with the image size) and of the image data in a JPEG of jpeg-encoder.
fn frame_and_data(jpeg: &[u8]) -> (usize, usize) {
    let (mut at, mut frame) = (2, 0);
    loop {
        let end = at + 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
        match jpeg[at + 1] {
            0xc0 => frame = at,
            0xda => return (frame, end),
            _ => {}
        }
        at = end;
    }
}

/// The file of a symbolic link, else `path`. A rename to a link replaces the link and not its file.
fn link_target(path: &Path) -> Result<PathBuf> {
    match path.is_symlink() {
        true => path.canonicalize().map_err(|e| {
            format!("cannot find the file of the link {}: {e}", path.display()).into()
        }),
        false => Ok(path.into()),
    }
}

/// `true` for a device or a pipe, and for a file that the shell has open (/dev/stdout, /dev/fd/3): a rename cannot
/// replace them.
fn is_stream(path: &Path) -> bool {
    let open_file = ["/dev", "/dev/fd", "/proc/self/fd"]
        .iter()
        .any(|folder| path.parent() == Some(Path::new(folder)));
    // Windows gives a device (NUL, CON) the path \\.\NUL, in each folder.
    let device = cfg!(windows)
        && std::path::absolute(path)
            .is_ok_and(|path| path.as_os_str().as_encoded_bytes().starts_with(br"\\.\"));
    device || path.exists() && (!path.is_file() || (cfg!(unix) && open_file))
}

/// Writes `output` with `write` through a temporary file next to it, then renames it. Thus, a stop or an error does
/// not leave a part of a file at `output`, and an older file stays until the new file is complete.
fn write_atomically(
    output: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> Result<()>,
) -> Result<()> {
    // An error of the system (a file that is in use, a full disk) does not have the path.
    write_and_rename(output, write).map_err(|error| match error.is::<std::io::Error>() {
        true => format!("cannot write {}: {error}", output.display()).into(),
        false => error,
    })
}

fn write_and_rename(
    output: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> Result<()>,
) -> Result<()> {
    // A pipe or a device has no directory for a temporary file: write to it directly. Append: `>> file` keeps its data.
    if is_stream(output) {
        let mut out = BufWriter::new(std::fs::OpenOptions::new().append(true).open(output)?);
        write(&mut out)?;
        return Ok(out.flush()?);
    }
    let output = &link_target(output)?;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut part = output.as_os_str().to_owned();
    part.push(format!(
        ".{}-{}.part",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    // `create_new`: a file or a link that is already at the temporary name is not written over or followed.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)?;
    let result = (|| -> Result<()> {
        let mut out = BufWriter::new(file);
        write(&mut out)?;
        out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        Ok(std::fs::rename(&part, output)?)
    })();
    if result.is_err() {
        std::fs::remove_file(&part).ok();
    }
    result
}

/// The EXIF segment of a JPEG file (the APP1 segment that starts with "Exif\0\0"), without its marker and
/// length. `None` if the file has no EXIF segment before the image data.
fn exif_segment(jpeg: impl Read) -> Option<Vec<u8>> {
    let mut jpeg = BufReader::new(jpeg);
    let mut two = [0u8; 2];
    jpeg.read_exact(&mut two).ok()?;
    if two != [0xff, 0xd8] {
        return None;
    }
    loop {
        let mut marker = [0u8; 2];
        jpeg.read_exact(&mut marker).ok()?;
        // SOS (start of the image data) or not a marker: no more segments.
        if marker[0] != 0xff || marker[1] == 0xda {
            return None;
        }
        jpeg.read_exact(&mut two).ok()?;
        let len = usize::from(u16::from_be_bytes(two)).checked_sub(2)?;
        let mut data = vec![0u8; len];
        jpeg.read_exact(&mut data).ok()?;
        if marker[1] == 0xe1 && data.starts_with(b"Exif\0\0") {
            return Some(data);
        }
    }
}

/// Decodes the JPEG of a .insp file (a usual JPEG with the trailer at the end). The decoder of `image` fills the part
/// of a damaged photo that it cannot read with grey, and gives no error. Thus a strict decode comes first. When only
/// the strict decode fails, the photo is damaged: `damaged` gets a message with its path and the reason. The strict decode finds
/// data that is not there and most wrong data, but not a part that is all zeros.
fn decode_photo(path: &Path, damaged: &mut Vec<String>) -> Result<image::RgbImage> {
    let mut bytes = Vec::new();
    open(path)?.read_to_end(&mut bytes)?;
    let options = DecoderOptions::default()
        .set_strict_mode(true)
        .set_max_width(usize::MAX)
        .set_max_height(usize::MAX);
    let mut strict = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(&bytes[..]), options);
    let strict = strict.decode().map(|pixels| {
        let (width, height) = strict.dimensions()?;
        image::RgbImage::from_raw(width as u32, height as u32, pixels)
    });
    let decoded = match strict {
        Ok(Some(decoded)) => decoded,
        strict => {
            let decoded = ImageReader::with_format(std::io::Cursor::new(&bytes), ImageFormat::Jpeg)
                .decode()
                .map_err(|e| format!("cannot decode the photo {}: {e}", path.display()))?
                .into_rgb8();
            if let Err(error) = strict {
                let error = error.to_string();
                let (path, why) = (path.display(), error.trim_matches('"'));
                damaged.push(format!("the photo {path} is damaged ({why})"));
            }
            decoded
        }
    };
    check_photo_layout(decoded.width() as usize, decoded.height() as usize)?;
    Ok(decoded)
}

/// Refuses an output that is the input, or that has the extension of a camera file: a slip of the keyboard must not
/// replace a recording. It also refuses a folder: the output cannot replace it.
fn check_output(input: &Path, output: &Path) -> Result<()> {
    check_different_files(input, output)?;
    if output.is_dir() {
        return Err(format!(
            "the output {} is a folder; give an output file",
            output.display()
        )
        .into());
    }
    let is_camera_file = |path: &Path| {
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        ["insv", "insp", "lrv"]
            .iter()
            .any(|e| extension.eq_ignore_ascii_case(e))
    };
    // The output of a link is the file of the link.
    if is_camera_file(output)
        || output
            .canonicalize()
            .is_ok_and(|file| is_camera_file(&file))
    {
        return Err(format!(
            "the output {} has the extension of a camera file; give another output file",
            output.display()
        )
        .into());
    }
    Ok(())
}

fn photo(
    input: &Path,
    output: &Path,
    quality: u8,
    level_from: Option<&Path>,
    bracket: &[PathBuf],
    gpu: GpuMode,
) -> Result<()> {
    let mut damaged = Vec::new();
    stitch_photo_file(
        input,
        output,
        quality,
        level_from,
        bracket,
        gpu,
        &mut damaged,
    )?;
    // As for a damaged video: the output is there, and the exit code tells that it is not good.
    match damaged.first() {
        Some(damaged) => Err(format!(
            "{damaged}. The output shows only the part of it that the decoder could read"
        )
        .into()),
        None => Ok(()),
    }
}

fn stitch_photo_file(
    input: &Path,
    output: &Path,
    quality: u8,
    level_from: Option<&Path>,
    bracket: &[PathBuf],
    gpu: GpuMode,
    damaged: &mut Vec<String>,
) -> Result<()> {
    check_output(input, output)?;
    // The GPU starts while the photo is decoded: its setup can take half a second.
    #[cfg(feature = "gpu")]
    let gpu = (gpu == GpuMode::Auto).then(|| std::thread::spawn(GpuStitcher::new));
    #[cfg(not(feature = "gpu"))]
    let _ = gpu;
    for other in bracket {
        check_different_files(other, output)
            .map_err(|_| "the output must be a different file than the --bracket photos")?;
    }
    let level = match level_from {
        Some(reference) => {
            check_different_files(reference, output)
                .map_err(|_| "the output must be a different file than the --level-from photo")?;
            let reference = Stitcher::new(trailer_of(reference)?);
            if let Some(why) = reference.unsupported_reason() {
                return Err(format!("the photo for --level-from cannot be used: {why}").into());
            }
            Some(reference.trailer)
        }
        None => None,
    };
    let trailer = trailer_of(input)?;
    let level = if bracket.is_empty() {
        level
    } else {
        Some(level.unwrap_or_else(|| trailer.clone()))
    };
    let stitcher_for = |path: &Path, trailer: Trailer| -> Result<Stitcher> {
        let mut stitcher = Stitcher::new(trailer);
        if let Some(level) = &level {
            stitcher = stitcher.with_level_of(level);
        }
        check_supported(path, &stitcher)?;
        Ok(stitcher)
    };
    let mut stitchers = vec![stitcher_for(input, trailer)?];
    for other in bracket {
        stitchers.push(stitcher_for(other, trailer_of(other)?)?);
    }
    // The messages and the errors keep the order of the photos.
    let decode = |path: &&Path| {
        let mut damaged = Vec::new();
        let photo = decode_photo(path, &mut damaged).map_err(|error| error.to_string());
        (photo, damaged)
    };
    let paths: Vec<&Path> = std::iter::once(input)
        .chain(bracket.iter().map(PathBuf::as_path))
        .collect();
    let mut photos = Vec::new();
    for (photo, messages) in paths.par_iter().map(decode).collect::<Vec<_>>() {
        damaged.extend(messages);
        photos.push(photo?);
    }
    let (stitcher, decoded) = if bracket.is_empty() {
        (stitchers.remove(0), photos.remove(0))
    } else {
        let size = photos[0].dimensions();
        if photos.iter().any(|photo| photo.dimensions() != size) {
            return Err("the photos of the bracket must have the same size".into());
        }
        let photos = photos.into_iter().map(|photo| photo.into_raw()).collect();
        // The photos of one bracket come from one camera: the calibration of the first photo serves for all.
        let lens = LensModel::new(&stitchers[0].trailer, size.1 as usize, IDENTITY)?;
        let merged = merge_bracket_owned(photos, size.0 as usize, size.1 as usize, Some(&lens))?;
        let decoded = image::RgbImage::from_raw(size.0, size.1, merged.data)
            .ok_or("the merged photo has a wrong size")?;
        (stitchers.swap_remove(merged.reference), decoded)
    };
    let (width, height) = (decoded.width() as usize, decoded.height() as usize);
    let model = stitcher.model(height)?;
    let source = Image {
        width,
        height,
        channels: 3,
        data: decoded.as_raw(),
    };
    let seam = PhotoSeam::new(&source, &model)?;
    // As the video keeps the metadata of its source, the photo keeps its EXIF (capture time, GPS).
    let exif = exif_segment(open(input)?);
    #[cfg(feature = "gpu")]
    {
        let gpu = match gpu {
            Some(setup) => setup.join().map_err(|_| "the setup of the GPU stopped")?,
            None => Err(insta360_stitch::Error::Unsupported("--gpu off".into())),
        };
        let on_gpu = gpu.as_ref().map_err(reason).and_then(|gpu| {
            Ok((
                gpu,
                gpu.upload(&source, &model, &seam).map_err(|e| reason(&e))?,
            ))
        });
        match on_gpu {
            Ok((gpu, mut photo)) => {
                eprintln!("insta360-stitch: photo stitch on the GPU ({})", gpu.name());
                // The GPU has the photo: release it on the processor.
                // shortcut: a GPU error after this point stops the photo (the decoded photo is freed); use --gpu off.
                drop(decoded);
                return std::thread::scope(|scope| {
                    let rows = Rows::bands(scope, width, height, GPU_BAND_ROWS, |first, band| {
                        photo.stitch_band(first, band)
                    });
                    write_panorama_jpeg(output, rows, quality, exif)
                });
            }
            Err(reason) => eprintln!("insta360-stitch: photo stitch on the processor ({reason})"),
        }
    }
    std::thread::scope(|scope| {
        let rows = Rows::stitched(scope, source, &model, &seam);
        write_panorama_jpeg(output, rows, quality, exif)
    })
}

/// Why the GPU does not stitch, on one line: a reason from the GPU driver can have more than one.
#[cfg(feature = "gpu")]
fn reason(error: &insta360_stitch::Error) -> String {
    match error {
        insta360_stitch::Error::Unsupported(reason) => reason.clone(),
        other => other.to_string(),
    }
    .replace(['\r', '\n'], " ")
}

fn preview(input: &Path, output: &Path) -> Result<()> {
    check_output(input, output)?;
    let trailer = trailer_of(input)?;
    let mut reader = BufReader::new(open(input)?);
    let preview = read_preview(&mut reader, &trailer)?;
    let rgb = preview_rgb(&preview);
    let rows = Rows::Plain {
        rgb: &rgb,
        width: preview.width as usize,
        height: preview.height as usize,
    };
    write_panorama_jpeg(output, rows, 92, None)
}

/// Makes a new, empty temporary folder with a unique name in `parent`.
/// `create_dir` fails if the path exists, also if it is a symbolic link. Thus, the CLI does not use a folder of a different process.
fn new_temp_folder(parent: &Path) -> Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    for attempt in 0..100 {
        // No leading dot: if the CLI stops before the cleanup, the user can see the folder and delete it.
        let name = format!("insta360-stitch-{}-{nanos}-{attempt}", std::process::id());
        let folder = parent.join(name);
        match std::fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                let parent = parent.display();
                return Err(format!("cannot make a folder in {parent}: {error}").into());
            }
        }
    }
    Err("cannot make a temporary folder".into())
}

/// Checks `--width`. A valid width also gives a valid lens size: an even number of at least 8 (width / 2).
fn parse_width(text: &str) -> std::result::Result<usize, String> {
    let width: usize = text
        .parse()
        .map_err(|_| format!("{text} is not a number"))?;
    if width < 16 || !width.is_multiple_of(4) || width > MAX_VIDEO_WIDTH {
        return Err(format!(
            "the width must be a multiple of 4 from 16 to {MAX_VIDEO_WIDTH}, not {width}"
        ));
    }
    Ok(width)
}

impl Probe {
    /// Tells if the lens pictures are those of a small copy (.lrv). The ONE X also writes recordings of full size with
    /// the lenses side by side. The lenses of a small copy are 832 pixels, those of the recordings are 1504 or more.
    fn is_small_copy(&self) -> bool {
        self.side_by_side && self.lens_size < 1024
    }
}

/// The lens streams of a .insv file, from ffprobe.
#[derive(Clone, Debug, PartialEq)]
struct Probe {
    lens_size: usize,
    /// The height of the lens streams: less than `lens_size` for the band streams of Bullet Time.
    lens_height: usize,
    /// One stream with the two lenses side by side, lens 0 on the left: a small copy (`.lrv`).
    side_by_side: bool,
    /// The file with lens 1, when each lens has its own file. `probe` sets it; the parser leaves `None`.
    second_lens: Option<PathBuf>,
    /// The frame rate as ffprobe gives it (for example 60000/1001), and as a number.
    rate: String,
    fps: f64,
    frame_count: usize,
    /// The colour tags of the source, as ffmpeg options for the raw pipe input. A raw pipe does not keep them.
    colour_args: Vec<String>,
    /// The source is full range (pc), as all supported cameras except the X6 record.
    full_range: bool,
    /// The bits each second of the whole .insv file. `probe` sets it; the parser leaves 0.
    file_bitrate: u64,
    /// The duration of the file in whole microseconds, as ffmpeg gives it. `probe` sets it; the parser leaves `None`.
    duration_us: Option<u64>,
    /// The time (s) of the first frame after the start of the file (the audio can start first). `probe` sets it; the
    /// parser leaves 0.
    start_s: f64,
    /// The frame times of the file are not usable (see `timeline`): each frame of the file is one output frame. `video`
    /// sets it.
    wrong_times: bool,
    /// The list of the files with the audio, when the recording has more than one part (see `write_audio_list`). `video`
    /// sets it.
    audio_list: Option<PathBuf>,
}

/// A file of the recording. The camera splits a long recording into more files.
struct Part {
    input: PathBuf,
    probe: Probe,
    /// The times of the frames of the file (s), if they are usable.
    times: Option<Vec<f64>>,
    /// The number of output frames.
    frames: usize,
}

/// The data of all the parts as that of one file. The parts must have the same pictures.
fn joined_probe(parts: &[Part]) -> Result<Probe> {
    let pictures = |p: &Probe| {
        let size = (p.lens_size, p.lens_height, p.side_by_side);
        (size, p.second_lens.is_some(), p.rate.clone(), p.full_range)
    };
    let mut probe = parts[0].probe.clone();
    let mut frames = parts[0].frames;
    for part in &parts[1..] {
        let next = &part.probe;
        if pictures(next) != pictures(&probe) {
            return Err(format!(
                "{} is not the next part of the recording: it has a different picture size or frame rate",
                part.input.display()
            )
            .into());
        }
        let bits = |p: &Probe| p.file_bitrate as f64 * p.frame_count as f64;
        let bits = bits(&probe) + bits(next);
        probe.frame_count += next.frame_count;
        probe.file_bitrate = (bits / probe.frame_count as f64) as u64;
        let before = (frames as f64 * 1e6 / probe.fps).round() as u64;
        probe.duration_us = next.duration_us.map(|duration| before + duration);
        frames += part.frames;
    }
    Ok(probe)
}

/// The next file of a split recording, by the names of the camera: only the last number of the name changes.
fn next_part_of(input: &Path) -> Option<PathBuf> {
    let (start, number) = input.file_stem()?.to_str()?.rsplit_once('_')?;
    let next = number.parse::<u32>().ok()?.checked_add(1)?;
    let width = number.len();
    let extension = input.extension()?.to_str()?;
    Some(input.with_file_name(format!("{start}_{next:0width$}.{extension}")))
}

/// The frames of `range` that are in a part with `frames` frames after the frame `before`, as a range of that part.
fn range_of_part(range: FrameRange, before: usize, frames: usize) -> Option<FrameRange> {
    let first = range.first.max(before);
    let end = (range.first + range.count).min(before + frames);
    (first < end).then(|| FrameRange {
        first: first - before,
        count: end - first,
        repeat_last: 0,
    })
}

/// Writes the list of the parts for the ffmpeg input `concat`, which gives their audio as one stream. The camera writes
/// the sound packet after packet into the next file: in our recording, the sound of the first file is 31 ms longer than
/// its picture. Thus, the sound of a part starts at the end of the sound before it, and only a larger difference from the
/// picture (lost sound) makes a gap.
fn write_audio_list(ffprobe: &str, parts: &[Part], list: &Path) -> Result<()> {
    let mut text = String::from("ffconcat version 1.0\n");
    let (mut before, mut sound_end) = (0, None::<f64>);
    // The time of the start of each file on the clock of the first.
    let mut starts = Vec::new();
    for part in parts {
        let picture = parts[0].probe.start_s + before as f64 / part.probe.fps;
        let mut start = picture - part.probe.start_s;
        if let Some((from, seconds)) = audio_span(ffprobe, &part.input)? {
            start = match sound_end {
                Some(end) if (start + from - end).abs() < 0.1 => end - from,
                _ => start,
            };
            sound_end = Some(start + from + seconds);
        }
        starts.push(start);
        before += part.frames;
    }
    starts.push(before as f64 / parts[0].probe.fps);
    for (part, start) in parts.iter().zip(starts.windows(2)) {
        let file = std::path::absolute(&part.input)?;
        let file = file.to_str().ok_or_else(|| {
            format!(
                "the path {} is not Unicode: it cannot be a part",
                file.display()
            )
        })?;
        text += &format!(
            "file 'file:{}'\nduration {:.6}\n",
            file.replace('\'', r"'\''"),
            start[1] - start[0]
        );
    }
    std::fs::write(list, text).map_err(|e| format!("cannot write {}: {e}", list.display()).into())
}

/// The start of the first audio stream after the start of the file, and its duration (s). `None` without audio.
fn audio_span(ffprobe: &str, input: &Path) -> Result<Option<(f64, f64)>> {
    let text = ffprobe_lines(
        ffprobe,
        input,
        "a:0",
        "stream=start_time,duration:format=start_time",
    )?;
    let mut lines = text.lines().map(|line| {
        let value = |key: &str| -> Option<f64> {
            let value = line.trim().split('|').find_map(|kv| kv.strip_prefix(key));
            value?.parse().ok()
        };
        (value("start_time="), value("duration="))
    });
    let (stream, file) = (lines.next(), lines.next());
    let (Some((Some(start), Some(duration))), Some((file_start, _))) = (stream, file) else {
        return Ok(None);
    };
    Ok(Some((start - file_start.unwrap_or(0.0), duration)))
}

fn parse_seconds(text: &str) -> std::result::Result<f64, String> {
    match text.parse::<f64>() {
        Ok(seconds) if seconds.is_finite() && seconds >= 0.0 => Ok(seconds),
        _ => Err(format!("`{text}` is not a time in seconds (0 or more)")),
    }
}

fn parse_strength(text: &str) -> std::result::Result<f32, String> {
    match text.parse::<f32>() {
        Ok(strength) if strength > 0.0 && strength <= 16.0 => Ok(strength),
        _ => Err(format!(
            "`{text}` is not a strength (more than 0, at most 16)"
        )),
    }
}

/// The denoise setting of Studio for the recording, with the knee and the limit multiplied by the strength that the
/// user asked for (default 1).
fn denoise_settings_for(
    requested: Option<f32>,
    trailer: &Trailer,
    lens_size: usize,
    fps: f64,
) -> DenoiseSettings {
    trailer
        .denoise_settings(lens_size, fps)
        .scaled(requested.unwrap_or(1.0))
}

/// The first frame before `end` where the step from the frame before it in the video (`video_s`, s) and in the camera
/// times (`camera_us`, µs) differ by more than half a frame. The frames of a video take the camera times in order,
/// thus a frame that only one of them has moves the times of all frames after it by one frame. A step at or after
/// `end` (the first frame that is not stitched) does not change the stitched frames.
fn first_unmatched_frame(
    video_s: &[f64],
    camera_us: &[f64],
    fps: f64,
    end: usize,
) -> Option<usize> {
    let half = 0.5e6 / fps;
    (1..video_s.len().min(camera_us.len()).min(end)).find(|&n| {
        let video = (video_s[n] - video_s[n - 1]) * 1e6;
        ((camera_us[n] - camera_us[n - 1]) - video).abs() > half
    })
}

/// The tolerance of the time range, in seconds. Studio uses the same value.
const RANGE_TOLERANCE: f64 = 0.001;

/// The frames of the time range `start` to `end` (seconds) of a video with `fps` and `frame_count`: the numbers of
/// the first frame and of the frames. Frame n is at the time n / fps. Studio keeps every frame with a time from
/// `start` to `end`, with a tolerance of 1 ms, and it does not resample.
fn frame_range(
    fps: f64,
    frame_count: usize,
    start: Option<f64>,
    end: Option<f64>,
) -> Result<(usize, usize)> {
    let first = start.map_or(0.0, |start| {
        ((start - RANGE_TOLERANCE) * fps).ceil().max(0.0)
    }) as usize;
    let last = end.map_or(f64::INFINITY, |end| ((end + RANGE_TOLERANCE) * fps).floor());
    let last = last.min(frame_count as f64 - 1.0);
    if first as f64 > last {
        return Err(format!(
            "the time range has no frame: the video has {frame_count} frames at {fps:.3} fps ({:.3} s)",
            frame_count as f64 / fps
        )
        .into());
    }
    Ok((first, last as usize - first + 1))
}

/// The frames to stitch, from the time range after the camera trim (`start`, `end`; `trimmed` if the trim changed it)
/// and the Bullet Time cut (`cut`: the first and the last frame), in this order: the cut fills only the ends that
/// have no time. Without an end time, Studio can export one frame more than the file has (`repeat_last`).
fn plan_range(
    probe: &Probe,
    (start, end): (Option<f64>, Option<f64>),
    trimmed: bool,
    cut: Option<(usize, usize)>,
) -> Result<FrameRange> {
    let (start, end) = match cut {
        Some((first, last)) => (
            start.or(Some(first as f64 / probe.fps)),
            end.or(Some(last as f64 / probe.fps)),
        ),
        None => (start, end),
    };
    let (first, count) =
        frame_range(probe.fps, probe.frame_count, start, end).map_err(|error| match trimmed {
            true => format!(
                "{error}. The camera trim of the file applies (--no-camera-trim keeps all frames)"
            )
            .into(),
            false => error,
        })?;
    let repeat_last = match end {
        // Studio adds at most one frame; a longer container (audio, the other lens) does not add more.
        None => studio_frame_count(probe)
            .saturating_sub(probe.frame_count)
            .min(1),
        Some(_) => 0,
    };
    Ok(FrameRange {
        first,
        count,
        repeat_last,
    })
}

/// The time range (`start`, `end`) with the trim of the camera (`trim_ms`, see `Trailer::trim_ms`) at each end that
/// has no time. As Insta360 Studio, the first frame is (int)(start trim * fps / 1000) and the last frame is
/// (int)((duration - end trim) * fps / 1000), with the times in ms. A trim that leaves no frame does not apply.
fn camera_trim(
    fps: f64,
    frame_count: usize,
    trim_ms: [u64; 2],
    start: Option<f64>,
    end: Option<f64>,
) -> (Option<f64>, Option<f64>) {
    let frame = |ms: f64| (ms * fps / 1000.0) as usize;
    let duration_ms = frame_count as f64 * 1000.0 / fps;
    let first = frame(trim_ms[0] as f64);
    // Studio keeps the frame at the end time too.
    let last = frame((duration_ms - trim_ms[1] as f64).max(0.0)).min(frame_count - 1);
    if first > last {
        return (start, end);
    }
    (
        start.or((trim_ms[0] > 0).then_some(first as f64 / fps)),
        end.or((trim_ms[1] > 0).then_some(last as f64 / fps)),
    )
}

/// The number of frames of a Studio export to the end of the video. Studio takes the duration of the file (whole
/// microseconds) and keeps each frame time n / fps up to it: floor(duration * fps) + 1 frames. When the duration is
/// exactly a whole number of frames (for example 90 frames of 1001/30000 s = 3003000 us), this is one frame more
/// than the file has, and the export repeats the last frame. We saw this on a timelapse (90 -> 91) and a TimeShift
/// (198 -> 199); the formula gave the frame count of the Studio exports of all 7 files that we checked.
fn studio_frame_count(probe: &Probe) -> usize {
    let Some(duration_us) = probe.duration_us else {
        return probe.frame_count;
    };
    let ticks = match probe.rate.split_once('/') {
        Some((n, d)) => match (n.parse::<u128>(), d.parse::<u128>()) {
            (Ok(n), Ok(d)) if d > 0 => (duration_us as u128 * n / (d * 1_000_000)) as usize,
            _ => (duration_us as f64 * probe.fps / 1e6) as usize,
        },
        None => (duration_us as f64 * probe.fps / 1e6) as usize,
    };
    ticks + 1
}

/// The times (s, from the first frame) of the first motion sample at or after the first frame and of the last motion
/// sample. shortcut: the trailer keeps the samples up to 120 s after the first frame; a Bullet Time clip is shorter.
fn gyro_span(trailer: &Trailer) -> Option<(f64, f64)> {
    let (imu, first_frame) = (trailer.imu.as_ref()?, trailer.first_frame_us?);
    let first = imu.ts.iter().find(|&&t| t >= first_frame)?;
    Some((
        (first - first_frame) / 1e6,
        (imu.ts.last()? - first_frame) / 1e6,
    ))
}

/// The frames that the command stitches: the number of the first frame, and the number of frames.
#[derive(Clone, Copy, Debug)]
struct FrameRange {
    first: usize,
    count: usize,
    /// The copies of the last frame after it (see `studio_frame_count`).
    repeat_last: usize,
}

impl FrameRange {
    /// All frames of a video.
    #[cfg(test)]
    fn whole(probe: &Probe) -> FrameRange {
        FrameRange {
            first: 0,
            count: probe.frame_count,
            repeat_last: 0,
        }
    }

    /// Tells if the range is shorter than the video.
    fn is_part_of(&self, probe: &Probe) -> bool {
        self.first > 0 || self.count < probe.frame_count
    }
}

/// Tells if an ffmpeg option sets the filters of the video output stream: `-vf`, `-filter` for all streams, or
/// `-filter` for the video streams or the first stream (the video).
fn is_video_filter(option: &str) -> bool {
    option == "-vf"
        || option.starts_with("-vf:")
        || option == "-filter"
        || option.starts_with("-filter:v")
        || option == "-filter:0"
        || option.starts_with("-filter:0:")
}

/// A path for ffmpeg: "file:" makes a path that starts with "-" a file and not an option, and a path with a colon
/// (`clip:1.insv`, `cache:x.mp4`) a file and not a protocol.
fn ffmpeg_file(path: &Path) -> std::ffi::OsString {
    let mut file = std::ffi::OsString::from("file:");
    file.push(path);
    file
}

/// Reads the size, the frame rate, the frame count and the colour tags of the lens streams.
/// A .insv file that the library can stitch has two square video streams, one for each lens. A small copy (.lrv) has
/// one stream with the two lenses side by side. The older cameras write each lens into its own file (see
/// `VideoOptions::second_lens`).
fn probe(ffprobe: &str, input: &Path, second_lens: Option<&Path>) -> Result<Probe> {
    let mut text = streams_of(ffprobe, input)?;
    let is_stream = |line: &&str| line.contains("width=");
    let mut bytes = std::fs::metadata(input)?.len();
    let streams = text.lines().filter(is_stream).count();
    let second_file = match second_lens {
        Some(_) if streams > 1 => {
            return Err(format!(
                "{} has the two lenses: it needs no --second-lens",
                input.display()
            )
            .into())
        }
        Some(file) => Some(file.to_path_buf()),
        None if streams == 1 => second_lens_of(input).filter(|file| file.exists()),
        None => None,
    };
    if let Some(file) = &second_file {
        let other = streams_of(ffprobe, file)?;
        text.push('\n');
        text.push_str(other.lines().find(is_stream).unwrap_or(""));
        bytes += std::fs::metadata(file)?.len();
    }
    let mut probe = parse_probe(&text).map_err(|error| -> Box<dyn std::error::Error> {
        match second_lens_of(input).filter(|_| streams == 1 && second_file.is_none()) {
            Some(file) => format!(
                "{error}. The second lens can be in its own file: {} is not there. Give the file with --second-lens",
                file.display()
            )
            .into(),
            None => error,
        }
    })?;
    probe.second_lens = second_file;
    // The lines of the streams have a width, the line of the format has none.
    let seconds = |stream: bool, key: &str| {
        text.lines()
            .find(|line| line.contains("width=") == stream && line.contains(key))
            .and_then(|line| line.trim().split('|').find_map(|kv| kv.strip_prefix(key)))
            .and_then(|seconds| seconds.parse::<f64>().ok())
    };
    // Seconds with 6 decimals, thus whole microseconds.
    probe.duration_us = seconds(false, "duration=").map(|seconds| (seconds * 1e6).round() as u64);
    if let (Some(video), Some(file)) = (seconds(true, "start_time="), seconds(false, "start_time="))
    {
        probe.start_s = (video - file).max(0.0);
    }
    probe.file_bitrate = file_bitrate(bytes, probe.frame_count, probe.fps);
    Ok(probe)
}

/// The file with the second lens, by the names of the camera: `VID_<date>_<time>_00_<number>.insv` has lens 0 and the
/// camera data, and `VID_<date>_<time>_10_<number>.insv` has lens 1.
fn second_lens_of(input: &Path) -> Option<PathBuf> {
    let name = input.file_name()?.to_str()?;
    let at = name.rfind("_00_")?;
    Some(input.with_file_name(format!("{}_10_{}", &name[..at], &name[at + 4..])))
}

/// The ffprobe lines of the video streams and of the file.
fn streams_of(ffprobe: &str, input: &Path) -> Result<String> {
    ffprobe_lines(ffprobe, input, "v", "stream=width,height,r_frame_rate,nb_frames,color_space,color_primaries,color_transfer,color_range,start_time:format=duration,start_time")
}

/// The ffprobe lines `key=value|key=value...` with the values `entries` of the streams `streams`.
fn ffprobe_lines(ffprobe: &str, input: &Path, streams: &str, entries: &str) -> Result<String> {
    let out = Command::new(ffprobe)
        .args(["-v", "error", "-select_streams", streams])
        .args(["-show_entries", entries])
        .args(["-of", "compact=p=0"])
        .arg("-i")
        .arg(ffmpeg_file(input))
        .output()
        .map_err(|e| format!("cannot start {ffprobe}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "ffprobe failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The bits each second of a file: its size divided by the duration of its video. Studio takes the bitrate of
/// its HEVC export from the .insv file in this way (within 1.4% on four clips).
fn file_bitrate(bytes: u64, frame_count: usize, fps: f64) -> u64 {
    (bytes as f64 * 8.0 / (frame_count as f64 / fps)) as u64
}

/// Parses the ffprobe lines `key=value|key=value...`, one for each video stream.
fn parse_probe(text: &str) -> Result<Probe> {
    let streams: Vec<std::collections::HashMap<&str, &str>> = text
        .lines()
        .filter(|line| line.contains("width="))
        .map(|line| {
            line.trim()
                .split('|')
                .filter_map(|kv| kv.split_once('='))
                .collect()
        })
        .collect();
    let (first, second) = match streams.as_slice() {
        [first, second, ..] => (first, second),
        [both] => (both, both),
        [] => return Err("the file has no video stream".into()),
    };
    let number = |s: &std::collections::HashMap<&str, &str>, key: &str| -> Option<usize> {
        s.get(key).and_then(|v| v.parse().ok())
    };
    let size = |s| -> Result<(usize, usize)> {
        Ok((
            number(s, "width").ok_or("no stream width")?,
            number(s, "height").ok_or("no stream height")?,
        ))
    };
    let (mut width, height) = size(first)?;
    let mut other = size(second)?;
    let side_by_side = streams.len() == 1;
    if side_by_side {
        if width != 2 * height {
            return Err("expected one video stream per lens".into());
        }
        width = height;
        other.0 = width;
    }
    if other != (width, height) || height > width {
        return Err(format!(
            "unsupported lens streams {width}x{height} and {}x{}",
            other.0, other.1
        )
        .into());
    }
    let rate = first.get("r_frame_rate").copied().unwrap_or("").to_string();
    let fps = match rate.split_once('/') {
        Some((n, d)) => n.parse::<f64>()? / d.parse::<f64>()?,
        None => rate.parse()?,
    };
    if !fps.is_finite() || fps <= 0.0 {
        return Err(format!("invalid frame rate {rate}").into());
    }
    // The two streams can differ by a frame. The CLI stitches the frames that both streams have.
    let frame_count = match (number(first, "nb_frames"), number(second, "nb_frames")) {
        (Some(a), Some(b)) => a.min(b),
        _ => return Err("ffprobe gives no frame count for the lens streams".into()),
    };
    if frame_count == 0 {
        return Err("the lens streams have no frames".into());
    }
    let mut colour_args = Vec::new();
    for (key, option) in [
        ("color_space", "-colorspace"),
        ("color_primaries", "-color_primaries"),
        ("color_transfer", "-color_trc"),
    ] {
        if let Some(value) = first.get(key).filter(|v| !v.is_empty() && **v != "unknown") {
            colour_args.extend([option.to_string(), value.to_string()]);
        }
    }
    // The decoder gives full range (see `decoder_command`).
    colour_args.extend(["-color_range", "pc"].map(String::from));
    Ok(Probe {
        lens_size: width,
        lens_height: height,
        side_by_side,
        second_lens: None,
        rate,
        fps,
        frame_count,
        colour_args,
        full_range: first.get("color_range") == Some(&"pc"),
        file_bitrate: 0,
        duration_us: None,
        start_s: 0.0,
        wrong_times: false,
        audio_list: None,
    })
}

/// The ffmpeg arguments of the encoder: the codec, then the quality options for libx264 and libx265,
/// then the options of the user. `--studio-encode` replaces the codec and the quality options.
/// `fps` is the frame rate of the output.
fn encoder_args(options: &VideoOptions, probe: &Probe, fps: f64) -> Vec<String> {
    let mut args = Vec::new();
    // NVENC has its own order of the 10-bit samples.
    let (format, nvenc_format, encoder) = match options.ten_bit {
        true => ("yuv420p10le", "p010le", "libx265"),
        false => ("yuv420p", "yuv420p", "libx264"),
    };
    let encoder = options.encoder.as_deref().unwrap_or(encoder);
    // One key frame each second (a GOP of the rounded frame rate) and no B-frames, as the Studio export.
    // hvc1 is the sample tag that Apple players need.
    let gop = fps.round().max(1.0);
    if options.studio_encode == Some(StudioEncoder::HevcNvenc) {
        // Studio sets only the bitrate, the B-frames and the GOP. The other settings are the ffmpeg defaults.
        args.extend([
            "-c:v".into(),
            "hevc_nvenc".into(),
            "-b:v".into(),
            probe.file_bitrate.to_string(),
            "-bf".into(),
            "0".into(),
            "-g".into(),
            gop.to_string(),
            "-pix_fmt".into(),
            nvenc_format.into(),
            "-tag:v".into(),
            "hvc1".into(),
        ]);
    } else if options.studio_encode.is_some() {
        args.extend([
            "-c:v".into(),
            "libx265".into(),
            "-preset".into(),
            options.preset.clone(),
            "-b:v".into(),
            probe.file_bitrate.to_string(),
            "-x265-params".into(),
            format!("keyint={gop}:min-keyint={gop}:scenecut=0:bframes=0"),
            "-pix_fmt".into(),
            format.into(),
            "-tag:v".into(),
            "hvc1".into(),
        ]);
    } else {
        args.extend(["-c:v".to_string(), encoder.to_string()]);
        if matches!(encoder, "libx264" | "libx265") {
            args.extend([
                "-preset".into(),
                options.preset.clone(),
                "-crf".into(),
                options.crf.to_string(),
            ]);
            args.extend(["-pix_fmt".into(), format.into()]);
        }
        // Without this tag, Apple players do not play HEVC.
        if encoder.starts_with("hevc") || matches!(encoder, "libx265" | "libkvazaar") {
            args.extend(["-tag:v".into(), "hvc1".into()]);
        }
    }
    args.extend(options.encoder_args.iter().cloned());
    args
}

/// Reads frames of `bytes` from `source` into buffers from `free`, and sends each full buffer to `full`.
/// It stops at the end of the stream, after `limit` frames, or when the receiver stops.
fn read_frames(
    mut source: impl Read,
    bytes: usize,
    limit: usize,
    free: Receiver<Vec<u8>>,
    full: SyncSender<Vec<u8>>,
) -> std::io::Result<usize> {
    let mut count = 0;
    while count < limit {
        let Ok(mut buffer) = free.recv() else { break };
        buffer.resize(bytes, 0);
        match source.read_exact(&mut buffer) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error),
        }
        if full.send(buffer).is_err() {
            break;
        }
        count += 1;
    }
    Ok(count)
}

/// The frames on each side of a video frame whose seam flows the CLI averages, as Insta360 (t - 2 to t + 2).
const FLOW_RADIUS: usize = 2;

/// What the pipeline prepares for each frame before its stitch: the seam flow and the colour fusion.
struct Prepared {
    flow: Option<FrameFlow>,
    fusion: Option<FrameFusion>,
}

/// Filters the frames that go to `inner` with the block denoise. Each frame is `frame_bytes` bytes, and `write` can
/// take any part of it. The frames come out later (see [`Denoiser`]); `flush` gives the last ones, thus call it
/// one time, when the last frame is written (the pipeline does).
struct DenoiseWriter<W: Write> {
    inner: W,
    denoiser: Denoiser,
    pending: Vec<u8>,
    filtered: Vec<u8>,
}

impl<W: Write> DenoiseWriter<W> {
    fn new(inner: W, denoiser: Denoiser) -> Self {
        DenoiseWriter {
            inner,
            denoiser,
            pending: Vec::new(),
            filtered: Vec::new(),
        }
    }
}

impl<W: Write> DenoiseWriter<W> {
    /// Pushes one frame and writes the filtered frame to `inner` when it is ready.
    fn push(&mut self, frame: &[u8]) -> std::io::Result<()> {
        if self
            .denoiser
            .push(frame, &mut self.filtered)
            .map_err(std::io::Error::other)?
        {
            self.inner.write_all(&self.filtered)?;
        }
        Ok(())
    }
}

impl<W: Write> Write for DenoiseWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let size = self.denoiser.frame_bytes();
        let mut rest = bytes;
        if self.pending.is_empty() {
            // The usual case: whole frames. Push them from the write, without a copy into `pending`.
            while rest.len() >= size {
                self.push(&rest[..size])?;
                rest = &rest[size..];
            }
        }
        self.pending.extend_from_slice(rest);
        let mut pending = std::mem::take(&mut self.pending);
        let full = pending.len() / size * size;
        for frame in pending[..full].chunks_exact(size) {
            self.push(frame)?;
        }
        pending.drain(..full);
        self.pending = pending;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        while self
            .denoiser
            .finish(&mut self.filtered)
            .map_err(std::io::Error::other)?
        {
            self.inner.write_all(&self.filtered)?;
        }
        self.inner.flush()
    }
}

/// Removes the fringes of the frames that go to `inner`. As for [`DenoiseWriter`], `write` can take any part of a frame.
struct DefringeWriter<W: Write> {
    inner: W,
    defringer: Defringer,
    pending: Vec<u8>,
}

impl<W: Write> Write for DefringeWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let rest = self.defringer.frame_bytes() - self.pending.len();
        let count = rest.min(bytes.len());
        self.pending.extend_from_slice(&bytes[..count]);
        if count == rest {
            self.defringer
                .apply(&mut self.pending)
                .map_err(std::io::Error::other)?;
            self.inner.write_all(&self.pending)?;
            self.pending.clear();
        }
        Ok(count)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Reads the stacked lens frames of `in_bytes` from `decoded`, stitches frame n with `stitch(n, frame, window, out)`
/// and writes each output of `out_bytes` to `encoded`. It stops after `limit` frames or at the end of
/// `decoded`, and gives the number of frames. Decode, stitch and encode overlap.
///
/// `prepare(frame)` makes the data of each frame (the seam flow). `window` has the data of the frames
/// n - `radius` to n + `radius` (fewer at the start and the end). With a radius, the data of frame n + radius + 1
/// is made on a second thread while frame n is stitched; thus, the pipeline keeps radius + 4 input frames, not 2.
/// `stitch` gets the output buffer of its frame and gives the output of the oldest frame that is done, if any: at most
/// `lag` calls later (the GPU stitch is one call late). After the last frame, `finish` gives the rest.
#[allow(clippy::too_many_arguments)]
fn pipeline<P: Send>(
    decoded: impl Read + Send,
    mut encoded: impl Write + Send,
    (in_bytes, out_bytes): (usize, usize),
    limit: usize,
    (radius, lag): (usize, usize),
    prepare: impl Fn(&[u8]) -> insta360_stitch::Result<P> + Sync,
    stitch: impl Fn(usize, &[u8], &[&P], Vec<u8>) -> Result<Option<Vec<u8>>>,
    finish: impl FnOnce() -> Result<Option<Vec<u8>>>,
) -> Result<usize> {
    // The frames after the frame that the pipeline stitches, and one buffer for each side in transfer.
    let lookahead = if radius == 0 { 0 } else { radius + 1 };
    let (free_in_tx, free_in) = sync_channel(2 + lookahead);
    let (full_tx, full) = sync_channel(2);
    let (free_out_tx, free_out) = sync_channel(2 + lag);
    let (done_tx, done) = sync_channel::<Vec<u8>>(2 + lag);
    for _ in 0..2 + lookahead {
        free_in_tx.send(Vec::new())?;
    }
    for _ in 0..2 + lag {
        free_out_tx.send(vec![0u8; out_bytes])?;
    }
    let started = std::time::Instant::now();
    let write_error = std::sync::OnceLock::new();
    let result = std::thread::scope(|scope| -> Result<usize> {
        // Moved into the scope: an early return drops it, thus a reader that waits for a free buffer stops.
        let free_in_tx = free_in_tx;
        let reader = scope.spawn(move || read_frames(decoded, in_bytes, limit, free_in, full_tx));
        let write_error = &write_error;
        let writer = scope.spawn(move || {
            let write = || -> std::io::Result<()> {
                for buffer in done {
                    encoded.write_all(&buffer)?;
                    if free_out_tx.send(buffer).is_err() {
                        break;
                    }
                }
                encoded.flush()
            };
            if let Err(error) = write() {
                write_error.set(error).ok();
            }
        });
        // The frames from `index` (the next frame to stitch), and the data of the frames from `first`.
        let mut held = std::collections::VecDeque::new();
        let mut data = std::collections::VecDeque::new();
        let (mut index, mut first) = (0, 0);
        fn window<P>(
            data: &std::collections::VecDeque<P>,
            first: usize,
            n: usize,
            radius: usize,
        ) -> Vec<&P> {
            (n.saturating_sub(radius)..=n + radius)
                .filter_map(|i| i.checked_sub(first).and_then(|i| data.get(i)))
                .collect()
        }
        let send = |frame: Vec<u8>, out: Option<Vec<u8>>, index: usize| -> Result<()> {
            free_in_tx.send(frame).ok();
            if let Some(out) = out {
                done_tx.send(out)?;
            }
            if (index + 1).is_multiple_of(30) {
                let fps = (index + 1) as f64 / started.elapsed().as_secs_f64();
                write!(
                    std::io::stderr(),
                    "\rframe {}/{limit} ({fps:.1} fps)",
                    index + 1
                )
                .ok();
            }
            Ok(())
        };
        for frame in full {
            held.push_back(frame);
            let newest = held.back().ok_or("no frame")?;
            let next = if lookahead > 0 && held.len() > lookahead {
                let out = free_out.recv()?;
                let near = window(&data, first, index, radius);
                let (next, stitched) = std::thread::scope(|threads| {
                    let next = threads.spawn(|| prepare(newest));
                    let stitched = stitch(index, &held[0], &near, out);
                    (next.join(), stitched)
                });
                let out = stitched?;
                send(held.pop_front().ok_or("no frame")?, out, index)?;
                index += 1;
                next.map_err(|_| "the seam flow thread panicked")??
            } else {
                prepare(newest)?
            };
            data.push_back(next);
            if lookahead == 0 {
                let out = free_out.recv()?;
                let out = stitch(index, &held[0], &window(&data, first, index, radius), out)?;
                send(held.pop_front().ok_or("no frame")?, out, index)?;
                index += 1;
            }
            while first + radius < index {
                data.pop_front();
                first += 1;
            }
        }
        // The end of the stream: the last frames have the data of all frames that exist.
        while let Some(frame) = held.pop_front() {
            let out = free_out.recv()?;
            let out = stitch(index, &frame, &window(&data, first, index, radius), out)?;
            send(frame, out, index)?;
            index += 1;
        }
        if let Some(out) = finish()? {
            done_tx.send(out)?;
        }
        drop(done_tx);
        let read = reader.join().map_err(|_| "the decoder thread panicked")??;
        writer.join().map_err(|_| "the encoder thread panicked")?;
        Ok(read.min(index))
    });
    // The loop sees only the closed channel of a writer that failed: the error of the writer is the cause.
    match write_error.into_inner() {
        Some(cause)
            if result
                .as_ref()
                .map_or_else(|e| encoder_stopped(&**e), |_| true) =>
        {
            Err(cause.into())
        }
        _ => result,
    }
}

/// The item of frame `index` in its window `near` (from [`pipeline`]): the window has the `radius` frames before the
/// frame, fewer at the start of the video.
fn frame_itself<'a, P>(near: &[&'a P], index: usize, radius: usize) -> Option<&'a P> {
    near.get(index.min(radius)).copied()
}

/// Tells if `error` of [`pipeline`] comes from an encoder pipe that closed.
fn encoder_stopped(error: &(dyn std::error::Error + 'static)) -> bool {
    error.is::<RecvError>()
        || error.is::<SendError<Vec<u8>>>()
        || (error.downcast_ref::<std::io::Error>())
            .is_some_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe)
}

/// The requested stabilization, else the default of Insta360 Studio: follow for a TimeShift recording, else lock.
fn stabilization_for(requested: Option<StabilizationArg>, time_shift: bool) -> Stabilization {
    match requested {
        Some(mode) => mode.into(),
        None if time_shift => Stabilization::Follow,
        None => Stabilization::Lock,
    }
}

/// Gives the frame rotations of `mode`. Lock and follow need orientations from the IMU stream. Without them,
/// the video uses off, with a warning.
/// The IMU data, or no data if the file has none (the "unsupported" error). Other errors stop the command.
fn imu_or_empty(imu: insta360_stitch::Result<Imu>) -> Result<Imu> {
    match imu {
        Err(insta360_stitch::Error::Unsupported(_)) => Ok(Imu::default()),
        imu => Ok(imu?),
    }
}

/// The full motion data of the parts of a recording.
fn motion_data(files: &mut [(BufReader<File>, Trailer)]) -> insta360_stitch::Result<Imu> {
    let mut parts: Vec<_> = files
        .iter_mut()
        .map(|(file, trailer)| (file, &*trailer))
        .collect();
    read_imu_of_parts(&mut parts)
}

fn stabilize<T>(
    mode: Stabilization,
    rotations: impl Fn(Stabilization) -> insta360_stitch::Result<Vec<T>>,
) -> Result<(Stabilization, Vec<T>)> {
    match rotations(mode) {
        Err(insta360_stitch::Error::Unsupported(why)) if mode != Stabilization::Off => {
            eprintln!("insta360-stitch: {why}. The video is not stabilized");
            Ok((Stabilization::Off, rotations(Stabilization::Off)?))
        }
        rotations => Ok((mode, rotations?)),
    }
}

/// The frame of the file that ffmpeg shows in each output frame. Output frame n is at the time n / `fps`: a frame that
/// the camera did not write repeats the frame before it. `video_s`: the times of the frames of the file (s). `None` if
/// each frame of the file is one output frame.
fn timeline(video_s: &[f64], fps: f64) -> Result<Option<Vec<usize>>> {
    let place = |time: f64| (time * fps).round() as usize;
    if video_s.iter().enumerate().all(|(n, &t)| place(t) == n) {
        return Ok(None);
    }
    let count = video_s.last().map_or(0, |&t| place(t) + 1);
    // A wrong time in the file would give an output without end. `video` then does not use the times.
    if count > 10 * video_s.len() {
        return Err(format!(
            "the recording has {} frames in the time of {count}: its frame times are not usable",
            video_s.len()
        )
        .into());
    }
    let mut frame = 0;
    let shown = (0..count).map(|n| {
        while video_s.get(frame + 1).is_some_and(|&t| place(t) <= n) {
            frame += 1;
        }
        frame
    });
    Ok(Some(shown.collect()))
}

/// Refuses the frame times `first` and `second` (s) of the two lens streams when one has a wrong time: that lens would
/// stop for the time of the error. With the same number of frames, the two streams end at the same time, also when each
/// of them misses other frames.
fn lens_times_agree(first: Option<&[f64]>, second: Option<&[f64]>) -> Result<()> {
    if let (Some(first), Some(second)) = (first, second) {
        let ends = first.last().zip(second.last());
        if first.len() == second.len() && ends.is_some_and(|(a, b)| (a - b).abs() > 1.0) {
            return Err(
                "the two lens streams have different frame times: they are not usable".into(),
            );
        }
    }
    Ok(())
}

/// Gives the frames at the start of `range` that are in a gap the rotation of the frame after the gap: ffmpeg starts at
/// the range, thus it does not have the frame before the gap.
fn start_after_gap<T: Clone>(rotations: &mut [T], timeline: &[usize], range: FrameRange) {
    let first = range.first;
    if first > 0 && timeline[first - 1] == timeline[first] && !rotations.is_empty() {
        let next = timeline.partition_point(|&frame| frame <= timeline[first]);
        let rotation = rotations[next].clone();
        rotations[first..next].fill(rotation);
    }
}

/// The output frames of `range` that have no motion sample within 0.1 s: the motion data starts late, ends early or has a
/// gap. They get their rotation from the nearest samples. `times`: the time of each output frame (us).
/// `motion_times`: the times of the samples, in time order.
fn frames_without_motion(times: &[f64], motion_times: &[f64], range: FrameRange) -> Vec<usize> {
    let near = |time: f64| {
        let next = motion_times.partition_point(|&sample| sample < time - 100_000.0);
        (motion_times.get(next)).is_some_and(|&sample| sample <= time + 100_000.0)
    };
    (range.first..range.first + range.count)
        .filter(|&frame| !near(times[frame]))
        .collect()
}

/// The value of each output frame, from the entries of the camera data (see `timeline` and `timeline_of_all_frames`).
fn on_timeline<T: Clone>(values: Vec<T>, timeline: Option<&[usize]>) -> Vec<T> {
    match timeline {
        Some(timeline) if !values.is_empty() => {
            timeline.iter().map(|&n| values[n].clone()).collect()
        }
        _ => values,
    }
}

/// The number of entries of the camera data, and the entry for each output frame, when the camera data also has frames that
/// are not in the video (all or some of them, see `timeline`). `None` if the entries fit the frames of the file, or if
/// they do not fit at all.
fn timeline_of_all_frames(
    trailer: &Trailer,
    video_s: &[f64],
    timeline: &[usize],
    fps: f64,
) -> Option<(usize, Vec<usize>)> {
    let frames = video_s.len();
    let fits = |times: &[f64]| first_unmatched_frame(video_s, times, fps, frames).is_none();
    // A TimeShift or timelapse has one time for each frame of the file.
    if trailer.frame_times.is_some() || fits(&frame_times_us(trailer, frames, fps)) {
        return None;
    }
    // The table can have fewer entries than there are output frames.
    let recorded = |count: usize| uses_recorded_frame_times(trailer, count);
    let counts: Vec<usize> = (frames..=timeline.len().max(frames)).collect();
    let more = counts.partition_point(|&count| recorded(count) == recorded(frames));
    let count = counts[more - 1];
    let times = frame_times_us(trailer, count, fps);
    // From the entry of one frame, the entry of the next frame is the one with the nearest time step.
    let mut entries = vec![0];
    for step in video_s.windows(2) {
        let last = entries[entries.len() - 1];
        let time = times[last] + (step[1] - step[0]) * 1e6;
        let nearer = |pair: &&[f64]| (pair[1] - time).abs() < (pair[0] - time).abs();
        entries.push(last + times[last..].windows(2).take_while(nearer).count());
    }
    let of_file: Vec<f64> = entries.iter().map(|&entry| times[entry]).collect();
    fits(&of_file).then(|| {
        (
            count,
            timeline.iter().map(|&frame| entries[frame]).collect(),
        )
    })
}

/// A running decoder. ffmpeg ends without an error after damage: it shows the nearest good picture. Only its messages tell
/// that there was damage (with `-xerror`, ffmpeg 6.1 stops early, also without an error).
struct Decoder {
    process: Child,
    output: ChildStdout,
    /// The number of bytes that came out.
    bytes: Arc<AtomicUsize>,
    /// Gives that number at the first message about damage.
    messages: JoinHandle<Option<usize>>,
}

impl Decoder {
    fn start(mut command: Command) -> std::io::Result<Self> {
        let mut process = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let output = process.stdout.take().expect("the output is a pipe");
        let messages = BufReader::new(process.stderr.take().expect("the messages are a pipe"));
        let bytes = Arc::new(AtomicUsize::new(0));
        let done = bytes.clone();
        let messages = std::thread::spawn(move || {
            let mut damaged = None;
            for line in messages.split(b'\n').map_while(|line| line.ok()) {
                let line = String::from_utf8_lossy(&line);
                eprintln!("{}", line.trim_end());
                // The second one is from the H.264 decoder. The HEVC decoder does not see all damage.
                if [
                    "Invalid data found when processing input",
                    "error while decoding",
                ]
                .iter()
                .any(|message| line.contains(message))
                {
                    damaged.get_or_insert_with(|| done.load(Ordering::Relaxed));
                }
            }
            damaged
        });
        Ok(Decoder {
            process,
            output,
            bytes,
            messages,
        })
    }
}

impl Read for Decoder {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let n = self.output.read(buffer)?;
        self.bytes.fetch_add(n, Ordering::Relaxed);
        Ok(n)
    }
}

/// The decoder: lens 0 is the second video stream, or the left half of the stream of a small copy, or the first of two
/// files. ffmpeg stacks the two lenses into one frame, lens 0 on top.
fn decoder_command(
    options: &VideoOptions,
    probe: &Probe,
    lens_size: usize,
    band: Option<usize>,
    input: &Path,
    range: FrameRange,
) -> Command {
    // yuvj420p is the full-range form of yuv420p (the same bytes). Thus, no ffmpeg version changes the range of a
    // full-range source. The colour fusion and the noise reduction need full range.
    let mut scale = Vec::new();
    if lens_size < probe.lens_size {
        // The positions: ffmpeg puts the colour samples between two columns. The stitch and the camera have them on
        // the left column, and the colour would be 0.3 pixel to the side.
        scale.push(format!(
            "{lens_size}:{}:flags=area:in_h_chr_pos=0:out_h_chr_pos=0",
            2 * lens_size
        ));
    }
    if !probe.full_range {
        // ffmpeg rounds the colour planes down when it changes the range: at 8 bits, the colours are half a level too
        // low (measured). At 12 bits, the error is 0.1 level. The last filter then changes the frame to 8 bits
        // (or to 10 bits: the colours are then 0.25 step of 10 bits too low).
        scale.push("in_range=tv:out_range=pc,format=yuv420p12le".into());
    }
    let scale = match scale.is_empty() {
        true => String::new(),
        false => format!("scale={},", scale.join(":")),
    };
    // For 10 bits, there is no format as yuvj420p: the filter gets the range.
    let (last, format) = match options.ten_bit {
        true => (
            "scale=in_range=pc:out_range=pc,format=yuv420p10le",
            "yuv420p10le",
        ),
        false => ("format=yuvj420p", "yuvj420p"),
    };
    // A band stream goes into a square at its row (see `band_offset`), lens 0 on top as for a square stream.
    let pad = band.map_or(String::new(), |row| {
        let size = probe.lens_size;
        format!("pad={size}:{size}:0:{row},")
    });
    // Each lens gets the frame rate as its clock: output frame n is the picture at the time n / fps. vstack alone pairs
    // the frames by time: a lens that is one tick late gives each frame two times.
    let start = match range.first > 0 || probe.wrong_times {
        true => 0.0,
        false => probe.start_s,
    };
    // Wrong times: the number of the frame gives its time and the start of the range.
    let count = match probe.wrong_times {
        true => format!(
            "select=gte(n\\,{}),setpts=N/({})/TB,",
            range.first, probe.rate
        ),
        false => String::new(),
    };
    // eof_action: a last frame that is shorter than half a frame stays. -frames:v removes a frame too many.
    let clock = format!(
        "{pad}{count}fps={}:start_time={start:.6}:eof_action=pass",
        probe.rate
    );
    let lenses = if probe.side_by_side {
        let size = probe.lens_size;
        format!(
            "[0:v:0]{clock},split[a][b];[a]crop={size}:{size}:0:0[l0];[b]crop={size}:{size}:{size}:0[l1];[l0][l1]"
        )
    } else {
        let (lens0, lens1) = match probe.second_lens {
            Some(_) => ("0:v:0", "1:v:0"),
            None => ("0:v:1", "0:v:0"),
        };
        format!("[{lens0}]{clock}[l0];[{lens1}]{clock}[l1];[l0][l1]")
    };
    let mut command = Command::new(&options.ffmpeg);
    command.args(["-v", "error", "-nostdin"]);
    // One filter thread is sufficient for vstack and the format change.
    command.args(["-filter_complex_threads", "1"]);
    // More decoder threads do not make an 8K lens stream faster (measured), but they use much more memory.
    let threads = options.decoder_threads.to_string();
    for file in std::iter::once(input).chain(probe.second_lens.as_deref()) {
        if let Some(hwaccel) = &options.hwaccel {
            command.args(["-hwaccel", hwaccel]);
        }
        command.args(["-threads", &threads]);
        // A quarter of a frame before the first frame of the range: the clock then rounds its time to 0, also when the
        // time is not exact.
        if range.first > 0 && !probe.wrong_times {
            let seek = probe.start_s + (range.first as f64 - 0.25) / probe.fps;
            command.args(["-ss", &format!("{seek:.6}")]);
        }
        command
            // Else the HEVC decoder is silent about damage inside a frame.
            .args(["-err_detect", "explode"])
            // Else ffmpeg ends with the status 69 when most frames are damaged, and the good frames are lost.
            .args(["-max_error_rate", "1"])
            // After the defaults: thus an option of the user replaces a default.
            .args(&options.decoder_args)
            .arg("-i")
            .arg(ffmpeg_file(file));
    }
    command
        .arg("-filter_complex")
        .arg(format!("{lenses}vstack=inputs=2,{scale}{last}[v]"))
        // passthrough: after the clock, no frame is dropped or repeated.
        .args(["-map", "[v]", "-fps_mode", "passthrough"])
        // The decoder stops by itself after the last frame of the range. Else it writes errors to a closed pipe.
        .args(["-frames:v", &range.count.to_string()]);
    command.args(["-f", "rawvideo", "-pix_fmt", format, "pipe:1"]);
    command
}

/// The decoders of the parts of a recording. Each decoder starts at the end of the one before it: at 8K, a decoder needs
/// much memory.
struct Decoders {
    now: Decoder,
    /// The bytes of the parts before `now`, and the bytes that `now` gives.
    before: usize,
    total: usize,
    /// The decoders of the next parts, and the bytes that each of them gives.
    next: std::vec::IntoIter<(Command, usize)>,
    /// The bytes before the first message about damage, in the parts that are done.
    damaged: Option<usize>,
}

impl Decoders {
    fn start(parts: Vec<(Command, usize)>) -> std::io::Result<Self> {
        let mut next = parts.into_iter();
        let (command, total) = next.next().expect("the range has a frame");
        Ok(Decoders {
            now: Decoder::start(command)?,
            before: 0,
            total,
            next,
            damaged: None,
        })
    }

    fn stop(&mut self) {
        self.now.process.kill().ok();
        self.now.process.wait().ok();
    }

    /// The bytes before the first message about damage. ffmpeg also decodes some frames after the range: a message about
    /// them does not count.
    fn damage(self) -> Option<usize> {
        let of_now = self.now.messages.join().ok().flatten();
        let of_now = of_now.filter(|&bytes| bytes < self.total);
        self.damaged.or(of_now.map(|bytes| self.before + bytes))
    }
}

impl Read for Decoders {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let n = self.now.read(buffer)?;
            // After a part with too few frames, the frames of the next part would be too early.
            if n > 0 || buffer.is_empty() || self.now.bytes.load(Ordering::Relaxed) < self.total {
                return Ok(n);
            }
            let Some((command, total)) = self.next.next() else {
                return Ok(0);
            };
            self.stop();
            let done = Decoders {
                now: std::mem::replace(&mut self.now, Decoder::start(command)?),
                next: Vec::new().into_iter(),
                ..*self
            };
            self.damaged = done.damage();
            self.before += self.total;
            self.total = total;
        }
    }
}

/// The ffmpeg input options and the file of the audio of `range`. The wind filter and the encoder use them both, thus
/// they get the same audio.
fn audio_source<'a>(
    probe: &'a Probe,
    input: &'a Path,
    range: FrameRange,
) -> (Vec<String>, &'a Path) {
    let cut = audio_range(probe, range);
    match &probe.audio_list {
        // safe: the paths in the list are the inputs of the user, in any folder. auto_convert: ffmpeg also reads the
        // video of the files here, and would stop at damage in it.
        Some(list) => (
            [
                ["-f", "concat", "-safe", "0", "-auto_convert", "0"]
                    .map(String::from)
                    .to_vec(),
                cut,
            ]
            .concat(),
            list,
        ),
        None => (cut, input),
    }
}

/// The `-ss` and `-t` input options that cut the audio to the frames of `range`.
fn audio_range(probe: &Probe, range: FrameRange) -> Vec<String> {
    match range.is_part_of(probe) || probe.start_s > 0.0 {
        true => vec![
            "-ss".into(),
            format!("{:.6}", probe.start_s + range.first as f64 / probe.fps),
            "-t".into(),
            format!("{:.6}", range.count as f64 / probe.fps),
        ],
        false => Vec::new(),
    }
}

/// The encoder: raw stitched frames from the pipe (input 0), the audio and the metadata from the .insv
/// (input 1), and the filtered audio (`audio`, input 2) when there is one.
#[allow(clippy::too_many_arguments)]
fn encoder_command(
    options: &VideoOptions,
    probe: &Probe,
    (width, height): (usize, usize),
    flat: Option<(usize, usize)>,
    input: &Path,
    stitched: &Path,
    range: FrameRange,
    audio: Option<&Path>,
) -> Command {
    // A flat Bullet Time view shows each frame at 29.97 fps, as the Studio export (slow motion).
    let (rate, fps) = if flat.is_some() {
        (BULLET_TIME_RATE, 30000.0 / 1001.0)
    } else {
        (&*probe.rate, probe.fps)
    };
    let mut command = Command::new(&options.ffmpeg);
    command
        // Without -xerror, ffmpeg ends the audio at a part of the file that it cannot read, and gives no error.
        .args(["-v", "error", "-y", "-xerror"])
        .args(["-f", "rawvideo", "-pix_fmt"])
        .arg(match options.ten_bit {
            true => "yuv420p10le",
            false => "yuv420p",
        })
        .args(["-s", &format!("{width}x{height}"), "-framerate", rate])
        // The colour tags of the source on the pipe input. Thus, the output gets them, and ffmpeg does not
        // convert the frames: with the tags on the output only, ffmpeg changes full range to limited range.
        .args(&probe.colour_args)
        .args(["-i", "pipe:0"]);
    // The audio of the same range. ffmpeg cuts the copied audio at the packets (approximately 21 ms).
    let cut = !audio_range(probe, range).is_empty();
    let (audio_options, audio_file) = audio_source(probe, input, range);
    command
        .args(audio_options)
        .arg("-i")
        .arg(ffmpeg_file(audio_file));
    // The filtered audio (input 2) is already cut to the range.
    if let Some(audio) = audio {
        command
            .args(["-f", "f32le", "-ar"])
            .arg(SAMPLE_RATE.to_string())
            .arg("-ac")
            .arg(CHANNELS.to_string())
            .arg("-i")
            .arg(ffmpeg_file(audio));
    }
    // A list does not give the metadata of its files.
    let metadata = match &probe.audio_list {
        Some(_) => {
            command.arg("-i").arg(ffmpeg_file(input));
            2 + usize::from(audio.is_some())
        }
        None => 1,
    };
    command.args(["-map", "0:v:0"]);
    let mut filters = Vec::new();
    // The view of the stitched frame, which looks along the stick (see `BULLET_TIME_VIEW`).
    if let Some((w, h)) = flat {
        filters.push(format!(
            "v360=e:sg:h_fov={BULLET_TIME_H_FOV}:v_fov={:.2}:w={w}:h={h}",
            bullet_time_v_fov(w, h)
        ));
    }
    if range.repeat_last > 0 {
        filters.push(format!("tpad=stop={}:stop_mode=clone", range.repeat_last));
    }
    // ffmpeg uses only the last video filter of a stream: the last one of the user (for example -vf hwupload) gets
    // our filters first. A -filter_complex of the user is not changed.
    let mut args = encoder_args(options, probe, fps);
    let user = args
        .iter()
        .rposition(|a| is_video_filter(a))
        .filter(|&at| at + 1 < args.len());
    match user {
        _ if filters.is_empty() => {}
        Some(at) => args[at + 1] = format!("{},{}", filters.join(","), args[at + 1]),
        None => {
            command.args(["-vf", &filters.join(",")]);
        }
    }
    match (flat, audio) {
        // The audio does not fit the slow motion.
        (Some(_), _) => command.arg("-an"),
        // Studio uses 128k. The X5 records approximately 190k: 256k loses less in this second encode.
        (None, Some(_)) => command.args(["-map", "2:a", "-c:a", "aac", "-b:a", "256k"]),
        (None, None) => command.args(["-map", "1:a?", "-c:a", "copy"]),
    };
    if cut {
        // Else the file keeps the copied audio from the key frame before the start, and only hides it.
        command.args(["-copypriorss", "0"]);
    }
    command
        // The global metadata (for example creation_time) of the .insv. ffmpeg copies it from input 0 only.
        .args(["-map_metadata", &metadata.to_string()])
        .args(args)
        // ffmpeg writes moov at the end. with_360_metadata moves it to the start and adds the 360 video metadata.
        .arg(ffmpeg_file(stitched));
    command
}

fn video(
    inputs: &[PathBuf],
    output: &Path,
    options: &VideoOptions,
    flow_threads: usize,
    gpu: GpuMode,
) -> Result<()> {
    for input in inputs {
        check_output(input, output)?;
    }
    let input = &inputs[0];
    if inputs.len() > 1 && options.second_lens.is_some() {
        return Err("--second-lens is for a recording of one part".into());
    }
    // The finished video becomes the output with a rename, which replaces a device or a pipe.
    if is_stream(output) {
        return Err(format!("the output {} is not a file", output.display()).into());
    }
    let output = &link_target(output)?;
    // A wrong model file stops the command here, before ffprobe and ffmpeg start.
    let seam_model = options
        .seam_model
        .as_deref()
        .map(seam_model::open)
        .transpose()?;
    let mut stitcher = Stitcher::new(trailer_of(input)?);
    check_supported(input, &stitcher)?;
    if let Some(second_lens) = &options.second_lens {
        check_different_files(second_lens, output)?;
    }
    let times_of = |file: &Path, stream: usize| {
        let mut file = BufReader::new(File::open(file).ok()?);
        video_sample_times(&mut file, stream).ok().flatten()
    };
    let mut same_times = Ok(());
    let mut parts = Vec::with_capacity(inputs.len());
    for input in inputs {
        let probe = probe(&options.ffprobe, input, options.second_lens.as_deref())?;
        let second = match &probe.second_lens {
            Some(file) => times_of(file, 0),
            None => times_of(input, 1),
        };
        let first = times_of(input, 0);
        same_times = same_times.and(lens_times_agree(first.as_deref(), second.as_deref()));
        let times = first.and_then(|times| Some(times.get(..probe.frame_count)?.to_vec()));
        parts.push(Part {
            input: input.clone(),
            frames: probe.frame_count,
            probe,
            times,
        });
    }
    // The times of all frames on the clock of the first part: a part starts one frame after the end of the part before.
    let mut video_times = Some(Vec::new());
    let mut before = 0;
    for part in &mut parts {
        let fps = part.probe.fps;
        if let Some(&last) = part.times.as_ref().and_then(|times| times.last()) {
            part.frames = (last * fps).round() as usize + 1;
        }
        video_times = video_times.zip(part.times.take()).map(|(mut all, times)| {
            all.extend(times.iter().map(|time| before as f64 / fps + time));
            all
        });
        before += part.frames;
    }
    let mut probe = joined_probe(&parts)?;
    // From here, `probe.frame_count` is the number of output frames.
    let file_frames = probe.frame_count;
    let timeline = match video_times
        .as_deref()
        .map(|times| same_times.and_then(|()| timeline(times, probe.fps)))
    {
        Some(Err(why)) => {
            eprintln!("insta360-stitch: {why}. Each frame of the recording is one output frame");
            // The duration of the file comes from the same times.
            (probe.wrong_times, probe.duration_us, video_times) = (true, None, None);
            for part in &mut parts {
                part.probe.wrong_times = true;
                part.frames = part.probe.frame_count;
            }
            None
        }
        Some(Ok(timeline)) => timeline,
        None => None,
    };
    let timeline = timeline.as_deref();
    if let Some(timeline) = timeline {
        probe.frame_count = timeline.len();
        eprintln!(
            "insta360-stitch: the recording has {file_frames} frames in the time of {}. The frame before each gap is repeated",
            timeline.len()
        );
    }
    // The motion data of all parts, with the trailers of the files as they are.
    let mut files = Vec::with_capacity(parts.len());
    for part in &parts {
        files.push((BufReader::new(open(&part.input)?), trailer_of(&part.input)?));
    }
    let mut before = parts[0].probe.frame_count;
    for (part, (_, next)) in parts.iter().zip(&files).skip(1) {
        stitcher
            .trailer
            .join_next_part(next, before, probe.fps)
            .map_err(|e| format!("cannot join {}: {e}", part.input.display()))?;
        before += part.probe.frame_count;
    }
    if let Some(next) =
        (inputs.last().and_then(|last| next_part_of(last))).filter(|next| next.exists())
    {
        eprintln!("insta360-stitch: {} is the next part of this recording: give it as one more input to have it in the video", next.display());
    }
    // The camera data has one entry for each frame of the file, or also entries of missing frames.
    let all_frames = timeline
        .zip(video_times.as_deref())
        .and_then(|(timeline, times)| {
            timeline_of_all_frames(&stitcher.trailer, times, timeline, probe.fps)
        });
    let (camera_frames, camera_timeline) = match &all_frames {
        Some((count, entries)) => (*count, Some(entries.as_slice())),
        None => (file_frames, timeline),
    };
    let trim_ms = if options.no_camera_trim {
        [0, 0]
    } else {
        stitcher.trailer.trim_ms
    };
    let (start, end) = camera_trim(
        probe.fps,
        probe.frame_count,
        trim_ms,
        options.start,
        options.end,
    );
    // Studio cuts a Bullet Time clip to the part where the camera turns (see `bullet_time_cut`).
    let cut_bullet_time = !options.no_camera_trim
        && stitcher.trailer.is_bullet_time()
        && (start.is_none() || end.is_none());
    // For an output that is narrower than two lens streams, ffmpeg scales the lenses down first (area filter).
    // Thus, the stitch does not alias, and the pipe moves less data.
    // The flat Bullet Time view comes from a stitch at the size of the lenses; --width is then the flat width.
    let flat = options.bullet_time_view.then(|| {
        let w = options.width.unwrap_or(2 * probe.lens_size);
        (w, (w * 9 / 16) & !1)
    });
    let width = match flat {
        Some(_) => 2 * probe.lens_size,
        None => options.width.unwrap_or(2 * probe.lens_size),
    };
    let lens_size = probe.lens_size.min(width / 2);
    let frames = stitcher.frame_stitcher(probe.lens_size, Some(width))?;
    let frames = match probe.is_small_copy() {
        true => frames.with_small_copy_lenses(),
        false => frames,
    }
    .with_scaled_lenses(lens_size)?;
    let frames = match options.ten_bit {
        true => frames.with_ten_bits(),
        false => frames,
    };
    let frames = match seam_model {
        Some(model) => seam_model::add(frames, model, options.seam_mix)?,
        None => frames,
    };
    let band = band_offset(&stitcher.trailer, probe.lens_size, probe.lens_height)?;
    if options.bullet_time_view && !stitcher.trailer.is_bullet_time() {
        return Err("--bullet-time-view is only for a Bullet Time clip".into());
    }
    let mode = match options.bullet_time_view {
        true => Stabilization::Off,
        false => stabilization_for(options.stabilization, stitcher.trailer.is_time_shift()),
    };
    let rolling = !options.no_rolling_shutter;
    // Lock, follow and the rolling shutter correction need the full IMU stream. Off uses the IMU window of the
    // trailer for its orientation.
    let imu = match (mode, rolling) {
        // The Bullet Time view needs the level of each frame.
        _ if options.bullet_time_view => motion_data(&mut files)?,
        (Stabilization::Off, false) if !cut_bullet_time => Imu::default(),
        // Without IMU data, the video has no stabilization (`stabilize` shows a warning), no rolling shutter
        // correction and no Bullet Time cut. A read error stops the command.
        _ => imu_or_empty(motion_data(&mut files))?,
    };
    let (mode, mut rotations) = stabilize(mode, |mode| {
        stitcher.frame_motions(&imu, camera_frames, probe.fps, mode, rolling)
    })?;
    rotations = on_timeline(rotations, camera_timeline);
    let levels = match flat.is_some() || cut_bullet_time {
        true => {
            match stitcher.frame_rotations(&imu, camera_frames, probe.fps, Stabilization::Lock) {
                // The cut is a default, not a request: without the level of the frames, the clip is not cut.
                Err(insta360_stitch::Error::Unsupported(why)) if flat.is_none() => {
                    eprintln!("insta360-stitch: {why}. The Bullet Time clip is not cut");
                    Vec::new()
                }
                levels => levels?,
            }
        }
        false => Vec::new(),
    };
    let levels = on_timeline(levels, camera_timeline);
    if flat.is_some() {
        bullet_time_rotations(&mut rotations, &levels, probe.fps);
    }
    let cut = cut_bullet_time
        .then(|| gyro_span(&stitcher.trailer))
        .flatten()
        .and_then(|span| bullet_time_cut(&levels, probe.fps, span));
    if let Some((first, last)) = cut {
        eprintln!("insta360-stitch: Bullet Time cut as Insta360 Studio: frames {first} to {last} (--no-camera-trim keeps all frames)");
    }
    let trimmed = (start, end) != (options.start, options.end);
    let range = plan_range(&probe, (start, end), trimmed, cut)?;
    // Only the frames of the range are stitched. A rotation with the rolling shutter rows needs approximately 840
    // bytes: 90 MB for each hour at 30 fps.
    if let Some(timeline) = timeline {
        start_after_gap(&mut rotations, timeline, range);
    }
    let rotations = rotations_of_range(rotations, range);
    drop(levels);
    if mode != Stabilization::Off && !uses_recorded_frame_times(&stitcher.trailer, camera_frames) {
        eprintln!("insta360-stitch: the file does not have the time of all frames, the frame times use the frame rate");
    }
    let stabilized = mode != Stabilization::Off || flat.is_some();
    let rows_corrected = (rotations.first()).is_some_and(|rotation| !rotation.rows[0].is_empty());
    if stabilized || rows_corrected {
        // A timelapse has the attitude of the camera in place of the IMU stream.
        let attitude = stitcher.trailer.attitude.iter().flatten();
        let attitude_times: Vec<f64> = attitude.map(|sample| sample.time_us).collect();
        let motion_times = if imu.is_empty() {
            &attitude_times
        } else {
            &imu.ts
        };
        let times = frame_times_us(&stitcher.trailer, camera_frames, probe.fps);
        let times = on_timeline(times, camera_timeline);
        let missing = frames_without_motion(&times, motion_times, range);
        if let Some(first) = missing.first() {
            let lost = match stabilized {
                true => "The video is not stabilized there",
                false => "The rolling shutter is not corrected there",
            };
            eprintln!("insta360-stitch: the motion data has no samples at {} of the {} frames, the first is frame {first}. {lost}", missing.len(), range.count);
        }
    }
    // A TimeShift or timelapse has its own capture time for each frame, thus a step in the video is normal there.
    if mode != Stabilization::Off && stitcher.trailer.frame_times.is_none() && all_frames.is_none()
    {
        let camera_times = frame_times_us(&stitcher.trailer, file_frames, probe.fps);
        let end = range.first + range.count;
        let end = timeline.map_or(end, |timeline| timeline[end - 1] + 1);
        if let Some(frame) = video_times
            .as_deref()
            .and_then(|video| first_unmatched_frame(video, &camera_times, probe.fps, end))
        {
            eprintln!("insta360-stitch: the time step before frame {frame} of the video is not in the camera frame times (a dropped frame?). The stabilization from this frame can be one frame early or late");
        }
    }
    drop(imu);
    let denoise = denoise_settings_for(
        options.denoise_strength,
        &stitcher.trailer,
        probe.lens_size,
        probe.fps,
    );
    // As Studio: no block denoise when the camera chip filtered the video in time.
    let denoise_on = !options.no_denoise && stitcher.trailer.studio_denoises();
    if !options.no_denoise && !denoise_on {
        eprintln!("insta360-stitch: no denoise: the camera already filtered this video in time (mctf_process_type 2), and Studio does not denoise it");
    }
    if denoise_on {
        eprintln!(
            "insta360-stitch: denoise as Studio: knee {:.1} levels, limit {} levels",
            denoise.knee, denoise.limit
        );
    }

    let defringe = options.defringe && stitcher.trailer.studio_defringes();
    if options.defringe && !defringe {
        eprintln!("insta360-stitch: no fringe filter: the camera does not ask for it in this video (remove_purple_fringing is not 2), and Studio does not filter it");
    }

    // The work folder is next to the output, not in the system temporary folder.
    // That folder can be in memory (tmpfs), and a long 8K encode can be larger than the memory.
    // Also, the stitched file can then become the output with a rename.
    let parent = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let folder = new_temp_folder(parent)?;
    let stitched = folder.join("stitched.mp4");
    let encoded = (|| -> Result<(usize, Option<usize>)> {
        // All the steps that can fail on the arguments run before ffmpeg starts: an error after the start leaves
        // the two processes running.
        let denoiser = denoise_on
            // The settings have the strength already: 1 keeps them.
            .then(|| {
                let make = match options.ten_bit {
                    true => Denoiser::with_ten_bits,
                    false => Denoiser::with_gpu,
                };
                make(frames.width(), frames.height(), 1.0, Some(denoise), gpu)
            })
            .transpose()?;
        if let Some(denoiser) = &denoiser {
            match denoiser.gpu() {
                Some(name) => eprintln!("insta360-stitch: denoise on the GPU ({name})"),
                None => eprintln!(
                    "insta360-stitch: denoise on the processor ({})",
                    // A reason from the GPU driver can have more than one line.
                    denoiser
                        .gpu_reason()
                        .unwrap_or("no GPU")
                        .replace(['\r', '\n'], " ")
                ),
            }
        }
        let defringer = defringe
            .then(|| Defringer::new(frames.width(), frames.height()))
            .transpose()?
            .map(|defringer| match options.ten_bit {
                true => defringer.with_ten_bits(),
                false => defringer,
            });
        #[cfg(feature = "gpu")]
        let on_gpu = match gpu {
            GpuMode::Auto => frames.gpu_video().map_err(|e| reason(&e)),
            GpuMode::Off => Err("--gpu off".to_string()),
        };
        #[cfg(feature = "gpu")]
        let on_gpu = match on_gpu {
            Ok(on_gpu) => {
                eprintln!(
                    "insta360-stitch: video stitch on the GPU ({})",
                    on_gpu.name()
                );
                Some(on_gpu)
            }
            Err(reason) => {
                eprintln!("insta360-stitch: video stitch on the processor ({reason})");
                None
            }
        };
        // The GPU gives the output of each frame one call later (see `pipeline`).
        #[cfg(feature = "gpu")]
        let lag = usize::from(on_gpu.is_some());
        #[cfg(not(feature = "gpu"))]
        let lag = 0;
        // The seam flow of the next frame runs on its own threads while the stitch uses the global pool. In one
        // pool, its work waits for the stitch, and the two steps do not overlap.
        let flow_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(flow_threads)
            .build()?;
        if parts.len() > 1 {
            let list = folder.join("audio.txt");
            write_audio_list(&options.ffprobe, &parts, &list)?;
            probe.audio_list = Some(list);
        }
        let audio = folder.join("audio.f32");
        let (audio_options, audio_file) = audio_source(&probe, input, range);
        let filtered = options.wind_filter
            && wind_filter::filter(
                &options.ffmpeg,
                &options.ffprobe,
                input,
                audio_file,
                &audio_options,
                &audio,
            )?;
        if options.wind_filter && !filtered {
            eprintln!("insta360-stitch: the video has no audio in the range: no wind filter");
        }
        let (mut decoders, mut before) = (Vec::new(), 0);
        for part in &parts {
            if let Some(range) = range_of_part(range, before, part.frames) {
                let command =
                    decoder_command(options, &part.probe, lens_size, band, &part.input, range);
                decoders.push((command, range.count * frames.input_frame_bytes()));
            }
            before += part.frames;
        }
        let mut decoder = Decoders::start(decoders)
            .map_err(|e| format!("cannot start {}: {e}", options.ffmpeg))?;
        let mut encoder = encoder_command(
            options,
            &probe,
            (frames.width(), frames.height()),
            flat,
            input,
            &stitched,
            range,
            filtered.then_some(audio.as_path()),
        )
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", options.ffmpeg))?;
        let encoded = BufWriter::new(encoder.stdin.take().ok_or("no encoder input")?);
        let encoded: Box<dyn Write + Send> = match defringer {
            Some(defringer) => Box::new(DefringeWriter {
                inner: encoded,
                defringer,
                pending: Vec::new(),
            }),
            None => Box::new(encoded),
        };
        let encoded: Box<dyn Write + Send> = match denoiser {
            Some(denoiser) => Box::new(DenoiseWriter::new(encoded, denoiser)),
            None => encoded,
        };

        // The colour fusion converts the frames to RGB as full-range BT.709, as the cameras record.
        let color_fusion = !options.no_color_fusion;
        // In the Bullet Time view, the seam flow made the seam less like the Studio export (Y PSNR of the seam band
        // 17.5 dB with the flow, 18.1 dB without): it pulls the stick on the seam into the image.
        let no_seam_flow = options.no_seam_flow || options.bullet_time_view;
        let radius = if no_seam_flow { 0 } else { FLOW_RADIUS };
        // Studio carries the fusion solve from frame to frame. `pipeline` prepares the frames in order.
        let fusion_history = std::sync::Mutex::new(insta360_stitch::FusionHistory::default());
        let started = std::time::Instant::now();
        let count = pipeline(
            &mut decoder,
            encoded,
            (frames.input_frame_bytes(), frames.output_frame_bytes()),
            range.count,
            (radius, lag),
            // Both run for the next frame beside the stitch of an earlier frame.
            |frame| {
                flow_pool.install(|| {
                    Ok(Prepared {
                        flow: match no_seam_flow {
                            true => None,
                            false => frames.frame_flow(frame)?,
                        },
                        fusion: match color_fusion {
                            true => Some(
                                frames.frame_fusion_after(
                                    frame,
                                    &mut fusion_history
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                                )?,
                            ),
                            false => None,
                        },
                    })
                })
            },
            |index, frame, near, mut out| {
                let flows: Vec<&FrameFlow> = near.iter().filter_map(|p| p.flow.as_ref()).collect();
                let flow = (!flows.is_empty()).then(|| FrameFlow::mean(&flows));
                // The frame itself is in the window after the frames before it (fewer at the start).
                let fusion = frame_itself(near, index, radius).and_then(|p| p.fusion.as_ref());
                #[cfg(feature = "gpu")]
                if let Some(gpu) = &on_gpu {
                    return Ok(frames.stitch_yuv420_gpu(
                        gpu,
                        &rotations[index],
                        flow.as_ref(),
                        fusion,
                        frame,
                        out,
                    )?);
                }
                frames.stitch_yuv420_full(
                    &rotations[index],
                    flow.as_ref(),
                    fusion,
                    frame,
                    &mut out,
                )?;
                Ok(Some(out))
            },
            || {
                #[cfg(feature = "gpu")]
                if let Some(gpu) = &on_gpu {
                    return Ok(frames.finish_gpu(gpu)?);
                }
                Ok(None)
            },
        );
        // Stop the decoder if the stitch stopped early. Its exit status is then not an error.
        let count = match count {
            Ok(count) => count,
            Err(error) => {
                decoder.stop();
                // An encoder that stopped is the cause, not the closed pipe that the stitch then sees.
                let status = encoder.wait()?;
                if !status.success() {
                    return Err(format!("the ffmpeg encoder exited with {status}").into());
                }
                if encoder_stopped(&*error) {
                    return Err("the ffmpeg encoder stopped before the last frame".into());
                }
                return Err(error);
            }
        };
        let decoder_status = if count < range.count {
            Some(decoder.now.process.wait()?)
        } else {
            decoder.stop();
            None
        };
        let encoder_status = encoder.wait()?;
        eprintln!(
            "\rframe {count}/{} in {:.1} s",
            range.count,
            started.elapsed().as_secs_f64()
        );
        if let Some(status) = decoder_status.filter(|status| !status.success()) {
            // A decoder that the system stopped for lack of memory gives signal 9 (SIGKILL).
            return Err(format!("the ffmpeg decoder exited with {status}").into());
        }
        if !encoder_status.success() {
            return Err(format!("the ffmpeg encoder exited with {encoder_status}").into());
        }
        if count == 0 {
            return Err("the decoder gave no frames".into());
        }
        // The decoder works ahead of its output: the damage is after this frame.
        let damaged = decoder
            .damage()
            .map(|bytes| range.first + bytes / frames.input_frame_bytes());
        Ok((count, damaged))
    })();
    // After an error here, the folder stays: it has the finished video.
    let mut kept = None;
    if let Ok((count, damaged)) = &encoded {
        let video = match flat {
            Some(_) => stitched,
            None => with_360_metadata(&stitched)?,
        };
        // A video of a damaged recording does not replace the video of an earlier run.
        if (*count < range.count || damaged.is_some()) && output.exists() {
            kept = Some(video);
        } else {
            move_video(&video, output)?;
        }
    }
    if kept.is_none() {
        std::fs::remove_dir_all(&folder).ok();
    }
    let (count, damaged) = encoded?;
    let result = |has: &str| match &kept {
        Some(video) => format!(
            "The file {} of an earlier run did not change: the new video is in {}. It has {has}",
            output.display(),
            video.display()
        ),
        None => format!("The output has {has}"),
    };
    if count < range.count {
        return Err(format!(
            "the decoder gave {count} of {} frames: the recording is damaged or not complete. {}",
            range.count,
            result("only these frames")
        )
        .into());
    }
    if let Some(frame) = damaged {
        return Err(format!(
            "the recording is damaged after frame {frame} ({:.2} s). The damage starts in the next second or two. {}",
            frame as f64 / probe.fps,
            result("all the frames: a damaged frame shows the nearest good picture")
        )
        .into());
    }
    Ok(())
}

/// The output direction -> camera rotation of the Bullet Time view when the world up is camera -z: the centre of the
/// stitched frame (output -z) looks along the stick (camera -y), and its top (output +y) is camera -z. We fitted the
/// Studio export of a Bullet Time clip: its view was 0.4 degrees from camera -y. Its top is the world up as seen
/// along the stick (see `bullet_time_view`).
const BULLET_TIME_VIEW: Mat3 = [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, -1.0, 0.0]];
/// The horizontal field of view of the flat Bullet Time view, a stereographic projection. The Studio view is a
/// virtual camera behind the centre of the sphere (its View panel shows 76.0 and 0.94). A fit of the Studio export:
/// the stereographic projection (camera at distance 1) with 143 degrees is 0.06 dB from the best distance (Y PSNR
/// 18.1 dB; a rectilinear view: 15.3 dB). ffmpeg v360 has no projection with other distances.
const BULLET_TIME_H_FOV: f64 = 143.0;
/// The frame rate of a flat Bullet Time video, as the Studio export.
const BULLET_TIME_RATE: &str = "30000/1001";
/// The Studio view follows a smoothed stick direction: a Gaussian with this sigma (seconds) fitted the direction of
/// the Studio export (pitch error 0.40 -> 0.15 degrees, correlation 0.92; yaw error 0.69 -> 0.53 degrees).
const BULLET_TIME_SMOOTHING_S: f64 = 0.11;

/// The vertical field of view of a stereographic view of `width` x `height` with `BULLET_TIME_H_FOV` (ffmpeg v360:
/// the image is tan(fov / 4) wide).
fn bullet_time_v_fov(width: usize, height: usize) -> f64 {
    let half = (BULLET_TIME_H_FOV / 4.0).to_radians().tan() * height as f64 / width as f64;
    4.0 * half.atan().to_degrees()
}

/// The Bullet Time view of a frame with the level rotation `level` (output -> camera, as `--stabilization lock`): it
/// looks along `forward` (camera coordinates, approximately the stick: camera -y), and its top is the world up as
/// seen along `forward`. Thus, the horizon does not turn in the image. In the Studio export of a Bullet Time clip,
/// the roll of the image followed the tilt of the camera with a factor of 0.98 (correlation 0.90 on 181 frames). If
/// the view is vertical, the top is camera -z.
fn bullet_time_view(level: &Mat3, forward: &[f64; 3]) -> Mat3 {
    let world_up = apply(level, &[0.0, 1.0, 0.0]);
    let along = dot(&world_up, forward);
    let up = std::array::from_fn(|i| world_up[i] - along * forward[i]);
    if norm(&up) < 1e-6 {
        return BULLET_TIME_VIEW;
    }
    let up = normalize(&up);
    let right = cross(forward, &up);
    std::array::from_fn(|i| [right[i], up[i], -forward[i]])
}

/// The view direction of each frame in camera coordinates: the stick direction (camera -y) in the world, smoothed
/// with a Gaussian of `sigma` frames (the ends repeat).
fn bullet_time_forwards(levels: &[Mat3], sigma: f64) -> Vec<[f64; 3]> {
    let stick: Vec<[f64; 3]> = levels
        .iter()
        .map(|level| apply(&transpose(level), &[0.0, -1.0, 0.0]))
        .collect();
    let reach = (4.0 * sigma).ceil() as isize;
    let last = stick.len() as isize - 1;
    levels
        .iter()
        .enumerate()
        .map(|(k, level)| {
            let mut sum = [0.0; 3];
            for d in -reach..=reach {
                let w = (-0.5 * (d as f64 / sigma.max(1e-9)).powi(2)).exp();
                let s = stick[(k as isize + d).clamp(0, last) as usize];
                (0..3).for_each(|i| sum[i] += w * s[i]);
            }
            apply(level, &normalize(&sum))
        })
        .collect()
}

/// Keeps only the rotations of the frames of `range`. The rotation of the frame `range.first + i` is then at `i`.
fn rotations_of_range<T>(mut rotations: Vec<T>, range: FrameRange) -> Vec<T> {
    rotations.truncate(range.first + range.count);
    rotations.drain(..range.first.min(rotations.len()));
    rotations.shrink_to_fit();
    rotations
}

/// Turns the rotations of `--stabilization off` into the Bullet Time view of each frame (`levels`: the rotations of
/// `--stabilization lock`, `fps`: the frame rate of the clip). The rolling shutter rotations keep their change in the
/// frame.
fn bullet_time_rotations(rotations: &mut [FrameRotation], levels: &[Mat3], fps: f64) {
    let forwards = bullet_time_forwards(levels, BULLET_TIME_SMOOTHING_S * fps);
    for ((rotation, level), forward) in rotations.iter_mut().zip(levels).zip(&forwards) {
        let view = bullet_time_view(level, forward);
        let fix = mul(&transpose(&rotation.centre), &view);
        rotation.centre = view;
        for rows in &mut rotation.rows {
            for row in rows.iter_mut() {
                *row = mul(row, &fix);
            }
        }
    }
}

/// Adds the 360 video metadata to the ffmpeg output `stitched`, in a new file in the same folder, and gives that
/// file. Thus an output that cannot be written (a file that is in use, a long name) does not lose the metadata.
/// If `stitched` is not an MP4 file that can have the metadata, the function gives `stitched`: the video is correct,
/// but players show it flat. A different error (a full disk) is an error: the CLI has no command that adds the
/// metadata later.
fn with_360_metadata(stitched: &Path) -> Result<PathBuf> {
    let finished = stitched.with_file_name("finished.mp4");
    match write_spherical_mp4_file(stitched, &finished) {
        Ok(()) => {
            std::fs::remove_file(stitched).ok();
            Ok(finished)
        }
        Err(insta360_stitch::Error::Unsupported(why)) => {
            eprintln!("insta360-stitch: the output has no 360 video metadata: {why}");
            Ok(stitched.to_path_buf())
        }
        Err(error) => Err(format!(
            "cannot add the 360 video metadata: {error}. The video without it is in {}",
            stitched.display()
        )
        .into()),
    }
}

/// Moves the finished video to `output`. The error tells where the video is.
fn move_video(stitched: &Path, output: &Path) -> Result<()> {
    std::fs::rename(stitched, output).map_err(|error| {
        format!(
            "cannot move the finished video to {}: {error}. The video is in {}",
            output.display(),
            stitched.display()
        )
        .into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use insta360_stitch::math::IDENTITY;
    use insta360_stitch::{stitch_photo, Lens};

    /// [`pipeline`] with a stitch that gives each output at once.
    fn pipeline_at_once<P: Send>(
        decoded: impl Read + Send,
        encoded: impl Write + Send,
        bytes: (usize, usize),
        limit: usize,
        radius: usize,
        prepare: impl Fn(&[u8]) -> insta360_stitch::Result<P> + Sync,
        stitch: impl Fn(usize, &[u8], &[&P], &mut [u8]) -> Result<()>,
    ) -> Result<usize> {
        pipeline(
            decoded,
            encoded,
            bytes,
            limit,
            (radius, 0),
            prepare,
            |index, frame, near, mut out| {
                stitch(index, frame, near, &mut out)?;
                Ok(Some(out))
            },
            || Ok(None),
        )
    }

    /// A small test model with two identical lenses, and a photo of `width` x `height` pixels for it.
    fn test_photo(width: usize, height: usize) -> (LensModel, Vec<u8>) {
        let pixels: Vec<u8> = (0..width * height * 3)
            .map(|i| (i * 7 % 251) as u8)
            .collect();
        let lens = Lens {
            rotation: IDENTITY,
            cx: 64.0,
            cy: 64.0,
            radius: 64.0,
            mei: None,
        };
        let model = LensModel {
            lenses: [lens, lens],
            coefficients: [0.0, 0.03159, -8.415e-5, 2.201e-6, -1.284e-8],
            half_fov: 100.0,
            level: IDENTITY,
            blend: None,
        };
        (model, pixels)
    }

    #[test]
    fn only_the_rotations_of_the_range_stay() {
        let range = |first, count| FrameRange {
            first,
            count,
            repeat_last: 1,
        };
        let kept = rotations_of_range((0..10).collect::<Vec<u32>>(), range(3, 4));
        assert_eq!(
            (kept.as_slice(), kept.capacity()),
            ([3, 4, 5, 6].as_slice(), 4)
        );
        assert_eq!(
            rotations_of_range((0..10).collect::<Vec<u32>>(), range(0, 10)),
            (0..10).collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_stripes_of_a_photo_give_the_picture_of_one_encode() {
        // 150 rows: two full bands of BAND_ROWS and a short band, whose last stripe is not full.
        let (width, height) = (300, 150);
        let (model, pixels) = test_photo(width, height);
        let source = Image {
            width,
            height,
            channels: 3,
            data: &pixels,
        };
        let stitched = stitch_photo(&source, &model).unwrap();
        let seam = PhotoSeam::new(&source, &model).unwrap();
        // Quality 80 has half the colour pixels, and stripes of 16 rows.
        for (quality, restarts) in [(80, 9), (95, 18)] {
            let mut one = Vec::new();
            Encoder::new(&mut one, quality)
                .encode(&stitched, width as u16, height as u16, ColorType::Rgb)
                .unwrap();
            let mut stripes = Vec::new();
            std::thread::scope(|scope| {
                let rows = Rows::stitched(scope, source, &model, &seam);
                encode_panorama(&mut stripes, rows, quality, None).unwrap();
            });
            let markers: Vec<u8> = stripes[frame_and_data(&stripes).1..]
                .windows(2)
                .filter(|w| w[0] == 0xff && (0xd0..0xd8).contains(&w[1]))
                .map(|w| w[1] - 0xd0)
                .collect();
            assert_eq!(markers, (0..restarts).map(|i| i % 8).collect::<Vec<u8>>());
            let decode = |jpeg: &[u8]| image::load_from_memory(jpeg).unwrap().to_rgb8();
            assert!(decode(&stripes) == decode(&one), "quality {quality}");
        }
    }

    #[test]
    fn a_stitch_error_stops_the_photo_and_leaves_no_file() {
        let (width, height) = (256, 128);
        let (model, pixels) = test_photo(width, height);
        let good = Image {
            width,
            height,
            channels: 3,
            data: &pixels,
        };
        let seam = PhotoSeam::new(&good, &model).unwrap();
        // One byte short: the stitch of the first band fails.
        let bad = Image {
            data: &pixels[1..],
            ..good
        };
        let folder = new_temp_folder(&std::env::temp_dir()).unwrap();
        let output = folder.join("pano.jpg");
        let result = std::thread::scope(|scope| {
            write_panorama_jpeg(&output, Rows::stitched(scope, bad, &model, &seam), 90, None)
        });
        let error = result.unwrap_err().to_string();
        assert!(error.contains("image data does not match"), "{error}");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn a_stitch_error_comes_before_the_write_error_that_follows_it() {
        /// Fails each write after the SOS segment: the encoder has then read rows.
        struct FailsInTheScan(Vec<u8>);
        impl Write for FailsInTheScan {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                match self.0.windows(2).position(|w| w == [0xff, 0xda]) {
                    Some(sos) if self.0.len() >= sos + 14 => {
                        Err(std::io::Error::other("disk full"))
                    }
                    _ => {
                        self.0.extend_from_slice(bytes);
                        Ok(bytes.len())
                    }
                }
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (width, height) = (256, 128);
        let (model, pixels) = test_photo(width, height);
        let good = Image {
            width,
            height,
            channels: 3,
            data: &pixels,
        };
        let seam = PhotoSeam::new(&good, &model).unwrap();
        let encode = |source| {
            std::thread::scope(|scope| {
                let rows = Rows::stitched(scope, source, &model, &seam);
                encode_panorama(FailsInTheScan(Vec::new()), rows, 90, None)
                    .unwrap_err()
                    .to_string()
            })
        };
        // A good photo: the write error.
        let error = encode(good);
        assert!(error.contains("disk full"), "{error}");
        // One byte short: the stitch of the first band fails, then the write fails.
        let error = encode(Image {
            data: &pixels[1..],
            ..good
        });
        assert!(error.contains("image data does not match"), "{error}");
    }

    #[test]
    fn the_stitch_thread_stops_when_the_encoder_stops_early() {
        let (width, height) = (512, 256);
        let (model, pixels) = test_photo(width, height);
        let source = Image {
            width,
            height,
            channels: 3,
            data: &pixels,
        };
        let seam = PhotoSeam::new(&source, &model).unwrap();
        // The scope waits for the stitch thread. It must not wait for ever when the rows are dropped.
        std::thread::scope(|scope| {
            let rows = Rows::stitched(scope, source, &model, &seam);
            let error = rows.for_each_band(|_| Err("disk full".into())).unwrap_err();
            assert_eq!(error.to_string(), "disk full");
        });
    }

    /// A new, empty folder for one test.
    fn test_folder(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("insta360-cli-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&folder).ok();
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn make_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&((8 + body.len()) as u32).to_be_bytes()[..], kind, body].concat()
    }

    /// A minimal MP4 file as ffmpeg writes it without faststart: ftyp, mdat, then moov with one video track.
    fn minimal_mp4() -> Vec<u8> {
        let full = |kind: &[u8; 4], body: &[u8]| make_box(kind, &[&[0u8; 4][..], body].concat());
        let ftyp = make_box(b"ftyp", b"isom\0\0\x02\0isomiso2");
        let mdat = make_box(b"mdat", b"VIDEO-ONE");
        let entry = make_box(b"avc1", &[0u8; 78]);
        let stsd = full(b"stsd", &[&1u32.to_be_bytes()[..], &entry].concat());
        let offset = (ftyp.len() as u32 + 8).to_be_bytes();
        let stco = full(b"stco", &[&1u32.to_be_bytes()[..], &offset].concat());
        let hdlr = full(b"hdlr", &[&[0u8; 4][..], b"vide", &[0u8; 13]].concat());
        let minf = make_box(b"minf", &make_box(b"stbl", &[stsd, stco].concat()));
        let trak = make_box(b"trak", &make_box(b"mdia", &[hdlr, minf].concat()));
        [ftyp, mdat, make_box(b"moov", &trak)].concat()
    }

    /// The last step of `video` for a 360 video.
    fn finish_video(stitched: &Path, output: &Path) -> Result<()> {
        move_video(&with_360_metadata(stitched)?, output)
    }

    #[test]
    fn finish_video_keeps_the_encode_when_the_metadata_step_fails() {
        let folder = test_folder("finish");
        let (stitched, output) = (folder.join("stitched.mp4"), folder.join("out.mp4"));
        std::fs::write(&stitched, minimal_mp4()).unwrap();
        finish_video(&stitched, &output).unwrap();
        let out = std::fs::read(&output).unwrap();
        assert!(out.windows(4).any(|w| w == b"sv3d"));

        // The metadata step refuses this file. The encode must become the output, not disappear.
        std::fs::write(&stitched, b"an encode that is not a usual MP4 file").unwrap();
        finish_video(&stitched, &output).unwrap();
        assert_eq!(
            std::fs::read(&output).unwrap(),
            b"an encode that is not a usual MP4 file"
        );
        assert!(!stitched.exists());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn finish_video_keeps_the_360_metadata_when_the_output_cannot_be_written() {
        let folder = test_folder("finish-kept");
        let (stitched, output) = (folder.join("stitched.mp4"), folder.join("out.mp4"));
        // A folder at the output: the move fails, as for an output that a player has open.
        std::fs::create_dir(&output).unwrap();
        std::fs::write(&stitched, minimal_mp4()).unwrap();
        let error = finish_video(&stitched, &output).unwrap_err().to_string();
        let kept = folder.join("finished.mp4");
        assert!(error.contains(&*kept.to_string_lossy()), "{error}");
        let video = std::fs::read(&kept).unwrap();
        assert!(video.windows(4).any(|w| w == b"sv3d"));
        assert!(!stitched.exists());

        // An error of the disk does not mean that the file cannot have the metadata: the older output must stay.
        std::fs::remove_dir(&output).unwrap();
        std::fs::write(&output, b"older").unwrap();
        std::fs::remove_file(&kept).unwrap();
        std::fs::create_dir(&kept).unwrap();
        std::fs::write(&stitched, minimal_mp4()).unwrap();
        let error = finish_video(&stitched, &output).unwrap_err().to_string();
        assert!(error.contains(&*stitched.to_string_lossy()), "{error}");
        assert_eq!(std::fs::read(&output).unwrap(), b"older");
        assert!(stitched.exists());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_file_that_is_not_there_gives_an_error_with_its_path() {
        let folder = test_folder("no-file");
        let (input, output) = (folder.join("no-such.insp"), folder.join("out.jpg"));
        for error in [
            gpx(&input, &output, false).unwrap_err(),
            preview(&input, &output).unwrap_err(),
            decode_photo(&input, &mut Vec::new()).unwrap_err(),
            write_atomically(&folder.join("no-such/out.jpg"), |_| Ok(())).unwrap_err(),
            new_temp_folder(&folder.join("no-such")).unwrap_err(),
        ] {
            assert!(error.to_string().contains("no-such"), "{error}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_file_without_a_trailer_gives_an_error_with_its_path() {
        let folder = test_folder("cut");
        let (whole, output) = (folder.join("whole.insp"), folder.join("out.jpg"));
        let fixture = include_bytes!("../../../tests/fixtures/synthetic_x5.insp");
        std::fs::write(&whole, fixture).unwrap();
        let cut = folder.join("cut.insp");
        std::fs::write(&cut, &fixture[..fixture.len() - 1000]).unwrap();
        let photo = |input: &Path, level: Option<&Path>, bracket: &[PathBuf]| {
            photo(input, &output, 95, level, bracket, GpuMode::Off).unwrap_err()
        };
        for error in [
            info(&cut).unwrap_err(),
            gpx(&cut, &output, false).unwrap_err(),
            preview(&cut, &output).unwrap_err(),
            photo(&cut, None, &[]),
            photo(&whole, Some(&cut), &[]),
            photo(&whole, None, &[whole.clone(), cut.clone()]),
            video(
                std::slice::from_ref(&cut),
                &output,
                &test_video_options(),
                1,
                GpuMode::Off,
            )
            .unwrap_err(),
        ] {
            let error = error.to_string();
            assert!(error.contains("cut.insp"), "{error}");
            assert!(error.contains("a copy that did not finish"), "{error}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_camera_that_is_not_supported_gives_that_reason_before_an_error_of_its_pictures() {
        let folder = test_folder("other-camera");
        let fixture = include_bytes!("../../../tests/fixtures/synthetic_x5.insp");
        let tail = &fixture[fixture.len() - insta360_stitch::TAIL_LENGTH..];
        let length = insta360_stitch::trailer_length(tail, fixture.len() as u64).unwrap() as usize;
        // One square picture, and the trailer with a different lens type (the low byte of the last number).
        let mut file = Vec::new();
        Encoder::new(&mut file, 90)
            .encode(&[0; 16 * 16 * 3], 16, 16, ColorType::Rgb)
            .unwrap();
        file.extend(&fixture[fixture.len() - length..]);
        let x5 = folder.join("x5.insp");
        std::fs::write(&x5, &file).unwrap();
        let at = file.windows(5).position(|w| w == b"_1137").unwrap();
        file[at..][..5].copy_from_slice(b"_1121");
        let other = folder.join("other.insp");
        std::fs::write(&other, &file).unwrap();

        let output = folder.join("out.jpg");
        let whole = folder.join("whole.insp");
        std::fs::write(&whole, fixture).unwrap();
        let photo = |input: &Path, bracket: &[PathBuf]| {
            photo(input, &output, 95, None, bracket, GpuMode::Off)
                .unwrap_err()
                .to_string()
        };
        for error in [
            photo(&other, &[]),
            photo(&whole, &[whole.clone(), other.clone()]),
            // ffprobe finds no lens streams in this file.
            video(
                std::slice::from_ref(&other),
                &output,
                &test_video_options(),
                1,
                GpuMode::Off,
            )
            .unwrap_err()
            .to_string(),
        ] {
            assert!(error.contains("unsupported lens type 97"), "{error}");
            assert!(error.contains("other.insp"), "{error}");
        }
        assert!(photo(&x5, &[]).contains("layout 16x16"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn an_output_that_cannot_be_written_gives_an_error_with_its_path() {
        let folder = test_folder("in-use");
        let output = folder.join("out.jpg");
        // A folder at the output: the rename fails, as for a file that another program has open.
        let error = write_atomically(&output, |_| Ok(std::fs::create_dir(&output)?)).unwrap_err();
        assert!(error.to_string().contains("out.jpg"), "{error}");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        std::fs::remove_dir(&output).unwrap();
        // A full disk, and an error that does not come from the output.
        let full = || std::io::Error::from(std::io::ErrorKind::StorageFull);
        let error = write_atomically(&output, |_| Err(full().into())).unwrap_err();
        assert!(error.to_string().contains("out.jpg"), "{error}");
        let error = write_atomically(&output, |_| Err("no frame".into())).unwrap_err();
        assert_eq!(error.to_string(), "no frame");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn nul_is_a_device_and_not_a_file() {
        for name in ["NUL", "nul", r"some-folder\NUL", r"\\.\NUL"] {
            assert!(is_stream(Path::new(name)), "{name}");
        }
        assert!(!is_stream(Path::new("annul.mp4")));
        write_atomically(Path::new("NUL"), |out| Ok(out.write_all(b"new")?)).unwrap();
        let input = Path::new("no-such.insv");
        let error = video(
            &[input.to_path_buf()],
            Path::new("NUL"),
            &test_video_options(),
            1,
            GpuMode::Off,
        );
        let error = error.unwrap_err().to_string();
        assert!(error.contains("the output NUL is not a file"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_stays_a_link_and_a_video_does_not_replace_a_device() {
        let folder = test_folder("link");
        let (file, link) = (folder.join("file.jpg"), folder.join("link.jpg"));
        std::fs::write(&file, b"old").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        write_atomically(&link, |out| Ok(out.write_all(b"new")?)).unwrap();
        assert!(link.is_symlink());
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert_eq!(link_target(&link).unwrap(), file.canonicalize().unwrap());
        assert_eq!(link_target(&file).unwrap(), file);
        // The rename goes to the file of the link: a link to a recording is as the recording.
        let (recording, to_recording) = (folder.join("VID_2.insv"), folder.join("play.mp4"));
        std::fs::write(&recording, b"recording").unwrap();
        std::os::unix::fs::symlink(&recording, &to_recording).unwrap();
        let input = folder.join("VID_1.insv");
        std::fs::write(&input, b"input").unwrap();
        let error = check_output(&input, &to_recording).unwrap_err().to_string();
        assert!(error.contains("the extension of a camera file"), "{error}");
        // A link without a file (for example, a network folder that is not there) stays.
        let dangling = folder.join("dangling.jpg");
        std::os::unix::fs::symlink(folder.join("no-such/out.jpg"), &dangling).unwrap();
        let error = write_atomically(&dangling, |_| Ok(())).unwrap_err();
        assert!(error.to_string().contains("dangling.jpg"), "{error}");
        assert!(dangling.is_symlink());
        // `video` renames a file to the output: as root, this replaced /dev/null.
        let input = folder.join("no-such.insv");
        let options = test_video_options();
        let error = video(&[input], Path::new("/dev/null"), &options, 1, GpuMode::Off);
        let error = error.unwrap_err().to_string();
        assert!(
            error.contains("the output /dev/null is not a file"),
            "{error}"
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn an_output_to_an_open_file_keeps_what_is_in_it() {
        // As `gpx a.insv /dev/stdout >> all.gpx`: the shell has the file open.
        let folder = test_folder("open-file");
        let all = folder.join("all.gpx");
        std::fs::write(&all, b"first ").unwrap();
        let open = std::fs::OpenOptions::new().append(true).open(&all).unwrap();
        let fd = std::os::fd::AsRawFd::as_raw_fd(&open);
        for output in [format!("/dev/fd/{fd}"), format!("/proc/self/fd/{fd}")] {
            write_atomically(Path::new(&output), |out| Ok(out.write_all(b"next ")?)).unwrap();
        }
        assert_eq!(std::fs::read(&all).unwrap(), b"first next next ");
        // `video` cannot replace it.
        let output = PathBuf::from(format!("/dev/fd/{fd}"));
        let input = folder.join("no-such.insv");
        let error = video(&[input], &output, &test_video_options(), 1, GpuMode::Off);
        let error = error.unwrap_err().to_string();
        assert!(error.contains("is not a file"), "{error}");
        // A usual file in memory.
        assert!(!is_stream(Path::new("/dev/shm/out.jpg")));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_bracket_of_three_photos_is_merged_and_a_bracket_of_two_is_refused() {
        let folder = test_folder("bracket");
        let photo_file = folder.join("IMG_1.insp");
        std::fs::write(
            &photo_file,
            include_bytes!("../../../tests/fixtures/synthetic_x5.insp"),
        )
        .unwrap();
        let out = folder.join("merged.jpg");
        let others = [photo_file.clone(), photo_file.clone()];
        photo(&photo_file, &out, 95, None, &others, GpuMode::Auto).unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() > 0);
        let two = folder.join("two.jpg");
        let error = photo(&photo_file, &two, 95, None, &others[..1], GpuMode::Auto).unwrap_err();
        assert!(error.to_string().contains("2 exposures"), "{error}");
        assert!(!two.exists());
        let error = photo(
            &photo_file,
            &out,
            95,
            None,
            &[out.clone(), photo_file.clone()],
            GpuMode::Auto,
        )
        .unwrap_err();
        assert!(error.to_string().contains("--bracket"), "{error}");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// The synthetic photo with other pixels (`change` gives each value), an EXIF segment and other gravity.
    fn photo_file_with(
        path: &Path,
        change: impl Fn(u8) -> u8,
        exif: Option<&[u8]>,
        gravity_on_x: bool,
    ) {
        let fixture = include_bytes!("../../../tests/fixtures/synthetic_x5.insp");
        let tail = &fixture[fixture.len() - insta360_stitch::TAIL_LENGTH..];
        let trailer = insta360_stitch::trailer_length(tail, fixture.len() as u64).unwrap() as usize;
        let (jpeg, trailer) = fixture.split_at(fixture.len() - trailer);
        let decoded = image::load_from_memory(jpeg).unwrap().into_rgb8();
        let pixels: Vec<u8> = decoded.as_raw().iter().map(|&v| change(v)).collect();
        let mut encoded = Vec::new();
        Encoder::new(&mut encoded, 95)
            .encode(
                &pixels,
                decoded.width() as u16,
                decoded.height() as u16,
                ColorType::Rgb,
            )
            .unwrap();
        let mut file = encoded[..2].to_vec();
        if let Some(exif) = exif {
            file.extend([0xff, 0xe1]);
            file.extend(((exif.len() + 2) as u16).to_be_bytes());
            file.extend(exif);
        }
        file.extend(&encoded[2..]);
        let mut trailer = trailer.to_vec();
        if gravity_on_x {
            // The two IMU samples of the fixture have 1 g on the z axis: time (8 bytes), then x, y and z.
            let first = 1_000_000u64.to_le_bytes();
            let at = trailer.windows(8).position(|w| w == first).unwrap();
            for sample in [at, at + 20] {
                trailer[sample + 8..][..2].copy_from_slice(&(32768u16 - 1024).to_le_bytes());
                trailer[sample + 12..][..2].copy_from_slice(&32768u16.to_le_bytes());
            }
        }
        file.extend(trailer);
        std::fs::write(path, file).unwrap();
    }

    #[test]
    fn a_bracket_gives_the_merged_photo_and_not_one_of_its_exposures() {
        let folder = test_folder("bracket-merge");
        let exposures = ["dark.insp", "middle.insp", "light.insp"].map(|name| folder.join(name));
        photo_file_with(&exposures[0], |v| v / 4, None, false);
        photo_file_with(&exposures[1], |v| v, None, false);
        photo_file_with(&exposures[2], |v| v / 2 + 128, None, false);
        let stitched = |input: &Path, others: &[PathBuf]| {
            let out = folder.join("out.jpg");
            photo(input, &out, 95, None, others, GpuMode::Off).unwrap();
            std::fs::read(&out).unwrap()
        };
        let merged = stitched(&exposures[1], &[exposures[0].clone(), exposures[2].clone()]);
        for exposure in &exposures {
            assert!(merged != stitched(exposure, &[]), "{}", exposure.display());
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_output_photo_keeps_the_exif_of_the_input() {
        let folder = test_folder("photo-exif");
        let (input, out) = (folder.join("IMG_1.insp"), folder.join("out.jpg"));
        // A TIFF header with an empty directory.
        let exif: &[u8] = b"Exif\0\0MM\0*\0\0\0\x08\0\0\0\0\0\0";
        photo_file_with(&input, |v| v, Some(exif), false);
        assert_eq!(exif_segment(open(&input).unwrap()), Some(exif.to_vec()));
        photo(&input, &out, 95, None, &[], GpuMode::Off).unwrap();
        assert_eq!(exif_segment(open(&out).unwrap()), Some(exif.to_vec()));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_denoise_strength_multiplies_the_knee_and_the_limit() {
        let fixture = include_bytes!("../../../tests/fixtures/synthetic_x5.insp");
        let trailer = read_trailer(&mut std::io::Cursor::new(&fixture[..])).unwrap();
        let usual = denoise_settings_for(None, &trailer, 3840, 30.0);
        let half = denoise_settings_for(Some(0.5), &trailer, 3840, 30.0);
        assert!(usual.limit >= 2 && usual.knee > 0.0);
        assert_eq!(half.knee, usual.knee * 0.5);
        assert_eq!(half.limit, (usual.limit as f32 * 0.5).round() as i32);
    }

    #[test]
    fn a_damaged_photo_is_stitched_and_gives_an_error() {
        let folder = test_folder("damaged-photo");
        let fixture = include_bytes!("../../../tests/fixtures/synthetic_x5.insp");
        let tail = &fixture[fixture.len() - insta360_stitch::TAIL_LENGTH..];
        let trailer = insta360_stitch::trailer_length(tail, fixture.len() as u64).unwrap() as usize;
        let trailer = &fixture[fixture.len() - trailer..];
        let (width, height) = (256, 128);
        let (_, pixels) = test_photo(width, height);
        let mut jpeg = Vec::new();
        Encoder::new(&mut jpeg, 90)
            .encode(&pixels, width as u16, height as u16, ColorType::Rgb)
            .unwrap();
        let write = |name: &str, jpeg: &[u8]| {
            let path = folder.join(name);
            std::fs::write(&path, [jpeg, trailer].concat()).unwrap();
            path
        };
        let good = write("good.insp", &jpeg);
        // The second half of the picture data is not there, as in a copy that did not finish.
        let cut = write("cut.insp", &jpeg[..jpeg.len() / 2]);
        let out = folder.join("out.jpg");
        photo(&good, &out, 90, None, &[], GpuMode::Off).unwrap();
        std::fs::remove_file(&out).unwrap();
        let error = photo(&cut, &out, 90, None, &[], GpuMode::Off).unwrap_err();
        let error = error.to_string();
        assert!(
            error.contains("damaged") && error.contains("cut.insp"),
            "{error}"
        );
        // The output has the part of the photo that the decoder could read.
        assert!(std::fs::metadata(&out).unwrap().len() > 0);
        // The error is about the first damaged photo, although the photos are decoded at the same time.
        let last = write("last.insp", &jpeg[..jpeg.len() / 2]);
        let others = [good.clone(), cut, last];
        let error = photo(&good, &out, 90, None, &others, GpuMode::Off).unwrap_err();
        assert!(error.to_string().contains("cut.insp"), "{error}");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_level_from_photo_gives_the_level_and_must_be_a_usable_other_file() {
        let folder = test_folder("level-from");
        let photo_file = folder.join("IMG_1.insp");
        std::fs::write(
            &photo_file,
            include_bytes!("../../../tests/fixtures/synthetic_x5.insp"),
        )
        .unwrap();
        let (plain, same) = (folder.join("plain.jpg"), folder.join("same.jpg"));
        photo(&photo_file, &plain, 95, None, &[], GpuMode::Auto).unwrap();
        // The photo as its own reference gives its own level, thus the same output.
        photo(
            &photo_file,
            &same,
            95,
            Some(&photo_file),
            &[],
            GpuMode::Auto,
        )
        .unwrap();
        assert_eq!(
            std::fs::read(&plain).unwrap(),
            std::fs::read(&same).unwrap()
        );
        let not_a_photo = folder.join("note.txt");
        std::fs::write(&not_a_photo, b"not an Insta360 file").unwrap();
        let out = folder.join("out.jpg");
        assert!(photo(
            &photo_file,
            &out,
            95,
            Some(&not_a_photo),
            &[],
            GpuMode::Auto
        )
        .is_err());
        assert!(!out.exists());
        let error = photo(&photo_file, &out, 95, Some(&out), &[], GpuMode::Auto)
            .unwrap_err()
            .to_string();
        assert!(error.contains("--level-from"), "{error}");
        // A reference photo of a camera on its side gives a different level, thus a different picture.
        let (on_its_side, tilted) = (folder.join("IMG_2.insp"), folder.join("tilted.jpg"));
        photo_file_with(&on_its_side, |v| v, None, true);
        photo(
            &photo_file,
            &tilted,
            95,
            Some(&on_its_side),
            &[],
            GpuMode::Auto,
        )
        .unwrap();
        assert!(std::fs::read(&plain).unwrap() != std::fs::read(&tilted).unwrap());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_timeline_repeats_the_frame_before_a_gap() {
        let times = |places: &[f64]| -> Vec<f64> { places.iter().map(|p| p / 30.0).collect() };
        // Each frame of the file is one output frame, also when a time is one tick late.
        assert_eq!(
            timeline(&times(&[0.0, 1.0, 2.001, 3.0]), 30.0).unwrap(),
            None
        );
        assert_eq!(timeline(&[], 30.0).unwrap(), None);
        let gap = timeline(&times(&[0.0, 1.0, 4.0, 5.0]), 30.0)
            .unwrap()
            .unwrap();
        assert_eq!(gap, [0, 1, 1, 1, 2, 3]);
        assert_eq!(on_timeline(vec!['a', 'b', 'c', 'd'], Some(&gap)).len(), 6);
        assert!(on_timeline(Vec::<u8>::new(), Some(&gap)).is_empty());
        // A wrong time in the file does not give an output without end.
        assert!(timeline(&times(&[0.0, 1000.0]), 30.0).is_err());
    }

    #[test]
    fn a_band_stream_is_padded_to_a_square_at_its_row() {
        let line =
            |w: u32, h: u32| format!("width={w}|height={h}|r_frame_rate=120/1|nb_frames=9\n");
        let probe = parse_probe(&line(2880, 1440).repeat(2)).unwrap();
        assert_eq!((probe.lens_size, probe.lens_height), (2880, 1440));
        let args: Vec<String> = decoder_command(
            &test_video_options(),
            &probe,
            2880,
            Some(1440),
            Path::new("in.insv"),
            FrameRange::whole(&probe),
        )
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
        let filter = &args[args.iter().position(|a| a == "-filter_complex").unwrap() + 1];
        let pads = "[0:v:1]pad=2880:2880:0:1440,fps=120/1:start_time=0.000000:eof_action=pass[l0];[0:v:0]pad=2880:2880:0:1440,fps=120/1:start_time=0.000000:eof_action=pass[l1];[l0][l1]vstack";
        assert!(filter.starts_with(pads), "{filter}");
        // A stream that is higher than wide is not a band.
        assert!(parse_probe(&line(1440, 2880).repeat(2)).is_err());
    }

    #[test]
    fn the_bullet_time_view_looks_along_the_stick_with_the_world_up_on_top() {
        use insta360_stitch::math::{apply, axis_rotation, IDENTITY};
        let close = |x: &[f64], y: &[f64]| x.iter().zip(y).all(|(p, q)| (p - q).abs() < 1e-12);
        // World up along camera -z: the fixed view.
        let level_z = axis_rotation('x', -90.0);
        assert!(close(&apply(&level_z, &[0.0, 1.0, 0.0]), &[0.0, 0.0, -1.0]));
        assert!(close(
            bullet_time_view(&level_z, &[0.0, -1.0, 0.0]).as_flattened(),
            BULLET_TIME_VIEW.as_flattened()
        ));
        // A camera that rolls 10 degrees about the stick: the top of the view is the world up, not camera -z.
        let level = mul(&axis_rotation('y', 10.0), &level_z);
        let view = bullet_time_view(&level, &[0.0, -1.0, 0.0]);
        let world_up = apply(&level, &[0.0, 1.0, 0.0]);
        assert!(close(&apply(&view, &[0.0, 0.0, -1.0]), &[0.0, -1.0, 0.0]));
        assert!(close(&apply(&view, &[0.0, 1.0, 0.0]), &world_up));
        // A vertical stick has no world up in the image: camera -z is the top.
        assert!(close(
            bullet_time_view(&IDENTITY, &[0.0, -1.0, 0.0]).as_flattened(),
            BULLET_TIME_VIEW.as_flattened()
        ));
        // The rolling rows keep their change in the frame: a row that turns by A in Off turns by A in the view.
        let f = axis_rotation('x', 30.0);
        let a = axis_rotation('z', 2.0);
        let mut rotations = [FrameRotation {
            centre: f,
            rows: [vec![f, mul(&a, &f)], vec![]],
        }];
        bullet_time_rotations(&mut rotations, &[level], 120.0);
        assert!(close(
            rotations[0].centre.as_flattened(),
            view.as_flattened()
        ));
        assert!(close(
            rotations[0].rows[0][0].as_flattened(),
            view.as_flattened()
        ));
        assert!(close(
            rotations[0].rows[0][1].as_flattened(),
            mul(&a, &view).as_flattened()
        ));
        assert!(rotations[0].rows[1].is_empty());
    }

    #[test]
    fn the_bullet_time_view_follows_a_smoothed_stick() {
        use insta360_stitch::math::{apply, axis_rotation};
        let level_z = axis_rotation('x', -90.0);
        // The camera turns about the world up by +1 and -1 degree in turn: the smoothed view looks to the middle.
        let levels: Vec<Mat3> = (0..41)
            .map(|k| {
                mul(
                    &level_z,
                    &axis_rotation('y', if k % 2 == 0 { 1.0 } else { -1.0 }),
                )
            })
            .collect();
        let forwards = bullet_time_forwards(&levels, 5.0);
        let middle = apply(&transpose(&levels[20]), &forwards[20]);
        let stick = apply(&transpose(&levels[20]), &[0.0, -1.0, 0.0]);
        let level_stick = apply(&transpose(&level_z), &[0.0, -1.0, 0.0]);
        let angle = |a: &[f64; 3], b: &[f64; 3]| dot(a, b).clamp(-1.0, 1.0).acos().to_degrees();
        assert!((angle(&stick, &level_stick) - 1.0).abs() < 1e-9);
        assert!(
            angle(&middle, &level_stick) < 0.01,
            "{}",
            angle(&middle, &level_stick)
        );
        // A camera that does not turn keeps its stick direction, also at the ends.
        let still = bullet_time_forwards(&[level_z; 3], 5.0);
        assert!(still.iter().all(|f| angle(f, &[0.0, -1.0, 0.0]) < 1e-6));
    }

    #[test]
    fn a_bullet_time_view_is_flat_at_29_97_fps_without_audio() {
        let probe = parse_probe(
            &"width=64|height=32|r_frame_rate=120000/1001|nb_frames=9
"
            .repeat(2),
        )
        .unwrap();
        let args: Vec<String> = encoder_command(
            &test_video_options(),
            &probe,
            (128, 64),
            Some((1920, 1080)),
            Path::new("in.insv"),
            Path::new("out.mp4"),
            FrameRange::whole(&probe),
            None,
        )
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
        let after = |key: &str| &args[args.iter().position(|a| a == key).unwrap() + 1];
        assert_eq!(after("-framerate"), "30000/1001");
        assert!(
            after("-vf").starts_with("v360=e:sg:h_fov=143:v_fov=88."),
            "{args:?}"
        );
        assert!(after("-vf").ends_with(":w=1920:h=1080"), "{args:?}");
        assert!(args.contains(&"-an".to_string()) && !args.contains(&"1:a?".to_string()));
        assert!((bullet_time_v_fov(1920, 1080) - 88.17).abs() < 0.05);
    }

    #[test]
    fn studio_encode_has_a_key_frame_each_second_of_the_bullet_time_view() {
        // The camera records 120 fps, and the view plays at 29.97 fps: 30 frames are one second, not 120.
        let probe = probe_of("120000/1001");
        let mut options = test_video_options();
        options.studio_encode = Some(StudioEncoder::Libx265);
        let args: Vec<String> = encoder_command(
            &options,
            &probe,
            (128, 64),
            Some((1920, 1080)),
            Path::new("in.insv"),
            Path::new("out.mp4"),
            FrameRange::whole(&probe),
            None,
        )
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
        assert!(
            args.iter()
                .any(|a| a.starts_with("keyint=30:min-keyint=30:")),
            "{args:?}"
        );
    }

    #[test]
    fn each_command_refuses_to_write_over_its_input() {
        let folder = test_folder("same");
        let file = folder.join("VID_1.insv");
        std::fs::write(&file, b"original footage").unwrap();
        let results = [
            photo(&file, &file, 95, None, &[], GpuMode::Auto),
            preview(&file, &file),
            video(
                std::slice::from_ref(&file),
                &file,
                &test_video_options(),
                2,
                GpuMode::Auto,
            ),
        ];
        for result in results {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("different file"), "{error}");
        }
        assert_eq!(std::fs::read(&file).unwrap(), b"original footage");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    fn test_video_options() -> VideoOptions {
        VideoOptions {
            second_lens: None,
            width: None,
            stabilization: None,
            studio_encode: None,
            encoder: None,
            ten_bit: false,
            crf: 20,
            preset: "medium".into(),
            encoder_args: vec!["-tune".into(), "film".into()],
            hwaccel: None,
            decoder_threads: 2,
            decoder_args: Vec::new(),
            no_rolling_shutter: false,
            no_seam_flow: false,
            seam_model: None,
            seam_mix: false,
            no_color_fusion: false,
            bullet_time_view: false,
            no_denoise: false,
            denoise: false,
            denoise_strength: None,
            defringe: false,
            wind_filter: false,
            start: None,
            end: None,
            no_camera_trim: false,
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
        }
    }

    #[test]
    fn probe_reads_square_lens_streams_the_smaller_frame_count_and_the_colour_tags() {
        let line = |frames: &str| {
            format!("width=3840|height=3840|r_frame_rate=24/1|nb_frames={frames}|color_range=tv|color_space=bt709|color_transfer=bt709|color_primaries=unknown\n")
        };
        let probe = parse_probe(&(line("80") + &line("81"))).unwrap();
        assert_eq!(
            probe,
            Probe {
                lens_size: 3840,
                lens_height: 3840,
                side_by_side: false,
                second_lens: None,
                rate: "24/1".into(),
                fps: 24.0,
                frame_count: 80,
                colour_args: [
                    "-colorspace",
                    "bt709",
                    "-color_trc",
                    "bt709",
                    "-color_range",
                    "pc"
                ]
                .map(String::from)
                .to_vec(),
                full_range: false,
                file_bitrate: 0,
                duration_us: None,
                start_s: 0.0,
                wrong_times: false,
                audio_list: None,
            }
        );
        // A small copy (.lrv): one stream with the two lenses.
        let small = parse_probe("width=1664|height=832|r_frame_rate=30/1|nb_frames=9\n").unwrap();
        assert_eq!(
            (small.lens_size, small.lens_height, small.side_by_side),
            (832, 832, true)
        );
        let ntsc = "width=2880|height=2880|r_frame_rate=60000/1001|nb_frames=233\n".repeat(2);
        assert!((parse_probe(&ntsc).unwrap().fps - 59.94).abs() < 0.01);
        for bad in [
            line("80"),
            String::new(),
            "width=1920|height=3840|r_frame_rate=24/1|nb_frames=80\n".repeat(2),
            "width=64|height=64|r_frame_rate=0/1|nb_frames=5\n".repeat(2),
            "width=64|height=64|r_frame_rate=24/1|nb_frames=N/A\n".repeat(2),
            // An aborted recording: no frames.
            "width=64|height=64|r_frame_rate=24/1|nb_frames=0\n".repeat(2),
        ] {
            assert!(parse_probe(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_full_size_recording_with_the_lenses_side_by_side_is_not_a_small_copy() {
        let probe = |width: usize| {
            let height = width / 2;
            parse_probe(&format!(
                "width={width}|height={height}|r_frame_rate=50/1|nb_frames=9"
            ))
            .unwrap()
        };
        assert!(probe(1664).is_small_copy());
        // The ONE X at 100 and 50 frames/s.
        for width in [3008, 3840] {
            assert!(probe(width).side_by_side && !probe(width).is_small_copy());
        }
    }

    fn probe_of(fps_rate: &str) -> Probe {
        let line = format!(
            "width=64|height=64|r_frame_rate={fps_rate}|nb_frames=5|color_range=pc
"
        );
        parse_probe(&line.repeat(2)).unwrap()
    }

    #[test]
    fn studio_exports_one_frame_more_when_the_duration_is_a_whole_number_of_frames() {
        // The durations (whole microseconds) and frame counts of 4 files and their Studio exports.
        for (frames, duration_us, studio) in [
            (90, 3_003_000, 91),
            (8, 266_933, 8),
            (198, 6_606_600, 199),
            (113, 3_770_433, 113),
        ] {
            let mut probe = probe_of("30000/1001");
            probe.frame_count = frames;
            probe.duration_us = Some(duration_us);
            assert_eq!(studio_frame_count(&probe), studio, "{frames} frames");
        }
        // Without a duration, the frames of the file.
        assert_eq!(studio_frame_count(&probe_of("30000/1001")), 5);
    }

    #[test]
    fn the_range_takes_the_cut_only_at_the_ends_without_a_time_and_repeats_only_to_the_end() {
        // 90 frames at 30 fps, and Studio exports 91 (a duration of exactly 90 frames).
        let mut probe = probe_of("30/1");
        (probe.frame_count, probe.duration_us) = (90, Some(3_000_000));
        let plan = |range, cut| plan_range(&probe, range, false, cut).unwrap();
        let of = |r: FrameRange| (r.first, r.count, r.repeat_last);
        // The whole file: the extra frame of Studio.
        assert_eq!(of(plan((None, None), None)), (0, 90, 1));
        // A Bullet Time cut with --start: the start stays, the end comes from the cut, no extra frame.
        assert_eq!(of(plan((Some(1.0), None), Some((10, 59)))), (30, 30, 0));
        // An end time (the user or the camera trim): no extra frame.
        assert_eq!(of(plan((None, Some(2.0)), None)), (0, 61, 0));
        // A container 2 frames longer than the lens streams (audio): still only one extra frame.
        probe.duration_us = Some(3_066_667);
        assert_eq!(
            of(plan_range(&probe, (None, None), false, None).unwrap()),
            (0, 90, 1)
        );
        probe.duration_us = Some(3_000_000);
        // A range that the camera trim emptied tells it.
        let error = plan_range(&probe, (Some(2.5), Some(0.5)), true, None).unwrap_err();
        assert!(error.to_string().contains("--no-camera-trim"), "{error}");
        let error = plan_range(&probe, (Some(2.5), Some(0.5)), false, None).unwrap_err();
        assert!(!error.to_string().contains("--no-camera-trim"), "{error}");
    }

    #[test]
    fn encoder_args_add_quality_only_for_x264_and_x265() {
        let probe = probe_of("24/1");
        let mut options = test_video_options();
        assert_eq!(
            encoder_args(&options, &probe, probe.fps),
            [
                "-c:v", "libx264", "-preset", "medium", "-crf", "20", "-pix_fmt", "yuv420p",
                "-tune", "film"
            ]
        );
        options.encoder = Some("hevc_vaapi".into());
        options.encoder_args = vec!["-vf".into(), "format=nv12,hwupload".into()];
        assert_eq!(
            encoder_args(&options, &probe, probe.fps),
            [
                "-c:v",
                "hevc_vaapi",
                "-tag:v",
                "hvc1",
                "-vf",
                "format=nv12,hwupload"
            ]
        );
        // The last tag counts for ffmpeg: a tag of the user wins.
        options.encoder_args = vec!["-tag:v".into(), "hev1".into()];
        let args = encoder_args(&options, &probe, probe.fps);
        assert_eq!(args[2..], ["-tag:v", "hvc1", "-tag:v", "hev1"]);
        // ffmpeg selects its HEVC encoder for the name of the codec.
        options.encoder_args.clear();
        for encoder in ["hevc", "libkvazaar"] {
            options.encoder = Some(encoder.into());
            let args = encoder_args(&options, &probe, probe.fps);
            assert_eq!(args[2..], ["-tag:v", "hvc1"], "{encoder}");
        }
        // H.264 has its own tag.
        options.encoder = Some("h264_nvenc".into());
        options.encoder_args.clear();
        assert_eq!(encoder_args(&options, &probe, probe.fps).len(), 2);
    }

    #[test]
    fn a_video_with_ten_bits_is_h265_when_the_user_gives_no_encoder() {
        let probe = probe_of("24/1");
        let mut options = test_video_options();
        options.ten_bit = true;
        options.encoder_args.clear();
        let args = |options: &VideoOptions| encoder_args(options, &probe, probe.fps).join(" ");
        assert_eq!(
            args(&options),
            "-c:v libx265 -preset medium -crf 20 -pix_fmt yuv420p10le -tag:v hvc1"
        );
        options.encoder = Some("libx264".into());
        assert_eq!(
            args(&options),
            "-c:v libx264 -preset medium -crf 20 -pix_fmt yuv420p10le"
        );
        options.encoder = None;
        for (encoder, format) in [
            (StudioEncoder::Libx265, "-pix_fmt yuv420p10le"),
            (StudioEncoder::HevcNvenc, "-pix_fmt p010le"),
        ] {
            options.studio_encode = Some(encoder);
            assert!(args(&options).contains(format), "{}", args(&options));
        }
    }

    #[test]
    fn studio_encode_gives_hevc_at_the_file_bitrate_with_a_key_frame_each_second() {
        let mut probe = probe_of("30000/1001");
        probe.file_bitrate = 153_314_373;
        let mut options = test_video_options();
        options.studio_encode = Some(StudioEncoder::Libx265);
        options.encoder_args = vec!["-threads".into(), "4".into()];
        assert_eq!(
            encoder_args(&options, &probe, probe.fps),
            [
                "-c:v",
                "libx265",
                "-preset",
                "medium",
                "-b:v",
                "153314373",
                "-x265-params",
                // 29.97 fps: a GOP of 30. scenecut=0 keeps the key frames at fixed places.
                "keyint=30:min-keyint=30:scenecut=0:bframes=0",
                "-pix_fmt",
                "yuv420p",
                "-tag:v",
                "hvc1",
                "-threads",
                "4"
            ]
        );
    }

    #[test]
    fn the_file_bitrate_is_the_size_over_the_video_duration() {
        // Studio clip 018: 1335808342 bytes, 2089 frames at 30000/1001 fps (69.703 s). ffprobe: 153314373.
        let bitrate = file_bitrate(1_335_808_342, 2089, 30000.0 / 1001.0);
        assert!(bitrate.abs_diff(153_314_373) < 1000, "{bitrate}");
    }

    #[test]
    fn studio_encode_does_not_go_with_an_encoder_or_a_crf() {
        use clap::Parser;
        let parse = |extra: &[&str]| {
            let mut args = vec!["insta360-stitch", "video", "in.insv", "out.mp4"];
            args.extend(extra);
            Cli::try_parse_from(args)
        };
        assert!(parse(&["--studio-encode", "--preset", "fast"]).is_ok());
        assert!(parse(&["--studio-encode=hevc_nvenc"]).is_ok());
        // Without "=", the option does not take the next argument, for example the input file.
        assert!(parse(&["--studio-encode", "libx265"]).is_err());
        let file_after = [
            "insta360-stitch",
            "video",
            "--studio-encode",
            "in.insv",
            "out.mp4",
        ];
        assert!(Cli::try_parse_from(file_after).is_ok());
        assert!(parse(&["--studio-encode=libx264"]).is_err());
        assert!(parse(&["--studio-encode", "--encoder", "libx264"]).is_err());
        assert!(parse(&["--studio-encode", "--crf", "18"]).is_err());
    }

    #[test]
    fn studio_encode_with_nvenc_has_the_encoder_settings_of_studio() {
        let mut probe = probe_of("30000/1001");
        probe.file_bitrate = 153_314_373;
        let mut options = test_video_options();
        options.studio_encode = Some(StudioEncoder::HevcNvenc);
        assert_eq!(
            encoder_args(&options, &probe, probe.fps),
            [
                "-c:v",
                "hevc_nvenc",
                "-b:v",
                "153314373",
                "-bf",
                "0",
                "-g",
                "30",
                "-pix_fmt",
                "yuv420p",
                "-tag:v",
                "hvc1",
                // The options of the user come last.
                "-tune",
                "film"
            ]
        );
    }

    #[test]
    fn a_file_at_the_temporary_name_is_not_written_over() {
        let folder = std::env::temp_dir().join(format!("insta360-cli-part-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let output = folder.join("out.gpx");
        // Files at the temporary names of the next calls of this process (pid and call counter). A link to
        // another file at the same name is the dangerous case: `create_new` refuses both.
        let parts: Vec<PathBuf> = (0..64)
            .map(|n| {
                let mut part = output.as_os_str().to_owned();
                part.push(format!(".{}-{n}.part", std::process::id()));
                std::fs::write(&part, b"keep").unwrap();
                part.into()
            })
            .collect();
        assert!(write_atomically(&output, |out| Ok(out.write_all(b"gpx")?)).is_err());
        assert!(!output.exists());
        for part in &parts {
            assert_eq!(std::fs::read(part).unwrap(), b"keep");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_program_that_does_not_start_is_named_in_the_error() {
        let error = probe("no-such-ffprobe-program", Path::new("in.insv"), None).unwrap_err();
        assert!(
            error.to_string().contains("no-such-ffprobe-program"),
            "{error}"
        );
    }

    #[test]
    fn only_the_video_filter_options_get_our_filters() {
        for option in [
            "-vf",
            "-vf:0",
            "-filter",
            "-filter:v",
            "-filter:v:0",
            "-filter:0",
        ] {
            assert!(is_video_filter(option), "{option}");
        }
        for option in [
            "-filter:a",
            "-filter:1",
            "-filter_complex",
            "-filter_script:v",
            "-af",
            "-vframes",
        ] {
            assert!(!is_video_filter(option), "{option}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_output_that_is_a_device_gets_the_data_directly() {
        // A temporary file next to /dev/null cannot be made by a normal user.
        let result = write_atomically(Path::new("/dev/null"), |out| Ok(out.write_all(b"gpx")?));
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn a_step_of_the_video_that_the_camera_times_do_not_have_is_found() {
        let fps = 30.0;
        let video: Vec<f64> = [0, 1, 2, 4, 5].iter().map(|&n| n as f64 / fps).collect();
        // The camera times have the same gap, with some jitter: the frames agree.
        let camera = [0.0, 33_400.0, 66_600.0, 133_300.0, 166_700.0];
        assert_eq!(first_unmatched_frame(&video, &camera, fps, 5), None);
        // The camera times have no gap: from frame 3, each frame gets the times of the frame before it.
        let camera = [0.0, 33_333.0, 66_667.0, 100_000.0, 133_333.0];
        assert_eq!(first_unmatched_frame(&video, &camera, fps, 5), Some(3));
        // A gap in the camera times only.
        let video = [0.0, 1.0 / fps, 2.0 / fps];
        assert_eq!(
            first_unmatched_frame(&video, &[0.0, 66_667.0, 100_000.0], fps, 3),
            Some(1)
        );
        // A step after the last stitched frame does not change the stitched frames.
        let video = [0.0, 1.0 / fps, 2.0 / fps, 4.0 / fps];
        let camera = [0.0, 33_333.0, 66_667.0, 100_000.0];
        assert_eq!(first_unmatched_frame(&video, &camera, fps, 3), None);
        assert_eq!(first_unmatched_frame(&video, &camera, fps, 4), Some(3));
    }

    #[test]
    fn the_denoise_strength_is_not_with_no_denoise_and_is_more_than_0_and_at_most_16() {
        use clap::Parser;
        let parse = |extra: &[&str]| {
            let mut args = vec!["insta360-stitch", "video", "in.insv", "out.mp4"];
            args.extend(extra);
            Cli::try_parse_from(args)
        };
        assert!(parse(&["--denoise-strength", "1.5"]).is_ok());
        assert!(parse(&["--denoise-strength", "16"]).is_ok());
        assert!(parse(&["--no-denoise", "--denoise-strength", "1.5"]).is_err());
        for bad in ["0", "-1", "16.5", "nan", "inf", "much"] {
            assert!(parse(&["--denoise-strength", bad]).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_encoder_copies_the_metadata_and_the_colour_tags_and_keeps_all_frames() {
        let line = "width=64|height=64|r_frame_rate=24/1|nb_frames=5|color_range=pc\n";
        let probe = parse_probe(&line.repeat(2)).unwrap();
        let command = encoder_command(
            &test_video_options(),
            &probe,
            (128, 64),
            None,
            Path::new("in.insv"),
            Path::new("out.mp4"),
            FrameRange::whole(&probe),
            None,
        );
        let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy()).collect();
        let at = |value: &str| args.iter().position(|a| a == value).unwrap();
        assert!(!args.iter().any(|a| a == "-ss" || a == "-t"), "{args:?}");
        // The metadata comes from the .insv, the second input. It is an output option: after the inputs.
        assert_eq!(args[at("file:in.insv") - 1], "-i");
        assert_eq!(args[at("-map_metadata") + 1], "1");
        assert!(at("-map_metadata") > at("file:in.insv"), "{args:?}");
        // The colour tags are input options of the pipe: ffmpeg then does not convert the frames.
        assert!(at("-color_range") < at("pipe:0"), "{args:?}");
        assert_eq!(args.iter().filter(|a| *a == "-color_range").count(), 1);
        // The audio of an X5 clip ends before the last frame: -shortest would remove the last frames.
        assert!(!args.iter().any(|a| a == "-shortest"), "{args:?}");
        // The output is the last argument, as a file: a folder name with "-" first is not an option.
        assert_eq!(args.last().unwrap(), "file:out.mp4");
    }

    #[test]
    fn the_encoder_encodes_the_filtered_audio_of_input_2_as_aac() {
        let line = "width=64|height=64|r_frame_rate=24/1|nb_frames=240|color_range=pc\n";
        let probe = parse_probe(&line.repeat(2)).unwrap();
        let range = FrameRange {
            first: 48,
            count: 24,
            repeat_last: 0,
        };
        let args: Vec<String> = encoder_command(
            &test_video_options(),
            &probe,
            (128, 64),
            None,
            Path::new("in.insv"),
            Path::new("out.mp4"),
            range,
            Some(Path::new("audio.f32")),
        )
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
        let has = |words: &[&str]| args.windows(words.len()).any(|w| w == words);
        let at = |value: &str| args.iter().position(|a| a == value).unwrap();
        // The filtered audio is already cut: only the .insv gets the range.
        assert!(has(&[
            "-f",
            "f32le",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-i",
            "file:audio.f32"
        ]));
        assert_eq!(args.iter().filter(|a| *a == "-ss").count(), 1);
        assert!(at("-ss") < at("file:in.insv"), "{args:?}");
        assert!(
            at("file:in.insv") < at("file:audio.f32") && at("file:audio.f32") < at("-map_metadata"),
            "{args:?}"
        );
        assert_eq!(args[at("-map_metadata") + 1], "1");
        assert!(has(&["-map", "0:v:0"]) && at("file:audio.f32") < at("0:v:0"));
        assert!(has(&["-map", "2:a", "-c:a", "aac", "-b:a", "256k"]));
        assert!(!args.iter().any(|a| a == "1:a?" || a == "copy"), "{args:?}");
    }

    #[test]
    fn the_output_must_not_be_the_input_or_a_camera_file() {
        let dir = std::env::temp_dir();
        let input = dir.join("VID_1_00_001.insv");
        assert!(check_output(&input, &dir.join("out.mp4")).is_ok());
        assert!(check_output(&input, &input).is_err());
        for other in ["VID_2_00_002.insv", "IMG_1.INSP", "LRV_1_01_001.lrv"] {
            assert!(check_output(&input, &dir.join(other)).is_err(), "{other}");
        }
        // A folder: the rename at the end of a long encode would fail.
        let error = check_output(&input, &dir).unwrap_err().to_string();
        assert!(error.contains("is a folder"), "{error}");
    }

    #[test]
    fn the_time_range_keeps_the_frames_that_studio_keeps() {
        let ntsc = 30000.0 / 1001.0;
        // Studio exports of three clips: the trim of the project, the frames of the source, the frames that Studio wrote.
        assert_eq!(
            frame_range(ntsc, 2089, Some(2.96963), Some(66.7)).unwrap(),
            (89, 1911)
        );
        assert_eq!(
            frame_range(ntsc, 446, Some(2.96963), Some(11.8785)).unwrap(),
            (89, 268)
        );
        assert_eq!(
            frame_range(60000.0 / 1001.0, 233, Some(0.0), Some(3.88722)).unwrap(),
            (0, 233)
        );
        assert_eq!(
            frame_range(120000.0 / 1001.0, 392, None, Some(3.26159)).unwrap(),
            (0, 392)
        );
        // No range is the whole video; a range after the end is an error; an end before the start too.
        assert_eq!(frame_range(24.0, 80, None, None).unwrap(), (0, 80));
        assert_eq!(frame_range(24.0, 80, Some(1.0), None).unwrap(), (24, 56));
        assert!(frame_range(24.0, 80, Some(10.0), None).is_err());
        assert!(frame_range(24.0, 80, Some(2.0), Some(1.0)).is_err());
        // A frame a little before the start time (within 1 ms) is in the range.
        assert_eq!(
            frame_range(24.0, 80, Some(1.0004), Some(1.0)).unwrap(),
            (24, 1)
        );
    }

    #[test]
    fn the_camera_trim_cuts_the_frames_that_studio_cuts_by_default() {
        let range = |fps: f64, n: usize, trim: [u64; 2], start: Option<f64>, end: Option<f64>| {
            let (start, end) = camera_trim(fps, n, trim, start, end);
            frame_range(fps, n, start, end).unwrap()
        };
        // The frame counts of Studio exports of 3000/3000 ms clips: 451 frames at 25 fps give 302, 732 and 446
        // frames at 29.97 fps give 554 and 268.
        let ntsc = 30000.0 / 1001.0;
        assert_eq!(range(25.0, 451, [3000, 3000], None, None), (75, 302));
        assert_eq!(range(ntsc, 732, [3000, 3000], None, None), (89, 554));
        assert_eq!(range(ntsc, 446, [3000, 3000], None, None), (89, 268));
        assert_eq!(range(25.0, 750, [3000, 0], None, None), (75, 675));
        assert_eq!(range(25.0, 750, [0, 0], None, None), (0, 750));
        // A time that the user gives replaces the trim at that end.
        assert_eq!(range(25.0, 750, [3000, 3000], Some(1.0), None), (25, 651));
        assert_eq!(range(25.0, 750, [3000, 3000], None, Some(20.0)), (75, 426));
        // A trim that leaves no frame does not apply.
        assert_eq!(range(25.0, 100, [3000, 3000], None, None), (0, 100));
    }

    #[test]
    fn a_time_range_seeks_the_decoder_and_cuts_the_audio_to_the_same_frames() {
        let line = "width=64|height=64|r_frame_rate=24/1|nb_frames=240|color_range=pc
";
        let probe = parse_probe(&line.repeat(2)).unwrap();
        let range = FrameRange {
            first: 48,
            count: 24,
            repeat_last: 0,
        };
        let strings = |command: Command| -> Vec<String> {
            command
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        let decoder = strings(decoder_command(
            &test_video_options(),
            &probe,
            64,
            None,
            Path::new("in.insv"),
            range,
        ));
        let seek = decoder.iter().position(|a| a == "-ss").expect("no seek");
        let frames = decoder
            .iter()
            .position(|a| a == "-frames:v")
            .expect("no frame limit");
        assert_eq!(decoder[frames + 1], "24");
        // A quarter of a frame before frame 48, and as an input option of the decoder.
        assert_eq!(decoder[seek + 1], "1.989583");
        assert!(
            seek < decoder.iter().position(|a| a == "file:in.insv").unwrap(),
            "{decoder:?}"
        );
        let encoder = strings(encoder_command(
            &test_video_options(),
            &probe,
            (128, 64),
            None,
            Path::new("in.insv"),
            Path::new("out.mp4"),
            range,
            None,
        ));
        let at = |value: &str| encoder.iter().position(|a| a == value).unwrap();
        assert_eq!(encoder[at("-ss") + 1], "2.000000");
        assert_eq!(encoder[at("-t") + 1], "1.000000");
        // The range options belong to the second input (the audio), not to the pipe.
        assert!(
            at("pipe:0") < at("-ss") && at("-ss") < at("file:in.insv"),
            "{encoder:?}"
        );
        assert!(!encoder.iter().any(|a| a == "-vf"), "{encoder:?}");
        // A copy of the last frame (see `studio_frame_count`) is a filter of the encoder.
        let repeat = FrameRange {
            repeat_last: 1,
            ..range
        };
        let encoder = strings(encoder_command(
            &test_video_options(),
            &probe,
            (128, 64),
            None,
            Path::new("in.insv"),
            Path::new("out.mp4"),
            repeat,
            None,
        ));
        let at = |value: &str| encoder.iter().position(|a| a == value).unwrap();
        assert_eq!(encoder[at("-vf") + 1], "tpad=stop=1:stop_mode=clone");
        // A -vf of the user gets the filter first, in the same -vf: ffmpeg uses only the last -vf.
        let mut options = test_video_options();
        options.encoder_args = vec!["-vf".into(), "hwupload".into()];
        let encoder = strings(encoder_command(
            &options,
            &probe,
            (128, 64),
            None,
            Path::new("in.insv"),
            Path::new("out.mp4"),
            repeat,
            None,
        ));
        assert_eq!(
            encoder.iter().filter(|a| *a == "-vf").count(),
            1,
            "{encoder:?}"
        );
        let at = |value: &str| encoder.iter().position(|a| a == value).unwrap();
        assert_eq!(
            encoder[at("-vf") + 1],
            "tpad=stop=1:stop_mode=clone,hwupload"
        );
        // ffmpeg uses the last one: only that one gets the filter. A last option with no value is not used.
        let tpad = "tpad=stop=1:stop_mode=clone";
        for (user, expected) in [
            (
                vec!["-vf", "a", "-filter:v:0", "b"],
                vec![vec![
                    "-vf",
                    "a",
                    "-filter:v:0",
                    "tpad=stop=1:stop_mode=clone,b",
                ]],
            ),
            (
                vec!["-vf", "a", "-vf"],
                vec![vec!["-vf", tpad], vec!["-vf", "a", "-vf"]],
            ),
        ] {
            let mut options = test_video_options();
            options.encoder_args = user.iter().map(|a| a.to_string()).collect();
            let encoder = strings(encoder_command(
                &options,
                &probe,
                (128, 64),
                None,
                Path::new("in.insv"),
                Path::new("out.mp4"),
                repeat,
                None,
            ));
            for args in expected {
                assert!(
                    encoder.windows(args.len()).any(|w| w == args),
                    "{encoder:?}"
                );
            }
        }
        // The whole video gets no range options.
        let whole = strings(decoder_command(
            &test_video_options(),
            &probe,
            64,
            None,
            Path::new("in.insv"),
            FrameRange::whole(&probe),
        ));
        assert!(!whole.iter().any(|a| a == "-ss"), "{whole:?}");
    }

    #[test]
    fn the_range_options_are_times_of_0_seconds_or_more() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from([&["insta360-stitch", "video", "a", "b"], args].concat())
        };
        let options = |cli: Cli| match cli.command {
            Commands::Video { options, .. } => options,
            _ => panic!("not the video command"),
        };
        let cli = options(parse(&["--start", "2.5", "--end", "10"]).unwrap());
        assert_eq!((cli.start, cli.end), (Some(2.5), Some(10.0)));
        let cli = options(parse(&[]).unwrap());
        assert_eq!((cli.start, cli.end), (None, None));
        assert!(parse(&["--start", "-1"]).is_err());
        assert!(parse(&["--end", "nan"]).is_err());
        assert!(parse(&["--start", "abc"]).is_err());
    }

    #[test]
    fn a_seam_model_does_not_go_with_no_seam_flow_or_the_bullet_time_view() {
        let parse = |extra: &[&str]| {
            let args = [
                "insta360-stitch",
                "video",
                "a",
                "b",
                "--seam-model",
                "m.onnx",
            ];
            Cli::try_parse_from([&args[..], extra].concat()).map(|cli| match cli.command {
                Commands::Video { options, .. } => options.seam_model,
                _ => None,
            })
        };
        assert_eq!(parse(&[]).unwrap(), Some(PathBuf::from("m.onnx")));
        for other in ["--no-seam-flow", "--bullet-time-view"] {
            let error = parse(&[other]).unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn a_seam_mix_needs_a_seam_model() {
        let parse = |extra: &[&str]| {
            Cli::try_parse_from([&["insta360-stitch", "video", "a", "b"][..], extra].concat()).map(
                |cli| match cli.command {
                    Commands::Video { options, .. } => options.seam_mix,
                    _ => false,
                },
            )
        };
        let error = parse(&["--seam-mix"]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert!(parse(&["--seam-model", "m.onnx", "--seam-mix"]).unwrap());
        assert!(!parse(&["--seam-model", "m.onnx"]).unwrap());
    }

    #[test]
    fn the_gpu_is_a_global_option_auto_or_off() {
        let gpu = |args: &[&str]| {
            Cli::try_parse_from([&["insta360-stitch"], args].concat())
                .map(|cli| GpuMode::from(cli.gpu))
        };
        assert_eq!(gpu(&["photo", "a", "b"]).unwrap(), GpuMode::Auto);
        assert_eq!(
            gpu(&["photo", "a", "b", "--gpu", "off"]).unwrap(),
            GpuMode::Off
        );
        assert_eq!(
            gpu(&["--gpu", "off", "video", "a", "b"]).unwrap(),
            GpuMode::Off
        );
        assert!(gpu(&["photo", "a", "b", "--gpu", "on"]).is_err());
    }

    #[test]
    fn a_photo_with_the_gpu_off_is_the_same_as_with_the_gpu() {
        let folder = test_folder("gpu-off");
        let photo_file = folder.join("IMG_1.insp");
        std::fs::write(
            &photo_file,
            include_bytes!("../../../tests/fixtures/synthetic_x5.insp"),
        )
        .unwrap();
        let (auto, off) = (folder.join("auto.jpg"), folder.join("off.jpg"));
        photo(&photo_file, &auto, 95, None, &[], GpuMode::Auto).unwrap();
        photo(&photo_file, &off, 95, None, &[], GpuMode::Off).unwrap();
        let decode = |path: &Path| image::open(path).unwrap().to_rgb8().into_raw();
        let (auto, off) = (decode(&auto), decode(&off));
        assert_eq!(auto.len(), off.len());
        // The GPU can be 1 level off on a few bytes; the JPEG encode can make that 2 or 3.
        assert!(auto.iter().zip(&off).all(|(a, b)| a.abs_diff(*b) <= 8));
    }

    #[test]
    fn threads_are_a_global_option_from_1_to_1024() {
        let parse = |args: &[&str]| Cli::try_parse_from([&["insta360-stitch"], args].concat());
        let cli = parse(&["video", "in.insv", "out.mp4", "--threads", "4"]).unwrap();
        assert_eq!(cli.threads, Some(4));
        assert_eq!(
            parse(&["--threads", "2", "photo", "a", "b"])
                .unwrap()
                .threads,
            Some(2)
        );
        assert!(parse(&["photo", "a", "b", "--threads", "0"]).is_err());
        assert!(parse(&["photo", "a", "b", "--threads", "1024"]).is_ok());
        assert!(parse(&["photo", "a", "b", "--threads", "1025"]).is_err());
        let Commands::Video { options, .. } = parse(&["video", "a", "b"]).unwrap().command else {
            panic!("not the video command")
        };
        assert_eq!(options.decoder_threads, 2);
        // The rolling shutter correction is on by default, as in Insta360 Studio.
        assert!(!options.no_rolling_shutter);
        let Commands::Video { options, .. } = parse(&["video", "a", "b", "--no-rolling-shutter"])
            .unwrap()
            .command
        else {
            panic!("not the video command")
        };
        assert!(options.no_rolling_shutter);
    }

    #[test]
    fn width_must_be_a_multiple_of_4_from_16() {
        for good in ["16", "3840", "16384"] {
            assert!(parse_width(good).is_ok(), "{good}");
        }
        // 3002 gives the odd lens size 1501, and 12 gives 6: the error must name the width.
        for bad in ["3002", "12", "0", "16388", "wide"] {
            assert!(parse_width(bad).is_err(), "{bad}");
        }
    }

    /// An encoder pipe that is slower than the stitch and stops after `0` writes, as an ffmpeg that exits.
    struct StoppingWriter(usize);

    impl Write for StoppingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            std::thread::sleep(std::time::Duration::from_millis(20));
            if self.0 == 0 {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            self.0 -= 1;
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Runs `run` in a thread and fails if it does not end in 10 s: a pipeline that waits without end.
    fn in_time<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(run()).ok());
        match rx.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(value) => value,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                panic!("the pipeline waits without end")
            }
            Err(_) => panic!("the pipeline thread panicked"),
        }
    }

    #[test]
    fn a_frame_is_at_position_index_or_radius_in_its_window() {
        // The colour fusion of a frame is the item of the frame itself, at the start, in the middle and at the end.
        for radius in [0, 2] {
            let seen = in_time(move || {
                let input: Vec<u8> = (0..7u8).collect();
                let mut output = Vec::new();
                pipeline_at_once(
                    &input[..],
                    &mut output,
                    (1, 1),
                    10,
                    radius,
                    |frame| Ok(frame[0]),
                    |index, frame, near, out| {
                        let own = frame_itself(near, index, radius).copied();
                        out[0] = u8::from(own == Some(frame[0]));
                        Ok(())
                    },
                )
                .map_err(|e| e.to_string())
                .map(|_| output)
            });
            assert_eq!(seen, Ok(vec![1; 7]), "radius {radius}");
        }
    }

    #[test]
    fn the_denoise_writer_gives_the_bytes_of_the_denoiser_for_all_write_sizes() {
        let (w, h) = (64usize, 64usize);
        let size = w * h * 3 / 2;
        let count = 9;
        // Frames that are not flat, so that a frame in the wrong place gives other bytes.
        let stream: Vec<u8> = (0..count * size)
            .map(|i| (i * 7 + i / size * 31) as u8)
            .collect();
        let mut expected = Vec::new();
        let mut denoiser = Denoiser::new(w, h, 1.0).unwrap();
        let mut out = Vec::new();
        for frame in stream.chunks(size) {
            if denoiser.push(frame, &mut out).unwrap() {
                expected.extend_from_slice(&out);
            }
        }
        while denoiser.finish(&mut out).unwrap() {
            expected.extend_from_slice(&out);
        }
        assert_eq!(expected.len(), count * size);

        // Whole frames; 1000 bytes; odd sizes, where a write completes the pending frame and holds more full frames.
        let odd = [
            size / 2,
            size * 5 / 2,
            size + 1,
            size - 1,
            1,
            size * 2,
            0,
            size * 2 - 1,
        ];
        let ways: [&[usize]; 3] = [&[size], &[1000], &odd];
        for sizes in ways {
            let mut sink = Vec::new();
            let mut writer = DenoiseWriter::new(&mut sink, Denoiser::new(w, h, 1.0).unwrap());
            let mut rest = &stream[..];
            for &n in sizes.iter().cycle() {
                if rest.is_empty() {
                    break;
                }
                let (part, next) = rest.split_at(n.min(rest.len()));
                assert_eq!(writer.write(part).unwrap(), part.len());
                assert!(writer.pending.len() < size);
                if sizes == [size] {
                    // Whole frames never go into `pending`.
                    assert_eq!(writer.pending.capacity(), 0);
                }
                rest = next;
            }
            writer.flush().unwrap();
            drop(writer);
            assert!(sink == expected, "{sizes:?}");
        }
    }

    #[test]
    fn pipeline_stitches_each_frame_in_order_and_stops_when_the_encoder_stops() {
        let (count, output) = in_time(|| {
            let input: Vec<u8> = (0..5u8).flat_map(|i| [i; 4]).collect();
            let mut output = Vec::new();
            let count = pipeline_at_once(
                &input[..],
                &mut output,
                (4, 2),
                10,
                0,
                |_| Ok(()),
                |index, frame, _, out| {
                    out.copy_from_slice(&[frame[0], index as u8]);
                    Ok(())
                },
            );
            // The error type is not Send: give its text.
            (count.map_err(|e| e.to_string()), output)
        });
        assert_eq!(count, Ok(5));
        assert_eq!(output, [0, 0, 1, 1, 2, 2, 3, 3, 4, 4]);

        // The encoder or the stitch stops while the decoder still has frames: the pipeline must give an error,
        // not wait. The writer is slower than the stitch, thus the stitch waits for an output buffer.
        let stops = |writes: usize, stitch_error_at: usize| {
            in_time(move || {
                pipeline_at_once(
                    std::io::repeat(1),
                    StoppingWriter(writes),
                    (16, 16),
                    1000,
                    0,
                    |_| Ok(()),
                    |index, _, _, _| match index == stitch_error_at {
                        true => Err("stitch error".into()),
                        false => Ok(()),
                    },
                )
                // The error type is not Send: give if the encoder stopped, and the text.
                .map_err(|e| (encoder_stopped(&*e), e.to_string()))
            })
        };
        assert!(matches!(stops(3, usize::MAX), Err((true, _))));
        assert_eq!(stops(usize::MAX, 5), Err((false, "stitch error".into())));
        // An error of the writer that is not a closed pipe (the denoise on the GPU) is not a problem of ffmpeg.
        let failed = in_time(|| {
            struct LostGpu;
            impl Write for LostGpu {
                fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                    Err(std::io::Error::other("the GPU stopped"))
                }
                fn flush(&mut self) -> std::io::Result<()> {
                    Ok(())
                }
            }
            pipeline_at_once(
                std::io::repeat(1),
                LostGpu,
                (16, 16),
                1000,
                0,
                |_| Ok(()),
                |_, _, _, _| Ok(()),
            )
            .map_err(|e| (encoder_stopped(&*e), e.to_string()))
        });
        assert_eq!(failed, Err((false, "the GPU stopped".into())));
        // The encoder stops at the last frame, after the stitch of all frames: the writer gives the error.
        let at_end = in_time(|| {
            let input = [7u8; 5 * 16];
            pipeline_at_once(
                &input[..],
                StoppingWriter(4),
                (16, 16),
                5,
                0,
                |_| Ok(()),
                |_, _, _, _| Ok(()),
            )
            .map_err(|e| encoder_stopped(&*e))
        });
        assert_eq!(at_end, Err(true));
    }

    #[test]
    fn lagged_pipeline_writes_the_late_outputs_in_order() {
        // The stitch gives the output of the frame before; `finish` gives the last. Radius 0 and 2.
        for radius in [0, 2] {
            let output = in_time(move || {
                let input: Vec<u8> = (0..6u8).collect();
                let mut output = Vec::new();
                let late = std::sync::Mutex::new(None::<Vec<u8>>);
                let count = pipeline(
                    &input[..],
                    &mut output,
                    (1, 1),
                    10,
                    (radius, 1),
                    |_| Ok(()),
                    |_, frame, _, mut out| {
                        out[0] = frame[0];
                        Ok(late.lock().unwrap().replace(out))
                    },
                    || Ok(late.lock().unwrap().take()),
                );
                (count.map_err(|e| e.to_string()), output)
            });
            assert_eq!(output, (Ok(6), vec![0, 1, 2, 3, 4, 5]), "radius {radius}");
        }
    }

    #[test]
    fn pipeline_gives_each_frame_the_data_of_its_neighbours() {
        // 7 frames, radius 2: frame n gets the data of frames n - 2 to n + 2 that exist, in order.
        let output = in_time(|| {
            let input: Vec<u8> = (0..7u8).collect();
            let mut output = Vec::new();
            let count = pipeline_at_once(
                &input[..],
                &mut output,
                (1, 6),
                10,
                2,
                |frame| Ok(frame[0]),
                |index, frame, near, out| {
                    let mut ids = [255u8; 5];
                    for (id, &&n) in ids.iter_mut().zip(near) {
                        *id = n;
                    }
                    out[0] = frame[0];
                    out[1..].copy_from_slice(&ids);
                    assert_eq!(index, frame[0] as usize);
                    Ok(())
                },
            );
            (count.map_err(|e| e.to_string()), output)
        });
        let want: Vec<u8> = (0..7i32)
            .flat_map(|n| {
                let near: Vec<u8> = ((n - 2).max(0)..=(n + 2).min(6)).map(|i| i as u8).collect();
                let mut row = vec![n as u8];
                row.extend(near.iter().copied().chain(std::iter::repeat(255)).take(5));
                row
            })
            .collect();
        assert_eq!(output, (Ok(7), want));
    }

    /// A JPEG start with the segments `(marker, data)`, then an image-data segment that has an APP1 in it.
    fn jpeg_head(segments: &[(u8, &[u8])]) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8];
        for (marker, data) in segments {
            out.extend([0xff, *marker]);
            out.extend(((data.len() + 2) as u16).to_be_bytes());
            out.extend(*data);
        }
        out.extend([0xff, 0xda, 0, 2, 0xff, 0xe1, 0, 8]);
        out.extend(b"Exif\0\0");
        out
    }

    #[test]
    fn the_seam_flow_threads_come_out_of_the_thread_budget() {
        assert_eq!(split_threads(None, true), (None, 2));
        assert_eq!(split_threads(Some(6), false), (Some(6), 2));
        assert_eq!(split_threads(Some(6), true), (Some(4), 2));
        assert_eq!(split_threads(Some(3), true), (Some(2), 1));
        assert_eq!(split_threads(Some(2), true), (Some(1), 1));
        assert_eq!(split_threads(Some(1), true), (Some(1), 1));
    }

    #[test]
    fn exif_segment_finds_the_exif_app1_before_the_image_data() {
        let jfif: &[u8] = b"JFIF\0\x01\x01";
        let xmp: &[u8] = b"http://ns.adobe.com/xap/1.0/\0<x/>";
        let exif: &[u8] = b"Exif\0\0MM\0*";
        let file = jpeg_head(&[(0xe0, jfif), (0xe1, xmp), (0xe1, exif)]);
        assert_eq!(exif_segment(&file[..]), Some(exif.to_vec()));
        // No EXIF before the image data, not a JPEG, or a cut file: no segment.
        assert_eq!(
            exif_segment(&jpeg_head(&[(0xe0, jfif), (0xe1, xmp)])[..]),
            None
        );
        assert_eq!(exif_segment(&b"GIF89a"[..]), None);
        assert_eq!(exif_segment(&file[..12]), None);
    }

    #[test]
    fn the_panorama_jpeg_decodes_near_its_pixels_with_and_without_avx2() {
        // jpeg-encoder uses AVX2 when the processor has it, else its plain code. Both give a JPEG near the
        // pixels. To test the plain code, see the test below.
        let (width, height) = (64, 32);
        let rgb: Vec<u8> = (0..width * height)
            .flat_map(|i| {
                let (x, y) = (i % width, i / width);
                [(x * 4) as u8, (y * 8) as u8, ((x + y) * 3) as u8]
            })
            .collect();
        let rows = Rows::Plain {
            rgb: &rgb,
            width,
            height,
        };
        let mut jpeg = Vec::new();
        encode_panorama(&mut jpeg, rows, 95, None).unwrap();
        let decoded = image::load_from_memory(&jpeg).unwrap().to_rgb8();
        assert_eq!(decoded.dimensions(), (width as u32, height as u32));
        let diffs: Vec<u32> = rgb
            .iter()
            .zip(decoded.as_raw())
            .map(|(&a, &b)| u32::from(a.abs_diff(b)))
            .collect();
        let mean = diffs.iter().sum::<u32>() as f64 / diffs.len() as f64;
        let max = *diffs.iter().max().unwrap();
        // The colour subsampling moves the sharp colour steps by up to approximately 20 levels.
        assert!(mean < 2.0 && max <= 32, "mean {mean:.2}, max {max}");
    }

    #[test]
    fn the_no_avx2_step_runs_without_avx2() {
        // To test the JPEG encoder without AVX2 on Linux, run the tests on an emulated processor (qemu 10 or later;
        // qemu 8.2 stops these tests with an illegal instruction):
        // INSTA360_EXPECT_NO_AVX2=1 CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER="qemu-x86_64 -cpu Westmere"
        // cargo test -p insta360-stitch-cli -- panorama_jpeg no_avx2_step
        // This test then makes sure that the emulated processor really has no AVX2, thus that the JPEG test above
        // used the plain code.
        if std::env::var_os("INSTA360_EXPECT_NO_AVX2").is_some() {
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            assert!(
                !std::is_x86_feature_detected!("avx2"),
                "the processor has AVX2"
            );
        }
    }

    #[test]
    fn the_panorama_jpeg_has_the_exif_then_the_360_metadata_and_no_temporary_file() {
        let folder = new_temp_folder(&std::env::temp_dir()).unwrap();
        let output = folder.join("pano.jpg");
        let rgb = vec![128u8; 8 * 4 * 3];
        let rows = Rows::Plain {
            rgb: &rgb,
            width: 8,
            height: 4,
        };
        let exif = b"Exif\0\0MM\0*".to_vec();
        write_panorama_jpeg(&output, rows, 90, Some(exif.clone())).unwrap();
        let bytes = std::fs::read(&output).unwrap();
        let at = |needle: &[u8]| bytes.windows(needle.len()).position(|w| w == needle);
        let (e, x) = (at(&exif).unwrap(), at(b"GPano:ProjectionType").unwrap());
        assert!(e < x);
        // The initial view and the software, as the Insta360 Studio export.
        for field in [
            &b"GPano:InitialViewVerticalFOVDegrees=\"95\""[..],
            b"GPano:InitialHorizontalFOVDegrees=\"100\"",
            b"GPano:StitchingSoftware=\"insta360-stitch\"",
        ] {
            assert!(at(field).is_some());
        }
        assert_eq!(exif_segment(&bytes[..]), Some(exif));
        let names: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["pano.jpg"]);
        std::fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn the_decoder_keeps_the_lens_order_and_the_full_range() {
        let line = |range: &str| {
            format!(
                "width=64|height=64|r_frame_rate=24/1|nb_frames=5|color_range={range}
"
            )
        };
        let args = |range: &str, lens_size: usize| -> Vec<String> {
            let probe = parse_probe(&line(range).repeat(2)).unwrap();
            decoder_command(
                &test_video_options(),
                &probe,
                lens_size,
                None,
                Path::new("in.insv"),
                FrameRange::whole(&probe),
            )
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
        };
        let full = args("pc", 64);
        assert!(
            full.contains(&"[0:v:1]fps=24/1:start_time=0.000000:eof_action=pass[l0];[0:v:0]fps=24/1:start_time=0.000000:eof_action=pass[l1];[l0][l1]vstack=inputs=2,format=yuvj420p[v]".to_string()),
            "{full:?}"
        );
        assert!(
            full.windows(2).any(|w| w == ["-pix_fmt", "yuvj420p"]),
            "{full:?}"
        );
        // The decoder threads and the options of the user come before the input, the options of the user last.
        let mut options = test_video_options();
        options.decoder_threads = 3;
        options.decoder_args = ["-threads", "8"].map(String::from).to_vec();
        let probe = parse_probe(&line("pc").repeat(2)).unwrap();
        let tuned: Vec<_> = decoder_command(
            &options,
            &probe,
            64,
            None,
            Path::new("in.insv"),
            FrameRange::whole(&probe),
        )
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
        let input = tuned.iter().position(|a| a == "file:in.insv").unwrap();
        let threads: Vec<_> = (0..input)
            .filter(|&i| tuned[i] == "-threads")
            .map(|i| &tuned[i + 1])
            .collect();
        assert_eq!(threads, ["3", "8"], "{tuned:?}");
        assert!(
            tuned[..input]
                .windows(2)
                .any(|w| w == ["-filter_complex_threads", "1"]),
            "{tuned:?}"
        );
        let limited = args("tv", 32);
        let filter = "[l0][l1]vstack=inputs=2,scale=32:64:flags=area:in_h_chr_pos=0:out_h_chr_pos=0:in_range=tv:out_range=pc,format=yuv420p12le,format=yuvj420p[v]";
        assert!(limited.iter().any(|a| a.ends_with(filter)), "{limited:?}");
        assert!(
            limited.windows(2).any(|w| w == ["-pix_fmt", "yuvj420p"]),
            "{limited:?}"
        );
    }

    #[test]
    fn the_scaled_colour_planes_stay_at_their_position() {
        if !crate::wind_filter::common::has("ffmpeg") {
            return;
        }
        let dir = new_temp_folder(&std::env::temp_dir()).unwrap();
        let input = dir.join("in.mkv");
        // Each colour sample is 7 levels more than the sample to its left.
        let ramp =
            "color=size=64x64:rate=24:duration=0.1,format=yuv420p,geq=lum=128:cb=10+7*X:cr=10+7*X";
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", ramp])
            .args(["-map", "0", "-map", "0", "-c:v", "ffv1"])
            .arg(&input)
            .status()
            .unwrap();
        assert!(status.success());
        let line = "width=64|height=64|r_frame_rate=24/1|nb_frames=1|color_range=tv\n";
        let probe = parse_probe(&line.repeat(2)).unwrap();
        let options = test_video_options();
        let range = FrameRange::whole(&probe);
        for size in [32, 48] {
            let out = decoder_command(&options, &probe, size, None, &input, range)
                .output()
                .unwrap();
            assert_eq!(out.stdout.len(), size * size * 3, "{size}");
            // The stitch reads colour sample x at luma column 2x (left siting).
            let (row, scale) = (
                &out.stdout[2 * size * size..][..size / 2],
                64.0 / size as f64,
            );
            let columns = 3..size / 2 - 3;
            let count = columns.len() as f64;
            let shift = columns.map(|x| {
                let source = ((2.0 * x as f64 + 0.5) * scale - 0.5) / 2.0;
                // The decoder gives full range.
                let limited = (f64::from(row[x]) - 128.0) * 224.0 / 255.0 + 128.0;
                (limited - 10.0) / 7.0 - source
            });
            let shift = shift.sum::<f64>() / count * 2.0 / scale;
            assert!(shift.abs() < 0.08, "{size}: {shift} pixels");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The X6 records 10 bits with a limited range.
    #[test]
    fn the_decoder_changes_a_limited_range_to_full_range() {
        if !crate::wind_filter::common::has("ffmpeg") {
            return;
        }
        let dir = new_temp_folder(&std::env::temp_dir()).unwrap();
        let input = dir.join("in.mkv");
        let mut options = test_video_options();
        // (10-bit limited range, 8-bit full range, 10-bit full range) of Y and of the two colour planes.
        for (luma, chroma) in [
            ((64, 0, 0), (512, 128, 512)),
            ((940, 255, 1023), (960, 255, 1023)),
            ((502, 128, 512), (64, 0, 0)),
        ] {
            let source = format!(
                "color=size=64x64:rate=24:duration=0.1,format=yuv420p10le,geq=lum={}:cb={1}:cr={1}",
                luma.0, chroma.0
            );
            let status = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i", &source])
                .args([
                    "-map",
                    "0",
                    "-map",
                    "0",
                    "-c:v",
                    "ffv1",
                    "-color_range",
                    "tv",
                ])
                .arg(&input)
                .status()
                .unwrap();
            assert!(status.success());
            // A stream without the tag is also limited range.
            for tag in ["|color_range=tv", ""] {
                let line = format!("width=64|height=64|r_frame_rate=24/1|nb_frames=1{tag}\n");
                let probe = parse_probe(&line.repeat(2)).unwrap();
                for size in [64, 32] {
                    let range = FrameRange::whole(&probe);
                    options.ten_bit = true;
                    let out = decoder_command(&options, &probe, size, None, &input, range)
                        .output()
                        .unwrap();
                    let samples: Vec<i32> = (out.stdout.as_chunks::<2>().0.iter())
                        .map(|&b| u16::from_le_bytes(b).into())
                        .collect();
                    assert_eq!(samples.len(), 3 * size * size);
                    let (y, colour) = samples.split_at(2 * size * size);
                    let near =
                        |plane: &[i32], want: i32| plane.iter().all(|v| (v - want).abs() <= 1);
                    assert!(near(y, luma.2), "{luma:?} {tag} {size}: {}", y[0]);
                    assert!(
                        near(colour, chroma.2),
                        "{chroma:?} {tag} {size}: {}",
                        colour[0]
                    );
                    options.ten_bit = false;
                    let out = decoder_command(&options, &probe, size, None, &input, range)
                        .output()
                        .unwrap();
                    let (y, colour) = out.stdout.split_at(2 * size * size);
                    assert_eq!(colour.len(), size * size);
                    let near = |plane: &[u8], want: i32| {
                        plane.iter().all(|&v| (i32::from(v) - want).abs() <= 1)
                    };
                    assert!(near(y, luma.1), "{luma:?} {tag} {size}: {}", y[0]);
                    assert!(
                        near(colour, chroma.1),
                        "{chroma:?} {tag} {size}: {}",
                        colour[0]
                    );
                }
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_photo_that_is_not_a_jpeg_gives_an_error_with_its_path() {
        let dir = new_temp_folder(&std::env::temp_dir()).unwrap();
        let path = dir.join("broken.insp");
        std::fs::write(&path, b"no picture").unwrap();
        let error = decode_photo(&path, &mut Vec::new())
            .unwrap_err()
            .to_string();
        assert!(error.contains("broken.insp"), "{error}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_stabilization_is_the_requested_one_else_follow_for_a_time_shift_else_lock() {
        assert_eq!(stabilization_for(None, false), Stabilization::Lock);
        assert_eq!(stabilization_for(None, true), Stabilization::Follow);
        for time_shift in [false, true] {
            let off = stabilization_for(Some(StabilizationArg::Off), time_shift);
            assert_eq!(off, Stabilization::Off);
            let lock = stabilization_for(Some(StabilizationArg::Lock), time_shift);
            assert_eq!(lock, Stabilization::Lock);
        }
    }

    #[test]
    fn lock_without_orientations_uses_off_and_other_errors_stop() {
        let rotations = |error: fn() -> insta360_stitch::Error| {
            move |mode| match mode {
                Stabilization::Off => Ok(vec![IDENTITY]),
                _ => Err(error()),
            }
        };
        let unsupported = || insta360_stitch::Error::Unsupported("too short".into());
        let invalid = || insta360_stitch::Error::InvalidArgument("bad".into());
        assert_eq!(
            stabilize(Stabilization::Lock, rotations(unsupported)).unwrap(),
            (Stabilization::Off, vec![IDENTITY])
        );
        assert!(stabilize(Stabilization::Follow, rotations(invalid)).is_err());
        let lock = stabilize(Stabilization::Lock, |_| Ok(vec![IDENTITY; 2])).unwrap();
        assert_eq!(lock.0, Stabilization::Lock);
    }

    #[test]
    fn frames_without_motion_data_near_their_time_are_found() {
        let second = |s: usize| s as f64 * 1e6;
        let times: Vec<f64> = (0..10).map(second).collect();
        // Samples each 50 ms from 1 s to 3 s and from 5 s to 7.95 s.
        let samples: Vec<f64> = (20..=60).chain(100..160).map(|i| i as f64 * 5e4).collect();
        let missing = |first, count| {
            let range = FrameRange {
                first,
                count,
                repeat_last: 0,
            };
            frames_without_motion(&times, &samples, range)
        };
        assert_eq!(missing(0, 10), [0, 4, 9]);
        assert_eq!(missing(5, 4), [0; 0]);
    }

    #[test]
    fn a_file_without_imu_data_gives_no_imu_data_and_other_errors_stop() {
        let none = imu_or_empty(Err(insta360_stitch::Error::Unsupported(
            "no IMU record in trailer".into(),
        )))
        .unwrap();
        assert!(none.is_empty());
        let io = std::io::Error::other("disk");
        assert!(imu_or_empty(Err(insta360_stitch::Error::Io(io))).is_err());
    }

    #[test]
    fn read_frames_gives_full_frames_and_stops_at_the_end_or_the_limit() {
        let data: Vec<u8> = (0..10).collect();
        let run = |limit: usize| {
            let (free_tx, free) = sync_channel(4);
            let (full_tx, full) = sync_channel(4);
            for _ in 0..4 {
                free_tx.send(Vec::new()).unwrap();
            }
            let n = read_frames(&data[..], 4, limit, free, full_tx).unwrap();
            (n, full.iter().collect::<Vec<_>>())
        };
        // 10 bytes in frames of 4: two full frames, the rest is not a frame.
        assert_eq!(run(10), (2, vec![vec![0, 1, 2, 3], vec![4, 5, 6, 7]]));
        assert_eq!(run(1), (1, vec![vec![0, 1, 2, 3]]));
    }
}

//! The stitch of the frames of a video in order, or of one frame at once.

use std::collections::VecDeque;
use std::sync::Arc;

#[cfg(feature = "gpu")]
use super::GpuVideo;
use super::{FrameFlow, FrameFusion, FrameRotation, FrameStitcher};
use crate::error::{invalid, Result};
use crate::fusion::FusionHistory;
use crate::GpuMode;

/// The frames on each side of a frame whose seam flows give the seam flow of the frame, as Insta360 (t - 2 to t + 2).
const FLOW_RADIUS: usize = 2;

/// The options of [`VideoStitcher::new`]. The default is that of the CLI: Studio uses its neural network for the seam.
#[derive(Clone, Debug, PartialEq)]
pub struct VideoStitcherOptions {
    /// Moves the picture of each lens at the seam, thus a near object does not show two times. Set it to `false` for
    /// the Bullet Time view: there, the seam is nearer to Studio without it.
    pub seam_flow: bool,
    /// Matches the colours of the two lenses at the seam.
    pub color_fusion: bool,
    pub gpu: GpuMode,
}

impl Default for VideoStitcherOptions {
    fn default() -> Self {
        VideoStitcherOptions {
            seam_flow: true,
            color_fusion: true,
            gpu: GpuMode::Auto,
        }
    }
}

/// What a frame needs before its stitch.
struct Prepared {
    flow: Option<FrameFlow>,
    fusion: Option<FrameFusion>,
}

/// Runs `a` on a thread of rayon and `b` on this thread, at the same time. It waits for both, also after a panic in one
/// of them. `b` can wait for the GPU, and such a wait would block a thread of rayon.
#[cfg(feature = "parallel")]
fn both<A: Send, B>(a: impl FnOnce() -> A + Send, b: impl FnOnce() -> B) -> (A, B) {
    let mut first = None;
    let second = rayon::in_place_scope(|scope| {
        scope.spawn(|_| first = Some(a()));
        b()
    });
    (first.expect("the scope waits for it"), second)
}

#[cfg(not(feature = "parallel"))]
fn both<A, B>(a: impl FnOnce() -> A, b: impl FnOnce() -> B) -> (A, B) {
    (a(), b())
}

/// Stitches the frames of a video: push the decoded frames in order, and take the stitched frames in the same order. For
/// a jump, [`VideoStitcher::frame`] gives one frame at once.
///
/// The seam flow of a frame is the mean of the flows of 5 frames, and the stitch of a frame runs at the same time as the
/// seam flow of a later one. Thus, a stitched frame is ready 3 frames later, and one more on the GPU. Without the seam
/// flow, it is ready at once, or one frame later on the GPU. The input and output frames are those of
/// [`FrameStitcher::stitch_yuv420`].
///
/// On the processor, the result is the same to the byte as that of the CLI without denoise. For the denoise, push the
/// stitched frames into a [`crate::Denoiser`].
///
/// ```no_run
/// # use insta360_stitch::{Recording, Result, VideoStitcher, VideoStitcherOptions};
/// # fn stitch(recording: Recording, decoded: Vec<Vec<u8>>, show: impl Fn(Vec<u8>)) -> Result<()> {
/// let frames = recording.stitcher.frame_stitcher(3840, &Default::default())?;
/// let options = VideoStitcherOptions::default();
/// let mut video = VideoStitcher::new(frames, recording.rotations, &options);
/// for frame in decoded {
///     video.push(frame)?.into_iter().for_each(&show);
/// }
/// while let Some(last) = video.finish()? {
///     show(last);
/// }
/// # Ok(())
/// # }
/// ```
pub struct VideoStitcher {
    frames: FrameStitcher,
    rotations: Arc<[FrameRotation]>,
    seam_flow: bool,
    color_fusion: bool,
    /// The number of the next frame to push.
    next: usize,
    /// The frames that wait for their stitch, with their numbers.
    held: VecDeque<(usize, Vec<u8>)>,
    /// The data of at most [`FLOW_RADIUS`] frames before `held`, then of the frames of `held`.
    near: VecDeque<Prepared>,
    history: FusionHistory,
    /// The frames that are stitched, but not given: a jump on the GPU takes them out of the GPU.
    ready: VecDeque<Vec<u8>>,
    ended: bool,
    #[cfg(feature = "gpu")]
    gpu: Option<GpuVideo>,
    gpu_reason: Option<String>,
}

impl VideoStitcher {
    /// `rotations`: the rotation of each frame of the video, for example [`crate::Recording::rotations`]. The frame
    /// numbers of this type are the positions in it. An `Arc` shares them with a second stitcher.
    ///
    /// Without a GPU that can do the work, the processor stitches the frames (see [`VideoStitcher::gpu_reason`]).
    pub fn new(
        frames: FrameStitcher,
        rotations: impl Into<Arc<[FrameRotation]>>,
        options: &VideoStitcherOptions,
    ) -> VideoStitcher {
        #[cfg(feature = "gpu")]
        let (gpu, gpu_reason) = match options.gpu {
            GpuMode::Off => (None, Some(crate::GPU_OFF.to_string())),
            GpuMode::Auto => match frames.gpu_video() {
                Ok(gpu) => (Some(gpu), None),
                Err(crate::Error::Unsupported(why)) => (None, Some(why)),
                Err(error) => (None, Some(error.to_string())),
            },
        };
        #[cfg(not(feature = "gpu"))]
        let gpu_reason = Some(match options.gpu {
            GpuMode::Off => crate::GPU_OFF.to_string(),
            GpuMode::Auto => "the library is built without the feature gpu".to_string(),
        });
        VideoStitcher {
            frames,
            rotations: rotations.into(),
            seam_flow: options.seam_flow,
            color_fusion: options.color_fusion,
            next: 0,
            held: VecDeque::new(),
            near: VecDeque::new(),
            history: FusionHistory::default(),
            ready: VecDeque::new(),
            ended: false,
            #[cfg(feature = "gpu")]
            gpu,
            gpu_reason,
        }
    }

    /// The stitcher of one frame, with the sizes of the frames.
    pub fn frames(&self) -> &FrameStitcher {
        &self.frames
    }

    /// The name of the GPU that stitches the frames, or `None` when the processor stitches them.
    pub fn gpu(&self) -> Option<&str> {
        #[cfg(feature = "gpu")]
        return self.gpu.as_ref().map(|gpu| gpu.name());
        #[cfg(not(feature = "gpu"))]
        None
    }

    /// Why the processor stitches the frames, or `None` when a GPU stitches them.
    pub fn gpu_reason(&self) -> Option<&str> {
        self.gpu_reason.as_deref()
    }

    /// Adds the next frame. Gives the oldest stitched frame that is not given yet, if one is ready.
    ///
    /// A frame that is refused ([`crate::Error::InvalidArgument`]) does not change the sequence. After an error of the
    /// GPU, make a new stitcher. After a panic, use [`VideoStitcher::seek`] to start again, not
    /// [`VideoStitcher::finish`].
    pub fn push(&mut self, frame: Vec<u8>) -> Result<Option<Vec<u8>>> {
        if self.ended {
            return invalid(
                "the video has finished, or it stopped after an error: use seek to start again",
            );
        }
        self.check(self.next, &frame)?;
        let mut history = std::mem::take(&mut self.history);
        // The frame before the new one is the last one that the seam flow of the oldest frame needs.
        let stitch = self.seam_flow && self.held.len() > FLOW_RADIUS;
        // A panic below leaves a hole in the sequence.
        self.ended = true;
        let (prepared, stitched) = both(
            || self.prepare(&frame, &mut history),
            || stitch.then(|| self.stitch_oldest()),
        );
        self.ended = false;
        self.history = history;
        if let Some(stitched) = stitched {
            self.drop_oldest(stitched)?;
        }
        self.near.push_back(prepared?);
        self.held.push_back((self.next, frame));
        self.next += 1;
        // Without the seam flow, there is no slow work to do beside the stitch: the frame does not wait.
        if !self.seam_flow {
            let stitched = self.stitch_oldest();
            self.drop_oldest(stitched)?;
        }
        Ok(self.ready.pop_front())
    }

    /// Ends the video. Each call gives one more of the last frames, then `None`.
    pub fn finish(&mut self) -> Result<Option<Vec<u8>>> {
        self.ended = true;
        while self.ready.is_empty() && !self.held.is_empty() {
            let stitched = self.stitch_oldest();
            self.drop_oldest(stitched)?;
        }
        if self.ready.is_empty() {
            return self.take_from_gpu();
        }
        Ok(self.ready.pop_front())
    }

    /// Starts again: the next frame that you push is frame `n`. The frames that are not given are lost.
    pub fn seek(&mut self, n: usize) {
        // A GPU that is lost gives its error again at the next frame.
        self.take_from_gpu().ok();
        self.held.clear();
        self.near.clear();
        self.ready.clear();
        self.history = FusionHistory::default();
        self.next = n;
        self.ended = false;
    }

    /// Stitches frame `n` at once, for a jump. The sequence of [`VideoStitcher::push`] does not change.
    ///
    /// The seam flow comes only from this frame, and the colour fusion does not know the frames before it. Thus, the
    /// seam can be a little different from that of the sequence. To follow a drag, switch the seam flow off: it needs most
    /// of the time.
    pub fn frame(&mut self, n: usize, frame: &[u8]) -> Result<Vec<u8>> {
        self.check(n, frame)?;
        // The GPU can have a frame of the sequence: it comes out now, and the next `push` or `finish` gives it.
        let earlier = self.take_from_gpu()?;
        self.ready.extend(earlier);
        let prepared = self.prepare(frame, &mut FusionHistory::default())?;
        let flow = prepared.flow.as_ref();
        match self.stitch(n, flow, prepared.fusion.as_ref(), frame)? {
            Some(out) => Ok(out),
            None => Ok(self.take_from_gpu()?.expect("the frame is on the GPU")),
        }
    }

    fn check(&self, n: usize, frame: &[u8]) -> Result<()> {
        if n >= self.rotations.len() {
            return invalid(format!(
                "there is no rotation for frame {n}: the video has {} frames",
                self.rotations.len()
            ));
        }
        self.frames.check_input(frame)
    }

    fn prepare(&self, frame: &[u8], history: &mut FusionHistory) -> Result<Prepared> {
        Ok(Prepared {
            flow: match self.seam_flow {
                true => self.frames.frame_flow(frame)?,
                false => None,
            },
            fusion: match self.color_fusion {
                true => Some(self.frames.frame_fusion(frame, history)?),
                false => None,
            },
        })
    }

    /// Stitches the first frame of `held`. The frames after it are in `held` or do not exist.
    fn stitch_oldest(&self) -> Result<Option<Vec<u8>>> {
        let (n, frame) = &self.held[0];
        let fusion = &self.near[self.near.len() - self.held.len()].fusion;
        let flows: Vec<&FrameFlow> = self.near.iter().filter_map(|p| p.flow.as_ref()).collect();
        let flow = (!flows.is_empty()).then(|| FrameFlow::mean(&flows));
        self.stitch(*n, flow.as_ref(), fusion.as_ref(), frame)
    }

    /// Removes the first frame of `held` after its stitch, which gave `out`.
    fn drop_oldest(&mut self, out: Result<Option<Vec<u8>>>) -> Result<()> {
        if self.near.len() - self.held.len() == FLOW_RADIUS || !self.seam_flow {
            self.near.pop_front();
        }
        self.held.pop_front();
        // An error here leaves a hole in the sequence.
        self.ended |= out.is_err();
        self.ready.extend(out?);
        Ok(())
    }

    /// Stitches frame `n`. The processor gives this frame, the GPU gives the frame before it.
    fn stitch(
        &self,
        n: usize,
        flow: Option<&FrameFlow>,
        fusion: Option<&FrameFusion>,
        frame: &[u8],
    ) -> Result<Option<Vec<u8>>> {
        let mut out = vec![0; self.frames.output_frame_bytes()];
        let rotation = &self.rotations[n];
        #[cfg(feature = "gpu")]
        if let Some(gpu) = &self.gpu {
            return self
                .frames
                .stitch_yuv420_gpu(gpu, rotation, flow, fusion, frame, out);
        }
        self.frames
            .stitch_yuv420(rotation, flow, fusion, frame, &mut out)?;
        Ok(Some(out))
    }

    /// The frame that is on the GPU, if any.
    fn take_from_gpu(&self) -> Result<Option<Vec<u8>>> {
        #[cfg(feature = "gpu")]
        if let Some(gpu) = &self.gpu {
            return self.frames.finish_gpu(gpu);
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    /// A test that is one after the other would wait for the time limit.
    #[cfg(feature = "parallel")]
    #[test]
    fn both_run_at_the_same_time() {
        let limit = std::time::Duration::from_secs(60);
        let (to_a, from_b) = std::sync::mpsc::channel();
        let (to_b, from_a) = std::sync::mpsc::channel();
        let (a, b) = both(
            move || to_b.send(()).is_ok() && from_b.recv_timeout(limit).is_ok(),
            move || to_a.send(()).is_ok() && from_a.recv_timeout(limit).is_ok(),
        );
        assert!(a && b);
    }

    /// A stitcher for 8 frames of a small video, and one frame.
    fn small_video(gpu: GpuMode) -> (VideoStitcher, Vec<u8>) {
        let photo = include_bytes!("../../../../tests/fixtures/synthetic_x5.insp");
        let stitcher = crate::Stitcher::new(crate::parse_trailer(photo).unwrap());
        let frames = stitcher.frame_stitcher(64, &Default::default()).unwrap();
        let frame = (0..frames.input_frame_bytes()).map(|k| (40 + k * 7 % 150) as u8);
        let frame = frame.collect();
        let turn = |n: usize| crate::math::axis_rotation('z', 9.0 * n as f64);
        let rotations: Vec<_> = (0..8).map(|n| FrameRotation::fixed(turn(n))).collect();
        let options = VideoStitcherOptions {
            gpu,
            ..Default::default()
        };
        (VideoStitcher::new(frames, rotations, &options), frame)
    }

    #[test]
    fn after_a_panic_in_the_stitch_the_sequence_needs_a_seek() {
        let (mut video, frame) = small_video(GpuMode::Off);
        for _ in 0..3 {
            assert!(video.push(frame.clone()).unwrap().is_none());
        }
        // There is no rotation for this frame.
        video.held[0].0 = 8;
        catch_unwind(AssertUnwindSafe(|| video.push(frame.clone()))).unwrap_err();
        let error = video.push(frame.clone()).unwrap_err().to_string();
        assert!(error.contains("use seek"), "{error}");
        video.seek(0);
        for n in 0..4 {
            assert_eq!(video.push(frame.clone()).unwrap().is_some(), n == 3);
        }
    }

    #[test]
    fn after_a_panic_before_the_first_stitch_the_sequence_needs_a_seek_too() {
        let (mut video, frame) = small_video(GpuMode::Off);
        assert!(video.push(frame.clone()).unwrap().is_none());
        // A frame without pixels is not possible from outside.
        let size = std::mem::take(&mut video.frames.lens_size);
        catch_unwind(AssertUnwindSafe(|| video.push(Vec::new()))).unwrap_err();
        video.frames.lens_size = size;
        let error = video.push(frame).unwrap_err().to_string();
        assert!(error.contains("use seek"), "{error}");
    }

    #[cfg(feature = "seam-model")]
    #[test]
    fn an_error_of_the_seam_flow_does_not_lose_the_frame_of_the_stitch_beside_it() {
        // The GPU gives a frame one call later: a second stitch of the same frame would come out also.
        for gpu in [GpuMode::Off, GpuMode::Auto] {
            let (mut video, frame) = small_video(gpu);
            // `bad`: before each frame, a push with a network that fails.
            let mut run = |bad: bool| {
                let mut out = Vec::new();
                for _ in 0..8 {
                    if bad {
                        video.frames.seam_model = Some(crate::seam_model::tests::nan_model());
                        let error = video.push(frame.clone()).unwrap_err().to_string();
                        assert!(error.contains("a value that is not a number"), "{error}");
                        video.frames.seam_model = None;
                    }
                    out.extend(video.push(frame.clone()).unwrap());
                }
                while let Some(last) = video.finish().unwrap() {
                    out.push(last);
                }
                video.seek(0);
                out
            };
            let good = run(false);
            assert!(good.len() == 8 && good[0] != good[1]);
            assert!(run(true) == good);
        }
    }

    #[test]
    fn a_panic_of_one_of_both_comes_after_the_end_of_the_other() {
        for first in [true, false] {
            let done = std::sync::atomic::AtomicUsize::new(0);
            let part = |fails: bool| {
                assert!(!fails, "a panic of the test");
                std::thread::sleep(std::time::Duration::from_millis(50));
                done.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            };
            catch_unwind(AssertUnwindSafe(|| both(|| part(first), || part(!first)))).unwrap_err();
            // Without rayon, a panic of the first one stops before the second one starts.
            let ran = usize::from(cfg!(feature = "parallel") || !first);
            assert_eq!(done.into_inner(), ran);
        }
    }
}

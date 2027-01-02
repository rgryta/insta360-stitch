from array import array
from collections.abc import Callable, Sequence
from os import PathLike
from pathlib import Path
from typing import Literal, TypeAlias

from typing_extensions import Buffer

class UnsupportedError(ValueError):
    """The library cannot stitch this file. A retry will not help."""

class Insta360File:
    """An Insta360 .insp or .insv file. The constructor reads its trailer."""

    def __init__(
        self,
        path: str | PathLike[str],
        *,
        gpu: Literal["auto", "off"] = "auto",
        dive_case: Literal["underwater", "above-water"] | None = None,
    ) -> None:
        """Reads the trailer of the file at ``path``.

        ``gpu`` is the use of the GPU for a full photo, as "Image Processing Acceleration" in Insta360 Studio:
        ``"auto"`` uses the GPU when there is one and the processor when the GPU cannot do the work, ``"off"`` always
        uses the processor. Another value raises ``ValueError``.

        ``dive_case`` is for a photo of the X4 in its dive case (``accessory`` is ``"DivingWater23"``): the file does not tell
        if the camera was under water. ``None`` is ``"underwater"``. It has no effect on other files.

        It reads only the records that the stitcher needs, and not the image or video data.
        It raises ``UnsupportedError`` if the file has no Insta360 trailer.
        It raises ``OSError`` if the read operation fails. The constructor releases the GIL.
        """
    @staticmethod
    async def open_async(
        path: str | PathLike[str],
        *,
        gpu: Literal["auto", "off"] = "auto",
        dive_case: Literal["underwater", "above-water"] | None = None,
    ) -> Insta360File:
        """The async form of the constructor. The event loop does not wait while the trailer is read."""
    @property
    def stitchable(self) -> bool:
        """Is ``True`` if the library supports the calibration, the lens guard and the IMU data."""
    @property
    def unsupported_reason(self) -> str | None:
        """The reason why the library cannot stitch the file, or ``None``."""
    @property
    def local_time(self) -> str | None:
        """The time on the camera clock when the camera made the file, as ``YYYYMMDDhhmmss``."""
    @property
    def camera(self) -> str | None:
        """The name of the camera, for example ``Insta360 X5``, or ``None`` if the file does not have it."""
    @property
    def recording_mode(self) -> str | None:
        """The name of the recording mode, as Insta360 Studio has it: for example ``VIDEO_NORMAL``, ``VIDEO_TIMESHIFT``,
        ``PHOTO_NORMAL`` or ``PHOTO_HDR``. ``None`` if the file has no mode, or one that this library does not know."""
    @property
    def accessory(self) -> str | None:
        """The name of the lens guard or accessory, as Insta360 Studio has it: for example ``Protect_A`` (the standard
        lens guard), ``Protect_S`` (the premium lens guard), ``DivingWater`` or ``Filter_ND16``. ``None`` without an
        accessory, and for one that this library does not know: ``offset_state`` has its number."""
    @property
    def offset_state(self) -> int:
        """The number of the lens guard or accessory: 0 = none, 4 = standard guard, 5 = premium guard. See ``accessory``."""
    @property
    def start_time_ms(self) -> int | None:
        """The UTC time at the start of a video, in ms from 1970-01-01, from the clock of the camera. ``None`` for a photo,
        and for many videos of the X3 and the older cameras: they do not have it."""
    @property
    def is_hdr(self) -> bool:
        """Is ``True`` for an HDR video, and for a photo of an HDR bracket."""
    @property
    def is_pure_video(self) -> bool:
        """Is ``True`` for a ``PUREVIDEO`` (night) recording: the camera already filters its noise in time."""
    @property
    def studio_denoises(self) -> bool:
        """Is ``True`` when Insta360 Studio denoises this video. Studio does not denoise a video that the camera chip
        already filtered in time (``mctf_process_type`` 2)."""
    @property
    def studio_defringes(self) -> bool:
        """Is ``True`` when Insta360 Studio removes the purple fringes of this video: the camera asks for it.
        See ``Defringer``."""
    @property
    def is_time_shift(self) -> bool:
        """Is ``True`` for a TimeShift (hyperlapse) recording."""
    @property
    def is_bullet_time(self) -> bool:
        """Is ``True`` for a Bullet Time recording."""
    @property
    def highlights_ms(self) -> list[float]:
        """The highlight marks that the user set during the recording, in ms from the first frame."""
    def gps_track(self, smooth: bool = True) -> list[tuple[int, float, float, float]]:
        """The GPS track of the recording as ``(time_ms, latitude, longitude, altitude)``, one point for each second.

        ``time_ms`` is the UTC time in ms from 1970-01-01, the positions are in degrees (+ north, + east) and the
        altitude is in metres. The list is empty if the file has no GPS data. ``smooth`` smooths the positions as
        Insta360 Studio.
        """
    def gpx(self, smooth: bool = True) -> str | None:
        """The GPS track as the text of a GPX file, as "Export GPX file" of Insta360 Studio, or ``None`` if the file has
        no GPS data. ``smooth`` is as in ``gps_track``."""
    @property
    def iso(self) -> int | None:
        """The ISO that was set by hand on the camera, or ``None`` for auto exposure (the camera does not write the ISO then)."""
    def denoise_settings(self, lens_size: int, fps: float) -> tuple[float, int]:
        """The denoise setting of Insta360 Studio for this video, as ``(knee, limit)``.

        Give it to ``Denoiser(width, height, strength, settings)``. ``lens_size`` is the width of a lens stream of the
        file, ``fps`` its frame rate. The setting follows the recording mode, the frame size and the ISO.
        """
    @property
    def photo_gpu(self) -> str | None:
        """The name of the GPU that stitched the last full photo, or ``None`` when the processor stitched it or before
        the first full photo. A band (``stitch_photo_band``) is stitched on the processor, except a band of all rows (a full photo)."""
    @property
    def photo_gpu_reason(self) -> str | None:
        """Why the processor stitched the last full photo (no GPU, a photo that the GPU cannot stitch, ``gpu="off"``
        or ``INSTA360_STITCH_NO_GPU``), or ``None`` when a GPU stitched it or before the first full photo."""
    @property
    def preview_size(self) -> tuple[int, int] | None:
        """The width and height of the preview, or ``None`` if the trailer has no preview."""
    def preview(self) -> tuple[int, int, bytes]:
        """Gives the small preview that the camera stitched, as ``(width, height, rgb_bytes)``. It releases the GIL."""
    async def preview_async(self) -> tuple[int, int, bytes]:
        """The async form of ``preview``. The event loop does not wait while the preview is read and converted."""
    def stitch_photo(self, raw: Buffer, width: int, height: int, channels: int = 3) -> bytes:
        """Stitches the decoded raw pixels into an equirectangular image.

        ``raw`` can be ``bytes``, ``bytearray``, ``memoryview`` or a C-contiguous ``uint8`` array.
        The function reads it without a copy. Do not change ``raw`` while the function runs.
        The two lenses are side by side (``width == 2 * height``).
        The output has the same size and channels. This function releases the GIL.
        """
    async def stitch_photo_async(self, raw: Buffer, width: int, height: int, channels: int = 3) -> bytes:
        """The async form of ``stitch_photo``. The event loop does not wait while the photo is stitched.

        If you cancel the call, the stitch continues to the end on its thread. Do not change ``raw`` until it is complete.
        """
    def stitch_photo_band(
        self, raw: Buffer, width: int, height: int, first_row: int, rows: int, channels: int = 3
    ) -> bytes:
        """Stitches only the output rows ``first_row`` to ``first_row + rows - 1`` of the photo.

        Use it to stitch a photo in parts, for example to show progress or to limit memory.
        The arguments ``raw``, ``width``, ``height`` and ``channels`` are the same as for ``stitch_photo``.
        This function releases the GIL.
        """
    async def stitch_photo_band_async(
        self, raw: Buffer, width: int, height: int, first_row: int, rows: int, channels: int = 3
    ) -> bytes:
        """The async form of ``stitch_photo_band``."""
    def stitch_photo_bands(
        self,
        raw: Buffer,
        width: int,
        height: int,
        rows_per_band: int,
        handler: Callable[[int, bytes], object],
        channels: int = 3,
    ) -> None:
        """Stitches the full photo and gives it to ``handler(first_row, band)`` in bands of ``rows_per_band`` rows.

        The bands come in order from the top, and the last one can have fewer rows. Thus only one band is in memory, not
        the full output. The GPU stitches the photo as in ``stitch_photo``. An error in ``handler`` stops the stitch, and
        this function raises it. ``handler`` must not be ``async``. ``handler`` runs on the thread of the call. The stitch between two bands releases the
        GIL. The arguments ``raw``, ``width``, ``height`` and ``channels`` are the same as for ``stitch_photo``.
        """
    def stitch_bracket(self, raws: Sequence[Buffer], width: int, height: int) -> bytes:
        """Merges the photos of an HDR bracket (3 or more exposures) and stitches the result, as Insta360 Studio.

        Use the file of the first photo of the bracket: the output has the level of that photo. ``raws`` has the
        decoded RGB pixels (3 channels) of each photo, in any order. The output has the size of one photo.
        It raises ``UnsupportedError`` for a bracket of 2 photos. This function releases the GIL.
        """
    async def stitch_bracket_async(self, raws: Sequence[Buffer], width: int, height: int) -> bytes:
        """The async form of ``stitch_bracket``. At the end, the copy of the photo into Python stops the event loop
        (approximately 0.1 s for a photo of 11904 x 5952)."""
    def live_view(self, lens_size: int) -> LiveView:
        """Makes a live view of a photo, with one frame (0). ``lens_size`` is the height of the photo in the file.

        For a video, use ``Recording.live_view``. Releases the GIL.
        """

async def add_spherical_metadata_async(input: str | PathLike[str], output: str | PathLike[str]) -> None:
    """The async form of ``add_spherical_metadata``. The event loop does not wait while the file is copied."""

class CameraFile:
    """A file of a recording or a shot, from ``group_files``."""

    @property
    def path(self) -> Path:
        """The file with the camera data. Open this one."""
    @property
    def second_lens(self) -> Path | None:
        """The file with lens 1, when each lens has its own file (X3, ONE X2, ONE X)."""
    @property
    def small_copy(self) -> Path | None:
        """The small copy that the camera writes next to a video."""

def group_files(paths: Sequence[str | PathLike[str]]) -> list[list[CameraFile]]:
    """Groups the files of camera folders by their names, without a look into the files.

    Each group is one recording or one shot. A long video has more than one file, in the order of the recording. The photos
    of an HDR bracket or a burst have one group too: ``Insta360File.recording_mode`` tells which it is. Files with another
    extension than .insv, .insp and .lrv are not in the result. A file that does not belong to another one is a group of
    one file, also a file with a name that is not from the camera. The groups are in the order of their names.

    For a video, give a group to ``Recording``: ``Recording([(f.path, None, f.second_lens) for f in group])``.
    """

class LensStreams:
    """The lens streams of a video of the camera, from the header of its file. See ``lens_streams``."""

    @property
    def size(self) -> int:
        """The width of the picture of one lens in the file."""
    @property
    def height(self) -> int:
        """The height of the picture of one lens: less than ``size`` for a Bullet Time clip (see
        ``Recording.band_offset``)."""
    @property
    def side_by_side(self) -> bool:
        """Is ``True`` if one stream has the two lenses side by side, lens 0 on the left: a small copy, or a recording of
        the ONE X with 50 frames/s. Else each lens has its own stream."""
    @property
    def rate(self) -> tuple[int, int]:
        """The frame rate as a fraction, for example 30000 and 1001. A slow-motion clip has that of the camera."""
    @property
    def fps(self) -> float:
        """The frame rate as a number."""
    @property
    def frame_count(self) -> int:
        """The number of frames that the two lenses have."""
    @property
    def full_range(self) -> bool:
        """Is ``True`` if the values go from 0 to 255. Else they go from 16 to 235: change them before the stitch."""
    @property
    def ten_bits(self) -> bool:
        """Is ``True`` if the samples have 10 bits, not 8."""
    @property
    def start_s(self) -> float:
        """The time (s) of the first picture. It is 0 for a file of the camera, but a program that cut the file can leave a
        time with only sound before it."""
    @property
    def small_copy(self) -> bool:
        """Is ``True`` if the lens pictures are those of a small copy (.lrv)."""

def lens_streams(path: str | PathLike[str], second_lens: str | PathLike[str] | None = None) -> LensStreams:
    """Reads the size, the frame rate and the number of frames of the lens streams from the header of a video file.

    ``second_lens`` is the file with lens 1, when each lens has its own file. It raises ``UnsupportedError`` for a file
    without the video of a 360 camera. This function releases the GIL.
    """

class DecoderRun:
    """One run of ffmpeg, which writes frames for the stitcher to its standard output. From ``Recording.decoder_args``."""

    @property
    def args(self) -> list[str]:
        """The arguments of ffmpeg, without the name of the program."""
    @property
    def frame_count(self) -> int:
        """The number of frames that it gives. A damaged file can give fewer."""

_Path: TypeAlias = str | PathLike[str]
_Part: TypeAlias = _Path | tuple[_Path, int | None] | tuple[_Path, int | None, _Path | None]

class Recording:
    """The camera data of a video recording of one or more files.

    It has the frames that Insta360 Studio keeps, and the rotation of each one. Output frame n is at the time n / fps. A
    frame that the camera did not write repeats the frame before it, as the filter ``fps`` of ffmpeg does.
    """

    def __init__(
        self,
        parts: Sequence[_Part],
        fps: float | None = None,
        *,
        stabilization: Literal["lock", "follow", "off"] | None = None,
        rolling_shutter: bool = True,
        start: float | None = None,
        end: float | None = None,
        camera_trim: bool = True,
        bullet_time_view: bool = False,
        dive_case: Literal["underwater", "above-water"] | None = None,
    ) -> None:
        """Reads the frame times and the motion data of the files. Releases the GIL.

        ``parts`` has the path of each file, or its path and its number of video frames: the camera splits a long recording
        into more files. When each lens has its own file (X3, ONE X2, ONE X), give the ``_00_`` file, the number of frames
        and the ``_10_`` file. ``fps`` is the frame rate of the video streams. Without a number of frames or a frame rate
        (``None``), they come from the header of the file.

        ``stabilization``: ``"lock"`` is a level horizon and a fixed view direction, ``"follow"`` is a level horizon and a
        view that turns with the camera, and with ``"off"`` the video turns and tilts with the camera. The default is
        ``"follow"`` for a TimeShift, else ``"lock"``. ``start`` and ``end`` are the time range in seconds.
        ``camera_trim`` cuts an end without a time as Studio: the trim that the camera wrote, and the part of a Bullet
        Time clip where the camera turns. ``bullet_time_view``, only for a Bullet Time clip, gives the rotations of a view
        that looks along the stick: use it with ``seam_flow=False``. ``dive_case`` is for a recording of the X4 in its dive
        case: ``None`` is ``"underwater"``, and ``notes`` then tells it.

        It raises ``UnsupportedError`` for a file that the library cannot stitch, ``OSError`` if the read operation fails
        and ``ValueError`` for wrong arguments, for example a file that is not the next part.
        """
    @staticmethod
    async def open_async(
        parts: Sequence[_Part],
        fps: float | None = None,
        *,
        stabilization: Literal["lock", "follow", "off"] | None = None,
        rolling_shutter: bool = True,
        start: float | None = None,
        end: float | None = None,
        camera_trim: bool = True,
        bullet_time_view: bool = False,
        dive_case: Literal["underwater", "above-water"] | None = None,
    ) -> Recording:
        """The async form of the constructor. The event loop does not wait while the files are read."""
    @property
    def fps(self) -> float:
        """The frame rate of the output."""
    @property
    def streams(self) -> LensStreams | None:
        """The lens streams of the first file. The other files have the same picture size and frame rate. ``None`` if the header
        of the file does not have them."""
    @property
    def frame_count(self) -> int:
        """The number of output frames of the whole recording."""
    @property
    def part_frames(self) -> list[int]:
        """The number of output frames of each file. If a file has fewer frames, repeat its last frame."""
    @property
    def file_times(self) -> bool:
        """Is ``False`` if the frame times in the files are not usable.

        Each frame of the files is then one output frame: do not use the filter ``fps`` of ffmpeg.
        """
    @property
    def first(self) -> int:
        """The first output frame of the range. Give the video stitcher the ``count`` frames from this frame."""
    @property
    def count(self) -> int:
        """The number of frames of the range."""
    @property
    def to_end(self) -> bool:
        """Is ``True`` if the range goes to the end of the recording, and no option or cut asked for its end."""
    @property
    def bullet_time_cut(self) -> tuple[int, int] | None:
        """The first and the last frame of the cut of a Bullet Time clip, or ``None``."""
    @property
    def notes(self) -> list[str]:
        """What is not as usual with this recording, for the user."""
    @property
    def highlights_ms(self) -> list[float]:
        """The highlight marks of the user in all the files, in ms of the output from the start of the recording.

        Output frame n is at n / fps, also when the range starts later. ``Insta360File.highlights_ms`` gives the time of the
        recording instead: a TimeShift or a timelapse is much shorter in the output.
        """
    def gps_track(self, smooth: bool = True) -> list[tuple[int, float, float, float]]:
        """The GPS track of all the files, see ``Insta360File.gps_track``."""
    def gpx(self, smooth: bool = True) -> str | None:
        """The GPS track of all the files as the text of a GPX file, see ``Insta360File.gpx``."""
    def decoder_args(
        self,
        first: int = 0,
        count: int | None = None,
        *,
        scaled_lens_size: int | None = None,
        ten_bits: bool = False,
        hwaccel: str | None = None,
        threads: int | None = None,
        args: Sequence[str] = (),
    ) -> list[DecoderRun]:
        """The arguments of ffmpeg (5.1 or later) that give frames of the range to the stitcher. Releases the GIL.

        ``first`` and ``count`` count from the start of the range. Without ``count``, the frames go to the end of the range.
        For a ``first`` that is not 0, call ``VideoStitcher.seek(first)`` before the first ``push``: else each frame gets the
        rotation of another frame.
        A recording of more than one file needs one run after the other. The frames of each run come from its standard
        output, for ``VideoStitcher.push``. The library does not start ffmpeg.

        ``scaled_lens_size``: ffmpeg makes the lens pictures smaller. Give the same value to ``VideoStitcher``, also for
        ``ten_bits`` (the frames have 10 bits, not 8). ``hwaccel`` is the value of ``-hwaccel``. ``threads`` is the number
        of threads for each lens stream (without it, ffmpeg decides). ``args`` has more input options.

        It raises ``ValueError`` for frames that are not in the range and for a path that is not Unicode, and
        ``UnsupportedError`` if the header of a file does not have the lens streams.
        """
    def encoder_args(
        self,
        output: str | PathLike[str],
        width: int,
        *,
        first: int = 0,
        count: int | None = None,
        ten_bits: bool = False,
        video: Sequence[str] = (),
        sound_list: str | PathLike[str] | None = None,
    ) -> list[str]:
        """The arguments of ffmpeg (5.1 or later) that make the MP4 file ``output`` from the stitched frames on its standard
        input. Releases the GIL.

        The video gets the sound, the date and the colour tags of the recording. For the 360 degree metadata, call
        ``add_spherical_metadata`` after it. ``width`` is the width of the stitched frames: the height is its half.
        ``first``, ``count`` and the errors are as in ``decoder_args``. ``ten_bits``: the frames have 10 bits, not 8.
        Without it, a video of such frames is noise, with no error.

        ``video`` has the options of the video codec, for example ``["-c:v", "libx264", "-crf", "20"]``. More output options
        are possible here, for example ``-an`` for a video without sound. If there are none, the codec is libx264, or
        libx265 for 10 bits. Else give the codec also: without it, ffmpeg selects one. HEVC gets ``-tag:v hvc1`` before
        them. ``sound_list`` is the path of a file with the text of
        the method ``sound_list``: a recording of more than one file needs it.
        """
    def sound_list(self) -> str:
        """The text of the file for the option ``sound_list`` of ``encoder_args``: it joins the sound of the files.

        It has the full paths of the files. Write it as UTF-8. Releases the GIL.
        """
    def band_offset(self, lens_width: int, lens_height: int) -> int | None:
        """The row at which a lens stream goes in a square of its width, or ``None`` for a square stream.

        Bullet Time has streams with half the height: pad each one with the filter ``pad`` of ffmpeg before the stitch.
        """
    def live_view(self, lens_size: int, *, small_copy: bool = False) -> LiveView:
        """Makes a live view of the frames of the range, for a player. Releases the GIL.

        ``lens_size`` is the size of the lens streams in the file. ``small_copy``: the file is a small copy of the camera
        (.lrv).
        """

class LiveView:
    """Gives where the two lens pictures show the directions of a view, to draw a video or a photo on a screen without a
    stitch of the full sphere. From ``Recording.live_view`` or ``Insta360File.live_view``.

    The app keeps the decoded lens pictures on the GPU and draws a mesh over its screen: with ``points``, each corner of
    the mesh gets its position in the two pictures and the weight to mix them. The seam flow and the colour fusion are not
    in it: at the seam, a stitched frame is better.
    """

    def points(self, n: int, directions: Buffer) -> bytes:
        """The lens positions of frame ``n`` of the range (0 for a photo) for the directions of a view. Releases the GIL.

        ``directions`` has ``float32`` values (from ``view_directions``, a NumPy array or an ``array("f")``), 3 for each
        direction, of any length: x (right), y (up) and z (to the centre of the stitched picture). The result has 5
        ``float32`` values for each one: x and y in the picture of lens 0, x and y in that of lens 1 (0 to 1, from the top
        left corner of the lens picture), and the weight of lens 0 (0 to 1). When a weight is 0, the position in that lens
        has no meaning.
        The streams of a Bullet Time clip show only the lower half of each lens. Above it, y is less than 0: draw black.

        Between two corners of a mesh, a linear interpolation is sufficient when they are not more than 1 degree apart.
        """

def view_directions(yaw: float, pitch: float, fov: float, aspect: float, columns: int, rows: int) -> array[float]:
    """The directions of a view for ``LiveView.points``, as an ``array("f")``. Releases the GIL.

    They are a mesh of ``columns`` x ``rows`` corners over the screen, row by row from the top left corner. The corners at
    the edges are on the edges of the screen. All angles are in degrees.

    ``yaw`` turns the view to the right and ``pitch`` turns it up. With 0 and 0, it looks to the centre of the stitched
    picture. ``fov`` is the field of view of the longer side of the screen (more than 0 and less than 180), and ``aspect``
    is its width divided by its height.
    """

class VideoStitcher:
    """Stitches the frames of a video.

    Push the decoded frames in order and take the stitched frames in the same order. An input frame is planar YUV 4:2:0 in
    full range, with the two lens pictures stacked (lens 0 on top): the samples of Y, then U, then V. An output frame has
    the same form. The calls must be one after the other: a call during another call raises ``ValueError``.
    """

    def __init__(
        self,
        recording: Recording,
        lens_size: int,
        *,
        width: int | None = None,
        scaled_lens_size: int | None = None,
        small_copy: bool = False,
        ten_bits: bool = False,
        seam_flow: bool = True,
        color_fusion: bool = True,
        seam_model: str | PathLike[str] | None = None,
        seam_mix: bool = False,
        gpu: Literal["auto", "off"] = "auto",
    ) -> None:
        """A stitcher for the frames of the range of ``recording``. Releases the GIL.

        ``lens_size`` is the size of the lens streams in the file, and ``scaled_lens_size`` that of the lens pictures, when
        you scale them before the stitch. ``width`` is the width of the output, a multiple of 4 (the default is
        ``2 * lens_size``). ``small_copy``: the file is a small copy of the camera (.lrv). ``ten_bits``: a sample has 10
        bits in two bytes, the low byte first (``yuv420p10le``).

        ``seam_flow`` aligns the two lenses at the seam, and ``color_fusion`` matches their colours there. ``seam_model``
        makes the seam flow with a neural network: ``"builtin"`` is that of this library, another value is the path of an
        ONNX file. Without it, the seam flow is the DIS flow. ``seam_mix`` mixes the two flows. ``gpu`` is as in
        ``Insta360File``.
        """
    @property
    def width(self) -> int:
        """The width of an output frame."""
    @property
    def height(self) -> int:
        """The height of an output frame."""
    @property
    def input_frame_bytes(self) -> int:
        """The number of bytes of an input frame."""
    @property
    def output_frame_bytes(self) -> int:
        """The number of bytes of an output frame."""
    @property
    def gpu(self) -> str | None:
        """The name of the GPU that stitches the frames, or ``None`` when the processor stitches them."""
    @property
    def gpu_reason(self) -> str | None:
        """Why the processor stitches the frames, or ``None`` when a GPU stitches them."""
    def push(self, frame: Buffer) -> bytes | None:
        """Adds the next frame. Gives the next stitched frame when one is ready, else ``None``. Releases the GIL.

        The first stitched frame comes with the fourth frame (without the seam flow, with the first), or one frame
        later on the GPU.
        """
    async def push_async(self, frame: Buffer) -> bytes | None:
        """The async form of ``push``. See ``Denoiser.push_async`` for the copy at the end and for a cancelled call."""
    def finish(self) -> bytes | None:
        """Gives the next stitched frame after the last frame has been pushed, or ``None`` when there is none.

        Call it until it gives ``None``. Releases the GIL.
        """
    async def finish_async(self) -> bytes | None:
        """The async form of ``finish``."""
    def frame(self, n: int, frame: Buffer) -> bytes:
        """Stitches frame ``n`` of the range at once, for a jump. Releases the GIL.

        It does not change the sequence of ``push``. The seam can be a little different, because the seam flow does not
        use the frames near it and the colour fusion does not use the frames before it. To follow a drag, switch
        ``seam_flow`` off: it needs most of the time.
        """
    async def frame_async(self, n: int, frame: Buffer) -> bytes:
        """The async form of ``frame``."""
    def seek(self, n: int) -> None:
        """Starts the sequence again: the next ``push`` is frame ``n`` of the range.

        The frames that did not come out are lost.
        """

def add_spherical_metadata(input: str | PathLike[str], output: str | PathLike[str]) -> None:
    """Copies the MP4 file at ``input`` to ``output`` and adds the 360 video metadata (Spherical Video V1 and V2).

    It also moves the ``moov`` box to the start, the same as ffmpeg ``-movflags +faststart``.
    Give ffmpeg an output without ``+faststart``, then use this function. ``output`` must be a different file.
    The function writes a temporary file next to ``output`` and renames it. Thus, after an error, ``output`` did not change.
    It raises ``UnsupportedError`` for a fragmented MP4 file, and for a file a little smaller than 4 GB with 32-bit data
    offsets. This function releases the GIL.
    """

def add_photo_metadata(jpeg: Buffer, source_path: str | PathLike[str]) -> bytes:
    """Adds the metadata to the JPEG file ``jpeg`` of a stitched photo, without a new encode.

    It adds the packet that makes other programs show the photo in 360 degrees, and the EXIF data (the time and the GPS
    position) of the photo of the camera at ``source_path``. It replaces an XMP packet and EXIF data that the file has. The
    photo must be two times as wide as high, else it raises ``ValueError``. This function releases the GIL.
    """

def camera_utc_offset_minutes(local_time: str, utc_unix_seconds: int) -> int | None:
    """Gives the UTC offset of the camera in minutes, from the camera clock and the same time in UTC.

    It gives ``None`` if the difference is not a real time zone. In that condition, the camera clock is wrong.
    """

class Denoiser:
    """The block denoise of a stitched video: the temporal filter of Insta360 Studio.

    Push the frames in order and take the filtered frames in the same order. A frame is planar YUV 4:2:0:
    ``width x height`` samples of Y, then U, then V. Each frame is averaged with the 3 frames before and
    after it, along the motion of each block of 16 x 16 pixels. The filtered frame n is ready when the frame n + 3 has
    been pushed, and the last 3 frames come out of ``finish``. The calls must be one after the other:
    a call during another call raises ``ValueError``.
    """

    def __init__(
        self,
        width: int,
        height: int,
        strength: float = 1.0,
        settings: tuple[float, int] | None = None,
        *,
        gpu: Literal["auto", "off"] = "auto",
        ten_bits: bool = False,
    ) -> None:
        """A denoise for frames of ``width`` x ``height`` pixels (even, at least 64).

        ``settings`` (from ``Insta360File.denoise_settings``) is the setting of Studio; without it, a fixed setting
        near Studio for a normal 8K video. ``strength`` multiplies the knee and the limit of the filter. ``gpu`` is as
        in ``Insta360File``. A sample has 8 bits, or with ``ten_bits`` 10 bits in two bytes, the low byte first
        (``yuv420p10le``). It raises ``ValueError`` for a wrong size, strength, setting or ``gpu``.
        """
    @property
    def frame_bytes(self) -> int:
        """The number of bytes of a frame: ``width * height * 3 // 2``, two times that for 10 bits."""
    @property
    def gpu(self) -> str | None:
        """The name of the GPU that filters the frames, or ``None`` when the processor filters them."""
    @property
    def gpu_reason(self) -> str | None:
        """Why the processor filters the frames (no GPU, a GPU that cannot do it, ``gpu="off"`` or
        ``INSTA360_STITCH_NO_GPU``),
        or ``None`` when a GPU filters them."""
    def push(self, frame: Buffer) -> bytes | None:
        """Adds the next frame. Gives the filtered frame when one is ready, else ``None``. Releases the GIL."""
    async def push_async(self, frame: Buffer) -> bytes | None:
        """The async form of ``push``. The event loop does not wait while the frame is filtered. At the end, the copy of
        the frame into Python stops it (approximately 17 ms for a frame of 7680 x 3840).

        Do not change ``frame`` until it is complete. If you cancel the call, its filtered frame is lost: do not use
        this denoiser again.
        """
    def finish(self) -> bytes | None:
        """Gives the next filtered frame after the last frame has been pushed, or ``None`` when there is none.

        Call it until it gives ``None``. Releases the GIL.
        """
    async def finish_async(self) -> bytes | None:
        """The async form of ``finish``. See ``push_async`` for the copy at the end."""

class Defringer:
    """The filter for the purple fringes of a stitched video.

    Give it the frames in order, after the denoise. A frame is planar YUV 4:2:0: ``width x height`` samples of Y, then
    U, then V. The calls must be one after the other: a call during another call raises ``ValueError``.
    """

    def __init__(self, width: int, height: int, *, ten_bits: bool = False) -> None:
        """A filter for frames of ``width`` x ``height`` pixels (even).

        A sample has 8 bits, or with ``ten_bits`` 10 bits in two bytes, the low byte first (``yuv420p10le``).
        """
    @property
    def frame_bytes(self) -> int:
        """The number of bytes of a frame."""
    def apply(self, frame: Buffer) -> bytes:
        """Gives the next frame without its purple fringes. Only the colour (U and V) changes. Releases the GIL."""
    async def apply_async(self, frame: Buffer) -> bytes:
        """The async form of ``apply``. See ``Denoiser.push_async`` for the copy at the end.

        Do not change ``frame`` until it is complete.
        """

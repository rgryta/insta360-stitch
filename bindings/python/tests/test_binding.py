import asyncio
import gc
import os
import shutil
import struct
import subprocess
import time
import tracemalloc
from array import array
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path
from threading import Barrier

import pytest

from insta360_stitch import (
    Defringer,
    Denoiser,
    Insta360File,
    Recording,
    UnsupportedError,
    VideoStitcher,
    add_photo_metadata,
    add_spherical_metadata,
    add_spherical_metadata_async,
    camera_utc_offset_minutes,
    group_files,
    lens_streams,
    view_directions,
)

FIXTURES = os.environ.get("INSTA360_FIXTURES")


def test_exposes_the_camera_clock_helper():
    utc = int(datetime(2026, 8, 21, 2, 53, 7, tzinfo=timezone.utc).timestamp())
    assert camera_utc_offset_minutes("20260821105307", utc) == 480
    assert camera_utc_offset_minutes("20260821050207", utc) is None


def test_tells_an_unreadable_file_from_an_unsupported_one():
    with pytest.raises(FileNotFoundError, match="IMG_1.insp"):
        Insta360File("/nonexistent/IMG_1.insp")
    with pytest.raises(UnsupportedError, match="no Insta360 trailer"):
        Insta360File(Path(__file__))


def test_opens_a_file_with_the_async_form(synthetic_x5):
    async def main():
        file = await Insta360File.open_async(synthetic_x5)
        assert file.stitchable and file.local_time == Insta360File(synthetic_x5).local_time
        with pytest.raises(FileNotFoundError):
            await Insta360File.open_async("/nonexistent/IMG_1.insp")
        with pytest.raises(UnsupportedError, match="no Insta360 trailer"):
            await Insta360File.open_async(Path(__file__))

    asyncio.run(main())


OFFSET = "2_2645.947_2700.400_2678.170_0.717_0.092_89.898_2646.118_8071.690_2674.010_-1.108_0.204_90.231_10752_5376_1137"


def varint(value):
    out = bytearray()
    while True:
        byte, value = value & 0x7F, value >> 7
        out.append(byte | 0x80 if value else byte)
        if not value:
            return bytes(out)


def field(number, value):
    if isinstance(value, bytes):
        return varint(number * 8 + 2) + varint(len(value)) + value
    return varint(number * 8) + varint(value)


def record(record_id, payload):
    return payload + struct.pack("<HI", record_id, len(payload))


def write_synthetic_x5(path, extra_metadata=b"", extra_records=b"", offset=OFFSET, imu=None, body=b"stand-in image"):
    """A synthetic X5 file: a stand-in image or the video ``body``, then a trailer with calibration and IMU data."""
    sample = (32768, 32768, 32768 - 1024, 32768, 32768, 32768)
    imu = imu or b"".join(struct.pack("<Q6H", 1_000_000 + i * 1000, *sample) for i in range(2))
    metadata = field(5, offset.encode()) + field(7, 20260821105307) + extra_metadata
    trailer = bytearray(extra_records + record(0x300, imu) + record(0x101, metadata) + bytes(72))
    struct.pack_into("<I", trailer, len(trailer) - 78 + 38, len(trailer))
    trailer[-32:] = b"8db42d694ccc418790edff439fe026bf"
    path.write_bytes(body + bytes(trailer))
    return path


@pytest.fixture
def synthetic_x5(tmp_path):
    return write_synthetic_x5(tmp_path / "IMG_1.insp")


# The calibrations of the core tests (`crates/insta360-stitch/tests`).
OFFSET_V6 = "2_2.000000_4263.350_4264.290_2702.450_2676.740_0.664_0.009_89.927_0.000000_0.000000_0.000000_0.25607905_1.25865686_0.20002288_-4.78776312_0.00000000_-0.00101437_0.00006524_0.00924580_-0.00165139_-0.00489589_0.00112694_-0.00998045_0.00543739_10752_5376_113_2.000000_4266.190_4266.150_8069.100_2673.990_-1.126_0.323_90.198_0.000380_0.000027_-0.031672_0.25595978_1.21600473_0.49966684_-5.51673508_0.00000000_-0.00276896_-0.00022798_0.00035699_-0.00054427_0.00097417_0.00044130_0.01042031_0.00056042_10752_5376_113_394240"
OLDER_CAMERAS = {
    "Insta360 X3": "2_2898.440_2982.220_2994.490_0.376_-0.067_90.866_2901.210_8926.540_2994.260_-0.107_0.024_89.756_11904_5952_2887",
    "Insta360 ONE X2": "2_1482.285_1521.993_1521.620_0.000_0.000_180.000_1482.249_4551.465_1521.741_-0.082_0.129_0.502_6080_3040_3113",
    "Insta360 One2": "2_1478.714_1524.114_1510.041_0.000_0.000_0.000_1484.618_4549.030_1528.669_0.058_-0.238_179.624_6080_3040_2323",
}


def write_camera(tmp_path, name, lens_type):
    metadata, offset, imu = field(2, name.encode()), OLDER_CAMERAS.get(name), None
    if lens_type:  # A camera with the v6 calibration.
        offset = OFFSET.replace("_1137", f"_{1024 + lens_type}")
        metadata += field(111, OFFSET_V6.replace("_113_", f"_{lens_type}_").encode())
    if name in ("Insta360 ONE X2", "Insta360 One2"):  # The time in ms, the acceleration in g and the rotation.
        imu = b"".join(struct.pack("<Q6d", 7000 + i * 4, 0, 0, 1, 0, 0, 0) for i in range(2))
    return write_synthetic_x5(tmp_path / "IMG_2.insp", metadata, offset=offset, imu=imu)


each_camera = pytest.mark.parametrize(
    ("name", "lens_type"),
    [("Insta360 X4", 71), ("Insta360 X4 Air", 131), ("Insta360 X6", 193), *((name, None) for name in OLDER_CAMERAS)],
)


@each_camera
def test_stitches_a_photo_of_each_camera(tmp_path, synthetic_x5, name, lens_type):
    file = Insta360File(write_camera(tmp_path, name, lens_type), gpu="off")
    assert file.unsupported_reason is None
    photo = bytes(i * 7 % 151 for i in range(128 * 64 * 3))
    stitched = file.stitch_photo(photo, 128, 64)
    assert file.camera == name
    # The lenses of the camera, not those of the X5.
    assert max(stitched) > 100 and stitched != Insta360File(synthetic_x5, gpu="off").stitch_photo(photo, 128, 64)


def test_tells_a_pure_video_from_the_sub_media_type(tmp_path, synthetic_x5):
    # ExtraMetadata field 26 holds the media type; its field 1 is the sub media type. 20 is PUREVIDEO.
    night = write_synthetic_x5(tmp_path / "VID_1.insv", field(26, field(1, 20)))
    normal = write_synthetic_x5(tmp_path / "VID_2.insv", field(26, field(1, 0)))
    assert Insta360File(night).is_pure_video
    assert not Insta360File(normal).is_pure_video
    assert not Insta360File(synthetic_x5).is_pure_video
    # Field 26 has the recording mode too. A file without it has none, and also no name of a camera.
    assert (Insta360File(night).recording_mode, Insta360File(normal).recording_mode) == ("VIDEO_PURE", "VIDEO_NORMAL")
    assert (Insta360File(synthetic_x5).recording_mode, Insta360File(synthetic_x5).camera) == (None, None)


def test_gives_the_start_time_and_the_hdr_mode(tmp_path, synthetic_x5):
    start = 1_787_280_787_000
    video = Insta360File(write_synthetic_x5(tmp_path / "VID_1.insv", field(36, start) + field(97, 2)))
    assert (video.start_time_ms, video.is_hdr) == (start, True)
    photo = Insta360File(synthetic_x5)
    assert (photo.start_time_ms, photo.is_hdr) == (None, False)


def test_gives_the_name_of_the_accessory(tmp_path):
    files = [Insta360File(write_synthetic_x5(tmp_path / f"IMG_{state}.insp", field(68, state))) for state in (0, 5, 2, 99)]
    assert [file.accessory for file in files] == [None, "Protect_S", "DivingWater", None]
    assert [file.offset_state for file in files] == [0, 5, 2, 99]


def test_a_dive_case_uses_the_lens_model_of_the_option(tmp_path):
    metadata = field(2, b"Insta360 X4") + field(68, 3) + field(111, OFFSET_V6.replace("_113_", "_71_").encode())
    offset = OFFSET.replace("_1137", "_1095")
    photo = write_synthetic_x5(tmp_path / "IMG_1.insp", metadata, offset=offset)
    raw = bytes(i * 7 % 251 for i in range(64 * 32 * 3))
    places = [{}, {"dive_case": "underwater"}, {"dive_case": "above-water"}]
    default, under, above = (Insta360File(photo, **place).stitch_photo(raw, 64, 32) for place in places)
    assert default == under != above
    assert asyncio.run(Insta360File.open_async(photo, dive_case="above-water")).stitch_photo(raw, 64, 32) == above
    video = write_synthetic_x5(tmp_path / "VID_1.insv", metadata + field(24, 1_000_000), offset=offset)
    recordings = [Recording([(video, 3)], 10, **place) for place in places]
    assert [sum("dive case" in note for note in recording.notes) for recording in recordings] == [1, 0, 0]
    direct = Recording([(video, 3)], 10, dive_case="above-water")
    assert asyncio.run(Recording.open_async([(video, 3)], 10, dive_case="above-water")).notes == direct.notes
    for wrong in (lambda: Insta360File(photo, dive_case="air"), lambda: Recording([(video, 3)], 10, dive_case="air")):
        with pytest.raises(ValueError, match="dive case"):
            wrong()


def test_studio_does_not_denoise_a_video_that_the_camera_chip_filtered(tmp_path, synthetic_x5):
    # ExtraMetadata field 149 is mctf_process_type: 1 = off, 2 = the filter of the camera chip, 4 = PUREVIDEO.
    chip = write_synthetic_x5(tmp_path / "VID_1.insv", field(149, 2))
    off = write_synthetic_x5(tmp_path / "VID_2.insv", field(149, 1))
    assert not Insta360File(chip).studio_denoises
    assert Insta360File(off).studio_denoises
    assert Insta360File(synthetic_x5).studio_denoises


GPS_START = 1_787_280_787_000


@pytest.fixture
def synthetic_marks(tmp_path):
    """A TimeShift recording (field 26) from 1 s (field 24, µs) with a flag for the fringe filter (field 156). It has the
    highlight marks at 1.5 s and 4.033333 s of the camera clock, and a GPS entry each second from 2 s before the start of
    the recording (field 36)."""

    def gps(i):
        time = GPS_START // 1000 - 2 + i
        return struct.pack("<QHcdcdcddd", time, 0, b"A", 33.5 + i / 1024, b"S", 151.25, b"E", 0, 0, 12.5 + i)

    metadata = field(26, field(1, 9)) + field(24, 1_000_000) + field(36, GPS_START) + field(156, 2)
    marks = record(0xA00, struct.pack("<BIqq", 1, 2, 1_500_000, 4_033_333))
    return write_synthetic_x5(tmp_path / "VID_1.insv", metadata, marks + record(0x700, b"".join(map(gps, range(5)))))


def test_gives_the_kind_the_highlight_marks_and_the_gps_track_of_a_recording(tmp_path, synthetic_marks, synthetic_x5):
    file = Insta360File(synthetic_marks)
    assert (file.is_time_shift, file.is_bullet_time, file.studio_defringes) == (True, False, True)
    assert file.highlights_ms == [500.0, 3033.333]
    raw = file.gps_track(smooth=False)
    assert raw == [(GPS_START + (i - 2) * 1000, -33.5 - i / 1024, 151.25, 12.5 + i) for i in (2, 3, 4)]
    # The filter of Studio is on by default. It keeps the times and moves the positions a little.
    smooth = file.gps_track()
    assert [p[0] for p in smooth] == [p[0] for p in raw] and smooth != raw
    assert '<trkpt lat="-33.501953125" lon="151.25">' in file.gpx(smooth=False)
    assert file.gpx() != file.gpx(smooth=False)

    plain = Insta360File(synthetic_x5)
    assert (plain.is_time_shift, plain.is_bullet_time, plain.studio_defringes) == (False, False, False)
    assert (plain.highlights_ms, plain.gps_track(), plain.gpx()) == ([], [], None)
    bullet_time = Insta360File(write_synthetic_x5(tmp_path / "VID_2.insv", field(26, field(1, 1))))
    assert bullet_time.is_bullet_time and not bullet_time.is_time_shift


def test_merges_an_hdr_bracket_and_stitches_it(synthetic_x5):
    file = Insta360File(synthetic_x5, gpu="off")
    dark, normal, bright = (
        bytes(min(255, int(i * 7 % 151 * gain)) for i in range(128 * 64 * 3)) for gain in (0.5, 1, 1.6)
    )
    hdr = file.stitch_bracket([normal, dark, bright], 128, 64)
    assert len(hdr) == 128 * 64 * 3 and hdr != file.stitch_photo(normal, 128, 64)
    # The order of the photos does not change the result: the merge sorts them by their brightness.
    assert file.stitch_bracket((memoryview(bright), bytearray(normal), dark), 128, 64) == hdr
    assert asyncio.run(file.stitch_bracket_async([normal, dark, bright], 128, 64)) == hdr
    with pytest.raises(UnsupportedError, match="an HDR bracket of 2"):
        file.stitch_bracket([normal, dark], 128, 64)
    for photos in ([], [normal, dark, bytes(9)]):
        with pytest.raises(ValueError) as error:
            file.stitch_bracket(photos, 128, 64)
        assert not isinstance(error.value, UnsupportedError)


def lamp_frame(ten_bits=False):
    """A white lamp on black with a blue ring: 256 x 128 pixels, planar YUV 4:2:0."""
    w, h = 256, 128
    y = [250 if (x - 128) ** 2 + (y - 64) ** 2 < 400 else 30 for y in range(h) for x in range(w)]
    ring = [400 <= (2 * x - 128) ** 2 + (2 * y - 64) ** 2 < 625 for y in range(h // 2) for x in range(w // 2)]
    samples = y + [190 if r else 128 for r in ring] + [140 if r else 128 for r in ring]
    return struct.pack(f"<{len(samples)}H", *(s * 4 for s in samples)) if ten_bits else bytes(samples)


@pytest.mark.parametrize("ten_bits", [False, True])
def test_the_fringe_filter_changes_only_the_colour(ten_bits):
    frame = lamp_frame(ten_bits)
    luma = len(frame) * 2 // 3
    defringer = Defringer(256, 128, ten_bits=ten_bits)
    assert defringer.frame_bytes == len(frame)
    out = defringer.apply(frame)
    assert len(out) == len(frame) and out[:luma] == frame[:luma] and out[luma:] != frame[luma:]
    assert asyncio.run(Defringer(256, 128, ten_bits=ten_bits).apply_async(bytearray(frame))) == out
    with pytest.raises(ValueError):
        defringer.apply(bytes(10))
    with pytest.raises(ValueError):
        Defringer(255, 128)


def test_the_fringe_filter_refuses_overlapping_calls():
    async def overlap():
        defringer, frame = Defringer(256, 128), lamp_frame()
        results = await asyncio.gather(
            defringer.apply_async(frame), defringer.apply_async(frame), return_exceptions=True
        )
        assert sum(isinstance(r, ValueError) for r in results) == 1
        assert len(await defringer.apply_async(frame)) == len(frame)

    asyncio.run(overlap())


def test_gives_the_iso_that_was_set_by_hand_else_none(tmp_path, synthetic_x5):
    # ExtraMetadata field 109: its field 3 is the manual ISO. The camera writes 0 for auto exposure.
    manual = write_synthetic_x5(tmp_path / "VID_1.insv", field(109, field(3, 400)))
    auto = write_synthetic_x5(tmp_path / "VID_2.insv", field(109, field(3, 0)))
    assert Insta360File(manual).iso == 400
    assert Insta360File(auto).iso is None
    assert Insta360File(synthetic_x5).iso is None


def test_gives_the_denoise_setting_of_studio_and_the_denoiser_takes_it(tmp_path):
    # 8K normal video at ISO 400: knee 900 / 64, limit 10. PUREVIDEO at automatic exposure: knee 400 / 64, limit 4.
    manual = Insta360File(write_synthetic_x5(tmp_path / "VID_1.insv", field(109, field(3, 400))))
    night = Insta360File(write_synthetic_x5(tmp_path / "VID_2.insv", field(26, field(1, 20))))
    assert manual.denoise_settings(3840, 30.0) == (900 / 64, 10)
    assert night.denoise_settings(3840, 30.0) == (400 / 64, 4)
    # The largest strength on the strongest setting is valid (a knee above 255).
    assert Denoiser(128, 96, 16.0, (1800 / 64, 20)).frame_bytes == 128 * 96 * 3 // 2
    # A GPU name or the reason for the processor, never both.
    denoiser = Denoiser(128, 96)
    assert (denoiser.gpu is None) != (denoiser.gpu_reason is None), (denoiser.gpu, denoiser.gpu_reason)
    with pytest.raises(ValueError):
        Denoiser(128, 96, 1.0, (0.0, 4))
    for limit in (0, -4):
        with pytest.raises(ValueError):
            Denoiser(128, 96, 1.0, (9.0, limit))
    off = Denoiser(128, 96, gpu="off")
    assert off.gpu is None and off.gpu_reason == "the GPU is off (gpu option)"
    with pytest.raises(ValueError):
        Denoiser(128, 96, gpu="on")


def test_the_gpu_off_stitches_a_full_photo_on_the_processor(synthetic_x5):
    file = Insta360File(synthetic_x5, gpu="off")
    pattern = bytes(i * 7 % 251 for i in range(64 * 32 * 3))
    whole = file.stitch_photo(pattern, 64, 32)
    assert file.photo_gpu is None and file.photo_gpu_reason == "the GPU is off (gpu option)"
    # The processor gives the bytes of the bands exactly.
    assert file.stitch_photo_band(pattern, 64, 32, 10, 7) == whole[10 * 64 * 3 : 17 * 64 * 3]
    opened = asyncio.run(Insta360File.open_async(synthetic_x5, gpu="off"))
    opened.stitch_photo(pattern, 64, 32)
    assert opened.photo_gpu_reason == "the GPU is off (gpu option)"
    with pytest.raises(ValueError):
        Insta360File(synthetic_x5, gpu="on")


def test_stitches_in_full_and_in_bands_from_any_buffer(synthetic_x5):
    file = Insta360File(synthetic_x5)
    assert file.stitchable and file.local_time == "20260821105307"
    pattern = bytes(i * 7 % 251 for i in range(64 * 32 * 3))
    whole = file.stitch_photo(pattern, 64, 32)
    assert len(whole) == len(pattern)
    # One of the two tells where the full photo was stitched.
    assert (file.photo_gpu is None) != (file.photo_gpu_reason is None), (file.photo_gpu, file.photo_gpu_reason)
    # A bytearray and a memoryview give the same result as bytes, without a copy.
    assert file.stitch_photo(bytearray(pattern), 64, 32) == whole
    assert file.stitch_photo(memoryview(pattern), 64, 32) == whole
    with pytest.raises(UnsupportedError):
        file.stitch_photo(bytes(27), 3, 3)
    # A band gives the same rows as the full stitch. A band after the last row is an error, also a very large one.
    assert near(file.stitch_photo_band(pattern, 64, 32, 10, 7), whole[10 * 64 * 3 : 17 * 64 * 3], file.photo_gpu)
    # A caller error is a ValueError, but not an UnsupportedError.
    for call in [
        lambda: file.stitch_photo_band(pattern, 64, 32, 30, 7),
        lambda: file.stitch_photo_band(pattern, 64, 32, 0, 4_000_000_000),
        lambda: file.stitch_photo(bytes(10), 64, 32),
    ]:
        with pytest.raises(ValueError) as error:
            call()
        assert not isinstance(error.value, UnsupportedError)


def test_gives_a_photo_in_bands_and_an_error_of_the_handler_stops_it(synthetic_x5):
    file = Insta360File(synthetic_x5, gpu="off")
    pattern = bytes(i * 7 % 251 for i in range(64 * 32 * 4))
    whole = file.stitch_photo(pattern, 64, 32, 4)
    bands = []

    def handler(first_row, band):
        # A call of the file in the handler does not stop the stitch.
        assert file.stitch_photo_band(pattern, 64, 32, first_row, len(band) // 256, 4) == band
        bands.append((first_row, band))

    file.stitch_photo_bands(bytearray(pattern), 64, 32, 10, handler, 4)
    assert [(first_row, len(band) // 256) for first_row, band in bands] == [(0, 10), (10, 10), (20, 10), (30, 2)]
    assert b"".join(band for _, band in bands) == whole

    calls = []

    def fails(first_row, band):
        calls.append(first_row)
        if first_row == 10:
            raise KeyError("disk full")

    with pytest.raises(KeyError, match="disk full"):
        file.stitch_photo_bands(pattern, 64, 32, 10, fails, 4)
    assert calls == [0, 10]
    with pytest.raises(TypeError):
        file.stitch_photo_bands(pattern, 64, 32, 10, None, 4)

    async def coroutine(first_row, band):
        calls.append(first_row)

    # Nothing would run it.
    with pytest.raises(TypeError, match="async"), pytest.warns(RuntimeWarning, match="never awaited"):
        file.stitch_photo_bands(pattern, 64, 32, 10, coroutine, 4)
    for raw, rows in ((pattern, 0), (bytes(10), 10), (memoryview(pattern + pattern)[::2], 10)):
        with pytest.raises(ValueError):
            file.stitch_photo_bands(raw, 64, 32, rows, fails, 4)
    with pytest.raises(OverflowError):
        file.stitch_photo_bands(pattern, 64, 32, -1, fails, 4)
    assert calls == [0, 10]


def in_threads(work, count):
    """Runs `work(n)` in `count` threads that start at the same time."""
    start = Barrier(count)

    def run(n):
        start.wait()
        return work(n)

    with ThreadPoolExecutor(count) as pool:
        return list(pool.map(run, range(count)))


def test_threads_that_share_a_file_get_their_own_photo(synthetic_x5):
    photos = [bytes(i * step % 251 for i in range(64 * 32 * 3)) for step in (3, 5, 7, 11)]
    want = [Insta360File(synthetic_x5, gpu="off").stitch_photo(photo, 64, 32) for photo in photos]
    file = Insta360File(synthetic_x5, gpu="off")

    def stitch(n):
        for _ in range(3):
            assert file.stitch_photo(photos[n], 64, 32) == want[n]
            assert file.stitch_photo_band(photos[n], 64, 32, 10, 7) == want[n][10 * 64 * 3 : 17 * 64 * 3]

    in_threads(stitch, len(photos))


def near(band, rows, gpu):
    """A band is stitched on the processor. A full photo stitched on the GPU is within 2 levels of it."""
    if gpu is None:
        return band == rows
    return len(band) == len(rows) and max(abs(a - b) for a, b in zip(band, rows)) <= 2


def make_box(kind, *parts):
    body = b"".join(parts)
    return struct.pack(">I", 8 + len(body)) + kind + body


def full_box(kind, *parts):
    return make_box(kind, bytes(4), *parts)


def minimal_mp4():
    """A minimal MP4 file as ffmpeg writes it without faststart: ftyp, mdat, then moov with one video track."""
    ftyp = make_box(b"ftyp", b"isom\0\0\x02\0isomiso2")
    mdat = make_box(b"mdat", b"VIDEO-ONE")
    entry = make_box(b"avc1", bytes(78), make_box(b"avcC", b"\x01\x02\x03"))
    stbl = make_box(
        b"stbl",
        full_box(b"stsd", struct.pack(">I", 1), entry),
        full_box(b"stco", struct.pack(">II", 1, len(ftyp) + 8)),
    )
    hdlr = full_box(b"hdlr", bytes(4), b"vide", bytes(13))
    trak = make_box(b"trak", full_box(b"tkhd", bytes(8)), make_box(b"mdia", hdlr, make_box(b"minf", stbl)))
    return ftyp + mdat + make_box(b"moov", full_box(b"mvhd", bytes(8)), trak)


def test_adds_360_video_metadata_to_an_mp4_file(tmp_path):
    source, target = tmp_path / "in.mp4", tmp_path / "out.mp4"
    source.write_bytes(minimal_mp4())
    add_spherical_metadata(source, target)
    out = target.read_bytes()
    first = struct.unpack(">I", out[:4])[0]
    assert out[4:8] == b"ftyp" and out[first + 4 : first + 8] == b"moov"
    assert b"sv3d" in out and b"st3d" in out and b"GSpherical:Spherical>true" in out
    with pytest.raises(ValueError) as error:
        add_spherical_metadata(source, source)
    assert not isinstance(error.value, UnsupportedError)
    # A bad input does not change the earlier output.
    source.write_bytes(b"not an mp4 file")
    with pytest.raises(UnsupportedError):
        add_spherical_metadata(source, target)
    assert target.read_bytes() == out


def test_async_forms_give_the_same_results_without_stopping_the_event_loop(synthetic_x5, tmp_path):
    file = Insta360File(synthetic_x5)
    pattern = bytes(i * 7 % 251 for i in range(64 * 32 * 3))

    async def main():
        whole = await file.stitch_photo_async(pattern, 64, 32)
        assert whole == file.stitch_photo(pattern, 64, 32)
        band = await file.stitch_photo_band_async(memoryview(pattern), 64, 32, 10, 7)
        assert near(band, whole[10 * 64 * 3 : 17 * 64 * 3], file.photo_gpu)

        # The errors keep their types.
        with pytest.raises(UnsupportedError):
            await file.stitch_photo_async(bytes(27), 3, 3)
        with pytest.raises(ValueError) as error:
            await file.stitch_photo_band_async(pattern, 64, 32, 0, 4_000_000_000)
        assert not isinstance(error.value, UnsupportedError)

        # The work runs on a different thread: a task on the event loop continues during a large stitch.
        large = bytes(4096 * 2048 * 3)
        ticks = 0
        done = False

        async def ticker():
            nonlocal ticks
            while not done:
                ticks += 1
                await asyncio.sleep(0)

        task = asyncio.create_task(ticker())
        await file.stitch_photo_async(large, 4096, 2048)
        done = True
        await task
        assert ticks > 10, f"the event loop ran only {ticks} times during the stitch"

        source, target = tmp_path / "in.mp4", tmp_path / "out.mp4"
        source.write_bytes(minimal_mp4())
        await add_spherical_metadata_async(source, target)
        assert b"sv3d" in target.read_bytes()

    asyncio.run(main())


def test_a_cancelled_async_stitch_keeps_its_output_until_the_worker_stops(synthetic_x5):
    file = Insta360File(synthetic_x5)
    pattern = bytes(i * 7 % 251 for i in range(64 * 32 * 3))
    large = bytes(4096 * 2048 * 3)

    async def main():
        # The worker thread writes into the output after the cancel. The output must stay alive until it stops.
        for _ in range(3):
            task = asyncio.create_task(file.stitch_photo_async(large, 4096, 2048))
            await asyncio.sleep(0)
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task
            gc.collect()
        return await file.stitch_photo_async(pattern, 64, 32)

    assert asyncio.run(main()) == file.stitch_photo(pattern, 64, 32)


def test_a_cancelled_async_stitch_frees_its_output_without_a_later_call(synthetic_x5):
    file = Insta360File(synthetic_x5, gpu="off")
    large = bytes(4096 * 2048 * 3)

    async def main():
        task = asyncio.create_task(file.stitch_photo_async(large, 4096, 2048))
        await asyncio.sleep(0)
        # The output is there: the check below can see it.
        assert tracemalloc.get_traced_memory()[0] > len(large) / 2
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task
        # No call into the module here: such a call also frees the output.
        end = time.monotonic() + 20
        while (left := tracemalloc.get_traced_memory()[0]) > len(large) / 2 and time.monotonic() < end:
            await asyncio.sleep(0.05)
        assert left < len(large) / 2, f"{left} bytes are left"

    tracemalloc.start()
    try:
        asyncio.run(main())
    finally:
        tracemalloc.stop()


def test_reads_the_preview_with_the_sync_and_the_async_form(tmp_path):
    # A 2 x 2 NV12 preview: 4 bytes of Y (black, white, two greys), then one U V pair (neutral).
    header = bytearray(struct.pack("<6I", 1, 46, 1, 0, 2, 2)) + bytes(16)
    path = write_synthetic_x5(tmp_path / "VID_1.insv", extra_records=record(0x200, bytes(header) + bytes([0, 255, 128, 128, 128, 128])))
    file = Insta360File(path)
    width, height, rgb = file.preview()
    assert (width, height) == (2, 2) and rgb[:6] == bytes([0, 0, 0, 255, 255, 255])
    assert asyncio.run(file.preview_async()) == (width, height, rgb)


@pytest.mark.skipif(not FIXTURES, reason="set INSTA360_FIXTURES")
def test_reads_the_preview_of_a_real_file():
    file = Insta360File(Path(FIXTURES) / "IMG_20261023_053237_00_253.insp")
    assert file.stitchable and file.offset_state == 0
    width, height, rgb = file.preview()
    assert len(rgb) == width * height * 3


W, H = 64, 64


def yuv_frame(level, noise=None):
    """A frame of 64 x 64 pixels: Y at `level` plus `noise[i]`, then flat U and V."""
    luma = bytearray(W * H)
    for i in range(W * H):
        luma[i] = max(0, min(255, round(level + (noise[i] if noise else 0))))
    return bytes(luma) + bytes([128]) * (W * H // 2)


def test_the_denoiser_gives_every_frame_once_in_order_and_the_last_frames_after_finish():
    denoiser = Denoiser(W, H)
    assert denoiser.frame_bytes == W * H * 3 // 2
    out = []
    for n in range(6):
        frame = denoiser.push(yuv_frame(100 + n))
        # The frame n - 3 is ready when the frame n has been pushed.
        assert (frame is None) == (n < 3), n
        if frame:
            out.append(frame)
    while (frame := denoiser.finish()) is not None:
        out.append(frame)
    assert len(out) == 6 and denoiser.finish() is None
    levels = [f[0] for f in out]
    assert levels == sorted(levels) and all(len(f) == denoiser.frame_bytes for f in out)


def test_the_denoiser_lowers_the_noise_of_a_static_scene():
    import random

    rng = random.Random(5)
    frames = [yuv_frame(120, [rng.gauss(0, 3) for _ in range(W * H)]) for _ in range(9)]
    denoiser = Denoiser(W, H)
    out = [f for f in (denoiser.push(frame) for frame in frames) if f]
    while (f := denoiser.finish()) is not None:
        out.append(f)

    def rms(frame):
        return (sum((v - 120) ** 2 for v in frame[: W * H]) / (W * H)) ** 0.5

    assert rms(out[4]) < 0.75 * rms(frames[4])


def test_the_denoiser_async_forms_give_the_same_frames():
    frames = [yuv_frame(100 + n) for n in range(5)]
    reference = Denoiser(W, H)
    expected = [f for f in (reference.push(x) for x in frames) if f]
    while (f := reference.finish()) is not None:
        expected.append(f)

    async def main():
        denoiser = Denoiser(W, H)
        out = [f for f in [await denoiser.push_async(x) for x in frames] if f]
        while (f := await denoiser.finish_async()) is not None:
            out.append(f)
        return out

    assert asyncio.run(main()) == expected


def test_the_denoiser_refuses_a_wrong_size_a_wrong_strength_and_overlapping_calls():
    with pytest.raises(ValueError):
        Denoiser(30, 96)
    with pytest.raises(ValueError):
        Denoiser(128, 96, 0.0)
    denoiser = Denoiser(W, H, 2.0)
    with pytest.raises(ValueError):
        denoiser.push(bytes(10))
    with pytest.raises(ValueError, match="contiguous"):
        denoiser.push(memoryview(yuv_frame(100))[::2])

    async def overlap():
        d = Denoiser(W, H)
        results = await asyncio.gather(
            d.push_async(yuv_frame(100)), d.push_async(yuv_frame(101)), return_exceptions=True
        )
        # One of the two calls ran, and the other found it busy. The next call works.
        assert sum(isinstance(r, ValueError) for r in results) == 1
        assert await d.push_async(yuv_frame(102)) is None

    asyncio.run(overlap())


def test_a_denoiser_that_two_threads_push_to_refuses_the_second_call_and_loses_no_frame():
    denoiser = Denoiser(256, 256, gpu="off")
    frame = bytes([100]) * denoiser.frame_bytes

    def push(_):
        done = []
        for _ in range(10):
            try:
                done.append(denoiser.push(frame))
            except ValueError as error:
                assert "the previous call of the denoiser has not finished" in str(error)
        return done

    done = sum(in_threads(push, 2), [])
    assert len(done) < 20
    out = [f for f in done if f]
    while (f := denoiser.finish()) is not None:
        out.append(f)
    assert out == [frame] * len(done)


VIDEO = Path(__file__).parents[3] / "tests" / "fixtures" / "synthetic_video.insv"


def video_frame(size, n, ten_bits=False):
    """Frame ``n`` of the video of ``synthetic_video.yuv``, as ``binding_frame`` in the tests of the library makes it."""
    luma = [40 + (k % size * 7 + k // size * 13 + n * 5) % 150 for k in range(2 * size * size)]
    samples = luma + [110 + (k * 3 + n) % 30 for k in range(size * size)]
    return struct.pack(f"<{len(samples)}H", *(v * 4 + 1 for v in samples)) if ten_bits else bytes(samples)


def stitch_all(video, frames):
    out = [f for f in map(video.push, frames) if f]
    while (f := video.finish()) is not None:
        out.append(f)
    return out


def test_stitches_a_video_as_the_library_with_the_default_and_with_the_other_options():
    recording = Recording([(VIDEO, 3)], 10)
    assert (recording.frame_count, recording.part_frames, recording.first, recording.count) == (3, [3], 0, 3)
    assert (recording.file_times, recording.to_end, recording.bullet_time_cut) == (True, True, None)
    assert [note.split(",")[0] for note in recording.notes] == ["the file does not have the time of all frames"]
    other = dict(width=64, scaled_lens_size=32, small_copy=True, ten_bits=True, seam_model="builtin", seam_mix=True)
    stitched = []
    for size, options in ((64, {}), (32, other)):
        video = VideoStitcher(recording, 64, gpu="off", **options)
        assert (video.gpu, video.gpu_reason) == (None, "the GPU is off (gpu option)")
        assert (video.width, video.height) == (2 * size, size)
        frames = [video_frame(size, n, "ten_bits" in options) for n in range(3)]
        assert video.input_frame_bytes == len(frames[0])
        out = stitch_all(video, frames)
        assert [len(f) for f in out] == [video.output_frame_bytes] * 3
        stitched += out
    stitched, expected = b"".join(stitched), VIDEO.with_suffix(".yuv").read_bytes()
    assert len(stitched) == len(expected)
    # Processors can give a byte that is different by 1.
    assert sum(abs(a - b) > 1 for a, b in zip(stitched, expected)) < 20


def test_each_option_of_a_video_changes_the_frames():
    frame = video_frame(64, 2)

    def stitched(recording_options={}, **options):
        recording = Recording([(VIDEO, 3)], 10, **recording_options)
        return VideoStitcher(recording, 64, gpu="off", **options).frame(recording.count - 1, frame)

    usual = stitched()
    for recording_options, options in (
        ({"stabilization": "off"}, {}),
        ({"start": 0, "end": 0.1}, {}),
        ({}, {"seam_flow": False}),
        ({}, {"color_fusion": False}),
        ({}, {"seam_model": "builtin"}),
        ({}, {"small_copy": True}),
    ):
        out = stitched(recording_options, **options)
        assert len(out) == len(usual) and out != usual, (recording_options, options)


def test_each_option_of_a_bullet_time_recording_does_its_work():
    picture = video_frame(64, 0)

    def stitched(**options):
        """The values of the recording, and its frame 120."""
        recording = Recording([(VIDEO.with_name("synthetic_bullet_time.insv"), 240)], 30, **options)
        frame = VideoStitcher(recording, 64, gpu="off").frame(120 - recording.first, picture)
        return (recording.first, recording.count, recording.to_end, recording.bullet_time_cut), frame

    cut, usual = stitched()
    assert cut == (65, 138, False, (65, 202))
    # Without the cut, frame 120 is the same.
    assert stitched(camera_trim=False) == ((0, 240, True, None), usual)
    for options in ({"rolling_shutter": False}, {"bullet_time_view": True}):
        values, frame = stitched(**options)
        assert values == cut and frame != usual, options


@each_camera
def test_stitches_a_video_of_each_camera(tmp_path, name, lens_type):
    path = write_camera(tmp_path, name, lens_type)
    # The older cameras have a file for each lens.
    recording = Recording([(path, 1) if lens_type else (path, 1, path)], 30)
    frame = VideoStitcher(recording, 64, gpu="off").frame(0, video_frame(64, 0))
    usual = VideoStitcher(Recording([(VIDEO, 1)], 30), 64, gpu="off").frame(0, video_frame(64, 0))
    # The lenses of the camera, not those of the X5.
    assert max(frame) > 100 and frame != usual


def test_the_video_async_forms_give_the_same_frames_also_after_a_jump_and_a_seek():
    frames = [video_frame(64, n) for n in range(3)]
    usual = VideoStitcher(Recording([(VIDEO, 3)], 10), 64, gpu="off")
    expected, jump = stitch_all(usual, frames), usual.frame(2, frames[2])

    async def main():
        recording = await Recording.open_async([(str(VIDEO), 3)], 10)
        video = VideoStitcher(recording, 64, gpu="off")
        for _ in range(2):
            assert await video.push_async(frames[0]) is None
            assert await video.frame_async(2, frames[2]) == jump
            out = [f for f in [await video.push_async(x) for x in frames[1:]] if f]
            while (f := await video.finish_async()) is not None:
                out.append(f)
            assert out == expected
            with pytest.raises(ValueError):
                await video.push_async(frames[0])
            video.seek(0)
        results = await asyncio.gather(*map(video.push_async, frames[:2]), return_exceptions=True)
        assert sum("previous call of the video stitcher" in str(r) for r in results) == 1

    asyncio.run(main())


def test_a_recording_joins_its_parts_and_refuses_wrong_files_and_options(tmp_path):
    def part(start):
        sample = (32768, 32768, 32768 - 1024, 32768, 32768, 32768)
        imu = b"".join(struct.pack("<Q6H", start + i * 1000, *sample) for i in range(2))
        return write_synthetic_x5(tmp_path / f"VID_{start}.insv", field(24, start), imu=imu), 3

    first, second = part(1_000_000), part(1_300_000)
    joined = Recording([first, second], 10)
    assert (joined.frame_count, joined.part_frames, joined.count) == (6, [3, 3], 6)
    cut = Recording([first, second], 10, start=0.2, end=0.4)
    assert (cut.first, cut.to_end) == (2, False)
    with pytest.raises(ValueError, match="cannot join .*VID_9000000"):
        Recording([first, part(9_000_000)], 10)
    for parts in ([(*first, "/not/there.insv")], [("/not/there.insv", 3)]):
        with pytest.raises(FileNotFoundError, match="there.insv"):
            Recording(parts, 10)
    with pytest.raises(UnsupportedError, match="synthetic_video.yuv"):
        Recording([(VIDEO.with_suffix(".yuv"), 3)], 10)
    wrong = ({"stabilization": "on"}, {"bullet_time_view": True}, {"start": float("nan")}, {"end": float("nan")})
    for parts, options in (([], {}), *(([first], options) for options in wrong)):
        with pytest.raises(ValueError):
            Recording(parts, 10, **options)
    for options in ({"seam_mix": True}, {"width": 126}, {"gpu": "on"}):
        with pytest.raises(ValueError):
            VideoStitcher(joined, 64, **options)
    with pytest.raises(FileNotFoundError, match="there.onnx"):
        VideoStitcher(joined, 64, seam_model="/not/there.onnx")
    video = VideoStitcher(joined, 64)
    # A GPU name or the reason for the processor, never both.
    assert (video.gpu is None) != (video.gpu_reason is None)
    with pytest.raises(ValueError, match="bytes"):
        video.push(bytes(10))
    with pytest.raises(ValueError, match="6 frames"):
        video.frame(6, video_frame(64, 0))
    with pytest.raises(ValueError, match="contiguous"):
        video.push(memoryview(video_frame(64, 0))[::2])


def test_gives_the_row_of_the_band_streams_of_a_bullet_time_recording(tmp_path):
    # Field 27: the streams show the lower half of each lens.
    crop = b"".join(field(i + 1, v) for i, v in enumerate((5376, 5376, 5312, 2656, 0, 1328)))
    path = write_synthetic_x5(tmp_path / "VID_1.insv", field(27, crop) + field(26, field(1, 1)))
    recording = Recording([(path, 3)], 10)
    assert (recording.band_offset(2880, 1440), recording.band_offset(2880, 2880)) == (1440, None)
    with pytest.raises(UnsupportedError):
        Recording([(VIDEO, 3)], 10).band_offset(64, 32)


def test_gives_the_lens_positions_of_a_live_view(tmp_path):
    recording = Recording([(VIDEO, 3)], 10)
    # To the centre of the stitched picture, to the opposite side, and to the seam on the right.
    directions = array("f", [0, 0, 1, 0, 0, -2, 1, 0, 0])
    photo = Insta360File(write_synthetic_x5(tmp_path / "IMG_1.insp"))
    points = array("f", recording.live_view(64).points(2, directions))
    # Each lens shows its side alone.
    assert (len(points), points[4], points[9]) == (15, 0, 1)
    assert [*points[2:4], *points[5:7]] == pytest.approx([0.5027, 0.6437, 0.5028, 0.3693], abs=1e-3)
    points = array("f", photo.live_view(64).points(0, directions))
    assert (points[4], points[9]) == (0, 1)
    # At the seam, the two lenses show the direction near their edge.
    assert points[10:] == pytest.approx(array("f", [0.5109, 0.0576, 0.5075, 0.0658, 0.5]), abs=1e-3)
    for n, wrong in ((3, directions), (0, array("f", [0, 0, 1, 0]))):
        with pytest.raises(ValueError, match="frame 3|3 values"):
            recording.live_view(64).points(n, wrong)
    with pytest.raises(BufferError):
        recording.live_view(64).points(0, bytes(12))
    with pytest.raises(ValueError):
        photo.live_view(7)


def test_the_denoiser_takes_frames_with_10_bits():
    denoiser = Denoiser(W, H, gpu="off", ten_bits=True)
    frame = struct.pack("<H", 401) * (W * H * 3 // 2)
    assert denoiser.frame_bytes == len(frame)
    assert denoiser.push(frame) is None
    assert denoiser.finish() == frame


def lens_video(frames, size=64, tracks=2):
    """The header of a video of the camera with 10 frames/s: one H.264 track for each lens."""
    entry = make_box(b"avc1", bytes(24), struct.pack(">HH", size, size), bytes(50))
    stbl = make_box(
        b"stbl",
        full_box(b"stsd", struct.pack(">I", 1), entry),
        full_box(b"stts", struct.pack(">III", 1, frames, 3000)),
    )
    hdlr = full_box(b"hdlr", bytes(4), b"vide", bytes(13))
    mdhd = full_box(b"mdhd", struct.pack(">IIII", 0, 0, 30000, frames * 3000), bytes(4))
    trak = make_box(b"trak", full_box(b"tkhd", bytes(8)), make_box(b"mdia", mdhd, hdlr, make_box(b"minf", stbl)))
    return make_box(b"ftyp", b"isom") + make_box(b"moov", *[trak] * tracks)


@pytest.fixture
def two_parts(tmp_path):
    """A recording of two files with 3 frames each. Each file has a highlight mark and a GPS position."""

    def part(number, start):
        gps = struct.pack("<QHcdcdcddd", GPS_START // 1000 + number, 0, b"A", 33.5, b"S", 151.25, b"E", 0, 0, 12.5)
        marks = record(0xA00, struct.pack("<BIq", 1, 1, start + 50_000))
        return write_synthetic_x5(
            tmp_path / f"VID_20260101_100000_00_00{number}.insv",
            field(24, start) + field(36, GPS_START),
            marks + record(0x700, gps),
            body=lens_video(3),
        )

    return part(1, 1_000_000), part(2, 1_300_000)


def test_groups_the_files_of_a_folder():
    names = ["VID_20260101_100000_00_001.insv", "VID_20260101_100000_00_002.insv", "VID_20260101_100000_10_001.insv"]
    first, second, lens_1 = (Path("DCIM") / name for name in names)
    small = Path("DCIM/LRV_20260101_100000_11_001.insv")
    photo = Path("DCIM/IMG_20260101_100500_00_003.insp")
    groups = group_files([str(second), small, lens_1, photo, first, "DCIM/notes.txt"])
    assert [[(file.path, file.second_lens, file.small_copy) for file in group] for group in groups] == [
        [(photo, None, None)],
        [(first, lens_1, small), (second, None, None)],
    ]
    assert group_files([]) == []


def test_reads_the_lens_streams_of_a_video(two_parts, tmp_path):
    streams = lens_streams(two_parts[0])
    assert (streams.size, streams.height, streams.side_by_side, streams.small_copy) == (64, 64, False, False)
    assert (streams.rate, streams.fps, streams.frame_count, streams.start_s) == ((10, 1), 10.0, 3, 0.0)
    assert (streams.full_range, streams.ten_bits) == (True, False)
    # Each lens has its own file.
    lens_0, lens_1 = tmp_path / "0.insv", tmp_path / "1.insv"
    lens_0.write_bytes(lens_video(3, tracks=1))
    lens_1.write_bytes(lens_video(2, tracks=1))
    assert lens_streams(str(lens_0), lens_1).frame_count == 2
    with pytest.raises(UnsupportedError, match="only one lens"):
        lens_streams(lens_0)
    with pytest.raises(UnsupportedError):
        lens_streams(__file__)
    for paths in (("/not/there.insv",), (lens_0, "/not/there.insv")):
        with pytest.raises(FileNotFoundError, match="there.insv"):
            lens_streams(*paths)


def test_adds_the_metadata_of_the_camera_photo_to_a_jpeg_file(tmp_path):
    def jpeg(width, *segments):
        size = b"\xff\xc0" + struct.pack(">HBHHB", 8, 8, 64, width, 0)
        return b"\xff\xd8" + b"".join(segments) + size + b"\xff\xda\x00\x02picture\xff\xd9"

    exif = b"Exif\0\0of the camera"
    source = tmp_path / "IMG_1.insp"
    source.write_bytes(jpeg(128, b"\xff\xe1" + struct.pack(">H", len(exif) + 2) + exif))
    out = add_photo_metadata(jpeg(128), source)
    assert exif in out and b"equirectangular" in out and out.endswith(b"picture\xff\xd9")
    assert add_photo_metadata(bytearray(jpeg(128)), str(source)) == out
    for wrong in (b"", jpeg(100), memoryview(jpeg(128))[::2]):
        with pytest.raises(ValueError):
            add_photo_metadata(wrong, source)
    with pytest.raises(FileNotFoundError, match="there.insp"):
        add_photo_metadata(jpeg(128), "/not/there.insp")


def test_gives_the_directions_of_a_view_for_the_live_view(synthetic_x5):
    directions = view_directions(90, 0, 90, 1, 3, 3)
    # The corner in the centre of the screen looks to the right.
    assert len(directions) == 27 and [*directions[12:15]] == pytest.approx([1, 0, 0], abs=1e-6)
    assert len(Insta360File(synthetic_x5).live_view(64).points(0, directions)) == 9 * 5 * 4
    nan = float("nan")
    for wrong in ((nan, 0, 90, 1, 3, 3), (0, 0, 180, 1, 3, 3), (0, 0, 90, 0, 3, 3), (0, 0, 90, 1, 1, 3)):
        with pytest.raises(ValueError):
            view_directions(*wrong)
    with pytest.raises(OverflowError):
        view_directions(0, 0, 90, 1, -3, 3)


def test_a_recording_takes_its_frame_rate_and_its_frame_counts_from_the_files(two_parts):
    first, second = two_parts
    recording = Recording([first, (str(second), None)])
    assert (recording.fps, recording.part_frames, recording.streams.size) == (10.0, [3, 3], 64)
    assert Recording([(first, 2, None)], 5).part_frames == [2]
    opened = asyncio.run(Recording.open_async([(first, None, None), second]))
    assert (opened.fps, opened.part_frames) == (10.0, [3, 3])
    # The header of this file does not have the streams.
    assert (Recording([(VIDEO, 3)], 10).streams, Recording([(VIDEO, 3)], 10).fps) == (None, 10.0)
    for parts in ([VIDEO], [(VIDEO, 3)]):
        with pytest.raises(UnsupportedError, match="synthetic_video.insv"):
            Recording(parts)
    for fps in (0, -1, float("nan")):
        with pytest.raises(ValueError):
            Recording([first], fps)
    with pytest.raises(ValueError):
        Recording([(first, 0)])
    for count in (-1, 2.5):
        with pytest.raises(TypeError):
            Recording([(first, count)])


def test_a_recording_has_the_marks_and_the_gps_track_of_all_its_files(two_parts):
    recording = Recording(two_parts)
    assert recording.highlights_ms == pytest.approx([50, 350])
    assert [point[0] for point in recording.gps_track()] == [GPS_START + 1000, GPS_START + 2000]
    assert recording.gps_track(smooth=False)[0] == (GPS_START + 1000, -33.5, 151.25, 12.5)
    assert recording.gpx(smooth=False).count("<trkpt") == 2
    plain = Recording([(VIDEO, 3)], 10)
    assert (plain.highlights_ms, plain.gps_track(), plain.gpx()) == ([], [], None)


def test_gives_the_arguments_of_ffmpeg_for_the_frames_of_the_range(two_parts, tmp_path):
    recording = Recording(two_parts, start=0.1)
    runs = recording.decoder_args()
    assert [run.frame_count for run in runs] == [2, 3]
    for run, path in zip(runs, two_parts):
        assert f"file:{path}" in run.args and all(type(arg) is str for arg in run.args)
    # ``first`` counts from the start of the range. Without ``count``, the frames go to its end.
    assert [run.frame_count for run in recording.decoder_args(1, 2)] == [1, 1]
    assert [run.frame_count for run in recording.decoder_args(first=3)] == [2]
    args = recording.decoder_args(
        0, 1, scaled_lens_size=32, ten_bits=True, hwaccel="auto", threads=2, args=["-flags2", "+showall"]
    )[0].args
    for pair in (("-hwaccel", "auto"), ("-threads", "2"), ("-flags2", "+showall"), ("-pix_fmt", "yuv420p10le")):
        assert pair in zip(args, args[1:])
    assert "scale=32:64" in args[args.index("-filter_complex") + 1]

    sounds = recording.sound_list()
    assert sounds.startswith("ffconcat version 1.0\n") and all(path.name in sounds for path in two_parts)
    output, sound_list = tmp_path / "out.mp4", tmp_path / "sound.txt"
    args = recording.encoder_args(output, 128, sound_list=sound_list)
    assert args[-1] == f"file:{output}" and f"file:{sound_list}" in args
    for pair in (("-s", "128x64"), ("-framerate", "10/1"), ("-c:v", "libx264"), ("-t", "0.500000")):
        assert pair in zip(args, args[1:])
    args = recording.encoder_args(
        str(output), 128, first=1, count=2, ten_bits=True, video=["-c:v", "hevc_nvenc"], sound_list=str(sound_list)
    )
    for pair in (("-c:v", "hevc_nvenc"), ("-pix_fmt", "yuv420p10le"), ("-t", "0.200000")):
        assert pair in zip(args, args[1:])

    for frames in ((5,), (0, 0), (0, 6), (2**63, 2**63)):
        with pytest.raises(ValueError, match="range of 5 frames"):
            recording.decoder_args(*frames)
        with pytest.raises(ValueError, match="range of 5 frames"):
            recording.encoder_args(output, 128, **dict(zip(("first", "count"), frames)), sound_list=sound_list)
    for wrong in ({"first": -1}, {"count": -1}, {"threads": -1}, {"threads": 70_000}, {"scaled_lens_size": -2}):
        with pytest.raises(OverflowError):
            recording.decoder_args(**wrong)
    with pytest.raises(ValueError):
        recording.decoder_args(scaled_lens_size=33)
    for width in (0, 126, 16388):
        with pytest.raises(ValueError, match="multiple of 4"):
            recording.encoder_args(output, width, sound_list=sound_list)
    with pytest.raises(ValueError, match="sound list"):
        recording.encoder_args(output, 128)
    with pytest.raises(ValueError, match="different file"):
        recording.encoder_args(two_parts[0], 128, sound_list=sound_list)
    with pytest.raises(ValueError):
        recording.encoder_args("out\udc80.mp4", 128, sound_list=sound_list)
    # The header of this file does not have the streams.
    with pytest.raises(UnsupportedError):
        Recording([(VIDEO, 3)], 10).decoder_args()


@pytest.mark.skipif(not shutil.which("ffmpeg"), reason="no ffmpeg")
def test_ffmpeg_takes_the_arguments_of_a_recording(tmp_path):
    def ffmpeg(args, frames=b""):
        run = subprocess.run(["ffmpeg", *args], input=frames, capture_output=True)
        assert (run.returncode, run.stderr) == (0, b"")
        return run.stdout

    lens = "testsrc2=size=64x64:rate=10:duration=1,scale=out_range=pc,format=yuvj420p"
    lenses = tmp_path / "lenses.mp4"
    args = ["-f", "lavfi", "-i", lens, "-f", "lavfi", "-i", f"{lens},negate", "-map", "0", "-map", "1"]
    ffmpeg(["-v", "error", *args, "-c:v", "libx264", "-qp", "0", lenses])
    path = write_synthetic_x5(tmp_path / "VID_1.insv", body=lenses.read_bytes())

    recording = Recording([path])
    assert (recording.count, recording.streams.size) == (10, 64)
    (run,) = recording.decoder_args()
    frames, frame = ffmpeg(run.args), 64 * 64 * 3
    assert len(frames) == run.frame_count * frame == 10 * frame
    (run,) = recording.decoder_args(4, 3)
    assert ffmpeg(run.args) == frames[4 * frame : 7 * frame]

    video = VideoStitcher(recording, 64, gpu="off")
    stitched = stitch_all(video, [frames[at : at + frame] for at in range(0, len(frames), frame)])
    output = tmp_path / "out.mp4"
    ffmpeg(recording.encoder_args(output, video.width), b"".join(stitched))
    # A picture that is two times as wide as high reads as two lenses side by side.
    streams = lens_streams(output)
    assert (streams.size, streams.side_by_side, streams.frame_count, streams.rate) == (64, True, 10, (10, 1))

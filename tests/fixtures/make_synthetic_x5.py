"""Makes synthetic_x5.insp: a 64x32 JPEG with an X5 trailer (calibration, IMU and a 2x2 preview).
It also makes synthetic_pure_video.insp: the same file with ExtraMetadata field 26 (sub media type 20, PUREVIDEO),
synthetic_iso400.insp: the same file with ExtraMetadata field 109 (its field 3 is the ISO that was set by hand: 400),
synthetic_marks.insp: the same file as a TimeShift recording with two highlight marks, a GPS track and the flag for
the fringe filter, and synthetic_video.insv: the same file with the motion data of a camera that turns, for 0.3 s from its
first frame at 1 s. The test `the_frames_of_the_bindings_are_those_of_the_library` makes synthetic_video.yuv from it.
synthetic_bullet_time.insv is a Bullet Time clip of 8 s: the camera turns about the vertical axis, 360 degrees each second.

It contains no image or motion data from a camera. The calibration string is from a real X5. Run it with: uv run --no-project --with pillow python make_synthetic_x5.py
"""
import io
import pathlib
import struct

from PIL import Image

OFFSET = b"2_2645.947_2700.400_2678.170_0.717_0.092_89.898_2646.118_8071.690_2674.010_-1.108_0.204_90.231_10752_5376_1137"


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
    if isinstance(value, float):
        return varint(number * 8 + 1) + struct.pack("<d", value)
    return varint(number * 8) + varint(value)


def record(record_id, payload):
    return payload + struct.pack("<HI", record_id, len(payload))


image = Image.new("RGB", (64, 32))
image.putdata([((x * 4) % 256, (y * 8) % 256, 128) for y in range(32) for x in range(64)])
jpeg = io.BytesIO()
image.save(jpeg, "JPEG", quality=90)

sample = (32768, 32768, 32768 - 1024, 32768, 32768, 32768)
imu = b"".join(struct.pack("<Q6H", 1_000_000 + i * 1000, *sample) for i in range(2))
preview = struct.pack("<6I", 1, 46, 1, 0, 2, 2).ljust(40, b"\0") + bytes([16, 235, 126, 126, 128, 128])


def gps(time, latitude, longitude, altitude):
    """A GPS entry of the camera (record 0x700), south and east."""
    return struct.pack("<QHcdcdcddd", time, 0, b"A", latitude, b"S", longitude, b"E", 0, 0, altitude)


def write(name, extra_metadata=b"", extra_records=b"", imu=imu):
    metadata = field(5, OFFSET) + field(7, 20260821105307) + extra_metadata
    trailer = bytearray(extra_records + record(0x200, preview) + record(0x300, imu) + record(0x101, metadata) + bytes(72))
    struct.pack_into("<I", trailer, len(trailer) - 78 + 38, len(trailer))
    trailer[-32:] = b"8db42d694ccc418790edff439fe026bf"
    out = pathlib.Path(__file__).with_name(name)
    out.write_bytes(jpeg.getvalue() + bytes(trailer))
    print(out, out.stat().st_size, "bytes")


write("synthetic_x5.insp")
write("synthetic_pure_video.insp", field(26, field(1, 20)))
write("synthetic_iso400.insp", field(109, field(3, 400)))
# Field 26: TimeShift. Field 24: the first frame at 1 s (µs). Field 36: the GPS entries before this time (ms) are not used.
# Field 156: the app must remove the purple fringes.
write(
    "synthetic_marks.insp",
    field(26, field(1, 9)) + field(24, 1_000_000) + field(36, 1_787_280_787_000) + field(156, 2),
    record(0xA00, struct.pack("<BIqq", 1, 2, 1_500_000, 4_033_333))
    + record(0x700, b"".join(gps(1_787_280_785 + i, 33.5 + i / 1024, 151.25, 12.5 + i) for i in range(5))),
)
turning = [(32768, 32768, 32768 - 1024, 32768 + 5 * i, 32768, 32768 + 20 * i) for i in range(300)]
write(
    "synthetic_video.insv",
    field(24, 1_000_000),
    imu=b"".join(struct.pack("<Q6H", 1_000_000 + i * 1000, *sample) for i, sample in enumerate(turning)),
)
# Field 25: the sensor reads its rows in 20 ms. Field 26: Bullet Time. 50 motion samples each second keep the file small.
spinning = (32768, 32768, 32768 - 1024, 32768, 32768, 32768 + 5900)
write(
    "synthetic_bullet_time.insv",
    field(24, 1_000_000) + field(25, 20.0) + field(26, field(1, 1)),
    imu=b"".join(struct.pack("<Q6H", 1_000_000 + i * 20_000, *spinning) for i in range(400)),
)

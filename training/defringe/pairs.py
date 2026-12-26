"""Makes the training data from Studio exports with and without the fringe filter (see README.md).

pairs.py copy IN.insv OUT.insv    Writes a copy that Studio exports without its fringe filter
pairs.py make OFF.mp4 ON.mp4 DATA NAME    Writes the data of one clip to the folder DATA"""

import json
import shutil
import struct
import subprocess
import sys
from pathlib import Path

import cv2
import numpy as np

MAGIC = b"8db42d694ccc418790edff439fe026bf"
FRINGES = 156  # ExtraMetadata field 156, `remove_purple_fringing`: 1 = the camera did it, 2 = the app must do it


def metadata(file):
    """The position and the length of the metadata record (0x101)."""
    size = file.seek(0, 2)
    file.seek(size - 78)
    tail = file.read(78)
    if tail[46:] != MAGIC:
        raise ValueError("this file has no Insta360 trailer")
    start = size - struct.unpack("<I", tail[38:42])[0]
    end = size - 78
    while end >= start:
        file.seek(end)
        record, length = struct.unpack("<HI", file.read(6))
        if record == 0x101:
            return end - length, length
        if record == 0:  # a table with the positions of the records
            file.seek(end - length)
            table = file.read(length)
            for number, size_, offset in struct.iter_unpack("<HII", table[: length // 10 * 10]):
                if size_:
                    file.seek(start + offset + size_)
                    if struct.unpack("<H", file.read(2))[0] == 0x101:
                        return start + offset, size_
            break
        end -= length + 6
    raise ValueError("the trailer has no metadata")


def varint(data, at):
    value = shift = 0
    while True:
        byte = data[at]
        at += 1
        value |= (byte & 127) << shift
        shift += 7
        if byte < 128:
            return value, at


def fringe_field(path):
    """The position of field 156 in the file, and its value."""
    with open(path, "rb") as file:
        start, length = metadata(file)
        file.seek(start)
        data = file.read(length)
    at = 0
    while at < length:
        key, at = varint(data, at)
        match key & 7:
            case 0:
                value, end = varint(data, at)
                if key >> 3 == FRINGES and end - at == 1:
                    return start + at, value
                at = end
            case 1:
                at += 8
            case 2:
                size, at = varint(data, at)
                at += size
            case 5:
                at += 4
            case kind:
                raise ValueError(f"wire type {kind}")
    raise ValueError("the camera does not ask for the fringe filter in this file (no field 156)")


def copy(source, output):
    at, _ = fringe_field(source)
    shutil.copyfile(source, output)
    with open(output, "r+b") as file:
        file.seek(at)
        file.write(b"\1")


def probe(path, *show):
    command = ["ffprobe", "-v", "error", "-select_streams", "v:0", *show, "-of", "json", path]
    return json.loads(subprocess.run(command, capture_output=True, check=True).stdout)


def key_frames(path):
    """The times of the key frames, and these frames at 1/4 of the size: 10 bits, full range as the exports."""
    stream = probe(path, "-show_entries", "stream=width,height")["streams"][0]
    w, h = stream["width"] // 4, stream["height"] // 4
    packets = probe(path, "-show_entries", "packet=pts_time,flags")["packets"]
    command = ["ffmpeg", "-v", "error", "-skip_frame", "nokey", "-i", path, "-vf"]
    command += [f"scale={w}:{h}:flags=area:in_range=pc:out_range=pc,format=yuv444p10le", "-fps_mode", "passthrough", "-f", "rawvideo", "-"]
    data = subprocess.run(command, capture_output=True, check=True).stdout
    times = [packet["pts_time"] for packet in packets if "K" in packet["flags"]]
    return times, np.frombuffer(data, "<u2").reshape(-1, 3, h, w)


def save(folder, name, off, on):
    """Writes the data of one clip from the frames of the two exports (10 bits). The unit of the files is 1/16 level."""
    change = on[:, 1:].astype(np.int16) - off[:, 1:].astype(np.int16)
    smooth = np.stack([np.stack([cv2.GaussianBlur(p.astype(np.float32) * 4, (0, 0), 1.5) for p in c]) for c in change])
    # Studio does not filter each frame, and its log does not tell the truth. The filter takes blue out, and the noise of
    # the two encodes goes both ways: compare the strong drops and rises of U.
    drops, rises = [(100 * m.mean((1, 2))) for m in (smooth[:, 0] < -64, smooth[:, 0] > 64)]
    filtered = drops > 3 * rises + 0.02
    folder.mkdir(parents=True, exist_ok=True)
    np.save(folder / f"{name}-frames.npy", (off * 4).astype(np.int16))
    np.save(folder / f"{name}-change.npy", change * 4)
    np.save(folder / f"{name}-smooth.npy", smooth.astype(np.int16))
    np.save(folder / f"{name}-filtered.npy", filtered)
    print(f"{name}: the filter ran in {filtered.sum()} of {len(filtered)} frames")


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["copy", source, output]:
            copy(source, output)
        case ["make", off, on, folder, name]:
            (times, off), (same, on) = key_frames(off), key_frames(on)
            if times != same or off.shape != on.shape:
                raise SystemExit("the two exports do not have the same frames")
            save(Path(folder), name, off, on)
        case _:
            raise SystemExit(__doc__)

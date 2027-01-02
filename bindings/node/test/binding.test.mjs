import assert from 'node:assert/strict';
import { createHook } from 'node:async_hooks';
import { createRequire } from 'node:module';
import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const {
  Insta360File, Defringer, Denoiser, Recording, addPhotoMetadata, addSphericalMetadata, cameraUtcOffsetMinutes,
  groupFiles, lensStreams, viewDirections,
} = require(
  // The release check sets this to an installed package. Then the tests check what a user gets from npm.
  process.env.INSTA360_STITCH_MODULE ?? '../index.js',
);
const fixtures = process.env.INSTA360_FIXTURES;

test('exposes the camera clock helper', () => {
  const utc = Date.UTC(2026, 7, 21, 2, 53, 7) / 1000;
  assert.equal(cameraUtcOffsetMinutes('20260821105307', utc), 480);
  assert.equal(cameraUtcOffsetMinutes('20260821050207', utc), null);
});

// A frame of 64 x 64 pixels: Y with the noise function `noise(i)`, then flat U and V.
const WIDTH = 64;
const HEIGHT = 64;
const yuvFrame = (level, noise = () => 0) => {
  const frame = Buffer.alloc((WIDTH * HEIGHT * 3) / 2, 128);
  for (let i = 0; i < WIDTH * HEIGHT; i++) frame[i] = Math.max(0, Math.min(255, Math.round(level + noise(i))));
  return frame;
};

test('the denoiser gives every frame once, in order, and the last frames after finish', async () => {
  const denoiser = new Denoiser(WIDTH, HEIGHT);
  assert.equal(denoiser.frameBytes, (WIDTH * HEIGHT * 3) / 2);
  const out = [];
  for (let n = 0; n < 6; n++) {
    const pending = denoiser.push(yuvFrame(100 + n));
    assert.ok(pending instanceof Promise);
    const frame = await pending;
    // The frame n - 3 is ready when the frame n has been pushed.
    assert.equal(frame === null, n < 3, `frame ${n}`);
    if (frame) out.push(frame);
  }
  for (let frame; (frame = await denoiser.finish()); ) out.push(frame);
  assert.equal(out.length, 6);
  assert.equal(await denoiser.finish(), null);
  const levels = out.map((f) => f[0]);
  assert.deepEqual(levels, [...levels].sort((a, b) => a - b), `${levels}`);
  assert.ok(out.every((f) => f.length === denoiser.frameBytes));
});

test('the denoiser lowers the noise of a static scene and keeps its brightness', async () => {
  let seed = 12345;
  const gauss = () => {
    let sum = 0;
    for (let k = 0; k < 12; k++) {
      seed = (seed * 1103515245 + 12345) % 2147483648;
      sum += seed / 2147483648;
    }
    return sum - 6;
  };
  const denoiser = new Denoiser(WIDTH, HEIGHT);
  const inputs = [];
  const out = [];
  for (let n = 0; n < 9; n++) {
    inputs.push(yuvFrame(120, () => 3 * gauss()));
    const frame = await denoiser.push(inputs[n]);
    if (frame) out.push(frame);
  }
  for (let frame; (frame = await denoiser.finish()); ) out.push(frame);
  const rms = (frame) => {
    let sum = 0;
    for (let i = 0; i < WIDTH * HEIGHT; i++) sum += (frame[i] - 120) ** 2;
    return Math.sqrt(sum / (WIDTH * HEIGHT));
  };
  assert.ok(rms(out[4]) < 0.75 * rms(inputs[4]), `${rms(inputs[4])} -> ${rms(out[4])}`);
});

test('the denoiser refuses a wrong size, a wrong strength and overlapping calls', async () => {
  assert.throws(() => new Denoiser(30, 96), /invalid argument/);
  assert.throws(() => new Denoiser(128, 96, 0), /invalid argument/);
  const denoiser = new Denoiser(WIDTH, HEIGHT, 2);
  await assert.rejects(denoiser.push(Buffer.alloc(10)), /invalid argument/);
  // The next call is not blocked by the call that failed.
  const first = denoiser.push(yuvFrame(100));
  assert.throws(() => denoiser.push(yuvFrame(101)), /previous call/);
  assert.equal(await first, null);
  assert.equal(await denoiser.push(yuvFrame(102)), null);
});

test('close frees the denoiser, and a later call is an error', async () => {
  const denoiser = new Denoiser(WIDTH, HEIGHT);
  const running = denoiser.push(yuvFrame(100));
  assert.throws(() => denoiser.close(), /previous call/);
  assert.equal(await running, null);
  denoiser.close();
  denoiser.close(); // Does nothing.
  await assert.rejects(denoiser.push(yuvFrame(101)), /invalid argument: the denoiser is closed/);
  await assert.rejects(denoiser.finish(), /invalid argument: the denoiser is closed/);
  assert.equal(denoiser.frameBytes, (WIDTH * HEIGHT * 3) / 2);
});

// The release of a GPU can take 100 ms. A clock and a GPU are not in each test run, thus this test looks for the work
// on the libuv pool.
test('close frees the denoiser off the event loop', () => {
  const denoiser = new Denoiser(WIDTH, HEIGHT);
  const works = [];
  const hook = createHook({ init: (_, type) => type === 'napi_rs_async_work' && works.push(type) }).enable();
  denoiser.close();
  denoiser.close(); // Has nothing to free.
  hook.disable();
  assert.equal(works.length, 1);
});

test('creates a denoiser off the event loop', async () => {
  const creating = Denoiser.create(WIDTH, HEIGHT, 2);
  assert.ok(creating instanceof Promise);
  const denoiser = await creating;
  assert.equal(denoiser.frameBytes, (WIDTH * HEIGHT * 3) / 2);
  // A GPU name or the reason for the processor, never both.
  assert.notEqual(denoiser.gpu === null, denoiser.gpuReason === null, `${denoiser.gpu} / ${denoiser.gpuReason}`);
  assert.equal(await denoiser.push(yuvFrame(100)), null);
  await assert.rejects(Denoiser.create(WIDTH, HEIGHT, 0), /invalid argument/);
});

test('opens a file off the event loop, and tells an unreadable file from an unsupported one', async () => {
  const opening = Insta360File.open(syntheticX5());
  assert.ok(opening instanceof Promise);
  assert.ok((await opening).stitchable);
  await assert.rejects(Insta360File.open('/nonexistent/IMG_1.insp'), /^Error: i\/o error: .*IMG_1\.insp/);
  await assert.rejects(Insta360File.open(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1')), /unsupported: no Insta360 trailer/);
});

// Functions that make a synthetic X5 file: a stand-in image, then a trailer with calibration and IMU data.
const varint = (value) => {
  const out = [];
  let v = BigInt(value);
  do {
    const byte = Number(v % 128n);
    v /= 128n;
    out.push(v > 0n ? byte | 0x80 : byte);
  } while (v > 0n);
  return Buffer.from(out);
};
const field = (number, value) =>
  Buffer.isBuffer(value)
    ? Buffer.concat([varint(number * 8 + 2), varint(value.length), value])
    : Buffer.concat([varint(number * 8), varint(value)]);
const record = (id, payload) => {
  const header = Buffer.alloc(6);
  header.writeUInt16LE(id, 0);
  header.writeUInt32LE(payload.length, 2);
  return Buffer.concat([payload, header]);
};
const OFFSET =
  '2_2645.947_2700.400_2678.170_0.717_0.092_89.898_2646.118_8071.690_2674.010_-1.108_0.204_90.231_10752_5376_1137';
const syntheticX5 = (extraMetadata = Buffer.alloc(0), name = 'IMG_1.insp', extraRecords = Buffer.alloc(0), start = 1_000_000, samples = 2, image = Buffer.from('stand-in image'), offset = OFFSET) => {
  const imu = Buffer.alloc(20 * samples);
  for (let i = 0; i < samples; i++) {
    imu.writeBigUInt64LE(BigInt(start + i * 1000), i * 20);
    for (const [k, value] of [0, 0, -1024, 0, 0, 0].entries()) imu.writeUInt16LE(32_768 + value, i * 20 + 8 + k * 2);
  }
  const metadata = Buffer.concat([field(5, Buffer.from(offset)), field(7, 20_260_821_105_307n), extraMetadata]);
  const trailer = Buffer.concat([extraRecords, record(0x300, imu), record(0x101, metadata), Buffer.alloc(72)]);
  trailer.writeUInt32LE(trailer.length, trailer.length - 78 + 38);
  trailer.write('8db42d694ccc418790edff439fe026bf', trailer.length - 32, 'latin1');
  const path = join(mkdtempSync(join(tmpdir(), 'insta360-')), name);
  writeFileSync(path, Buffer.concat([image, trailer]));
  return path;
};

test('the garbage collector knows the memory of an open file', async () => {
  // The motion data of 120 s: 8 bytes for the time and 12 for the values of each sample.
  const path = syntheticX5(field(24, 1_000_000), 'VID_1.insv', undefined, undefined, 120_000);
  const script = `
    const { Insta360File } = require(process.argv[1]);
    (async () => {
      const files = [];
      for (let i = 0; i < 60; i++) files.push(new WeakRef(await Insta360File.open(process.argv[2])));
      console.log(files.filter((file) => file.deref()).length);
    })();`;
  const module = Object.keys(require.cache).find((path) => path.endsWith('.node'));
  // A small heap, as for the recordings below.
  const args = ['--max-old-space-size=64', '-e', script, module, path];
  const { stdout, stderr } = spawnSync(process.execPath, args, { encoding: 'utf8' });
  const left = Number(stdout.trim() || NaN);
  assert.ok(left < 40, `${left} of 60 files are left ${stderr}`);
});

test('the garbage collector knows the memory of a live view', () => {
  const script = `
    const { Insta360File } = require(process.argv[1]);
    (async () => {
      const file = await Insta360File.open(process.argv[2]);
      const views = [];
      // A new turn: a WeakRef keeps its object to the end of the turn.
      for (let i = 0; i < 100; i++) views.push(new WeakRef(file.liveView(64))), await new Promise(setImmediate);
      console.log(views.filter((view) => view.deref()).length);
    })();`;
  const module = Object.keys(require.cache).find((path) => path.endsWith('.node'));
  // A small heap, as for the recordings below.
  const args = ['--max-old-space-size=64', '-e', script, module, syntheticX5()];
  const { stdout, stderr } = spawnSync(process.execPath, args, { encoding: 'utf8' });
  const left = Number(stdout.trim() || NaN);
  assert.ok(left < 80, `${left} of 100 live views are left ${stderr}`);
});

test('tells a pure video from the sub media type', async () => {
  // ExtraMetadata field 26 holds the media type; its field 1 is the sub media type. 20 is PUREVIDEO.
  const night = await Insta360File.open(syntheticX5(field(26, field(1, 20)), 'VID_1.insv'));
  const normal = await Insta360File.open(syntheticX5(field(26, field(1, 0)), 'VID_2.insv'));
  assert.equal(night.isPureVideo, true);
  assert.equal(normal.isPureVideo, false);
  assert.equal((await Insta360File.open(syntheticX5())).isPureVideo, false);
});

// A TimeShift recording (field 26) from 1 s (field 24, µs) with a flag for the fringe filter (field 156). It has the
// highlight marks at 1.5 s and 4.033333 s of the camera clock, and a GPS entry each second from 2 s before the start of
// the recording (field 36).
const GPS_START = 1_787_280_787_000;
const syntheticMarks = () => {
  const marks = Buffer.alloc(21);
  marks.writeUInt8(1, 0);
  marks.writeUInt32LE(2, 1);
  marks.writeBigInt64LE(1_500_000n, 5);
  marks.writeBigInt64LE(4_033_333n, 13);
  const gps = Buffer.alloc(5 * 53);
  for (let i = 0; i < 5; i++) {
    const entry = gps.subarray(i * 53);
    entry.writeBigUInt64LE(BigInt(GPS_START / 1000 - 2 + i), 0);
    entry.write('A', 10);
    entry.writeDoubleLE(33.5 + i / 1024, 11);
    entry.write('S', 19);
    entry.writeDoubleLE(151.25, 20);
    entry.write('E', 28);
    entry.writeDoubleLE(12.5 + i, 45);
  }
  const metadata = [field(26, field(1, 9)), field(24, 1_000_000), field(36, GPS_START), field(156, 2)];
  return syntheticX5(Buffer.concat(metadata), 'VID_1.insv', Buffer.concat([record(0xa00, marks), record(0x700, gps)]));
};

test('gives the kind, the highlight marks and the GPS track of a recording', async () => {
  const file = await Insta360File.open(syntheticMarks());
  assert.deepEqual([file.isTimeShift, file.isBulletTime, file.studioDefringes], [true, false, true]);
  assert.deepEqual(file.highlightsMs, [500, 3033.333]);
  const raw = file.gpsTrack(false);
  assert.deepEqual(
    raw,
    [2, 3, 4].map((i) => ({ timeMs: GPS_START + (i - 2) * 1000, latitude: -33.5 - i / 1024, longitude: 151.25, altitude: 12.5 + i })),
  );
  // The filter of Studio is on by default. It keeps the times and moves the positions a little.
  const smooth = file.gpsTrack();
  assert.deepEqual(smooth.map((p) => p.timeMs), raw.map((p) => p.timeMs));
  assert.notDeepEqual(smooth, raw);
  assert.match(file.gpx(false), /<trkpt lat="-33\.501953125" lon="151\.25">\s*<ele>14\.5<\/ele>/);
  assert.notEqual(file.gpx(), file.gpx(false));

  const plain = await Insta360File.open(syntheticX5());
  assert.deepEqual([plain.isTimeShift, plain.isBulletTime, plain.studioDefringes], [false, false, false]);
  assert.deepEqual([plain.highlightsMs, plain.gpsTrack(), plain.gpx()], [[], [], null]);
  const bulletTime = await Insta360File.open(syntheticX5(field(26, field(1, 1))));
  assert.deepEqual([bulletTime.isTimeShift, bulletTime.isBulletTime], [false, true]);
});

test('merges an HDR bracket and stitches it off the event loop', async () => {
  const file = await Insta360File.open(syntheticX5(), 'off');
  const photo = (gain) => Uint8Array.from({ length: 128 * 64 * 3 }, (_, i) => Math.min(255, ((i * 7) % 151) * gain));
  const same = [photo(1), photo(1), photo(1)];
  const merging = file.stitchBracket(same, 128, 64);
  assert.ok(merging instanceof Promise);
  const merged = await merging;
  assert.equal(merged.length, 128 * 64 * 3);
  // The order of the photos does not change the result: the merge sorts them by their brightness.
  const bracket = [photo(1), photo(0.5), photo(1.6)];
  const hdr = await file.stitchBracket(bracket, 128, 64);
  assert.deepEqual(await file.stitchBracket([bracket[2], bracket[0], bracket[1]], 128, 64), hdr);
  assert.notDeepEqual(hdr, merged);
  await assert.rejects(file.stitchBracket(bracket.slice(1), 128, 64), /unsupported: an HDR bracket of 2/);
  await assert.rejects(file.stitchBracket([], 128, 64), /invalid argument/);
  await assert.rejects(file.stitchBracket([...bracket.slice(1), Buffer.alloc(9)], 128, 64), /invalid argument/);
  assert.throws(() => file.stitchBracket([bracket[0], 'x', bracket[1]], 128, 64));
});

// A white lamp on black with a blue ring: 256 x 128 pixels, planar YUV 4:2:0, samples of `bytes` bytes.
const lampFrame = (bytes = 1) => {
  const [w, h] = [256, 128];
  const frame = Buffer.alloc(((w * h * 3) / 2) * bytes);
  const put = (i, value) => (bytes === 1 ? frame.writeUInt8(value, i) : frame.writeUInt16LE(value * 4, i * 2));
  for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) put(y * w + x, Math.hypot(x - 128, y - 64) < 20 ? 250 : 30);
  for (let y = 0; y < h / 2; y++) {
    for (let x = 0; x < w / 2; x++) {
      const r = Math.hypot(2 * x - 128, 2 * y - 64);
      const ring = r >= 20 && r < 25;
      put(w * h + (y * w) / 2 + x, ring ? 190 : 128);
      put(w * h + (w * h) / 4 + (y * w) / 2 + x, ring ? 140 : 128);
    }
  }
  return frame;
};

test('the fringe filter changes only the colour, in 8 and in 10 bits', async () => {
  for (const bytes of [1, 2]) {
    const defringer = new Defringer(256, 128, bytes === 2);
    const frame = lampFrame(bytes);
    const before = Buffer.from(frame);
    assert.equal(defringer.frameBytes, frame.length);
    const filtering = defringer.apply(frame);
    assert.ok(filtering instanceof Promise);
    assert.throws(() => defringer.apply(frame), /previous call/);
    const out = await filtering;
    assert.deepEqual(frame, before, 'the input does not change');
    const luma = 256 * 128 * bytes;
    assert.deepEqual(out.subarray(0, luma), frame.subarray(0, luma));
    assert.notDeepEqual(out.subarray(luma), frame.subarray(luma));
    await assert.rejects(defringer.apply(Buffer.alloc(10)), /invalid argument/);
    defringer.close();
    defringer.close(); // Does nothing.
    await assert.rejects(defringer.apply(frame), /invalid argument: the fringe filter is closed/);
  }
  assert.throws(() => new Defringer(255, 128), /invalid argument/);
});

// Frame `n` of the video of `synthetic_video.yuv`, as `binding_frame` in the tests of the library makes it.
const videoFrame = (size, n, tenBits = false) => {
  const samples = Uint16Array.from({ length: 3 * size * size }, (_, k) =>
    k < 2 * size * size ? 40 + (((k % size) * 7 + Math.floor(k / size) * 13 + n * 5) % 150) : 110 + (((k - 2 * size * size) * 3 + n) % 30),
  );
  return Buffer.from(tenBits ? samples.map((value) => value * 4 + 1).buffer : Uint8Array.from(samples));
};
const videoFixture = (name) => fileURLToPath(new URL(`../../../tests/fixtures/${name}`, import.meta.url));
const openVideo = (options) => Recording.open([{ path: videoFixture('synthetic_video.insv'), frameCount: 3 }], 10, options);
const stitchAll = async (video, frames) => {
  const out = [];
  for (const frame of frames) out.push(await video.push(frame));
  for (let last; (last = await video.finish()); ) out.push(last);
  return out.filter(Boolean);
};
// Processors can give a byte that is different by 1.
const assertNear = (actual, expected) => {
  assert.equal(actual.length, expected.length);
  const apart = actual.filter((byte, i) => Math.abs(byte - expected[i]) > 1).length;
  assert.ok(apart < 20, `${apart} bytes are different`);
};

test('stitches a video as the library, with the default and with the other options', async () => {
  const recording = await openVideo();
  assert.deepEqual([recording.frameCount, recording.partFrames, recording.first, recording.count], [3, [3], 0, 3]);
  assert.deepEqual([recording.fileTimes, recording.toEnd, recording.bulletTimeCut], [true, true, null]);
  assert.match(recording.notes.join(), /^the file does not have the time of all frames[^,]*,[^,]*$/);
  const other = { width: 64, scaledLensSize: 32, smallCopy: true, tenBits: true, seamModel: 'builtin', seamMix: true };
  const all = [];
  for (const [size, options] of [[64, {}], [32, other]]) {
    const creating = recording.videoStitcher(64, { ...options, gpu: 'off' });
    assert.ok(creating instanceof Promise);
    const video = await creating;
    assert.deepEqual([video.gpu, video.gpuReason], [null, 'the GPU is off (gpu option)']);
    assert.deepEqual([video.width, video.height], [2 * size, size]);
    const frames = [0, 1, 2].map((n) => videoFrame(size, n, options.tenBits));
    assert.equal(video.inputFrameBytes, frames[0].length);
    const out = await stitchAll(video, frames);
    assert.deepEqual(out.map((frame) => frame.length), [0, 1, 2].map(() => video.outputFrameBytes));
    all.push(...out);
    video.close();
  }
  assertNear(Buffer.concat(all), readFileSync(videoFixture('synthetic_video.yuv')));
});

test('each option of a video changes the frames', async () => {
  const frame = videoFrame(64, 2);
  const stitched = async (recordingOptions, options) => {
    const recording = await openVideo(recordingOptions);
    const video = await recording.videoStitcher(64, { gpu: 'off', ...options });
    return video.frame(recording.count - 1, frame);
  };
  const usual = await stitched();
  for (const [recordingOptions, options] of [
    [{ stabilization: 'off' }],
    [{ start: 0, end: 0.1 }],
    [{}, { seamFlow: false }],
    [{}, { colorFusion: false }],
    [{}, { seamModel: 'builtin' }],
    [{}, { smallCopy: true }],
  ]) {
    const out = await stitched(recordingOptions, options);
    assert.ok(out.length === usual.length && !out.equals(usual), JSON.stringify([recordingOptions, options]));
  }
});

test('each option of a Bullet Time recording does its work', async () => {
  const picture = videoFrame(64, 0);
  // The values of the recording, and its frame 120.
  const stitched = async (options) => {
    const recording = await Recording.open([{ path: videoFixture('synthetic_bullet_time.insv'), frameCount: 240 }], 30, options);
    const video = await recording.videoStitcher(64, { gpu: 'off' });
    const values = [recording.first, recording.count, recording.toEnd, recording.bulletTimeCut];
    return [values, await video.frame(120 - recording.first, picture)];
  };
  const [cut, usual] = await stitched();
  assert.deepEqual(cut, [65, 138, false, [65, 202]]);
  // Without the cut, frame 120 is the same.
  const [all, same] = await stitched({ cameraTrim: false });
  assert.deepEqual(all, [0, 240, true, null]);
  assert.ok(same.equals(usual));
  for (const options of [{ rollingShutter: false }, { bulletTimeView: true }]) {
    const [values, frame] = await stitched(options);
    assert.deepEqual(values, cut);
    assert.ok(!frame.equals(usual), JSON.stringify(options));
  }
});

test('a jump in a video gives one frame at once, and seek starts the sequence again', async () => {
  const video = await (await openVideo()).videoStitcher(64, { gpu: 'off' });
  const frames = [0, 1, 2].map((n) => videoFrame(64, n));
  const all = await stitchAll(video, frames);
  await assert.rejects(video.push(frames[0]), /invalid argument/);
  await video.seek(0);
  assert.equal(await video.push(frames[0]), null);
  assert.equal((await video.frame(2, frames[2])).length, video.outputFrameBytes);
  assert.deepEqual(await stitchAll(video, frames.slice(1)), all);
  await assert.rejects(video.frame(3, frames[2]), /invalid argument: .*3 frames/);
  for (const n of [NaN, -1, 1.7, 2 ** 32]) {
    await assert.rejects(video.frame(n, frames[0]), /invalid argument: .* is not the number of a frame/, `frame ${n}`);
    await assert.rejects(video.seek(n), /invalid argument: .* is not the number of a frame/, `seek ${n}`);
  }
  await assert.rejects(video.push(Buffer.alloc(10)), /invalid argument/);
});

test('close frees the video stitcher, not during a call, and a later call is an error', async () => {
  const video = await (await openVideo()).videoStitcher(64);
  assert.notEqual(video.gpu === null, video.gpuReason === null, `${video.gpu} / ${video.gpuReason}`);
  const running = video.push(videoFrame(64, 0));
  assert.throws(() => video.close(), /invalid argument: the previous call of the video stitcher/);
  assert.throws(() => video.seek(0), /previous call/);
  assert.equal(await running, null);
  video.close();
  video.close(); // Does nothing.
  await assert.rejects(video.push(videoFrame(64, 1)), /invalid argument: the video stitcher is closed/);
  await assert.rejects(video.seek(0), /invalid argument: the video stitcher is closed/);
});

// A recording that is large enough for the frames: at least 64 bytes for each one, here in a free box at the start.
const longVideo = (t, frames) => {
  const box = Buffer.alloc(64 * frames);
  box.writeUInt32BE(box.length);
  box.write('free', 4);
  const folder = mkdtempSync(join(tmpdir(), 'insta360-long-'));
  t.after(() => rmSync(folder, { recursive: true, maxRetries: 5 }));
  const path = join(folder, 'long.insv');
  writeFileSync(path, Buffer.concat([box, readFileSync(videoFixture('synthetic_video.insv'))]));
  return path;
};

// The garbage collector starts by the memory that it knows, and the size of a class of napi-rs is not in it.
test('the garbage collector knows the size of a recording', (t) => {
  const module = Object.keys(require.cache).find((path) => path.endsWith('.node'));
  const script = `
    const { Recording } = require(process.argv[1]);
    const parts = [{ path: process.argv[2], frameCount: 100_000 }];
    (async () => {
      const recordings = [];
      for (let i = 0; i < 30; i++) recordings.push(new WeakRef(await Recording.open(parts, 10)));
      console.log(recordings.filter((recording) => recording.deref()).length);
    })();`;
  // A small heap: with the default one, V8 15 starts only at about 1 GB of external memory.
  const args = ['--max-old-space-size=64', '-e', script, module, longVideo(t, 100_000)];
  const { stdout, stderr } = spawnSync(process.execPath, args, { encoding: 'utf8' });
  const left = Number(stdout.trim() || NaN);
  assert.ok(left < 20, `${left} of 30 recordings are left ${stderr}`);
});

test('joins the parts of a recording, and refuses wrong files and options', async () => {
  const part = (start) => ({ path: syntheticX5(field(24, start), 'VID_1.insv', undefined, start), frameCount: 3 });
  const [first, second] = [part(1_000_000), part(1_300_000)];
  const joined = await Recording.open([first, second], 10);
  assert.deepEqual([joined.frameCount, joined.partFrames, joined.count], [6, [3, 3], 6]);
  const range = await Recording.open([first, second], 10, { start: 0.2, end: 0.4 });
  assert.deepEqual([range.first, range.toEnd], [2, false]);
  await assert.rejects(Recording.open([first, part(9_000_000)], 10), /invalid argument: cannot join .*VID_1\.insv/);
  await assert.rejects(Recording.open([{ ...first, secondLens: '/not/there.insv' }], 10), /i\/o error: .*there\.insv/);
  await assert.rejects(Recording.open([{ path: '/not/there.insv', frameCount: 3 }], 10), /i\/o error: .*there\.insv/);
  await assert.rejects(Recording.open([{ path: videoFixture('synthetic_video.yuv'), frameCount: 3 }], 10), /unsupported: .*synthetic_video/);
  await assert.rejects(Recording.open([], 10), /invalid argument/);
  await assert.rejects(openVideo({ stabilization: 'on' }), /invalid argument: stabilization/);
  await assert.rejects(openVideo({ start: NaN }), /invalid argument: a time of the range is not a number$/);
  await assert.rejects(openVideo({ end: NaN }), /invalid argument/);
  assert.equal((await openVideo({ end: Infinity })).count, 3);
  await assert.rejects(openVideo({ bulletTimeView: true }), /invalid argument: .*Bullet Time/);
  await assert.rejects(joined.videoStitcher(64, { seamMix: true }), /invalid argument: .*seam model/);
  await assert.rejects(joined.videoStitcher(64, { seamModel: '/not/there.onnx' }), /i\/o error: .*there\.onnx/);
  await assert.rejects(joined.videoStitcher(64, { width: 126 }), /invalid argument/);
  await assert.rejects(joined.videoStitcher(64, { gpu: 'on' }), /invalid argument/);
});

test('gives the row of the band streams of a Bullet Time recording', async () => {
  // Field 27: the streams show the lower half of each lens.
  const crop = field(27, Buffer.concat([5376, 5376, 5312, 2656, 0, 1328].map((value, i) => field(i + 1, value))));
  const path = syntheticX5(Buffer.concat([crop, field(26, field(1, 1))]), 'VID_1.insv');
  const recording = await Recording.open([{ path, frameCount: 3 }], 10);
  assert.deepEqual([recording.bandOffset(2880, 1440), recording.bandOffset(2880, 2880)], [1440, null]);
  const usual = await openVideo();
  assert.throws(() => usual.bandOffset(64, 32), /unsupported/);
});

test('gives the lens positions of a live view', async () => {
  const near = (points, expected) =>
    expected.forEach((value, i) => assert.ok(Math.abs(points[i] - value) < 1e-3, `${points[i]} is not ${value}`));
  // To the centre of the stitched picture, to the opposite side, and to the seam on the right.
  const directions = Float32Array.of(0, 0, 1, 0, 0, -2, 1, 0, 0);
  const video = (await openVideo()).liveView(64);
  let points = video.points(2, directions);
  assert.ok(points instanceof Float32Array);
  // Each lens shows its side alone.
  assert.deepEqual([points.length, points[4], points[9]], [15, 0, 1]);
  near([...points.slice(2, 4), ...points.slice(5, 7)], [0.5027, 0.6437, 0.5028, 0.3693]);
  const photo = await Insta360File.open(syntheticX5());
  points = photo.liveView(64).points(0, directions);
  assert.deepEqual([points[4], points[9]], [0, 1]);
  // At the seam, the two lenses show the direction near their edge.
  near(points.slice(10), [0.5109, 0.0576, 0.5075, 0.0658, 0.5]);
  assert.equal(video.points(0, new Float32Array()).length, 0);
  assert.throws(() => video.points(3, directions), /invalid argument: .*3 frames/);
  assert.throws(() => video.points(-1, directions), /invalid argument/);
  assert.throws(() => video.points(0, directions.subarray(1)), /invalid argument: .*3 values/);
  assert.throws(() => photo.liveView(7), /unsupported/);
});

test('the denoiser takes frames with 10 bits', async () => {
  const denoiser = new Denoiser(WIDTH, HEIGHT, 1, null, 'off', true);
  assert.equal(denoiser.frameBytes, WIDTH * HEIGHT * 3);
  const frame = Buffer.from(Uint16Array.from({ length: (WIDTH * HEIGHT * 3) / 2 }, () => 401).buffer);
  assert.equal(await denoiser.push(frame), null);
  assert.deepEqual(await denoiser.finish(), frame);
  assert.equal((await Denoiser.create(WIDTH, HEIGHT, 1, null, 'off', true)).frameBytes, WIDTH * HEIGHT * 3);
});

test('gives the ISO that was set by hand, else null', async () => {
  // ExtraMetadata field 109: its field 3 is the manual ISO. The camera writes 0 for auto exposure.
  const manual = await Insta360File.open(syntheticX5(field(109, field(3, 400)), 'VID_1.insv'));
  const auto = await Insta360File.open(syntheticX5(field(109, field(3, 0)), 'VID_2.insv'));
  assert.equal(manual.iso, 400);
  assert.equal(auto.iso, null);
  assert.equal((await Insta360File.open(syntheticX5())).iso, null);
});

test('gives the denoise setting of Studio for the mode and the ISO, and the denoiser takes it', async () => {
  // 8K normal video at ISO 400: knee 900 / 64, limit 10. PUREVIDEO at automatic exposure: knee 400 / 64, limit 4.
  const manual = await Insta360File.open(syntheticX5(field(109, field(3, 400)), 'VID_1.insv'));
  const night = await Insta360File.open(syntheticX5(field(26, field(1, 20)), 'VID_2.insv'));
  assert.deepEqual(manual.denoiseSettings(3840, 30), { knee: 900 / 64, limit: 10 });
  assert.deepEqual(night.denoiseSettings(3840, 30), { knee: 400 / 64, limit: 4 });
  const denoiser = new Denoiser(WIDTH, HEIGHT, 16, { knee: 1800 / 64, limit: 20 });
  assert.equal(denoiser.frameBytes, WIDTH * HEIGHT * 3 / 2);
  assert.throws(() => new Denoiser(WIDTH, HEIGHT, 1, { knee: 0, limit: 4 }), /invalid argument/);
  for (const limit of [0, -4, NaN]) {
    assert.throws(() => new Denoiser(WIDTH, HEIGHT, 1, { knee: 9, limit }), /invalid argument/);
  }
});

test('stitches off the event loop, in full and in bands', async () => {
  const file = await Insta360File.open(syntheticX5());
  assert.equal(file.stitchable, true);
  assert.equal(file.localTime, '20260821105307');
  const pattern = Buffer.from(Array.from({ length: 64 * 32 * 3 }, (_, i) => (i * 7) % 251));
  const whole = await file.stitchPhoto(pattern, 64, 32, 3);
  assert.equal(whole.length, pattern.length);
  // One of the two tells where the full photo was stitched.
  const gpu = file.photoGpu;
  assert.notEqual(gpu === null, file.photoGpuReason === null, `${gpu} ${file.photoGpuReason}`);
  await assert.rejects(file.stitchPhoto(Buffer.alloc(27), 3, 3, 3), /unsupported/);
  // A band gives the same rows as the full stitch (a band is stitched on the processor; a full photo on the GPU is
  // within 2 levels of it). A band after the last row is an error, also a very large one.
  const band = await file.stitchPhotoBand(pattern, 64, 32, 3, 10, 7);
  const rows = whole.subarray(10 * 64 * 3, 17 * 64 * 3);
  if (gpu === null) assert.deepEqual(band, rows);
  else assert.ok(band.length === rows.length && band.every((b, i) => Math.abs(b - rows[i]) <= 2));
  await assert.rejects(file.stitchPhotoBand(pattern, 64, 32, 3, 30, 7), /^Error: invalid argument/);
  await assert.rejects(file.stitchPhotoBand(pattern, 64, 32, 3, 0, 4_000_000_000), /^Error: invalid argument/);
  for (const wrong of [6.5, NaN, -1, 2 ** 32]) {
    await assert.rejects(file.stitchPhotoBand(pattern, 64, 32, 3, 0, wrong), /^Error: invalid argument: .* row/);
    await assert.rejects(file.stitchPhotoBand(pattern, 64, 32, 3, wrong, 1), /^Error: invalid argument: .* row/);
  }
  // A photo or a frame of the wrong type throws at the call.
  for (const wrong of ['abc', new ArrayBuffer(64 * 32 * 3), undefined]) {
    assert.throws(() => file.stitchPhoto(wrong, 64, 32, 3), /^Error: invalid argument: .*Buffer/);
    assert.throws(() => file.stitchPhotoBand(wrong, 64, 32, 3, 0, 1), /^Error: invalid argument: .*Buffer/);
    assert.throws(() => new Denoiser(WIDTH, HEIGHT).push(wrong), /^Error: invalid argument: .*Buffer/);
  }
  // A wrong buffer size is also a caller error, not an unsupported file.
  await assert.rejects(file.stitchPhoto(Buffer.alloc(10), 64, 32, 3), /^Error: invalid argument/);
});

test('the GPU off stitches and denoises on the processor', async () => {
  const file = await Insta360File.open(syntheticX5(), 'off');
  const pattern = Buffer.from(Array.from({ length: 64 * 32 * 3 }, (_, i) => (i * 7) % 251));
  const whole = await file.stitchPhoto(pattern, 64, 32, 3);
  assert.equal(file.photoGpu, null);
  assert.equal(file.photoGpuReason, 'the GPU is off (gpu option)');
  // The processor gives the bytes of the bands exactly.
  assert.deepEqual(await file.stitchPhotoBand(pattern, 64, 32, 3, 10, 7), whole.subarray(10 * 64 * 3, 17 * 64 * 3));
  await assert.rejects(Insta360File.open(syntheticX5(), 'on'), /invalid argument/);
  const denoiser = new Denoiser(WIDTH, HEIGHT, 1, null, 'off');
  assert.equal(denoiser.gpu, null);
  assert.equal(denoiser.gpuReason, 'the GPU is off (gpu option)');
  assert.equal((await Denoiser.create(WIDTH, HEIGHT, 1, null, 'off')).gpu, null);
  assert.throws(() => new Denoiser(WIDTH, HEIGHT, 1, null, 'on'), /invalid argument/);
});

// A minimal MP4 file as ffmpeg writes it without faststart: ftyp, mdat, then moov with one video track.
const box = (kind, ...parts) => {
  const body = Buffer.concat(parts);
  const header = Buffer.alloc(8);
  header.writeUInt32BE(8 + body.length, 0);
  header.write(kind, 4, 'latin1');
  return Buffer.concat([header, body]);
};
const fullBox = (kind, ...parts) => box(kind, Buffer.alloc(4), ...parts);
const minimalMp4 = () => {
  const ftyp = box('ftyp', Buffer.from('isom\0\0\x02\0isomiso2', 'latin1'));
  const mdat = box('mdat', Buffer.from('VIDEO-ONE'));
  const offsets = Buffer.alloc(8);
  offsets.writeUInt32BE(1, 0);
  offsets.writeUInt32BE(ftyp.length + 8, 4);
  const entry = box('avc1', Buffer.alloc(78), box('avcC', Buffer.from([1, 2, 3])));
  const count = Buffer.alloc(4);
  count.writeUInt32BE(1, 0);
  const stbl = box('stbl', fullBox('stsd', count, entry), fullBox('stco', offsets));
  const hdlr = fullBox('hdlr', Buffer.alloc(4), Buffer.from('vide'), Buffer.alloc(13));
  const trak = box('trak', fullBox('tkhd', Buffer.alloc(8)), box('mdia', hdlr, box('minf', stbl)));
  return Buffer.concat([ftyp, mdat, box('moov', fullBox('mvhd', Buffer.alloc(8)), trak)]);
};

test('adds 360 video metadata to an MP4 file', async () => {
  const folder = mkdtempSync(join(tmpdir(), 'insta360-'));
  const [input, output] = [join(folder, 'in.mp4'), join(folder, 'out.mp4')];
  writeFileSync(input, minimalMp4());
  await addSphericalMetadata(input, output);
  const out = readFileSync(output);
  assert.equal(out.toString('latin1', 4, 8), 'ftyp');
  assert.equal(out.toString('latin1', out.readUInt32BE(0) + 4, out.readUInt32BE(0) + 8), 'moov');
  assert.ok(out.includes('sv3d') && out.includes('st3d') && out.includes('GSpherical:Spherical>true'));
  await assert.rejects(addSphericalMetadata(input, input), /^Error: invalid argument/);
  // A bad input does not change the earlier output.
  writeFileSync(input, 'not an mp4 file');
  await assert.rejects(addSphericalMetadata(input, output), /^Error: unsupported/);
  assert.deepEqual(readFileSync(output), out);
});

test('reads the preview of a real file', { skip: !fixtures && 'set INSTA360_FIXTURES' }, async () => {
  const file = await Insta360File.open(`${fixtures}/IMG_20261023_053237_00_253.insp`);
  assert.equal(file.stitchable, true);
  assert.equal(file.offsetState, 0);
  const { width, height, rgb } = await file.preview();
  assert.equal(rgb.length, width * height * 3);
});

// Node.js unloads a native module after the last Worker that loaded it ends. The threads of the stitch then run code that
// is not there, and the process crashes at a random time. Windows cannot delete a library that is loaded: that is the check.
test('the module stays loaded after its last worker ends', { skip: process.platform !== 'win32' && 'Windows only' }, () => {
  const folder = mkdtempSync(join(tmpdir(), 'insta360-worker-'));
  const copy = join(folder, 'copy.node');
  copyFileSync(Object.keys(require.cache).find((path) => path.endsWith('.node')), copy);
  const script = `
    const { Worker } = require('node:worker_threads');
    const worker = new Worker('require(require("node:worker_threads").workerData)', { eval: true, workerData: process.argv[1] });
    worker.on('exit', (code) => {
      let state = 'unloaded';
      try { require('node:fs').unlinkSync(process.argv[1]); } catch (error) { state = error.code; }
      console.log(code, state);
    });`;
  const { stdout, stderr } = spawnSync(process.execPath, ['-e', script, copy], { encoding: 'utf8' });
  assert.equal(stdout.trim(), '0 EPERM', stderr);
  // Windows can keep the file for a moment after the process ends.
  rmSync(folder, { recursive: true, maxRetries: 5 });
});

// napi-rs does not free its `Buffer` arguments after the first environment that loaded the module ends.
test('a worker does not keep the frames after the first worker ends', () => {
  const module = Object.keys(require.cache).find((path) => path.endsWith('.node'));
  const script = `
    const { Worker, isMainThread, parentPort, workerData } = require('node:worker_threads');
    if (isMainThread) {
      const run = (work) => new Promise((done) => new Worker(process.argv[1], {
        eval: true, workerData: { script: process.argv[1], module: process.argv[2], work },
      }).on('message', console.log).on('exit', done));
      run(false).then(() => run(true));
    } else (async () => {
      const { Denoiser } = require(workerData.module);
      if (!workerData.work) return;
      require('node:v8').setFlagsFromString('--expose-gc');
      const gc = require('node:vm').runInNewContext('gc');
      const denoiser = new Denoiser(256, 128, 1, undefined, 'off');
      // Node.js has buffers of its own: more than 3 frames in some versions.
      const used = async () => {
        for (let i = 0; i < 3; i++) { gc(); await new Promise((done) => setTimeout(done, 20)); }
        return process.memoryUsage().arrayBuffers;
      };
      const before = await used();
      for (let i = 0; i < 20; i++) await denoiser.push(Buffer.alloc(denoiser.frameBytes));
      const again = Buffer.alloc(denoiser.frameBytes);
      const first = denoiser.push(again);
      try { denoiser.push(Buffer.alloc(denoiser.frameBytes)); } catch {}
      await first;
      denoiser.close();
      parentPort.postMessage(Math.round((await used() - before) / denoiser.frameBytes));
    })();`;
  const { stdout, stderr } = spawnSync(process.execPath, ['-e', script, script, module], { encoding: 'utf8' });
  // `again` can still be there.
  assert.ok(Number(stdout.trim() || NaN) <= 2, `${stdout.trim()} frames are left ${stderr}`);
});

// With many JS objects, the garbage collection that the size of the recording starts is a stop of the event loop too.
for (const objects of [0, 1_200_000]) {
  test(`a worker with ${objects} objects that ends at the end of Recording.open does not keep the recording`, (t) => {
    const module = Object.keys(require.cache).find((path) => path.endsWith('.node'));
    const script = `
      const { Worker, isMainThread, workerData } = require('node:worker_threads');
      if (isMainThread) (async () => {
        const [, script, module, path, objects] = process.argv;
        require(module);
        const run = () => new Promise((done) => {
          const turns = new Int32Array(new SharedArrayBuffer(4));
          const worker = new Worker(script, {
            eval: true, workerData: { module, path, objects, turns }, resourceLimits: { maxOldGenerationSizeMb: 200 },
          });
          let [ended, last, since] = [false, 0, 0];
          worker.on('exit', () => { ended = true; done(); });
          // A stop of the event loop is the end of the call, which makes the object: the worker ends in that time.
          const watch = () => {
            const turn = Atomics.load(turns, 0);
            if (turn !== last) [last, since] = [turn, performance.now()];
            else if (turn > 0 && performance.now() - since > 10) return worker.terminate();
            if (!ended) setImmediate(watch);
          };
          watch();
        });
        await run();
        const before = process.memoryUsage().rss;
        for (let i = 0; i < 6; i++) await run();
        console.log(Math.round((process.memoryUsage().rss - before) / 2 ** 20));
      })(); else {
        const { module, path, objects, turns } = workerData;
        const { Recording } = require(module);
        globalThis.objects = Array.from({ length: objects }, (_, i) => ({ i, list: [i] }));
        const turn = () => { Atomics.add(turns, 0, 1); setImmediate(turn); };
        turn();
        Recording.open([{ path, frameCount: 1_000_000 }], 30).then(() => process.exit());
      }`;
    const args = ['-e', script, script, module, longVideo(t, 1_000_000), String(objects)];
    const { stdout, stderr } = spawnSync(process.execPath, args, {
      encoding: 'utf8',
      // As in the test of the output below. macOS on arm64 keeps the large blocks that a program released, also without a
      // Worker: 76 MB for each recording.
      env: { ...process.env, MALLOC_ARENA_MAX: '1', MallocLargeCache: '0' },
    });
    const megabytes = Number(stdout.trim() || NaN);
    // One recording has about 115 MB.
    assert.ok(megabytes < 200, `${megabytes} MB are left after 6 workers ${stderr}`);
  });
}

test('a worker that ends during a call does not keep the output', () => {
  const module = Object.keys(require.cache).find((path) => path.endsWith('.node'));
  const script = `
    const { Worker, isMainThread, parentPort, workerData } = require('node:worker_threads');
    const [width, height] = [4096, 2048];
    if (isMainThread) (async () => {
      const [, script, module, photo] = process.argv;
      require(module);
      const run = () => new Promise((done) => {
        const worker = new Worker(script, { eval: true, workerData: { module, photo } });
        worker.on('message', () => worker.terminate()).on('exit', done);
      });
      await run();
      const before = process.memoryUsage().rss;
      for (let i = 0; i < 6; i++) await run();
      console.log((process.memoryUsage().rss - before) / (width * height * 3));
    })(); else (async () => {
      const file = await require(workerData.module).Insta360File.open(workerData.photo, 'off');
      const stitched = file.stitchPhoto(Buffer.alloc(width * height * 3), width, height, 3);
      parentPort.postMessage('started');
      await stitched;
    })();`;
  const photo = syntheticX5();
  const { stdout, stderr } = spawnSync(process.execPath, ['-e', script, script, module, photo], {
    encoding: 'utf8',
    // Without this, glibc keeps released memory for each thread, and the test cannot see the difference.
    env: { ...process.env, MALLOC_ARENA_MAX: '1' },
  });
  const outputs = Number(stdout.trim() || NaN);
  assert.ok(outputs < 3, `${outputs} of 6 outputs are left ${stderr}`);
});

// A GPU denoiser takes its memory at the start. On the processor, the memory comes with the first frame, thus this
// check sees nothing there.
const gpuDenoiser = (() => {
  const denoiser = new Denoiser(WIDTH, HEIGHT);
  const gpu = denoiser.gpu !== null;
  denoiser.close();
  return gpu;
})();

for (const call of ['Denoiser.create(3840, 1920)', 'new Denoiser(3840, 1920)']) {
  test(`a worker that ends during ${call} does not keep the denoiser`, { skip: !gpuDenoiser && 'needs a GPU' }, () => {
    const module = Object.keys(require.cache).find((path) => path.endsWith('.node'));
    const script = `
      const { Worker, isMainThread, parentPort, workerData } = require('node:worker_threads');
      if (isMainThread) (async () => {
        const [, script, module, call] = process.argv;
        require(module);
        const run = () => new Promise((done) => {
          const worker = new Worker(script, { eval: true, workerData: { module, call } });
          worker.on('message', () => setTimeout(() => worker.terminate(), 50)).on('exit', done);
        });
        await run();
        const before = process.memoryUsage().rss;
        for (let i = 0; i < 6; i++) await run();
        console.log(Math.round((process.memoryUsage().rss - before) / 2 ** 20));
      })(); else {
        const { Denoiser } = require(workerData.module);
        parentPort.postMessage('started');
        eval(workerData.call);
        setInterval(() => {}, 1000);
      }`;
    const { stdout, stderr } = spawnSync(process.execPath, ['-e', script, script, module, call], { encoding: 'utf8' });
    const megabytes = Number(stdout.trim() || NaN);
    // One denoiser of this size keeps about 230 MB, of which the process has used about 37 MB.
    assert.ok(megabytes < 100, `${megabytes} MB are left after 6 workers ${stderr}`);
  });
}

test('groups the files of a camera folder, and a group opens as a recording', async () => {
  const names = ['VID_20260101_100000_00_002.insv', 'VID_20260101_100000_10_001.insv', 'IMG_20260101_120000_00_003.insp',
    'LRV_20260101_100000_01_002.lrv', 'VID_20260101_100000_00_001.insv', 'notes.txt'];
  assert.deepEqual(groupFiles(names), [
    [{ path: names[2] }],
    [{ path: names[4], secondLens: names[1] }, { path: names[0], smallCopy: names[3] }],
  ]);
  assert.deepEqual(groupFiles([]), []);
  assert.throws(() => groupFiles([1]));
  const [group] = groupFiles([syntheticVideo(0)]);
  assert.equal((await Recording.open(group)).frameCount, 6);
});

// A JPEG file with these segments: a marker and the data of each one.
const jpeg = (...segments) => {
  const parts = segments.map(([marker, data]) => {
    const header = Buffer.from([0xff, marker, 0, 0]);
    header.writeUInt16BE(data.length + 2, 2);
    return Buffer.concat([header, data]);
  });
  return Buffer.concat([Buffer.from([0xff, 0xd8]), ...parts, Buffer.from([0xff, 0xda, 0, 2, 0x12, 0xff, 0xd9])]);
};

test('adds the metadata of the camera and the 360 packet to a stitched JPEG file', async () => {
  const exif = [0xe1, Buffer.from('Exif\0\0MM\0*', 'latin1')];
  const size = (width, height) => [0xc0, Buffer.from([8, 0, height, 0, width, 1, 1, 0x11, 0])];
  const source = join(mkdtempSync(join(tmpdir(), 'insta360-')), 'IMG_1.insp');
  writeFileSync(source, jpeg(exif, size(16, 8)));
  const photo = jpeg(size(64, 32));
  const adding = addPhotoMetadata(photo, source);
  assert.ok(adding instanceof Promise);
  const done = await adding;
  assert.ok(Buffer.isBuffer(done) && done.includes(exif[1]) && done.includes('GPano:FullPanoWidthPixels="64"'));
  assert.deepEqual(done.subarray(-photo.length + 2), photo.subarray(2));
  assert.deepEqual(await addPhotoMetadata(Uint8Array.from(done), source), done);
  await assert.rejects(addPhotoMetadata(jpeg(size(32, 32)), source), /^Error: invalid argument: .*panorama/);
  await assert.rejects(addPhotoMetadata(Buffer.alloc(0), source), /^Error: invalid argument: .*JPEG/);
  await assert.rejects(addPhotoMetadata(photo, '/not/there.insp'), /^Error: i\/o error: .*there\.insp/);
  assert.throws(() => addPhotoMetadata('abc', source), /^Error: invalid argument: .*Buffer/);
});

test('gives the directions of a view for the live view', async () => {
  const mesh = viewDirections(0, 0, 90, 2, 3, 5);
  assert.ok(mesh instanceof Float32Array);
  assert.equal(mesh.length, 3 * 3 * 5);
  const near = (got, want) => want.forEach((value, i) => assert.ok(Math.abs(got[i] - value) < 1e-6, `${got} is not ${want}`));
  near(mesh, [-1, 0.5, 1]);
  near(mesh.subarray(7 * 3), [0, 0, 1]);
  near(viewDirections(90, 0, 90, 1, 3, 3).subarray(4 * 3), [1, 0, 0]);
  assert.equal((await openVideo()).liveView(64).points(0, mesh).length, 5 * 3 * 5);
  for (const [i, wrong] of [[0, NaN], [1, Infinity], [2, 180], [2, -1], [3, 0], [4, 1], [4, 2.5], [4, -3], [5, NaN], [5, 2 ** 32 + 3]]) {
    const values = [0, 0, 90, 1, 3, 3];
    values[i] = wrong;
    assert.throws(() => viewDirections(...values), /^Error: invalid argument/, `${values}`);
  }
});

test('gives the camera and the recording mode', async () => {
  const mode = (value, name) => syntheticX5(Buffer.concat([field(2, Buffer.from('Insta360 X5')), field(26, field(1, value))]), name);
  const video = await Insta360File.open(mode(9, 'VID_1.insv'));
  assert.deepEqual([video.camera, video.recordingMode], ['Insta360 X5', 'VIDEO_TIMESHIFT']);
  assert.equal((await Insta360File.open(mode(9999, 'VID_2.insv'))).recordingMode, null);
  const plain = await Insta360File.open(syntheticX5());
  assert.deepEqual([plain.camera, plain.recordingMode], [null, null]);
});

test('gives the start time and the HDR mode', async () => {
  const start = 1_787_280_787_000;
  const open = (extra, name) => Insta360File.open(syntheticX5(extra, name));
  const video = await open(Buffer.concat([field(36, start), field(97, 2)]), 'VID_1.insv');
  assert.deepEqual([video.startTimeMs, video.isHdr], [start, true]);
  const photo = await Insta360File.open(syntheticX5());
  assert.deepEqual([photo.startTimeMs, photo.isHdr], [null, false]);
});

const OFFSET_V6 = '2_2.000000_4263.350_4264.290_2702.450_2676.740_0.664_0.009_89.927_0.000000_0.000000_0.000000_0.25607905_1.25865686_0.20002288_-4.78776312_0.00000000_-0.00101437_0.00006524_0.00924580_-0.00165139_-0.00489589_0.00112694_-0.00998045_0.00543739_10752_5376_113_2.000000_4266.190_4266.150_8069.100_2673.990_-1.126_0.323_90.198_0.000380_0.000027_-0.031672_0.25595978_1.21600473_0.49966684_-5.51673508_0.00000000_-0.00276896_-0.00022798_0.00035699_-0.00054427_0.00097417_0.00044130_0.01042031_0.00056042_10752_5376_113_394240';
test('a dive case uses the lens model of the option', async () => {
  const metadata = [field(2, Buffer.from('Insta360 X4')), field(68, 3), field(111, Buffer.from(OFFSET_V6.replaceAll('_113_', '_71_')))];
  const offset = OFFSET.replace('_1137', '_1095');
  const x4 = (name, ...more) => syntheticX5(Buffer.concat([...metadata, ...more]), name, undefined, undefined, undefined, undefined, offset);
  const photo = x4('IMG_1.insp');
  const raw = Buffer.from(Uint8Array.from({ length: 64 * 32 * 3 }, (_, i) => (i * 7) % 251));
  const places = [undefined, 'underwater', 'above-water'];
  const stitch = async (place) => (await Insta360File.open(photo, undefined, place)).stitchPhoto(raw, 64, 32, 3);
  const [byDefault, under, above] = await Promise.all(places.map(stitch));
  assert.deepEqual(byDefault, under);
  assert.notDeepEqual(byDefault, above);
  const part = { path: x4('VID_1.insv', field(24, 1_000_000)), frameCount: 3 };
  const notes = await Promise.all(places.map(async (diveCase) => (await Recording.open([part], 10, { diveCase })).notes));
  assert.deepEqual(notes.map((list) => list.filter((note) => note.includes('dive case')).length), [1, 0, 0]);
  await assert.rejects(Insta360File.open(photo, 'auto', 'air'), /invalid argument: the dive case/);
  await assert.rejects(Recording.open([part], 10, { diveCase: 'air' }), /invalid argument: the dive case/);
});

test('gives the name of the accessory', async () => {
  const open = (state) => Insta360File.open(syntheticX5(field(68, state), `IMG_${state}.insp`));
  const files = await Promise.all([0, 5, 2, 99].map(open));
  assert.deepEqual(files.map((file) => file.accessory), [null, 'Protect_S', 'DivingWater', null]);
  assert.deepEqual(files.map((file) => file.offsetState), [0, 5, 2, 99]);
});

test('gives the highlight marks and the GPS track of a recording', async () => {
  const path = syntheticMarks();
  const file = await Insta360File.open(path);
  const recording = await Recording.open([{ path, frameCount: 40 }], 10);
  assert.deepEqual(recording.highlightsMs, [500, 3033.333]);
  assert.equal(recording.gpsTrack().length, 3);
  for (const smooth of [undefined, true, false]) {
    assert.deepEqual(recording.gpsTrack(smooth), file.gpsTrack(smooth));
    assert.equal(recording.gpx(smooth), file.gpx(smooth));
  }
  const plain = await openVideo();
  assert.deepEqual([plain.highlightsMs, plain.gpsTrack(), plain.gpx()], [[], [], null]);
});

// File `n` of a recording at 10 frames/s with 6 frames in each file: the header of a video, and the trailer. There are no
// pictures in it.
const syntheticVideo = (n, { width = 64, height = 64, tracks = 2, image } = {}) => {
  const numbers = (...values) => {
    const out = Buffer.alloc(4 * values.length);
    values.forEach((value, i) => out.writeUInt32BE(value, 4 * i));
    return out;
  };
  const visual = Buffer.alloc(78);
  visual.writeUInt16BE(width, 24);
  visual.writeUInt16BE(height, 26);
  const stbl = box('stbl', fullBox('stsd', numbers(1), box('hvc1', visual)), fullBox('stts', numbers(1, 6, 100)));
  const hdlr = fullBox('hdlr', numbers(0), Buffer.from('vide'), Buffer.alloc(13));
  const trak = box('trak', box('mdia', fullBox('mdhd', numbers(0, 0, 1000, 600)), hdlr, box('minf', stbl)));
  const header = Buffer.concat([box('moov', ...Array(tracks).fill(trak)), box('free', Buffer.alloc(1000))]);
  const start = 1_000_000 + 600_000 * n;
  return syntheticX5(field(24, start), `VID_${n}.insv`, undefined, start, 2, image ?? header);
};

test('reads the lens streams from the header of a video', async () => {
  const usual = {
    size: 64, height: 64, sideBySide: false, rate: [10, 1], fps: 10, frameCount: 6, fullRange: true, tenBits: false, startS: 0, smallCopy: false,
  };
  const path = syntheticVideo(0);
  const reading = lensStreams(path);
  assert.ok(reading instanceof Promise);
  assert.deepEqual(await reading, usual);
  const copy = syntheticVideo(0, { width: 1664, height: 832, tracks: 1 });
  assert.deepEqual(await lensStreams(copy), { ...usual, size: 832, height: 832, sideBySide: true, smallCopy: true });
  const lens = syntheticVideo(0, { tracks: 1 });
  assert.deepEqual(await lensStreams(lens, lens), usual);
  await assert.rejects(lensStreams(lens), /^Error: unsupported: .*one lens/);
  await assert.rejects(lensStreams(syntheticX5()), /^Error: unsupported/);
  await assert.rejects(lensStreams('/not/there.insv'), /^Error: i\/o error: .*there\.insv/);
  await assert.rejects(lensStreams(lens, '/not/there.insv'), /^Error: i\/o error: .*there\.insv/);
});

test('takes the frame count and the frame rate from the file, or from the caller', async () => {
  const path = syntheticVideo(0);
  const streams = await lensStreams(path);
  for (const [frameCount, fps, options] of [[undefined, undefined], [undefined, null, {}], [6, undefined], [undefined, 10], [6, 10]]) {
    const recording = await Recording.open([frameCount ? { path, frameCount } : { path }], fps, options);
    assert.deepEqual([recording.fps, recording.frameCount, recording.streams], [10, 6, streams]);
  }
  // The values of the caller go before those of the file: 3 pictures at 0, 0.1 and 0.2 s.
  const other = await Recording.open([{ path, frameCount: 3 }], 20);
  assert.deepEqual([other.fps, other.frameCount], [20, 5]);
  assert.equal((await openVideo()).streams, null);
  const noHeader = videoFixture('synthetic_video.insv');
  await assert.rejects(Recording.open([{ path: noHeader }], 10), /^Error: unsupported: .*synthetic_video/);
  await assert.rejects(Recording.open([{ path: noHeader, frameCount: 3 }]), /^Error: unsupported: .*frame rate/);
  for (const wrong of [NaN, -1, 2.5, 2 ** 32, 0]) {
    await assert.rejects(Recording.open([{ path, frameCount: wrong }]), /^Error: invalid argument/, `frameCount ${wrong}`);
  }
  for (const wrong of [NaN, -10, 0, Infinity]) await assert.rejects(Recording.open([{ path }], wrong), /^Error: invalid argument/, `fps ${wrong}`);
});

test('gives the arguments of ffmpeg for the frames of the range', async () => {
  const paths = [syntheticVideo(0), syntheticVideo(1)];
  const recording = await Recording.open(paths.map((path) => ({ path })), undefined, { start: 0.2 });
  assert.deepEqual([recording.first, recording.count], [2, 10]);
  const runs = (...values) => recording.decoderArgs(...values).map(({ args, frameCount }) => {
    assert.equal(args[args.indexOf('-frames:v') + 1], String(frameCount));
    return [args[args.indexOf('-i') + 1], frameCount];
  });
  const [one, two] = paths.map((path) => `file:${path}`);
  assert.deepEqual(runs(), [[one, 4], [two, 6]]);
  assert.deepEqual(runs(3), [[one, 1], [two, 6]]);
  assert.deepEqual(runs(3, 2), [[one, 1], [two, 1]]);
  assert.deepEqual(runs(null, 2), [[one, 2]]);
  assert.deepEqual(runs(4, 1), [[two, 1]]);
  const [{ args }] = recording.decoderArgs(0, 1, { scaledLensSize: 32, tenBits: true, hwaccel: 'auto', threads: 2, args: ['-flags', 'low_delay'] });
  for (const part of ['-hwaccel auto', '-threads 2', '-flags low_delay', 'scale=32:64', '-pix_fmt yuv420p10le']) {
    assert.ok(args.join(' ').includes(part), `no ${part} in ${args}`);
  }
  for (const wrong of [[10], [0, 0], [0, 11], [-1], [NaN], [0.5], [0, -1], [0, 1.5], [0, NaN], [2 ** 32, 1], [0, 2 ** 32 + 1]]) {
    assert.throws(() => recording.decoderArgs(...wrong), /^Error: invalid argument/, `${wrong}`);
  }
  for (const wrong of [0, 33, 128, -32, NaN, 32.5, 2 ** 32 + 32]) {
    assert.throws(() => recording.decoderArgs(0, 1, { scaledLensSize: wrong }), /^Error: invalid argument/, `scaledLensSize ${wrong}`);
  }
  for (const wrong of [-1, NaN, 1.5, 65536]) {
    assert.throws(() => recording.decoderArgs(0, 1, { threads: wrong }), /^Error: invalid argument/, `threads ${wrong}`);
  }

  const listing = recording.soundList();
  assert.ok(listing instanceof Promise);
  assert.ok((await listing).startsWith(`ffconcat version 1.0\nfile '${one}'\n`));
  const soundList = 'sound.txt';
  const encoder = recording.encoderArgs('out.mp4', 128, { soundList, first: 1, count: 5, tenBits: true, video: ['-c:v', 'libsvtav1'] });
  for (const part of ['-s 128x64', '-framerate 10/1', '-i file:sound.txt', '-ss 0.300000 -t 0.500000', '-pix_fmt yuv420p10le', '-c:v libsvtav1 file:out.mp4']) {
    assert.ok(encoder.join(' ').includes(part), `no ${part} in ${encoder}`);
  }
  assert.ok(recording.encoderArgs('out.mp4', 128, { soundList }).join(' ').includes('-c:v libx264'));
  assert.throws(() => recording.encoderArgs('out.mp4', 128), /^Error: invalid argument: .*sound list/);
  assert.throws(() => recording.encoderArgs(paths[1], 128, { soundList }), /^Error: invalid argument: .*different file/);
  for (const wrong of [0, -128, 126, 128.5, NaN, 16388, 2 ** 32 + 128]) {
    assert.throws(() => recording.encoderArgs('out.mp4', wrong, { soundList }), /^Error: invalid argument/, `width ${wrong}`);
  }
  for (const wrong of [{ first: 10 }, { first: -1 }, { count: 0 }, { count: NaN }]) {
    assert.throws(() => recording.encoderArgs('out.mp4', 128, { soundList, ...wrong }), /^Error: invalid argument/, JSON.stringify(wrong));
  }
  const noHeader = await openVideo();
  assert.throws(() => noHeader.decoderArgs(), /^Error: unsupported/);
  assert.throws(() => noHeader.encoderArgs('out.mp4', 128), /^Error: unsupported/);
  await assert.rejects(noHeader.soundList(), /^Error: unsupported/);
});

const noFfmpeg = spawnSync('ffmpeg', ['-version']).status !== 0 && 'needs ffmpeg';

test('ffmpeg takes the arguments and gives the frames and the video of a recording', { skip: noFfmpeg }, async (t) => {
  const folder = mkdtempSync(join(tmpdir(), 'insta360-ffmpeg-'));
  t.after(() => rmSync(folder, { recursive: true, maxRetries: 5 }));
  const run = (args, input) => {
    const { status, stdout, stderr } = spawnSync('ffmpeg', args, { input, maxBuffer: 2 ** 28 });
    assert.ok(status === 0 && stderr.length === 0, `${stderr}`);
    return stdout;
  };
  // The camera splits a recording in the same way: the picture and the sound continue in the next file.
  const lens = 'testsrc2=size=64x64:rate=10:duration=1.2';
  run(['-v', 'error', '-f', 'lavfi', '-i', `${lens},negate`, '-f', 'lavfi', '-i', lens, '-f', 'lavfi', '-i', 'sine=duration=1.2',
    '-map', '0:v', '-map', '1:v', '-map', '2:a', '-c:v', 'libx264', '-qp', '0', '-g', '3', '-pix_fmt', 'yuv420p', '-c:a', 'aac', join(folder, 'all.mp4')]);
  run(['-v', 'error', '-i', join(folder, 'all.mp4'), '-map', '0', '-c', 'copy', '-f', 'segment', '-segment_times', '0.6',
    '-reset_timestamps', '1', join(folder, 'part%d.mp4')]);
  const paths = [0, 1].map((n) => syntheticVideo(n, { image: readFileSync(join(folder, `part${n}.mp4`)) }));
  const recording = await Recording.open(paths.map((path) => ({ path })));
  assert.deepEqual([recording.fps, recording.partFrames], [10, [6, 6]]);
  const frame = 3 * 64 * 64;
  const decode = (...range) => Buffer.concat(recording.decoderArgs(...range).map(({ args, frameCount }) => {
    const frames = run(args);
    assert.equal(frames.length, frameCount * frame);
    return frames;
  }));
  const all = decode();
  assert.equal(all.length, 12 * frame);
  assert.ok(decode(4, 5).equals(all.subarray(4 * frame, 9 * frame)));

  const [soundList, output] = [join(folder, 'sound.txt'), join(folder, 'out.mp4')];
  writeFileSync(soundList, await recording.soundList());
  // The two lens pictures have as many bytes as a frame of this output.
  run(recording.encoderArgs(output, 128, { soundList }), all);
  const entries = ['-v', 'error', '-show_entries', 'stream=codec_type,width,nb_frames', '-of', 'csv=p=0', output];
  const probe = spawnSync('ffprobe', entries, { encoding: 'utf8' }).stdout;
  assert.match(probe, /^video,128,12\s+audio,\d+\s*$/);
});

// A photo of 64 x 32 pixels.
const photoPattern = Buffer.from(Array.from({ length: 64 * 32 * 3 }, (_, i) => (i * 7) % 251));

test('gives a photo to the handler in bands, one after the other', async () => {
  const file = await Insta360File.open(syntheticX5(), 'off');
  const whole = await file.stitchPhoto(photoPattern, 64, 32, 3);
  const listeners = process.listenerCount('exit');
  for (const rows of [10, 32, 500]) {
    const [firstRows, bands] = [[], []];
    let running = false;
    const stitching = file.stitchPhotoBands(photoPattern, 64, 32, 3, rows, (firstRow, band) => {
      assert.ok(!running && Buffer.isBuffer(band));
      running = true;
      firstRows.push(firstRow);
      bands.push(band);
      running = false;
    });
    assert.ok(stitching instanceof Promise);
    assert.equal(bands.length, 0);
    assert.equal(await stitching, undefined);
    assert.deepEqual(firstRows, rows === 10 ? [0, 10, 20, 30] : [0]);
    assert.deepEqual(Buffer.concat(bands), whole);
  }
  assert.equal(file.photoGpuReason, 'the GPU is off (gpu option)');
  // One listener is sufficient for all photos.
  await Promise.all(Array.from({ length: 12 }, () => file.stitchPhotoBands(photoPattern, 64, 32, 3, 32, () => {})));
  assert.ok(process.listenerCount('exit') <= listeners + 1);
});

test('an error in the handler stops the photo and goes to the caller', async () => {
  const file = await Insta360File.open(syntheticX5(), 'off');
  const bands = (handler, ...values) => {
    const [raw = photoPattern, width = 64, height = 32, channels = 3, rows = 8] = values;
    return file.stitchPhotoBands(raw, width, height, channels, rows, handler);
  };
  const error = new RangeError('the disk is full');
  let calls = 0;
  await assert.rejects(bands(() => { if (++calls === 2) throw error; }), (got) => got === error);
  assert.equal(calls, 2);
  // A DOMException, for example of `signal.throwIfAborted()`, is not a native error of V8.
  for (const wrong of ['stop', undefined, Symbol('stop'), Object.create(null), AbortSignal.abort().reason]) {
    await assert.rejects(bands(() => { throw wrong; }), (got) => got === wrong);
  }
  // The stitch does not wait for a promise, thus an error in it would be lost.
  calls = 0;
  await assert.rejects(bands(async () => { calls++; }), /^Error: invalid argument: .*promise/);
  assert.equal(calls, 1);
  await assert.rejects(bands(async () => { throw error; }), /^Error: invalid argument: .*promise/);
  const none = () => assert.fail('the handler has a band');
  for (const values of [
    [Buffer.alloc(10)],
    [undefined, -64], [undefined, 64.5], [undefined, NaN], [undefined, 2 ** 32 + 64],
    [undefined, 64, 2 ** 32 + 32], [undefined, 64, 32, 3.5],
    ...[0, -1, 1.5, NaN, 2 ** 32 + 8].map((rows) => [undefined, 64, 32, 3, rows]),
  ]) {
    await assert.rejects(bands(none, ...values), /^Error: invalid argument/, `${values.slice(1)}`);
  }
  await assert.rejects(bands(none, Buffer.alloc(27), 3, 3), /^Error: unsupported/);
  for (const wrong of [undefined, 'abc', {}]) assert.throws(() => bands(wrong), /^Error: invalid argument: .*function/);
  assert.throws(() => bands(none, 'abc'), /^Error: invalid argument: .*Buffer/);
  // The file is usable after the errors, also for photos at the same time.
  const count = async () => { let n = 0; await bands(() => { n++; }); return n; };
  assert.deepEqual(await Promise.all(Array.from({ length: 6 }, count)), [4, 4, 4, 4, 4, 4]);
});

// The end of the process waits for the libuv threads, and one of them waits for the handler.
test('the process ends while a photo waits for the handler', () => {
  const module = Object.keys(require.cache).find((path) => path.endsWith('.node'));
  const script = `
    const [, module, photo, place] = process.argv;
    // The listeners after it do not run.
    if (place === 'listener') process.on('exit', () => { throw new Error('stop'); });
    require(module).Insta360File.open(photo, 'off').then((file) => {
      const end = () => { if (place === 'error') throw new Error('stop'); process.exit(3); };
      file.stitchPhotoBands(Buffer.alloc(64 * 32 * 3), 64, 32, 3, 1, place === 'handler' ? end : () => {});
      if (place !== 'handler') setImmediate(() => {
        // The first band is ready in this time.
        for (const start = Date.now(); Date.now() - start < 300; );
        end();
      });
    });`;
  const photo = syntheticX5();
  for (const [place, code] of [['handler', 3], ['later', 3], ['error', 1], ['listener', 3]]) {
    const { status, signal } = spawnSync(process.execPath, ['-e', script, module, photo, place], { timeout: 20_000 });
    assert.deepEqual([status, signal], [code, null], place);
  }
});

test('a worker that ends while a photo waits for the handler does not stop the process', () => {
  const module = Object.keys(require.cache).find((path) => path.endsWith('.node'));
  const script = `
    const { Worker, isMainThread, parentPort, workerData } = require('node:worker_threads');
    if (isMainThread) (async () => {
      const [, script, module, photo] = process.argv;
      const run = (place) => new Promise((done) => {
        const worker = new Worker(script, { eval: true, workerData: { module, photo, place } });
        worker.on('message', () => worker.terminate()).on('exit', done);
      });
      for (let i = 0; i < 4; i++) for (const place of ['busy', 'handler', 'exit', 'idle']) await run(place);
      console.log('done');
    })(); else (async () => {
      const { module, photo, place } = workerData;
      const file = await require(module).Insta360File.open(photo, 'off');
      const busy = () => { parentPort.postMessage('started'); for (;;); };
      const handler = { busy() {}, handler: busy, exit: () => process.exit(), idle() {} }[place];
      file.stitchPhotoBands(Buffer.alloc(1024 * 512 * 3), 1024, 512, 3, 1, handler);
      if (place === 'busy') setImmediate(busy);
      if (place === 'idle') parentPort.postMessage('started');
    })();`;
  const { stdout, stderr, status } = spawnSync(process.execPath, ['-e', script, script, module, syntheticX5()], { encoding: 'utf8', timeout: 60_000 });
  assert.deepEqual([stdout.trim(), status], ['done', 0], stderr);
});

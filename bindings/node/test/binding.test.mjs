import assert from 'node:assert/strict';
import { createHook } from 'node:async_hooks';
import { createRequire } from 'node:module';
import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

const require = createRequire(import.meta.url);
const { Insta360File, Denoiser, FFMPEG_FILTER, addSphericalMetadata, cameraUtcOffsetMinutes } = require(
  // The release check sets this to an installed package. Then the tests check what a user gets from npm.
  process.env.INSTA360_STITCH_MODULE ?? '../index.js',
);
const fixtures = process.env.INSTA360_FIXTURES;

test('exposes the ffmpeg filter and the camera clock helper', () => {
  assert.match(FFMPEG_FILTER, /maskedmerge/);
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
const syntheticX5 = (extraMetadata = Buffer.alloc(0), name = 'IMG_1.insp') => {
  const imu = Buffer.alloc(40);
  for (let i = 0; i < 2; i++) {
    imu.writeBigUInt64LE(BigInt(1_000_000 + i * 1000), i * 20);
    for (const [k, value] of [0, 0, -1024, 0, 0, 0].entries()) imu.writeUInt16LE(32_768 + value, i * 20 + 8 + k * 2);
  }
  const metadata = Buffer.concat([field(5, Buffer.from(OFFSET)), field(7, 20_260_821_105_307n), extraMetadata]);
  const trailer = Buffer.concat([record(0x300, imu), record(0x101, metadata), Buffer.alloc(72)]);
  trailer.writeUInt32LE(trailer.length, trailer.length - 78 + 38);
  trailer.write('8db42d694ccc418790edff439fe026bf', trailer.length - 32, 'latin1');
  const path = join(mkdtempSync(join(tmpdir(), 'insta360-')), name);
  writeFileSync(path, Buffer.concat([Buffer.from('stand-in image'), trailer]));
  return path;
};

test('tells a pure video from the sub media type', async () => {
  // ExtraMetadata field 26 holds the media type; its field 1 is the sub media type. 20 is PUREVIDEO.
  const night = await Insta360File.open(syntheticX5(field(26, field(1, 20)), 'VID_1.insv'));
  const normal = await Insta360File.open(syntheticX5(field(26, field(1, 0)), 'VID_2.insv'));
  assert.equal(night.isPureVideo, true);
  assert.equal(normal.isPureVideo, false);
  assert.equal((await Insta360File.open(syntheticX5())).isPureVideo, false);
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

test('makes video maps twice as wide as one lens by default', async () => {
  const file = await Insta360File.open(syntheticX5());
  const maps = await file.videoMaps(64, 64);
  assert.deepEqual([maps.width, maps.height, maps.mask.length, maps.x0.length], [128, 64, 128 * 64, 128 * 64 * 2]);
  const narrow = await file.videoMaps(64, 64, 64);
  assert.deepEqual([narrow.width, narrow.height], [64, 32]);
  for (const width of [126, 127]) {
    await assert.rejects(file.videoMaps(64, 64, width), /^Error: invalid argument/);
  }
});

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

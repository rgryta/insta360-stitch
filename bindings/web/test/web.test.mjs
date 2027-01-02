import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { init, Insta360File, Recording, addPhotoMetadata, viewDirections } from '../index.js';

const read = (path) => readFileSync(new URL(path, import.meta.url));
const fixture = (name) => new Blob([read(`../../../tests/fixtures/${name}`)]);
const pattern = Uint8Array.from({ length: 64 * 32 * 4 }, (_, i) => (i * 7) % 251);

// A video of the camera: the pictures, the header of the MP4 file, then the trailer. It has the same boxes as ffmpeg writes.
const box = (kind, ...body) => {
  const bytes = Buffer.concat(body.map((part) => (Array.isArray(part) ? numbers(part) : Buffer.from(part))));
  return Buffer.concat([numbers([8 + bytes.length]), Buffer.from(kind), bytes]);
};
const numbers = (values) => {
  const bytes = Buffer.alloc(4 * values.length);
  values.forEach((value, i) => bytes.writeUInt32BE(value, 4 * i));
  return bytes;
};
const track = (width, height, frames = 3) => box('trak', box('mdia',
  box('mdhd', [0, 0, 0, 10, 0]),
  box('hdlr', [0, 0], 'vide', [0, 0, 0]),
  box('minf', box('stbl',
    box('stsd', [0, 1], box('hvc1', new Uint8Array(24), [width * 65536 + height], new Uint8Array(50))),
    box('stts', [0, 1, frames, 1])))));
const video = (tracks, trailer = read('../../../tests/fixtures/synthetic_video.insv')) =>
  new Blob([box('mdat', new Uint8Array(100_000)), box('moov', ...tracks), trailer]);

// A file of the X4 in its dive case: only the trailer, with two samples of the motion sensor.
const varint = (value) => (value < 128 ? [value] : [value % 128 | 0x80, ...varint(Math.floor(value / 128))]);
const field = (number, value) => (typeof value === 'string'
  ? Buffer.concat([Buffer.from([...varint(number * 8 + 2), ...varint(value.length)]), Buffer.from(value)])
  : Buffer.from([...varint(number * 8), ...varint(value)]));
const record = (id, payload) => {
  const header = Buffer.alloc(6);
  header.writeUInt16LE(id);
  header.writeUInt32LE(payload.length, 2);
  return Buffer.concat([payload, header]);
};
const imu = Buffer.alloc(40);
for (const at of [0, 20]) {
  imu.writeBigUInt64LE(1_000_000n + BigInt(at * 50), at);
  [0, 0, -1024, 0, 0, 0].forEach((value, i) => imu.writeUInt16LE(32_768 + value, at + 8 + 2 * i));
}
const calibration = '2_2.000000_4263.350_4264.290_2702.450_2676.740_0.664_0.009_89.927_0.000000_0.000000_0.000000_0.25607905_1.25865686_0.20002288_-4.78776312_0.00000000_-0.00101437_0.00006524_0.00924580_-0.00165139_-0.00489589_0.00112694_-0.00998045_0.00543739_10752_5376_113_2.000000_4266.190_4266.150_8069.100_2673.990_-1.126_0.323_90.198_0.000380_0.000027_-0.031672_0.25595978_1.21600473_0.49966684_-5.51673508_0.00000000_-0.00276896_-0.00022798_0.00035699_-0.00054427_0.00097417_0.00044130_0.01042031_0.00056042_10752_5376_113_394240';
const offset = '2_2645.947_2700.400_2678.170_0.717_0.092_89.898_2646.118_8071.690_2674.010_-1.108_0.204_90.231_10752_5376_1095';
const metadata = [field(2, 'Insta360 X4'), field(5, offset), field(24, 1_000_000), field(68, 3), field(111, calibration.replaceAll('_113_', '_71_'))];
const trailer = Buffer.concat([record(0x300, imu), record(0x101, Buffer.concat(metadata)), Buffer.alloc(72)]);
trailer.writeUInt32LE(trailer.length, trailer.length - 78 + 38);
trailer.write('8db42d694ccc418790edff439fe026bf', trailer.length - 32, 'latin1');
const x4 = new Blob([trailer]);

test('tells to call init first', async () => {
  await assert.rejects(Insta360File.open(fixture('synthetic_x5.insp')), /init/);
});

test('works after init', async (t) => {
  await init(read('../insta360-stitch.wasm'));
  const file = await Insta360File.open(fixture('synthetic_x5.insp'));

  await t.test('gives the data of the file', async () => {
    assert.equal(file.localTime, '20260821105307');
    assert.equal(file.unsupportedReason, null);
    assert.equal(file.recordingMode, null);
    assert.equal((await Insta360File.open(fixture('synthetic_marks.insp'))).recordingMode, 'VIDEO_TIMESHIFT');
  });

  await t.test('refuses a file that is not of the camera', async () => {
    await assert.rejects(Insta360File.open(new Blob(['short'])), /^Error: unsupported: no Insta360 trailer/);
    await assert.rejects(Insta360File.open(new Blob([new Uint8Array(5000)])), /^Error: unsupported: no Insta360 trailer/);
  });

  await t.test('stitches in full and in bands', () => {
    const whole = file.stitchPhoto(pattern, 64, 32, 4);
    assert.equal(whole.length, pattern.length);
    assert.notDeepEqual(whole, pattern);
    assert.ok(new Set(whole).size > 50);
    const bands = [];
    file.stitchPhotoBands(pattern, 64, 32, 4, 10, (firstRow, band) => bands.push([firstRow, band]));
    assert.deepEqual(bands.map(([firstRow]) => firstRow), [0, 10, 20, 30]);
    assert.deepEqual(Buffer.concat(bands.map(([, band]) => band)), Buffer.from(whole));
  });

  await t.test('two workers can share a photo', () => {
    const bands = [];
    for (const [first, end] of [[0, 15], [15, 32]]) {
      file.stitchPhotoBands(pattern, 64, 32, 4, 10, (firstRow, band) => bands.push([firstRow, band]), first, end);
    }
    assert.deepEqual(bands.map(([firstRow]) => firstRow), [0, 10, 15, 25]);
    assert.deepEqual(Buffer.concat(bands.map(([, band]) => band)), Buffer.from(file.stitchPhoto(pattern, 64, 32, 4)));
    for (const [first, end] of [[-1, 32], [0, 33], [5, 5], [0.5, 32], [NaN, 32]]) {
      assert.throws(() => file.stitchPhotoBands(pattern, 64, 32, 4, 10, () => {}, first, end), /^Error: invalid argument/);
    }
  });

  await t.test('refuses wrong photos', () => {
    assert.throws(() => file.stitchPhoto(new Uint8Array(10), 64, 32, 4), /^Error: invalid argument/);
    assert.throws(() => file.stitchPhoto(pattern, 32, 64, 4), /unexpected .insp layout/);
    for (const wrong of [0, -1, 1.5, NaN, 2 ** 32]) {
      assert.throws(() => file.stitchPhoto(pattern, wrong, 32, 4), /^Error: invalid argument/, `${wrong}`);
      assert.throws(() => file.stitchPhotoBands(pattern, 64, 32, 4, wrong, () => {}), /^Error: invalid argument/, `${wrong}`);
    }
  });

  await t.test('an error in the handler goes to the caller, and the next stitch is correct', () => {
    const fail = () => { throw new Error('stop'); };
    assert.throws(() => file.stitchPhotoBands(pattern, 64, 32, 4, 10, fail), /^Error: stop/);
    assert.equal(file.stitchPhoto(pattern, 64, 32, 4).length, pattern.length);
  });

  await t.test('gives the lens positions of a view', () => {
    const directions = viewDirections(0, 0, 90, 2, 3, 3);
    assert.equal(directions.length, 27);
    const points = file.liveView(32).points(directions);
    assert.equal(points.length, 45);
    // The centre of the picture is in one lens.
    assert.ok(points.every(Number.isFinite));
    assert.ok([0, 1].includes(points[4 * 5 + 4]), `${points}`);
    assert.throws(() => file.liveView(32).points(new Float32Array(4)), /a direction has 3 values/);
    assert.throws(() => viewDirections(0, 0, 180, 2, 3, 3), /^Error: invalid argument/);
  });

  await t.test('opens a video and gives the lens positions of each frame', async () => {
    const recording = await Recording.open(video([track(64, 64), track(64, 64)]));
    const { fps, frameCount, lensSize, lensHeight, sideBySide } = recording;
    assert.deepEqual({ fps, frameCount, lensSize, lensHeight, sideBySide },
      { fps: 10, frameCount: 3, lensSize: 64, lensHeight: 64, sideBySide: false });
    const view = recording.liveView();
    const directions = viewDirections(0, 0, 90, 2, 3, 3);
    const frames = [0, 1, 2].map((frame) => view.points(directions, frame));
    assert.ok(frames.every((points) => points.length === 45 && points.every(Number.isFinite)));
    assert.notDeepEqual(frames[0], frames[2]);
    assert.throws(() => view.points(directions, 3), /frame 3 is not in the range of 3 frames/);
  });

  await t.test('a dive case uses the lens model of the option', async () => {
    const places = [undefined, 'underwater', 'above-water'];
    const stitch = async (diveCase) => (await Insta360File.open(x4, { diveCase })).stitchPhoto(pattern, 64, 32, 4);
    const [byDefault, under, above] = await Promise.all(places.map(stitch));
    assert.deepEqual(byDefault, under);
    assert.notDeepEqual(byDefault, above);
    const clip = video([track(64, 64), track(64, 64)], Buffer.from(await x4.arrayBuffer()));
    const open = (diveCase) => Recording.open(clip, undefined, { diveCase });
    const notes = (await Promise.all(places.map(open))).map((recording) => recording.notes);
    assert.deepEqual(notes.map((list) => list.filter((note) => note.includes('dive case')).length), [1, 0, 0]);
    await assert.rejects(Insta360File.open(x4, { diveCase: 'air' }), /^Error: invalid argument: diveCase/);
    await assert.rejects(open('air'), /^Error: invalid argument: diveCase/);
  });

  await t.test('gives a video for each lens, lens 0 first', async () => {
    const tracks = async (blob) => (await Recording.open(blob)).lensVideos;
    const input = video([track(64, 64), track(64, 64)]);
    const original = Buffer.from(await input.arrayBuffer());
    const places = [original.indexOf('trak'), original.lastIndexOf('trak')];
    const lenses = await tracks(input);
    assert.deepEqual(lenses.map((blob) => [blob.type, blob.size]), Array(2).fill(['video/mp4', input.size]));
    // Lens 0 is the second track, thus the first one must not show.
    for (const [lens, place] of places.entries()) {
      const want = Buffer.from(original);
      want.write('free', place);
      assert.ok(want.equals(Buffer.from(await lenses[lens].arrayBuffer())), `lens ${lens}`);
    }
    const small = video([track(128, 64)]);
    assert.deepEqual(await tracks(small), [new Blob([small], { type: 'video/mp4' })]);
    assert.equal((await Recording.open(small)).sideBySide, true);
    const second = new Blob([box('moov', track(64, 64))]);
    const two = await Recording.open(video([track(64, 64)]), second);
    assert.deepEqual(two.lensVideos.map((blob) => blob.size), [video([track(64, 64)]).size, second.size]);
    assert.equal(two.sideBySide, false);
  });

  await t.test('refuses a file that is not a video of the camera', async () => {
    await assert.rejects(Recording.open(new Blob(['short'])), /no Insta360 trailer/);
    await assert.rejects(Recording.open(fixture('synthetic_x5.insp')), /^Error: unsupported/);
    await assert.rejects(Recording.open(video([track(64, 64)])), /only one lens/);
  });

  await t.test('adds the metadata to a JPEG file', async () => {
    const jpeg = new Uint8Array(await fixture('synthetic_x5.insp').arrayBuffer());
    const out = Buffer.from(await addPhotoMetadata(jpeg, fixture('synthetic_x5.insp')));
    assert.ok(out.includes('GPano:FullPanoWidthPixels="64"'));
    await assert.rejects(addPhotoMetadata(new Uint8Array(9), fixture('synthetic_x5.insp')), /not a JPEG/);
  });
});

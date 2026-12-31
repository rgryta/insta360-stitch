import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { init, Insta360File, addPhotoMetadata, viewDirections } from '../index.js';

const read = (path) => readFileSync(new URL(path, import.meta.url));
const fixture = (name) => new Blob([read(`../../../tests/fixtures/${name}`)]);
const pattern = Uint8Array.from({ length: 64 * 32 * 4 }, (_, i) => (i * 7) % 251);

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

  await t.test('adds the metadata to a JPEG file', async () => {
    const jpeg = new Uint8Array(await fixture('synthetic_x5.insp').arrayBuffer());
    const out = Buffer.from(await addPhotoMetadata(jpeg, fixture('synthetic_x5.insp')));
    assert.ok(out.includes('GPano:FullPanoWidthPixels="64"'));
    await assert.rejects(addPhotoMetadata(new Uint8Array(9), fixture('synthetic_x5.insp')), /not a JPEG/);
  });
});

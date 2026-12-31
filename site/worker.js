// Stitches rows of a photo, or makes the JPEG file from all the rows.
import { init, Insta360File, addPhotoMetadata } from './pkg/index.js';
import { decode } from './photo.js';

const ROWS = 64;
const jobs = { stitch, save };

self.onmessage = async ({ data }) => {
  try {
    await init();
    await jobs[data.job](data);
  } catch (error) {
    self.postMessage({ error: error.message });
  }
};

async function stitch({ blob, width, height, firstRow, endRow }) {
  const file = await Insta360File.open(blob);
  const pixels = await pixelsOf(blob, width, height);
  file.stitchPhotoBands(pixels, width, height, 4, ROWS, (row, data) => {
    self.postMessage({ row, data }, [data.buffer]);
  }, firstRow, endRow);
}

async function pixelsOf(blob, width, height) {
  const picture = await decode(blob, null, [width, height]);
  const pixels = new Uint8ClampedArray(width * height * 4);
  // A canvas with the full photo is too large for some browsers.
  const canvas = new OffscreenCanvas(width, 512);
  const context = canvas.getContext('2d', { willReadFrequently: true });
  for (let row = 0; row < height; row += canvas.height) {
    const rows = Math.min(canvas.height, height - row);
    context.drawImage(picture, 0, -row);
    pixels.set(context.getImageData(0, 0, width, rows).data, row * width * 4);
  }
  picture.close();
  return pixels;
}

async function save({ blob, width, height, bands }) {
  const canvas = new OffscreenCanvas(width, height);
  const context = canvas.getContext('2d');
  if (!context) throw new Error('The photo is too large for this browser.');
  for (const { row, data } of bands) {
    context.putImageData(new ImageData(new Uint8ClampedArray(data.buffer), width), 0, row);
  }
  const jpeg = await canvas.convertToBlob({ type: 'image/jpeg', quality: 0.95 });
  const bytes = await addPhotoMetadata(new Uint8Array(await jpeg.arrayBuffer()), blob);
  self.postMessage({ jpeg: new Blob([bytes], { type: 'image/jpeg' }) });
}

let wasm;

/** Loads the WebAssembly module. See index.d.ts for all the functions. */
export async function init(source = new URL('./insta360-stitch.wasm', import.meta.url)) {
  if (typeof source === 'string' || source instanceof URL) source = await fetch(source);
  if (typeof Response !== 'undefined' && source instanceof Response) {
    if (!source.ok) throw new Error(`i/o error: cannot load ${source.url} (${source.status})`);
    // Not `instantiateStreaming`: it refuses a server that does not know the type of a .wasm file.
    source = await source.arrayBuffer();
  }
  const module = source instanceof WebAssembly.Module ? source : await WebAssembly.compile(source);
  wasm = (await WebAssembly.instantiate(module)).exports;
}

/** Runs `f` with the exports. A trap of the module becomes an error with a clear text. */
function call(f) {
  if (!wasm) throw new Error('invalid argument: call init() first and wait for it');
  try {
    return f(wasm);
  } catch (error) {
    if (!(error instanceof WebAssembly.RuntimeError)) throw error;
    throw new Error('internal error: the stitcher stopped, possibly because the memory is full', { cause: error });
  }
}

// An address above 2 GB comes as a negative number.
const result = () => new Uint8Array(wasm.memory.buffer, wasm.result_data() >>> 0, wasm.result_len() >>> 0).slice();
const text = () => new TextDecoder().decode(result());

function check(status) {
  if (!status) throw new Error(text());
  return status;
}

/** Copies the typed arrays into the module for the time of `f`, which gets their addresses. */
function withInputs(arrays, f) {
  const inputs = [];
  try {
    for (const array of arrays) {
      const address = wasm.input_new(array.byteLength) >>> 0;
      if (!address) throw new Error('i/o error: there is not sufficient memory for the photo');
      inputs.push([address, array.byteLength]);
      const bytes = new Uint8Array(array.buffer, array.byteOffset, array.byteLength);
      new Uint8Array(wasm.memory.buffer, address).set(bytes);
    }
    return f(...inputs.map(([address]) => address));
  } finally {
    for (const [address, length] of inputs) wasm.input_free(address, length);
  }
}

const bytesOf = async (blob) => new Uint8Array(await blob.arrayBuffer());

function count(value, name) {
  if (!Number.isInteger(value) || value < 1 || value >= 2 ** 32) {
    throw new Error(`invalid argument: ${name} must be a positive integer`);
  }
}

/** The number of a `diveCase` option for the module. */
function placeOf(diveCase) {
  const place = [undefined, 'underwater', 'above-water'].indexOf(diveCase ?? undefined);
  if (place < 0) throw new Error(`invalid argument: diveCase must be 'underwater' or 'above-water', not ${diveCase}`);
  return place;
}

const floats = () => new Float32Array(result().buffer);

// The garbage collector frees the objects of the module.
const files = new FinalizationRegistry((address) => wasm.file_free(address));
const views = new FinalizationRegistry((address) => wasm.view_free(address));
const recordings = new FinalizationRegistry((address) => wasm.recording_free(address));

const TAIL_LENGTH = 78;

/** The position of the trailer, which is at the end of the file. */
async function trailerStart(blob) {
  const tail = await bytesOf(blob.slice(Math.max(0, blob.size - TAIL_LENGTH)));
  return blob.size - call((w) => check(withInputs([tail], (at) => w.trailer_length(at, tail.length, blob.size))));
}

export class Insta360File {
  #address;

  static async open(blob, { diveCase } = {}) {
    const place = placeOf(diveCase);
    const trailer = await bytesOf(blob.slice(await trailerStart(blob)));
    return call((w) => {
      const file = new Insta360File();
      file.#address = check(withInputs([trailer], (at) => w.file_open(at, trailer.length, place)));
      files.register(file, file.#address);
      w.file_info(file.#address);
      return Object.assign(file, JSON.parse(text()));
    });
  }

  liveView(lensSize) {
    count(lensSize, 'lensSize');
    return call((w) => new LiveView(check(w.view_new(this.#address, lensSize))));
  }

  stitchPhoto(raw, width, height, channels) {
    let photo;
    this.stitchPhotoBands(raw, width, height, channels, height, (_, band) => (photo = band));
    return photo;
  }

  stitchPhotoBands(raw, width, height, channels, rowsPerBand, handler, firstRow = 0, endRow = height) {
    for (const [name, value] of Object.entries({ width, height, channels, rowsPerBand })) count(value, name);
    if (raw.byteLength !== width * height * channels) {
      throw new Error(`invalid argument: the photo has ${raw.byteLength} bytes, not ${width * height * channels}`);
    }
    if (!(Number.isInteger(firstRow) && Number.isInteger(endRow) && firstRow >= 0 && firstRow < endRow && endRow <= height)) {
      throw new Error(`invalid argument: the rows ${firstRow} to ${endRow} are not in the photo`);
    }
    call((w) => withInputs([raw], (at) => {
      for (let row = firstRow; row < endRow; row += rowsPerBand) {
        const rows = Math.min(rowsPerBand, endRow - row);
        check(w.stitch(this.#address, at, width, height, channels, row, rows));
        handler(row, result());
      }
    }));
  }
}

export class Recording {
  #address;

  static async open(file, secondLens, { diveCase } = {}) {
    const place = placeOf(diveCase);
    const blobs = secondLens ? [file, secondLens] : [file];
    const sources = blobs.map((blob) => call((w) => w.source_new(blob.size)));
    const load = async (n, start, end) => {
      const bytes = await bytesOf(blobs[n].slice(start, end));
      call((w) => withInputs([bytes], (at) => w.source_add(sources[n], start, at, bytes.length)));
    };
    try {
      // With the trailer, the module only needs the headers of the MP4 file: one or two parts for each box.
      await load(0, await trailerStart(file));
      for (let tries = 0; tries < 200; tries++) {
        const address = call((w) => w.recording_open(sources[0], sources[1] ?? 0, place));
        const n = sources.findIndex((source) => wasm.source_missing(source));
        if (n < 0) return new Recording(check(address), sources[0], blobs);
        if (address) wasm.recording_free(address);
        const [start, length] = new Float64Array(result().buffer);
        await load(n, start, start + Math.max(length, 1 << 16));
      }
      throw new Error('unsupported: the MP4 file has too many parts');
    } finally {
      for (const source of sources) wasm.source_free(source);
    }
  }

  constructor(address, source, [file, secondLens]) {
    this.#address = address;
    recordings.register(this, address);
    const { tracks, ...info } = call((w) => {
      check(w.recording_info(address, source));
      return JSON.parse(text());
    });
    Object.assign(this, info);
    const video = (blob, hidden) => {
      const parts = hidden === undefined ? [blob] : [blob.slice(0, hidden + 4), 'free', blob.slice(hidden + 8)];
      return new Blob(parts, { type: 'video/mp4' });
    };
    // A browser plays only the first video track. In a file with two, that is lens 1.
    this.lensVideos = secondLens ? [video(file), video(secondLens)]
      : this.sideBySide ? [video(file)] : [video(file, tracks[0]), video(file, tracks[1])];
  }

  liveView() {
    return call((w) => new LiveView(check(w.recording_view(this.#address))));
  }
}

class LiveView {
  #address;

  constructor(address) {
    this.#address = address;
    views.register(this, address);
  }

  points(directions, frame = 0) {
    return call((w) => {
      check(withInputs([directions], (at) => w.view_points(this.#address, at, directions.length, frame)));
      return floats();
    });
  }
}

export function viewDirections(yaw, pitch, fov, aspect, columns, rows) {
  count(columns, 'columns');
  count(rows, 'rows');
  return call((w) => {
    check(w.view_directions(yaw, pitch, fov, aspect, columns, rows));
    return floats();
  });
}

export async function addPhotoMetadata(jpeg, source) {
  // The EXIF data is at the start of the file.
  const head = await bytesOf(source.slice(0, 1 << 20));
  return call((w) => {
    check(withInputs([jpeg, head], (a, b) => w.add_photo_metadata(a, jpeg.length, b, head.length)));
    return result();
  });
}

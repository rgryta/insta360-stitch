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

const floats = () => new Float32Array(result().buffer);

// The garbage collector frees the objects of the module.
const files = new FinalizationRegistry((address) => wasm.file_free(address));
const views = new FinalizationRegistry((address) => wasm.view_free(address));

const TAIL_LENGTH = 78;

export class Insta360File {
  #address;

  static async open(blob) {
    const tail = await bytesOf(blob.slice(Math.max(0, blob.size - TAIL_LENGTH)));
    const length = call((w) => check(withInputs([tail], (at) => w.trailer_length(at, tail.length, blob.size))));
    const trailer = await bytesOf(blob.slice(blob.size - length));
    return call((w) => {
      const file = new Insta360File();
      file.#address = check(withInputs([trailer], (at) => w.file_open(at, trailer.length)));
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

class LiveView {
  #address;

  constructor(address) {
    this.#address = address;
    views.register(this, address);
  }

  points(directions) {
    return call((w) => {
      check(withInputs([directions], (at) => w.view_points(this.#address, at, directions.length)));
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

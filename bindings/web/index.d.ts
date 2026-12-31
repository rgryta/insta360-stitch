/**
 * Loads the WebAssembly module. Call it one time before all other functions. The default is the file
 * `insta360-stitch.wasm` next to `index.js`. Each Worker needs its own call.
 */
export declare function init(source?: string | URL | Response | BufferSource | WebAssembly.Module): Promise<void>;

/**
 * An Insta360 .insp or .insv file. The open operation reads only its trailer, not the image or the video data.
 * The stitch operations are for photos.
 */
export declare class Insta360File {
  private constructor();
  /** Reads the trailer. `blob` is a `File` of the user, or the `blob()` of a `fetch`. Nothing leaves the browser. */
  static open(blob: Blob): Promise<Insta360File>;
  /** The name of the camera, for example `Insta360 X5`, or null. */
  readonly camera: string | null;
  /** The name of the recording mode, as Insta360 Studio has it, for example `PHOTO_NORMAL`. Null if it is not known. */
  readonly recordingMode: string | null;
  /** The time on the camera clock when the camera made the file, as `YYYYMMDDhhmmss`. */
  readonly localTime: string | null;
  /** The name of the lens guard or accessory, for example `Protect_A`. Null without one, or if it is not known. */
  readonly accessory: string | null;
  /** Is `true` for an HDR video, and for a photo of an HDR bracket. */
  readonly isHdr: boolean;
  /** The reason why the library cannot stitch the file, or null. */
  readonly unsupportedReason: string | null;
  /** Makes a live view of a photo. `lensSize` is the height of the photo in the file. */
  liveView(lensSize: number): LiveView;
  /**
   * Stitches the decoded raw pixels of the photo into an equirectangular image. The two lenses are side by side
   * (`width = 2 * height`). The output has the same size and channels. With 4 channels, `raw` can be the `data` of an
   * `ImageData`.
   *
   * It runs on the thread of the caller: use a Worker, because a photo of the X5 needs approximately 30 seconds.
   */
  stitchPhoto(raw: Uint8Array | Uint8ClampedArray, width: number, height: number, channels: number): Uint8Array;
  /**
   * Stitches the photo in bands of `rowsPerBand` rows and gives each band to `handler`, from the top to the bottom. Use
   * it to show the progress, or to use less memory. `firstRow` and `endRow` (not included) are the part of the photo to
   * stitch: some Workers can share one photo. The default is the full photo.
   */
  stitchPhotoBands(
    raw: Uint8Array | Uint8ClampedArray,
    width: number,
    height: number,
    channels: number,
    rowsPerBand: number,
    handler: (firstRow: number, band: Uint8Array) => void,
    firstRow?: number,
    endRow?: number,
  ): void;
}

/**
 * Gives where the two lens pictures show the directions of a view. With it, WebGL can show a photo without a stitch.
 * The correction at the seam is not in it.
 */
export interface LiveView {
  /**
   * `directions` has 3 values for each direction: x (right), y (up) and z (to the centre of the stitched picture). The
   * result has 5 values for each one: x and y in the picture of lens 0, x and y in that of lens 1 (0 to 1, from the top
   * left corner of the lens picture), and the weight of lens 0 (0 to 1). When a weight is 0, the position in that lens
   * has no meaning.
   */
  points(directions: Float32Array): Float32Array;
}

/**
 * The directions of a view for `LiveView.points`: a mesh of `columns` x `rows` corners over the screen, row by row from
 * the top left corner. All angles are in degrees. `yaw` turns the view to the right and `pitch` turns it up. `fov` is
 * the field of view of the longer side of the screen, and `aspect` is its width divided by its height.
 */
export declare function viewDirections(
  yaw: number,
  pitch: number,
  fov: number,
  aspect: number,
  columns: number,
  rows: number,
): Float32Array;

/**
 * Adds the metadata to the JPEG file `jpeg` of a stitched photo, without a new encode: the packet that makes other
 * programs show it in 360 degrees, and the EXIF data (the time and the GPS position) of `source`, the photo of the
 * camera.
 */
export declare function addPhotoMetadata(jpeg: Uint8Array, source: Blob): Promise<Uint8Array>;

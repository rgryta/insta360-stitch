/**
 * Loads the WebAssembly module. Call it one time before all other functions. The default is the file
 * `insta360-stitch.wasm` next to `index.js`. Each Worker needs its own call.
 */
export declare function init(source?: string | URL | Response | BufferSource | WebAssembly.Module): Promise<void>;

/** The options of `Insta360File.open` and `Recording.open`. */
export interface OpenOptions {
  /**
   * For a file of the X4 in its dive case (`accessory` is `DivingWater23`): the file does not tell if the camera was under
   * water. The default is `'underwater'`, and the `notes` of a `Recording` then tell it. It has no effect on other files.
   */
  diveCase?: 'underwater' | 'above-water';
}

/**
 * An Insta360 .insp or .insv file. The open operation reads only its trailer, not the image or the video data.
 * The stitch operations are for photos. To play a video, use `Recording`.
 */
export declare class Insta360File {
  private constructor();
  /** Reads the trailer. `blob` is a `File` of the user, or the `blob()` of a `fetch`. Nothing leaves the browser. */
  static open(blob: Blob, options?: OpenOptions): Promise<Insta360File>;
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
 * A video of the camera (.insv or .lrv), to play it in a live view. The open operation reads only the headers and the
 * motion data, not the pictures: the browser decodes them.
 */
export declare class Recording {
  private constructor();
  /**
   * `secondLens` is the file with the stream of lens 1, when each lens has its own file: for `VID_..._00_001.insv`, it
   * is `VID_..._10_001.insv` (X3, ONE X2, ONE X).
   */
  static open(file: Blob, secondLens?: Blob, options?: OpenOptions): Promise<Recording>;
  /** The frames in one second. Frame n is at the time n / fps. */
  readonly fps: number;
  readonly frameCount: number;
  /** The width of the picture of one lens in the file. */
  readonly lensSize: number;
  /** The height of that picture: less than `lensSize` for a Bullet Time clip. */
  readonly lensHeight: number;
  /** One video has the two lenses side by side, lens 0 on the left. */
  readonly sideBySide: boolean;
  /**
   * The videos for the `<video>` elements: the one of lens 0 and the one of lens 1, or only one if `sideBySide` is true.
   * Each is an MP4 file with one video track, and it does not copy the data. The videos of an .insv file are H.264 or
   * H.265: not each browser can play H.265. Each one has the sound of the file: mute all but the first.
   */
  readonly lensVideos: Blob[];
  /** What is not as usual with this recording, for the user. */
  readonly notes: string[];
  /**
   * Makes a live view of the frames. To find the frame that a `<video>` shows, use the `mediaTime` of
   * `requestVideoFrameCallback`: `Math.round(mediaTime * fps)`.
   */
  liveView(): LiveView;
}

/**
 * Gives where the two lens pictures show the directions of a view. With it, WebGL can show a photo or a video without a
 * stitch.
 * The correction at the seam is not in it.
 */
export interface LiveView {
  /**
   * `directions` has 3 values for each direction: x (right), y (up) and z (to the centre of the stitched picture). The
   * result has 5 values for each one: x and y in the picture of lens 0, x and y in that of lens 1 (0 to 1, from the top
   * left corner of the lens picture), and the weight of lens 0 (0 to 1). When a weight is 0, the position in that lens
   * has no meaning. In a Bullet Time clip, y is less than 0 above the picture: draw black there.
   *
   * `frame` is the frame of the video. A photo has only the frame 0, the default.
   */
  points(directions: Float32Array, frame?: number): Float32Array;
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

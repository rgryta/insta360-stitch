package eu.gryta.insta360stitch

/** Loads the JNI library: from the jar on the JVM, from the APK on Android. */
internal expect fun loadNativeLibrary()

/** The JNI functions of the Rust bridge (`bindings/kotlin/native/src/jni.rs`). A handle is a pointer to the open file. */
internal object Native {
    init {
        loadNativeLibrary()
    }

    /** [gpuOff]: the processor stitches the full photos ([GpuMode.OFF]). */
    @JvmStatic external fun open(path: String, gpuOff: Boolean): Long

    @JvmStatic external fun free(handle: Long)

    @JvmStatic external fun unsupportedReason(handle: Long): String?

    @JvmStatic external fun photoGpu(handle: Long): String?

    @JvmStatic external fun photoGpuReason(handle: Long): String?

    @JvmStatic external fun localTime(handle: Long): String?

    @JvmStatic external fun camera(handle: Long): String?

    @JvmStatic external fun recordingMode(handle: Long): String?

    @JvmStatic external fun offsetState(handle: Long): Int

    @JvmStatic external fun isPureVideo(handle: Long): Boolean

    @JvmStatic external fun studioDenoises(handle: Long): Boolean

    @JvmStatic external fun studioDefringes(handle: Long): Boolean

    @JvmStatic external fun isTimeShift(handle: Long): Boolean

    @JvmStatic external fun isBulletTime(handle: Long): Boolean

    @JvmStatic external fun highlightsMs(handle: Long): DoubleArray

    /** 4 values for each point, see [gpsPoints]. */
    @JvmStatic external fun gpsTrack(handle: Long, smooth: Boolean): DoubleArray

    @JvmStatic external fun gpx(handle: Long, smooth: Boolean): String?

    /** The ISO that was set by hand, or 0. */
    @JvmStatic external fun iso(handle: Long): Int
    @JvmStatic external fun denoiseSettings(handle: Long, lensSize: Int, fps: Double): FloatArray

    /** `[width, height]`, or null. */
    @JvmStatic external fun previewSize(handle: Long): IntArray?

    /** Writes `[width, height]` into [size] and gives the RGB data. */
    @JvmStatic external fun preview(handle: Long, size: IntArray): ByteArray

    /** Stitches the rows [firstRow] to `firstRow + rows - 1`. */
    @JvmStatic external fun stitch(
        handle: Long,
        raw: ByteArray,
        width: Int,
        height: Int,
        channels: Int,
        firstRow: Int,
        rows: Int,
    ): ByteArray

    /** Stitches the full photo and calls [onBand] for each band of [rowsPerBand] rows. */
    @JvmStatic external fun stitchBands(
        handle: Long,
        raw: ByteArray,
        width: Int,
        height: Int,
        channels: Int,
        rowsPerBand: Int,
        onBand: PhotoBandHandler,
    )

    @JvmStatic external fun stitchBracket(handle: Long, raws: Array<ByteArray>, width: Int, height: Int): ByteArray

    /** Writes `[width, height]` into [size] and gives x0, y0, x1, y1 and the mask. [width] -1 is the default. */
    @JvmStatic external fun videoMaps(handle: Long, lensWidth: Int, lensHeight: Int, width: Int, size: IntArray): Array<ByteArray>

    /** A pointer to a new denoiser. [strength] multiplies the [knee] and the [limit], which it uses only if [hasSettings]. */
    @JvmStatic external fun denoiserNew(
        width: Int,
        height: Int,
        strength: Float,
        hasSettings: Boolean,
        knee: Float,
        limit: Int,
        gpuOff: Boolean,
        tenBits: Boolean,
    ): Long

    @JvmStatic external fun denoiserFree(handle: Long)

    /** The name of the GPU of the denoiser, or null. */
    @JvmStatic external fun denoiserGpu(handle: Long): String?

    /** Why the processor filters the frames, or null. */
    @JvmStatic external fun denoiserGpuReason(handle: Long): String?

    /** Pushes a frame. Gives the filtered frame, or null when none is ready. */
    @JvmStatic external fun denoiserPush(handle: Long, frame: ByteArray): ByteArray?

    /** Gives the next filtered frame after the last frame, or null when there is none. */
    @JvmStatic external fun denoiserFinish(handle: Long): ByteArray?

    @JvmStatic external fun defringerNew(width: Int, height: Int, tenBits: Boolean): Long

    @JvmStatic external fun defringerFree(handle: Long)

    @JvmStatic external fun defringerApply(handle: Long, frame: ByteArray): ByteArray

    /** One element of the arrays for each file, with -1 for no number of frames. [fps], [start] and [end] are NaN for no value. */
    @JvmStatic external fun recordingOpen(
        paths: Array<String>,
        frameCounts: IntArray,
        secondLenses: Array<String?>,
        fps: Double,
        stabilization: String?,
        rollingShutter: Boolean,
        start: Double,
        end: Double,
        cameraTrim: Boolean,
        bulletTimeView: Boolean,
    ): Long

    @JvmStatic external fun recordingFree(handle: Long)

    /** See [RecordingInfo]. */
    @JvmStatic external fun recordingInfo(handle: Long): IntArray

    /** Null after the last note. */
    @JvmStatic external fun recordingNote(handle: Long, index: Int): String?

    /** The frame rate, then the values for [lensStreams] if the header has them. */
    @JvmStatic external fun recordingStreams(handle: Long): DoubleArray

    @JvmStatic external fun recordingHighlightsMs(handle: Long): DoubleArray

    /** 4 values for each point, see [gpsPoints]. */
    @JvmStatic external fun recordingGpsTrack(handle: Long, smooth: Boolean): DoubleArray

    @JvmStatic external fun recordingGpx(handle: Long, smooth: Boolean): String?

    /**
     * The arguments of each run. Writes the number of frames of each run into [frameCounts], which has one element for each
     * file. [count], [scaledLensSize] and [threads] are -1 for no value.
     */
    @JvmStatic external fun recordingDecoderArgs(
        handle: Long,
        first: Int,
        count: Int,
        scaledLensSize: Int,
        tenBits: Boolean,
        hwaccel: String?,
        threads: Int,
        args: Array<String>,
        frameCounts: IntArray,
    ): Array<Array<String>>

    /** [count] is -1 for no value. */
    @JvmStatic external fun recordingEncoderArgs(
        handle: Long,
        output: String,
        width: Int,
        first: Int,
        count: Int,
        tenBits: Boolean,
        video: Array<String>,
        soundList: String?,
    ): Array<String>

    @JvmStatic external fun recordingSoundList(handle: Long): String

    /** -1 for a square stream. */
    @JvmStatic external fun recordingBandOffset(handle: Long, lensWidth: Int, lensHeight: Int): Int

    /** A pointer to a new video stitcher. [width] and [scaledLensSize] are -1 for no value. */
    @JvmStatic external fun videoNew(
        recording: Long,
        lensSize: Int,
        width: Int,
        scaledLensSize: Int,
        smallCopy: Boolean,
        tenBits: Boolean,
        seamFlow: Boolean,
        colorFusion: Boolean,
        seamModel: String?,
        seamMix: Boolean,
        gpuOff: Boolean,
    ): Long

    @JvmStatic external fun videoFree(handle: Long)

    @JvmStatic external fun liveNew(recording: Long, lensSize: Int, smallCopy: Boolean): Long

    @JvmStatic external fun liveNewPhoto(file: Long, lensSize: Int): Long

    @JvmStatic external fun liveFree(handle: Long)

    /** 3 values for each direction, 5 values for each point. */
    @JvmStatic external fun livePoints(handle: Long, n: Int, directions: FloatArray): FloatArray

    /** The width and the height of an output frame, then the bytes of an input frame and of an output frame. */
    @JvmStatic external fun videoSizes(handle: Long): IntArray

    @JvmStatic external fun videoGpu(handle: Long): String?

    @JvmStatic external fun videoGpuReason(handle: Long): String?

    @JvmStatic external fun videoPush(handle: Long, frame: ByteArray): ByteArray?

    @JvmStatic external fun videoFinish(handle: Long): ByteArray?

    @JvmStatic external fun videoFrame(handle: Long, n: Int, frame: ByteArray): ByteArray

    @JvmStatic external fun videoSeek(handle: Long, n: Int)

    @JvmStatic external fun addSphericalMetadata(input: String, output: String)

    /** The values for [cameraFiles]. */
    @JvmStatic external fun groupFiles(paths: Array<String>): IntArray

    /** The values for [lensStreams]. */
    @JvmStatic external fun lensStreams(path: String, secondLens: String?): DoubleArray

    @JvmStatic external fun addPhotoMetadata(jpeg: ByteArray, sourcePath: String): ByteArray

    @JvmStatic external fun viewDirections(yaw: Double, pitch: Double, fov: Double, aspect: Double, columns: Int, rows: Int): FloatArray

    /** `Int.MIN_VALUE` for null. */
    @JvmStatic external fun cameraUtcOffsetMinutes(localTime: String, utcUnixSeconds: Long): Int

    @JvmStatic external fun ffmpegFilter(): String

    /** Android only: reads the trailer from a file descriptor. The bridge keeps its own duplicate. */
    @JvmStatic external fun openFd(fd: Int, gpuOff: Boolean): Long

    /** Android only: stitches [source] into [output] (both `ARGB_8888`, the same size), without a copy. */
    @JvmStatic external fun stitchBitmap(handle: Long, source: Any, output: Any)
}

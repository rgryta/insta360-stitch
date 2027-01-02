package eu.gryta.insta360stitch

/** Gets the bands of [Insta360File.stitchPhotoBands]. */
fun interface PhotoBandHandler {
    /**
     * [band] has the output rows from [firstRow]. The handler can keep the array. An exception stops the stitch and
     * goes to the caller of `stitchPhotoBands`.
     */
    @Throws(IOException::class)
    fun onBand(firstRow: Int, band: ByteArray)
}

/** Checks the band size here, thus the message is the same on all platforms. */
internal fun requireRowsPerBand(rows: Int) = require(rows > 0) { "invalid argument: rowsPerBand must be 1 or more, it is $rows" }

/**
 * An Insta360 .insp or .insv file. The open operation reads its trailer and calculates the level rotation one time.
 * The file holds native memory: close it after use (`use {}` in Kotlin, try-with-resources in Java).
 */
expect class Insta360File : AutoCloseable {
    /** Is `true` if the library supports the calibration, the lens guard and the IMU data. */
    val stitchable: Boolean

    /** The reason why the library cannot stitch the file, or null. */
    val unsupportedReason: String?

    /** The time on the camera clock when the camera made the file, as `YYYYMMDDhhmmss`. */
    val localTime: String?

    /** The name of the camera, for example `Insta360 X5`, or null if the file does not have it. */
    val camera: String?

    /**
     * The name of the recording mode, as Insta360 Studio has it: for example `VIDEO_NORMAL`, `VIDEO_TIMESHIFT`,
     * `PHOTO_NORMAL` or `PHOTO_HDR`. Null if the file has no mode, or one that this library does not know.
     */
    val recordingMode: String?

    /**
     * The name of the lens guard or accessory, as Insta360 Studio has it: for example `Protect_A` (the standard lens
     * guard), `Protect_S` (the premium lens guard), `DivingWater` or `Filter_ND16`. Null without an accessory, and for
     * one that this library does not know: [offsetState] has its number.
     */
    val accessory: String?

    /** The number of the lens guard or accessory: 0 = none, 4 = standard guard, 5 = premium guard. See [accessory]. */
    val offsetState: Int

    /**
     * The UTC time at the start of a video, in ms from 1970-01-01, from the clock of the camera. Null for a photo, and for
     * many videos of the X3 and the older cameras: they do not have it.
     */
    val startTimeMs: Long?

    /** Is `true` for an HDR video, and for a photo of an HDR bracket. */
    val isHdr: Boolean

    /**
     * Is `true` for a `PUREVIDEO` (night) recording: the camera already filters its noise in time.
     */
    val isPureVideo: Boolean

    /**
     * Is `true` when Insta360 Studio denoises this video. Studio does not denoise a video that the camera chip already filtered in time (`mctf_process_type` 2).
     */
    val studioDenoises: Boolean

    /** Is `true` when Insta360 Studio removes the purple fringes of this video: the camera asks for it. See [Defringer]. */
    val studioDefringes: Boolean

    /** Is `true` for a TimeShift (hyperlapse) recording. */
    val isTimeShift: Boolean

    /** Is `true` for a Bullet Time recording. */
    val isBulletTime: Boolean

    /** The highlight marks that the user set during the recording, in ms from the first frame. */
    val highlightsMs: List<Double>

    /**
     * The GPS track of the recording, one point for each second. Empty if the file has no GPS data. [smooth] smooths
     * the positions as Insta360 Studio.
     */
    fun gpsTrack(smooth: Boolean): List<GpsPoint>

    /** [gpsTrack] with the smooth positions. */
    fun gpsTrack(): List<GpsPoint>

    /**
     * The GPS track as the text of a GPX file, as "Export GPX file" of Insta360 Studio, or null if the file has no GPS
     * data. [smooth] is as in [gpsTrack].
     */
    fun gpx(smooth: Boolean): String?

    /** [gpx] with the smooth positions. */
    fun gpx(): String?

    /** The ISO that was set by hand on the camera, or null for auto exposure (the camera does not write the ISO then). */
    val iso: Int?

    /** The width and height of the preview, or null if the trailer has no preview. */
    val previewSize: Size?

    /** Gives the small equirectangular preview that the camera stitched. */
    suspend fun preview(): PreviewImage

    /**
     * Stitches the decoded raw pixels of the photo into an equirectangular image.
     * The two lenses are side by side (`width = 2 * height`). The output has the same size and channels (1 to 4).
     * @throws IllegalArgumentException if the size of [raw] is not `width * height * channels`.
     */
    suspend fun stitchPhoto(raw: ByteArray, width: Int, height: Int, channels: Int): ByteArray

    /**
     * Stitches only the output rows [firstRow] to `firstRow + rows - 1` of the photo.
     * Use it to stitch a photo in parts, for example to show progress or to limit memory.
     * The other arguments are the same as for [stitchPhoto].
     * To stitch all the rows of a photo in parts, use [stitchPhotoBands]: it is faster.
     */
    suspend fun stitchPhotoBand(raw: ByteArray, width: Int, height: Int, channels: Int, firstRow: Int, rows: Int): ByteArray

    /**
     * Stitches the full photo and gives it to [onBand] in bands of [rowsPerBand] rows, from the top to the bottom. The
     * last band can be shorter. Use it to write a photo without the full output in memory, or to show progress.
     * The handler runs on a background thread, one band at a time. It must not close the file, and it must not
     * wait for another thread that uses the file. After a cancel, it gets no more bands.
     * The other arguments are the same as for [stitchPhoto].
     */
    suspend fun stitchPhotoBands(raw: ByteArray, width: Int, height: Int, channels: Int, rowsPerBand: Int, onBand: PhotoBandHandler)

    /**
     * Merges the photos of an HDR bracket (3 or more exposures) and stitches the result, as Insta360 Studio. Use the
     * file of the first photo of the bracket: the output has the level of that photo.
     * [exposures] has the decoded RGB pixels (3 channels) of each photo, in any order. The output has the size of one
     * photo.
     * @throws Insta360UnsupportedException for a bracket of 2 photos.
     */
    suspend fun stitchBracket(exposures: List<ByteArray>, width: Int, height: Int): ByteArray

    /**
     * Makes a live view of a photo, with one frame (0). [lensSize] is the height of the photo in the file. For a video,
     * use [Recording.liveView].
     * @throws Insta360UnsupportedException if the library cannot stitch the photo.
     */
    fun liveView(lensSize: Int): LiveView

    /** Frees the native memory. A call after `close()` throws `IllegalStateException`. A second `close()` does nothing. */
    override fun close()

    companion object {
        /**
         * Reads the trailer. It reads only the records that the stitcher needs, and not the image or video data.
         * [gpu] is the use of the GPU for a full photo. [diveCase] is for a photo of the X4 in its dive case: null is
         * [DiveCase.UNDERWATER].
         * @throws IOException if the read fails.
         * @throws Insta360UnsupportedException if the file has no trailer that the library can read.
         */
        suspend fun open(path: String, gpu: GpuMode = GpuMode.AUTO, diveCase: DiveCase? = null): Insta360File
    }
}

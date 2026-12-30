package eu.gryta.insta360stitch

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.asExecutor
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executor

/** The executor of the `...Async` forms without an `Executor` argument. */
internal val defaultExecutor: Executor = Dispatchers.IO.asExecutor()

/**
 * The part of [Insta360File] that the JVM and Android share. Do not use this class directly.
 *
 * An Insta360 .insp or .insv file. The open operation reads its trailer and calculates the level rotation one time.
 * The file holds native memory: close it after use (`use {}` in Kotlin, try-with-resources in Java). If you do not
 * close it, a `Cleaner` frees the memory after the garbage collector finds the file.
 *
 * Java: each slow operation has a blocking form (for example `stitchPhoto`) and a `CompletableFuture` form
 * (`stitchPhotoAsync`). Kotlin: use the `suspend` forms (`open`, `stitchPhoto`, ...); the `...Blocking` and
 * `...Async` forms are for Java.
 */
abstract class Insta360FileBase internal constructor(value: Long) : AutoCloseable {
    internal val handle = NativeHandle(value)
    private val cleanable = cleaner.register(this, handle)

    @get:JvmName("isStitchable")
    val stitchable: Boolean get() = handle.use { Native.unsupportedReason(it) == null }
    val unsupportedReason: String? get() = handle.use { Native.unsupportedReason(it) }
    val localTime: String? get() = handle.use { Native.localTime(it) }
    val camera: String? get() = handle.use { Native.camera(it) }
    val recordingMode: String? get() = handle.use { Native.recordingMode(it) }
    val offsetState: Int get() = handle.use { Native.offsetState(it) }
    val isPureVideo: Boolean get() = handle.use { Native.isPureVideo(it) }
    val studioDenoises: Boolean get() = handle.use { Native.studioDenoises(it) }
    val studioDefringes: Boolean get() = handle.use { Native.studioDefringes(it) }
    val isTimeShift: Boolean get() = handle.use { Native.isTimeShift(it) }
    val isBulletTime: Boolean get() = handle.use { Native.isBulletTime(it) }
    val highlightsMs: List<Double> get() = handle.use { Native.highlightsMs(it) }.asList()

    fun gpsTrack(smooth: Boolean): List<GpsPoint> = gpsPoints(handle.use { Native.gpsTrack(it, smooth) })
    fun gpsTrack(): List<GpsPoint> = gpsTrack(true)
    fun gpx(smooth: Boolean): String? = handle.use { Native.gpx(it, smooth) }
    fun gpx(): String? = gpx(true)

    val iso: Int? get() = handle.use { Native.iso(it) }.takeIf { it > 0 }

    /**
     * The name of the GPU that stitched the last full photo, or null when the processor stitched it or before the
     * first full photo. A band (`stitchPhotoBand`) is stitched on the processor, except a band of all rows (a full photo).
     */
    val photoGpu: String? get() = handle.use { Native.photoGpu(it) }

    /**
     * Why the processor stitched the last full photo (no GPU, a photo that the GPU cannot stitch,
     * [GpuMode.OFF] or `INSTA360_STITCH_NO_GPU`), or null when a GPU stitched it or before the first full photo.
     */
    val photoGpuReason: String? get() = handle.use { Native.photoGpuReason(it) }

    /**
     * The denoise setting of Insta360 Studio for this video, for `Denoiser(width, height, strength, settings)`.
     * [lensSize] is the width of a lens stream of the file, [fps] its frame rate. The setting follows the recording
     * mode, the frame size and the ISO.
     */
    fun denoiseSettings(lensSize: Int, fps: Double): DenoiseSettings =
        handle.use { Native.denoiseSettings(it, lensSize, fps) }.let { DenoiseSettings(it[0], it[1].toInt()) }
    val previewSize: Size? get() = handle.use { Native.previewSize(it) }?.let { Size(it[0], it[1]) }

    @JvmSynthetic
    suspend fun preview(): PreviewImage = withContext(Dispatchers.IO) { previewBlocking() }

    /** Gives the small equirectangular preview that the camera stitched. */
    @JvmName("preview")
    @Throws(IOException::class)
    fun previewBlocking(): PreviewImage = handle.use {
        val size = IntArray(2)
        val rgb = Native.preview(it, size)
        PreviewImage(size[0], size[1], rgb)
    }

    @JvmOverloads
    fun previewAsync(executor: Executor = defaultExecutor): CompletableFuture<PreviewImage> =
        CompletableFuture.supplyAsync({ previewBlocking() }, executor)

    @JvmSynthetic
    suspend fun stitchPhoto(raw: ByteArray, width: Int, height: Int, channels: Int): ByteArray =
        withContext(Dispatchers.IO) { stitchPhotoBlocking(raw, width, height, channels) }

    /** See the `suspend` form. */
    @JvmName("stitchPhoto")
    fun stitchPhotoBlocking(raw: ByteArray, width: Int, height: Int, channels: Int): ByteArray =
        handle.use { Native.stitch(it, raw, width, height, channels, 0, height) }

    @JvmOverloads
    fun stitchPhotoAsync(
        raw: ByteArray,
        width: Int,
        height: Int,
        channels: Int,
        executor: Executor = defaultExecutor,
    ): CompletableFuture<ByteArray> =
        CompletableFuture.supplyAsync({ stitchPhotoBlocking(raw, width, height, channels) }, executor)

    @JvmSynthetic
    suspend fun stitchPhotoBand(
        raw: ByteArray,
        width: Int,
        height: Int,
        channels: Int,
        firstRow: Int,
        rows: Int,
    ): ByteArray = withContext(Dispatchers.IO) { stitchPhotoBandBlocking(raw, width, height, channels, firstRow, rows) }

    /** See the `suspend` form. */
    @JvmName("stitchPhotoBand")
    @Throws(IOException::class)
    fun stitchPhotoBandBlocking(raw: ByteArray, width: Int, height: Int, channels: Int, firstRow: Int, rows: Int): ByteArray =
        handle.use { Native.stitch(it, raw, width, height, channels, firstRow, rows) }

    @JvmOverloads
    fun stitchPhotoBandAsync(
        raw: ByteArray,
        width: Int,
        height: Int,
        channels: Int,
        firstRow: Int,
        rows: Int,
        executor: Executor = defaultExecutor,
    ): CompletableFuture<ByteArray> =
        CompletableFuture.supplyAsync({ stitchPhotoBandBlocking(raw, width, height, channels, firstRow, rows) }, executor)

    @JvmSynthetic
    suspend fun stitchPhotoBands(
        raw: ByteArray,
        width: Int,
        height: Int,
        channels: Int,
        rowsPerBand: Int,
        onBand: PhotoBandHandler,
    ): Unit = withContext(Dispatchers.IO) {
        stitchPhotoBandsBlocking(raw, width, height, channels, rowsPerBand) { firstRow, band ->
            // After a cancel, the handler gets no more bands.
            ensureActive()
            onBand.onBand(firstRow, band)
        }
    }

    /** See the `suspend` form. The handler runs on the thread of this call. */
    @JvmName("stitchPhotoBands")
    @Throws(IOException::class)
    fun stitchPhotoBandsBlocking(
        raw: ByteArray,
        width: Int,
        height: Int,
        channels: Int,
        rowsPerBand: Int,
        onBand: PhotoBandHandler,
    ) {
        requireRowsPerBand(rowsPerBand)
        handle.use { Native.stitchBands(it, raw, width, height, channels, rowsPerBand, onBand) }
    }

    @JvmOverloads
    fun stitchPhotoBandsAsync(
        raw: ByteArray,
        width: Int,
        height: Int,
        channels: Int,
        rowsPerBand: Int,
        onBand: PhotoBandHandler,
        executor: Executor = defaultExecutor,
    ): CompletableFuture<Void?> =
        CompletableFuture.runAsync({ stitchPhotoBandsBlocking(raw, width, height, channels, rowsPerBand, onBand) }, executor)

    @JvmSynthetic
    suspend fun stitchBracket(exposures: List<ByteArray>, width: Int, height: Int): ByteArray =
        withContext(Dispatchers.IO) { stitchBracketBlocking(exposures, width, height) }

    /** See the `suspend` form. */
    @JvmName("stitchBracket")
    fun stitchBracketBlocking(exposures: List<ByteArray>, width: Int, height: Int): ByteArray =
        handle.use { Native.stitchBracket(it, exposures.toTypedArray(), width, height) }

    @JvmOverloads
    fun stitchBracketAsync(
        exposures: List<ByteArray>,
        width: Int,
        height: Int,
        executor: Executor = defaultExecutor,
    ): CompletableFuture<ByteArray> =
        CompletableFuture.supplyAsync({ stitchBracketBlocking(exposures, width, height) }, executor)

    @JvmSynthetic
    suspend fun videoMaps(lensWidth: Int, lensHeight: Int): VideoMaps = videoMaps(lensWidth, lensHeight, null)

    @JvmSynthetic
    suspend fun videoMaps(lensWidth: Int, lensHeight: Int, width: Int?): VideoMaps =
        withContext(Dispatchers.IO) { videoMapsBlocking(lensWidth, lensHeight, width) }

    /** See the `suspend` form. Java: `videoMaps(lensWidth, lensHeight)` uses the default width. */
    @JvmName("videoMaps")
    @JvmOverloads
    fun videoMapsBlocking(lensWidth: Int, lensHeight: Int, width: Int? = null): VideoMaps {
        // -1 is the default width in the bridge. A negative width from the caller is an error there.
        require(width != -1) { "invalid argument: width must not be negative, it is -1" }
        return handle.use {
            val size = IntArray(2)
            val (x0, y0, x1, y1, mask) = Native.videoMaps(it, lensWidth, lensHeight, width ?: -1, size)
            VideoMaps(size[0], size[1], x0, y0, x1, y1, mask)
        }
    }

    @JvmOverloads
    fun videoMapsAsync(
        lensWidth: Int,
        lensHeight: Int,
        width: Int? = null,
        executor: Executor = defaultExecutor,
    ): CompletableFuture<VideoMaps> =
        CompletableFuture.supplyAsync({ videoMapsBlocking(lensWidth, lensHeight, width) }, executor)

    /**
     * Makes a live view of a photo, with one frame (0). [lensSize] is the height of the photo in the file. For a video,
     * use [Recording.liveView].
     * @throws Insta360UnsupportedException if the library cannot stitch the photo.
     */
    fun liveView(lensSize: Int): LiveView = LiveView(handle.use { Native.liveNewPhoto(it, lensSize) })

    /** Frees the native memory. It waits for the calls that run. A second `close()` does nothing. */
    override fun close() {
        handle.checkNotInACall()
        cleanable.clean()
    }
}

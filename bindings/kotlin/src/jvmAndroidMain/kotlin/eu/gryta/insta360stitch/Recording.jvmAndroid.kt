package eu.gryta.insta360stitch

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.lang.ref.Reference
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executor

/** See the common class. Java: each slow operation has a blocking form and a `CompletableFuture` form (`openAsync`). */
actual class Recording private constructor(value: Long) : AutoCloseable {
    private val handle = NativeHandle(value, "recording", Native::recordingFree)
    private val cleanable = cleaner.register(this, handle)
    private val info = RecordingInfo(handle.use(Native::recordingInfo))

    actual val frameCount: Int get() = info.frameCount
    actual val partFrames: List<Int> get() = info.partFrames
    actual val fileTimes: Boolean get() = info.fileTimes
    actual val first: Int get() = info.first
    actual val count: Int get() = info.count
    actual val toEnd: Boolean get() = info.toEnd
    actual val bulletTimeCut: IntRange? get() = info.bulletTimeCut
    actual val notes: List<String> = handle.use { notes { index -> Native.recordingNote(it, index) } }

    actual fun bandOffset(lensWidth: Int, lensHeight: Int): Int? =
        handle.use { Native.recordingBandOffset(it, lensWidth, lensHeight) }.takeIf { it >= 0 }

    @JvmSynthetic
    actual suspend fun videoStitcher(lensSize: Int, options: VideoStitcherOptions): VideoStitcher =
        createOnIo { videoStitcherBlocking(lensSize, options) }

    /** See the `suspend` form. */
    @JvmName("videoStitcher")
    @JvmOverloads
    @Throws(IOException::class)
    fun videoStitcherBlocking(lensSize: Int, options: VideoStitcherOptions = VideoStitcherOptions()): VideoStitcher =
        with(options) {
            val (width, scaledLensSize) = width.orNoValue("width") to scaledLensSize.orNoValue("scaledLensSize")
            VideoStitcher(
                handle.use {
                    Native.videoNew(
                        it, lensSize, width, scaledLensSize, smallCopy, tenBits, seamFlow, colorFusion, seamModel, seamMix,
                        gpu == GpuMode.OFF,
                    )
                },
            )
        }

    /** If the future is cancelled, the start continues to its end, and the new video stitcher is closed. */
    @JvmOverloads
    fun videoStitcherAsync(
        lensSize: Int,
        options: VideoStitcherOptions = VideoStitcherOptions(),
        executor: Executor = defaultExecutor,
    ): CompletableFuture<VideoStitcher> = createAsync(executor) { videoStitcherBlocking(lensSize, options) }

    /** See [LiveView]. [lensSize] is the size of the lens streams in the file, [smallCopy] is for an `.lrv`. */
    fun liveView(lensSize: Int, smallCopy: Boolean = false): LiveView =
        LiveView(handle.use { Native.liveNew(it, lensSize, smallCopy) })

    /** Frees the native memory. It waits for the calls that run. A second `close()` does nothing. */
    actual override fun close() = cleanable.clean()

    actual companion object {
        @JvmSynthetic
        actual suspend fun open(parts: List<RecordingPart>, fps: Double, options: RecordingOptions): Recording =
            createOnIo { openBlocking(parts, fps, options) }

        /** See the `suspend` form. */
        @JvmStatic
        @JvmName("open")
        @JvmOverloads
        @Throws(IOException::class)
        fun openBlocking(parts: List<RecordingPart>, fps: Double, options: RecordingOptions = RecordingOptions()): Recording =
            try {
                with(options) {
                    Recording(
                        Native.recordingOpen(
                            Array(parts.size) { parts[it].path }, IntArray(parts.size) { parts[it].frameCount },
                            Array(parts.size) { parts[it].secondLens }, fps, stabilization?.option, rollingShutter,
                            start.orNoValue("start"), end.orNoValue("end"), cameraTrim, bulletTimeView,
                        ),
                    )
                }
            } finally {
                // See RecordingPart.openFiles. Not only `parts`: R8 removes a field that nobody reads.
                parts.forEach { Reference.reachabilityFence(it.openFiles) }
            }

        /** If the future is cancelled, the read continues to its end, and the new recording is closed. */
        @JvmStatic
        @JvmOverloads
        fun openAsync(
            parts: List<RecordingPart>,
            fps: Double,
            options: RecordingOptions = RecordingOptions(),
            executor: Executor = defaultExecutor,
        ): CompletableFuture<Recording> = createAsync(executor) { openBlocking(parts, fps, options) }
    }
}

/** Where the lens pictures show the directions of a view, to draw it without a stitched frame. */
class LiveView internal constructor(value: Long) : AutoCloseable {
    private val handle = NativeHandle(value, "live view", Native::liveFree)
    private val cleanable = cleaner.register(this, handle)

    /**
     * For frame [n] of the range and each direction (x right, y up, z to the centre of the stitched picture): x and y in
     * lens 0, x and y in lens 1 (0 to 1 from the top left corner), and the weight of lens 0.
     */
    fun points(n: Int, directions: FloatArray): FloatArray = handle.use { Native.livePoints(it, n, directions) }

    override fun close() = cleanable.clean()
}

/**
 * See the common class. Java: each operation has a blocking form (`push`) and a `CompletableFuture` form (`pushAsync`).
 * `push`, `finish` and `frame` throw [IOException] if the GPU stops during the stitch. Then close this object and make a new one.
 */
actual class VideoStitcher internal constructor(value: Long) : AutoCloseable {
    private val handle = NativeHandle(value, "video stitcher", Native::videoFree)
    private val cleanable = cleaner.register(this, handle)
    private val sizes = handle.use(Native::videoSizes)

    actual val width: Int get() = sizes[0]
    actual val height: Int get() = sizes[1]
    actual val inputFrameBytes: Int get() = sizes[2]
    actual val outputFrameBytes: Int get() = sizes[3]

    /** The name of the GPU that stitches the frames, or null when the processor stitches them. */
    val gpu: String? = handle.use(Native::videoGpu)

    /** Why the processor stitches the frames, or null when a GPU stitches them. */
    val gpuReason: String? = handle.use(Native::videoGpuReason)

    @JvmSynthetic
    actual suspend fun push(frame: ByteArray): ByteArray? = withContext(Dispatchers.IO) { pushBlocking(frame) }

    /** See the `suspend` form. */
    @JvmName("push")
    @Throws(IOException::class)
    fun pushBlocking(frame: ByteArray): ByteArray? = handle.useAlone { Native.videoPush(it, frame) }

    @JvmOverloads
    fun pushAsync(frame: ByteArray, executor: Executor = defaultExecutor): CompletableFuture<ByteArray?> =
        CompletableFuture.supplyAsync({ pushBlocking(frame) }, executor)

    @JvmSynthetic
    actual suspend fun finish(): ByteArray? = withContext(Dispatchers.IO) { finishBlocking() }

    /** See the `suspend` form. */
    @JvmName("finish")
    @Throws(IOException::class)
    fun finishBlocking(): ByteArray? = handle.useAlone(Native::videoFinish)

    @JvmOverloads
    fun finishAsync(executor: Executor = defaultExecutor): CompletableFuture<ByteArray?> =
        CompletableFuture.supplyAsync({ finishBlocking() }, executor)

    @JvmSynthetic
    actual suspend fun frame(n: Int, frame: ByteArray): ByteArray = withContext(Dispatchers.IO) { frameBlocking(n, frame) }

    /** See the `suspend` form. */
    @JvmName("frame")
    @Throws(IOException::class)
    fun frameBlocking(n: Int, frame: ByteArray): ByteArray = handle.useAlone { Native.videoFrame(it, n, frame) }

    @JvmOverloads
    fun frameAsync(n: Int, frame: ByteArray, executor: Executor = defaultExecutor): CompletableFuture<ByteArray> =
        CompletableFuture.supplyAsync({ frameBlocking(n, frame) }, executor)

    actual fun seek(n: Int) = handle.useAlone { Native.videoSeek(it, n) }

    /** Frees the native memory. It waits for the call that runs. A second `close()` does nothing. */
    actual override fun close() = cleanable.clean()
}

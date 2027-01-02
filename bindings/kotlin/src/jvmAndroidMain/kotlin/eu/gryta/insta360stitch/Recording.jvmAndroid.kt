package eu.gryta.insta360stitch

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.lang.ref.Reference
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executor

/**
 * The options of [Recording.decoderArgs]. Java: use the constructor without arguments and the setters.
 *
 * @property scaledLensSize ffmpeg makes the lens pictures smaller: the same value as [VideoStitcherOptions.scaledLensSize].
 * @property tenBits the frames have 10 bits, not 8: the same value as [VideoStitcherOptions.tenBits].
 * @property hwaccel the value of `-hwaccel`.
 * @property threads the threads for each lens stream. With null, ffmpeg decides.
 * @property args more input options.
 */
class DecoderOptions(
    var scaledLensSize: Int? = null,
    var tenBits: Boolean = false,
    var hwaccel: String? = null,
    var threads: Int? = null,
    var args: List<String> = emptyList(),
)

/**
 * The options of [Recording.encoderArgs]. Java: use the constructor without arguments and the setters.
 *
 * @property first the first frame, from the start of the range.
 * @property count the number of frames. null is the frames to the end of the range.
 * @property tenBits the frames have 10 bits, not 8. Without it, a video of such frames is noise, with no error.
 * @property video the options of the video codec, for example `-c:v libx264 -crf 20`, one element for each word. More output
 *   options are possible here, for example `-an` for a video without sound. If there are none, the codec is libx264, or
 *   libx265 for 10 bits. Else give the codec also: without it, ffmpeg selects one. HEVC gets `-tag:v hvc1` before them.
 * @property soundList the file with the text of [Recording.soundList], for a recording of more than one file.
 */
class EncoderOptions(
    var first: Int = 0,
    var count: Int? = null,
    var tenBits: Boolean = false,
    var video: List<String> = emptyList(),
    var soundList: String? = null,
)

/**
 * One run of ffmpeg, which writes frames for the stitcher to its standard output. [args] are the arguments without the name
 * of the program. [frameCount] is the number of frames that it gives. A damaged file can give fewer.
 */
@JvmRecord
data class DecoderRun(val args: List<String>, val frameCount: Int)

/** See the common class. Java: each slow operation has a blocking form and a `CompletableFuture` form (`openAsync`). */
actual class Recording private constructor(value: Long) : AutoCloseable {
    private val handle = NativeHandle(value, "recording", Native::recordingFree)
    private val cleanable = cleaner.register(this, handle)
    private val info = RecordingInfo(handle.use(Native::recordingInfo))
    private val format = handle.use(Native::recordingStreams).asList()

    actual val fps: Double get() = format[0]
    actual val streams: LensStreams? = format.drop(1).ifEmpty { null }?.let(::lensStreams)
    actual val frameCount: Int get() = info.frameCount
    actual val partFrames: List<Int> get() = info.partFrames
    actual val fileTimes: Boolean get() = info.fileTimes
    actual val first: Int get() = info.first
    actual val count: Int get() = info.count
    actual val toEnd: Boolean get() = info.toEnd
    actual val bulletTimeCut: IntRange? get() = info.bulletTimeCut
    actual val notes: List<String> = handle.use { notes { index -> Native.recordingNote(it, index) } }

    actual val highlightsMs: List<Double> = handle.use(Native::recordingHighlightsMs).asList()

    actual fun gpsTrack(smooth: Boolean): List<GpsPoint> = gpsPoints(handle.use { Native.recordingGpsTrack(it, smooth) })
    actual fun gpsTrack(): List<GpsPoint> = gpsTrack(true)
    actual fun gpx(smooth: Boolean): String? = handle.use { Native.recordingGpx(it, smooth) }
    actual fun gpx(): String? = gpx(true)

    /**
     * The arguments of ffmpeg (5.1 or later) that give [count] frames from the frame [first] of the range to the stitcher.
     * Without them, all the frames of the range. A recording of more than one file needs one run after the other. For a
     * [first] that is not 0, call [VideoStitcher.seek] with it before the first `push`: else each frame gets the rotation of
     * another frame.
     * @throws IllegalArgumentException if the frames are not in the range, or an option is wrong.
     * @throws Insta360UnsupportedException if the header of a file does not have the lens streams.
     */
    @JvmOverloads
    fun decoderArgs(first: Int = 0, count: Int? = null, options: DecoderOptions = DecoderOptions()): List<DecoderRun> {
        val frameCounts = IntArray(partFrames.size)
        val runs = with(options) {
            val (size, threads) = scaledLensSize.orNoValue("scaledLensSize") to threads.orNoValue("threads")
            val (frames, args) = count.orNoValue("count") to args.toTypedArray()
            handle.use { Native.recordingDecoderArgs(it, first, frames, size, tenBits, hwaccel, threads, args, frameCounts) }
        }
        return runs.mapIndexed { i, args -> DecoderRun(args.asList(), frameCounts[i]) }
    }

    /**
     * The arguments of ffmpeg (5.1 or later) that make the MP4 file [output] from the stitched frames on its standard input.
     * [width] is the width of the frames. The video gets the sound, the date and the colour tags of the recording. For the 360
     * degree metadata, call [addSphericalMetadata] after it.
     * @throws IllegalArgumentException if [output] is a file of the recording, or an option is wrong.
     * @throws Insta360UnsupportedException if the header of a file does not have the lens streams.
     */
    @JvmOverloads
    fun encoderArgs(output: String, width: Int, options: EncoderOptions = EncoderOptions()): List<String> = with(options) {
        val (count, video) = count.orNoValue("count") to video.toTypedArray()
        handle.use { Native.recordingEncoderArgs(it, output, width, first, count, tenBits, video, soundList) }.asList()
    }

    /**
     * The text of the file for [EncoderOptions.soundList]: it joins the sound of the files. It has the full paths of the files.
     * @throws IOException if the read of a file fails.
     * @throws Insta360UnsupportedException if the header of a file does not have the lens streams.
     */
    @JvmSynthetic
    suspend fun soundList(): String = withContext(Dispatchers.IO) { soundListBlocking() }

    /** See the `suspend` form. */
    @JvmName("soundList")
    @Throws(IOException::class)
    fun soundListBlocking(): String = handle.use(Native::recordingSoundList)

    @JvmOverloads
    fun soundListAsync(executor: Executor = defaultExecutor): CompletableFuture<String> =
        CompletableFuture.supplyAsync({ soundListBlocking() }, executor)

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

    actual fun liveView(lensSize: Int, smallCopy: Boolean): LiveView = LiveView(handle.use { Native.liveNew(it, lensSize, smallCopy) })
    actual fun liveView(lensSize: Int): LiveView = liveView(lensSize, false)

    /** Frees the native memory. It waits for the calls that run. A second `close()` does nothing. */
    actual override fun close() = cleanable.clean()

    actual companion object {
        @JvmSynthetic
        actual suspend fun open(parts: List<RecordingPart>, fps: Double?, options: RecordingOptions): Recording =
            createOnIo { openBlocking(parts, fps, options) }

        /** See the `suspend` form. */
        @JvmStatic
        @JvmName("open")
        @JvmOverloads
        @Throws(IOException::class)
        fun openBlocking(parts: List<RecordingPart>, fps: Double? = null, options: RecordingOptions = RecordingOptions()): Recording =
            try {
                with(options) {
                    Recording(
                        Native.recordingOpen(
                            Array(parts.size) { parts[it].path }, IntArray(parts.size) { parts[it].frameCount.orNoValue("frameCount") },
                            Array(parts.size) { parts[it].secondLens }, fps.orNoValue("fps"), stabilization?.option, rollingShutter,
                            start.orNoValue("start"), end.orNoValue("end"), cameraTrim, bulletTimeView, diveCase?.option,
                        ),
                    )
                }
            } finally {
                // See RecordingPart.openFiles. Not only `parts`: R8 removes a field that nobody reads.
                parts.forEach { Reference.reachabilityFence(it.openFiles) }
            }

        /** For Java, which does not change an `int` such as 30 to a `Double`. */
        @JvmStatic
        @JvmName("open")
        @JvmOverloads
        @Throws(IOException::class)
        fun openBlocking(parts: List<RecordingPart>, fps: Double, options: RecordingOptions = RecordingOptions()): Recording =
            openBlocking(parts, fps as Double?, options)

        /** If the future is cancelled, the read continues to its end, and the new recording is closed. */
        @JvmStatic
        @JvmOverloads
        fun openAsync(
            parts: List<RecordingPart>,
            fps: Double? = null,
            options: RecordingOptions = RecordingOptions(),
            executor: Executor = defaultExecutor,
        ): CompletableFuture<Recording> = createAsync(executor) { openBlocking(parts, fps, options) }

        /** See [openBlocking] with a `double`. */
        @JvmStatic
        @JvmOverloads
        fun openAsync(
            parts: List<RecordingPart>,
            fps: Double,
            options: RecordingOptions = RecordingOptions(),
            executor: Executor = defaultExecutor,
        ): CompletableFuture<Recording> = openAsync(parts, fps as Double?, options, executor)
    }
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

package eu.gryta.insta360stitch

import cnames.structs.I360Recording
import cnames.structs.I360Video
import eu.gryta.insta360stitch.cinterop.I360Buffer
import eu.gryta.insta360stitch.cinterop.I360RecordingOptions
import eu.gryta.insta360stitch.cinterop.I360RecordingPart
import eu.gryta.insta360stitch.cinterop.I360VideoOptions
import eu.gryta.insta360stitch.cinterop.I360_OK
import eu.gryta.insta360stitch.cinterop.i360_buffer_free
import eu.gryta.insta360stitch.cinterop.i360_live_new
import eu.gryta.insta360stitch.cinterop.i360_recording_band_offset
import eu.gryta.insta360stitch.cinterop.i360_recording_free
import eu.gryta.insta360stitch.cinterop.i360_recording_gps_track
import eu.gryta.insta360stitch.cinterop.i360_recording_gpx
import eu.gryta.insta360stitch.cinterop.i360_recording_highlights_ms
import eu.gryta.insta360stitch.cinterop.i360_recording_info
import eu.gryta.insta360stitch.cinterop.i360_recording_note
import eu.gryta.insta360stitch.cinterop.i360_recording_open
import eu.gryta.insta360stitch.cinterop.i360_recording_streams
import eu.gryta.insta360stitch.cinterop.i360_video_finish
import eu.gryta.insta360stitch.cinterop.i360_video_frame
import eu.gryta.insta360stitch.cinterop.i360_video_free
import eu.gryta.insta360stitch.cinterop.i360_video_new
import eu.gryta.insta360stitch.cinterop.i360_video_push
import eu.gryta.insta360stitch.cinterop.i360_video_seek
import eu.gryta.insta360stitch.cinterop.i360_video_sizes
import kotlinx.cinterop.ByteVar
import kotlinx.cinterop.CPointer
import kotlinx.cinterop.CPointerVar
import kotlinx.cinterop.ExperimentalForeignApi
import kotlinx.cinterop.IntVar
import kotlinx.cinterop.addressOf
import kotlinx.cinterop.alloc
import kotlinx.cinterop.allocArray
import kotlinx.cinterop.convert
import kotlinx.cinterop.cstr
import kotlinx.cinterop.get
import kotlinx.cinterop.ptr
import kotlinx.cinterop.readValue
import kotlinx.cinterop.reinterpret
import kotlinx.cinterop.usePinned
import kotlinx.cinterop.value
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.IO
import kotlinx.coroutines.withContext
import kotlin.experimental.ExperimentalNativeApi
import kotlin.native.ref.Cleaner
import kotlin.native.ref.createCleaner

/** Asks [read] for the number of values, then for the values. */
@OptIn(ExperimentalForeignApi::class)
private inline fun ints(read: (CPointer<IntVar>?, ULong) -> ULong): IntArray {
    val values = IntArray(read(null, 0u).toInt())
    if (values.isNotEmpty()) values.usePinned { read(it.addressOf(0), values.size.convert()) }
    return values
}

@OptIn(ExperimentalForeignApi::class, ExperimentalNativeApi::class)
actual class Recording private constructor(recording: CPointer<I360Recording>) : AutoCloseable {
    private val handle = NativeHandle(recording, "recording") { i360_recording_free(it) }

    @Suppress("unused") // Frees the native recording when the caller does not close it.
    private val cleaner: Cleaner = createCleaner(handle) { it.release() }
    private val info = RecordingInfo(handle.use { ints { out, size -> i360_recording_info(it, out, size) } })
    private val format = handle.use { doubles { out, size -> i360_recording_streams(it, out, size) } }.asList()

    actual val fps: Double get() = format[0]
    actual val streams: LensStreams? = format.drop(1).ifEmpty { null }?.let { lensStreams(it) }
    actual val frameCount: Int get() = info.frameCount
    actual val partFrames: List<Int> get() = info.partFrames
    actual val fileTimes: Boolean get() = info.fileTimes
    actual val first: Int get() = info.first
    actual val count: Int get() = info.count
    actual val toEnd: Boolean get() = info.toEnd
    actual val bulletTimeCut: IntRange? get() = info.bulletTimeCut
    actual val notes: List<String> = handle.use { notes { index -> i360_recording_note(it, index).takeString() } }

    actual val highlightsMs: List<Double> =
        handle.use { doubles { out, size -> i360_recording_highlights_ms(it, out, size) } }.asList()

    actual fun gpsTrack(smooth: Boolean): List<GpsPoint> =
        gpsPoints(handle.use { doubles { out, size -> i360_recording_gps_track(it, smooth, out, size) } })

    actual fun gpsTrack(): List<GpsPoint> = gpsTrack(true)

    @Throws(Exception::class)
    actual fun gpx(smooth: Boolean): String? =
        handle.use { recording -> text { out, error -> i360_recording_gpx(recording, smooth, out, error) } }

    @Throws(Exception::class)
    actual fun gpx(): String? = gpx(true)

    @Throws(Exception::class)
    actual fun bandOffset(lensWidth: Int, lensHeight: Int): Int? = handle.use { recording ->
        checked { error ->
            val row = alloc<IntVar>()
            val status = i360_recording_band_offset(recording, lensWidth, lensHeight, row.ptr, error)
            status to if (status == I360_OK) row.value else -1
        }
    }.takeIf { it >= 0 }

    @Throws(Exception::class)
    actual suspend fun videoStitcher(lensSize: Int, options: VideoStitcherOptions): VideoStitcher =
        createOnIo {
            val video = handle.use { recording ->
                checked { error ->
                    val native = alloc<I360VideoOptions>()
                    native.seam_model = options.seamModel?.cstr?.getPointer(this)
                    native.width = options.width.orNoValue("width")
                    native.scaled_lens_size = options.scaledLensSize.orNoValue("scaledLensSize")
                    native.small_copy = options.smallCopy
                    native.ten_bits = options.tenBits
                    native.seam_flow = options.seamFlow
                    native.color_fusion = options.colorFusion
                    native.seam_mix = options.seamMix
                    val out = alloc<CPointerVar<I360Video>>()
                    val status = i360_video_new(recording, lensSize, native.ptr, out.ptr, error)
                    status to if (status == I360_OK) out.value else null
                }
            }
            VideoStitcher(video!!)
        }

    @Throws(Exception::class)
    actual fun liveView(lensSize: Int, smallCopy: Boolean): LiveView = handle.use { recording ->
        liveView { out, error -> i360_live_new(recording, lensSize, smallCopy, out, error) }
    }

    @Throws(Exception::class)
    actual fun liveView(lensSize: Int): LiveView = liveView(lensSize, false)

    actual override fun close() = handle.free()

    actual companion object {
        @Throws(Exception::class)
        actual suspend fun open(parts: List<RecordingPart>, fps: Double?, options: RecordingOptions): Recording =
            createOnIo {
                val recording = checked { error ->
                    // One more element: a list without parts then gives no null pointer.
                    val files = allocArray<I360RecordingPart>(parts.size + 1)
                    parts.forEachIndexed { i, part ->
                        files[i].path = part.path.cstr.getPointer(this)
                        files[i].frame_count = part.frameCount.orNoValue("frameCount")
                        files[i].second_lens = part.secondLens?.cstr?.getPointer(this)
                    }
                    val native = alloc<I360RecordingOptions>()
                    native.stabilization = options.stabilization?.option?.cstr?.getPointer(this)
                    native.dive_case = options.diveCase?.option?.cstr?.getPointer(this)
                    native.start = options.start.orNoValue("start")
                    native.end = options.end.orNoValue("end")
                    native.rolling_shutter = options.rollingShutter
                    native.camera_trim = options.cameraTrim
                    native.bullet_time_view = options.bulletTimeView
                    val out = alloc<CPointerVar<I360Recording>>()
                    val status = i360_recording_open(files, parts.size.convert(), fps.orNoValue("fps"), native.ptr, out.ptr, error)
                    status to if (status == I360_OK) out.value else null
                }
                Recording(recording!!)
            }
    }
}

@OptIn(ExperimentalForeignApi::class, ExperimentalNativeApi::class)
actual class VideoStitcher internal constructor(video: CPointer<I360Video>) : AutoCloseable {
    private val handle = NativeHandle(video, "video stitcher") { i360_video_free(it) }

    @Suppress("unused") // Frees the native video stitcher when the caller does not close it.
    private val cleaner: Cleaner = createCleaner(handle) { it.release() }
    private val sizes = handle.use { ints { out, size -> i360_video_sizes(it, out, size) } }

    actual val width: Int get() = sizes[0]
    actual val height: Int get() = sizes[1]
    actual val inputFrameBytes: Int get() = sizes[2]
    actual val outputFrameBytes: Int get() = sizes[3]

    /** Runs [call] alone and copies the frame that it writes, or gives null when there is none. */
    private suspend fun step(
        call: (CPointer<I360Video>, CPointer<I360Buffer>, CPointer<CPointerVar<ByteVar>>) -> Int,
    ): ByteArray? = withContext(Dispatchers.IO) {
        handle.useAlone { video ->
            checked { error ->
                val out = alloc<I360Buffer>()
                val status = call(video, out.ptr, error)
                val frame = if (status == I360_OK && out.data != null) {
                    out.bytes().also { i360_buffer_free(out.readValue()) }
                } else {
                    null
                }
                status to frame
            }
        }
    }

    @Throws(Exception::class)
    actual suspend fun push(frame: ByteArray): ByteArray? = step { video, out, error ->
        frame.pinned { i360_video_push(video, it?.reinterpret(), frame.size.convert(), out, error) }
    }

    @Throws(Exception::class)
    actual suspend fun finish(): ByteArray? = step { video, out, error -> i360_video_finish(video, out, error) }

    @Throws(Exception::class)
    actual suspend fun frame(n: Int, frame: ByteArray): ByteArray = step { video, out, error ->
        frame.pinned { i360_video_frame(video, n, it?.reinterpret(), frame.size.convert(), out, error) }
    }!!

    @Throws(Exception::class)
    actual fun seek(n: Int) = handle.useAlone { video -> checked { error -> i360_video_seek(video, n, error) to Unit } }

    actual override fun close() = handle.free()
}

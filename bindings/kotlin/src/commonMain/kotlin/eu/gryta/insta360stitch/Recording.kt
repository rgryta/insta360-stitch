package eu.gryta.insta360stitch

import kotlin.jvm.JvmOverloads

/**
 * A file of a recording. The camera splits a long recording into more files.
 *
 * @param path the .insv or .lrv file. When each lens has its own file (X3, ONE X2, ONE X): the `_00_` file.
 * @param frameCount the number of frames of the video stream. For two streams, the smaller number. null is the number from the
 *   header of the file.
 * @param secondLens the `_10_` file with lens 1, when each lens has its own file.
 */
data class RecordingPart @JvmOverloads constructor(
    val path: String,
    val frameCount: Int? = null,
    val secondLens: String? = null,
) {
    /** Android: the open files of the paths. Without a reference, the garbage collector can close them. */
    internal var openFiles: Any? = null
}

/**
 * [LOCK]: a level horizon and a fixed view direction. [FOLLOW]: a level horizon, and the view turns with the camera.
 * [OFF]: the video turns and tilts with the camera.
 */
enum class Stabilization { LOCK, FOLLOW, OFF }

/**
 * The options of [Recording.open]. The default is that of Insta360 Studio. Java: use the constructor without
 * arguments and the setters.
 *
 * @property stabilization null is [Stabilization.FOLLOW] for a TimeShift, else [Stabilization.LOCK].
 * @property rollingShutter corrects the rolling shutter.
 * @property start the start of the time range in seconds. The first frame is at 0.
 * @property end the end of the time range in seconds.
 * @property cameraTrim cuts an end without a time as Studio: the trim that the camera wrote, and the part of a Bullet
 *   Time clip where the camera turns.
 * @property bulletTimeView the rotations of the Bullet Time view: the centre of the picture looks along the stick. Only
 *   for a Bullet Time clip. Use it without [VideoStitcherOptions.seamFlow].
 * @property diveCase for a recording of the X4 in its dive case: null is [DiveCase.UNDERWATER], and [Recording.notes] then
 *   tells it.
 */
class RecordingOptions(
    var stabilization: Stabilization? = null,
    var rollingShutter: Boolean = true,
    var start: Double? = null,
    var end: Double? = null,
    var cameraTrim: Boolean = true,
    var bulletTimeView: Boolean = false,
    var diveCase: DiveCase? = null,
)

/**
 * The options of [Recording.videoStitcher]. The default is that of the CLI without denoise. Java: use the constructor
 * without arguments and the setters.
 *
 * @property width the width of the output, a multiple of 4. null is two times the size of the lens streams.
 * @property scaledLensSize the size of the lens pictures, when you scale them before the stitch.
 * @property smallCopy the file is a small copy of the camera (.lrv).
 * @property tenBits a sample has 10 bits in two bytes, the low byte first (`yuv420p10le`).
 * @property seamFlow aligns the two lenses at the seam.
 * @property colorFusion matches the colours of the two lenses at the seam.
 * @property seamModel makes the seam flow with a neural network: `builtin` is that of this library, another value is the
 *   path of an ONNX file. With null, the seam flow is the DIS flow. It has no effect without [seamFlow].
 * @property seamMix mixes the flow of [seamModel] with the DIS flow.
 * @property gpu the use of the GPU. On iOS, the processor stitches the frames.
 */
class VideoStitcherOptions(
    var width: Int? = null,
    var scaledLensSize: Int? = null,
    var smallCopy: Boolean = false,
    var tenBits: Boolean = false,
    var seamFlow: Boolean = true,
    var colorFusion: Boolean = true,
    var seamModel: String? = null,
    var seamMix: Boolean = false,
    var gpu: GpuMode = GpuMode.AUTO,
)

/**
 * The camera data of a video recording of one or more files: the frames that Insta360 Studio keeps, and the rotation of
 * each one. [videoStitcher] stitches them.
 *
 * Output frame n of the recording is at the time n / fps. When the camera did not write a frame, show the frame before
 * it, as the filter `fps` of ffmpeg does.
 *
 * It holds native memory: close it after use. A [VideoStitcher] does not need it. The values stay after `close()`.
 */
expect class Recording : AutoCloseable {
    /** The frame rate of the output. */
    val fps: Double

    /**
     * The lens streams of the first file. The other files have the same picture size and frame rate. Null if the header of
     * the file does not have them.
     */
    val streams: LensStreams?

    /** The number of output frames of the whole recording. */
    val frameCount: Int

    /** The number of output frames of each file. If a file has fewer frames, repeat its last frame. */
    val partFrames: List<Int>

    /**
     * Is `false` if the frame times in the files are not usable. Each frame of the files is then one output frame: do
     * not use the filter `fps` of ffmpeg.
     */
    val fileTimes: Boolean

    /** The first output frame of the range. Give the video stitcher the [count] frames from this frame. */
    val first: Int

    /** The number of frames of the range. */
    val count: Int

    /** Is `true` if the range goes to the end of the recording, and no option or cut asked for its end. */
    val toEnd: Boolean

    /** The first and the last frame of the cut of a Bullet Time clip, or null. */
    val bulletTimeCut: IntRange?

    /** What is not as usual with this recording, for the user. */
    val notes: List<String>

    /**
     * The highlight marks of the user in all the files, in ms of the output from the start of the recording: output frame n
     * is at n / fps, also when the range starts later. [Insta360File.highlightsMs] gives the time of the recording instead: a
     * TimeShift or a timelapse is much shorter in the output.
     */
    val highlightsMs: List<Double>

    /** The GPS track of all the files, see [Insta360File.gpsTrack]. */
    fun gpsTrack(smooth: Boolean): List<GpsPoint>

    /** [gpsTrack] with the smooth positions. */
    fun gpsTrack(): List<GpsPoint>

    /** The GPS track of all the files as the text of a GPX file, see [Insta360File.gpx]. */
    fun gpx(smooth: Boolean): String?

    /** [gpx] with the smooth positions. */
    fun gpx(): String?

    /**
     * The row at which a lens stream of [lensWidth] x [lensHeight] goes in a square of [lensWidth] x [lensWidth], or
     * null for a square stream. Bullet Time has streams with half the height: pad each one with the filter `pad` of
     * ffmpeg before the stitch.
     */
    fun bandOffset(lensWidth: Int, lensHeight: Int): Int?

    /**
     * Makes a stitcher for the frames of the range. [lensSize] is the size of the lens streams in the file. The start
     * of the GPU can take seconds.
     * @throws IllegalArgumentException if an option is wrong.
     * @throws Insta360UnsupportedException if the file has no lens data for this [lensSize].
     * @throws IOException if the file of the seam model cannot be read.
     */
    suspend fun videoStitcher(lensSize: Int, options: VideoStitcherOptions = VideoStitcherOptions()): VideoStitcher

    /**
     * Makes a live view of the frames of the range, for a player. [lensSize] is the size of the lens streams in the file.
     * [smallCopy]: the file is a small copy of the camera (.lrv).
     * @throws Insta360UnsupportedException if the file has no lens data for this [lensSize].
     */
    fun liveView(lensSize: Int, smallCopy: Boolean): LiveView

    /** [liveView] for the file of the recording. */
    fun liveView(lensSize: Int): LiveView

    /** Frees the native memory. A call after `close()` throws `IllegalStateException`. A second `close()` does nothing. */
    override fun close()

    companion object {
        /**
         * Reads the frame times and the motion data of the files. [fps] is the frame rate of the video streams. null is the
         * frame rate from the header of the first file.
         * @throws IOException if the read fails.
         * @throws Insta360UnsupportedException if the library cannot stitch the video, or if the header of a file does not
         *   have a value that is null here.
         * @throws IllegalArgumentException if the files are not parts of one recording, or an option is wrong.
         */
        suspend fun open(parts: List<RecordingPart>, fps: Double? = null, options: RecordingOptions = RecordingOptions()): Recording
    }
}

/**
 * Stitches the frames of a video, from [Recording.videoStitcher]. Push the decoded frames in order and take the stitched
 * frames in the same order.
 *
 * An input frame is planar YUV 4:2:0 in full range, with the two lens pictures stacked (lens 0 on top): the samples of
 * Y, then U, then V. An output frame has the same form.
 *
 * The calls must be one after the other, because the frames have an order: a call during another call throws
 * `IllegalStateException`. The stitcher holds native memory: close it after use.
 */
expect class VideoStitcher : AutoCloseable {
    /** The width of an output frame. */
    val width: Int

    /** The height of an output frame. */
    val height: Int

    /** The number of bytes of an input frame. */
    val inputFrameBytes: Int

    /** The number of bytes of an output frame. */
    val outputFrameBytes: Int

    /**
     * Adds the next frame. Gives the next stitched frame when one is ready, else null: the first one comes with the
     * fourth frame (without the seam flow, with the first), or one frame later on the GPU.
     * @throws IllegalArgumentException if [frame] does not have [inputFrameBytes] bytes, or after the last frame.
     */
    suspend fun push(frame: ByteArray): ByteArray?

    /** Gives the next stitched frame after the last frame has been pushed, or null when there is none. Call it until it gives null. */
    suspend fun finish(): ByteArray?

    /**
     * Stitches frame [n] of the range at once, for a jump. It does not change the sequence of [push]. The seam can be a
     * little different, because the seam flow does not use the frames near it and the colour fusion does not use the
     * frames before it. To follow a drag, switch [VideoStitcherOptions.seamFlow] off: it needs most of the time.
     */
    suspend fun frame(n: Int, frame: ByteArray): ByteArray

    /**
     * Starts the sequence again: the next [push] is frame [n] of the range. The frames that did not come out are lost.
     * It can wait for the GPU: do not call it on the main thread of an app.
     */
    fun seek(n: Int)

    /**
     * Frees the native memory. A call after `close()` throws `IllegalStateException`. A second `close()` does nothing.
     * It waits for a running call and for the GPU: do not call it on the main thread of an app.
     */
    override fun close()
}

/** The numbers of a recording from the bridge (`RecordingHandle::info` in `native/src/video.rs`). */
internal class RecordingInfo(private val values: IntArray) {
    val frameCount: Int get() = values[0]
    val first: Int get() = values[1]
    val count: Int get() = values[2]
    val fileTimes: Boolean get() = values[3] != 0
    val toEnd: Boolean get() = values[4] != 0
    val bulletTimeCut: IntRange? get() = if (values[5] < 0) null else values[5]..values[6]
    val partFrames: List<Int> get() = values.drop(7)
}

/** The messages of the bridge: [note] gives null after the last one. */
internal fun notes(note: (Int) -> String?): List<String> = generateSequence(0) { it + 1 }.map(note).takeWhile { it != null }.filterNotNull().toList()

/** A size for the bridge, where -1 is no value. */
internal fun Int?.orNoValue(name: String): Int {
    require(this == null || this >= 0) { "invalid argument: $name must not be negative, it is $this" }
    return this ?: -1
}

/** A time or a frame rate for the bridge, where NaN is no value. */
internal fun Double?.orNoValue(name: String): Double {
    require(this?.isNaN() != true) { "invalid argument: $name is not a number" }
    return this ?: Double.NaN
}

/** The name of the option in the bridge. */
internal val Stabilization.option: String get() = name.lowercase()

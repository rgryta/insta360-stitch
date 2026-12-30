package eu.gryta.insta360stitch

// The value types are Java records on the JVM and Android, thus they are expect classes here.

/**
 * The use of the GPU, as "Image Processing Acceleration" in Insta360 Studio. [AUTO] uses the GPU when there is one, and
 * the processor when the GPU cannot do the work. [OFF] always uses the processor. On iOS, the processor does the work.
 */
enum class GpuMode { AUTO, OFF }

/** A width and a height in pixels. */
expect class Size(width: Int, height: Int) {
    val width: Int
    val height: Int
}

/**
 * A point of the GPS track. [timeMs] is the UTC time in ms from 1970-01-01. [latitude] (+ north) and [longitude]
 * (+ east) are in degrees, [altitude] is in metres.
 */
expect class GpsPoint(timeMs: Long, latitude: Double, longitude: Double, altitude: Double) {
    val timeMs: Long
    val latitude: Double
    val longitude: Double
    val altitude: Double
}

/** The points of the flat array of the bridge: 4 values for each point. */
internal fun gpsPoints(values: DoubleArray): List<GpsPoint> =
    values.asList().chunked(4) { (time, latitude, longitude, altitude) -> GpsPoint(time.toLong(), latitude, longitude, altitude) }

/**
 * A file of a recording or a shot, from [groupFiles].
 *
 * [path] is the file with the camera data: open this one. [secondLens] is the file with lens 1, when each lens has its own
 * file (X3, ONE X2, ONE X). [smallCopy] is the small copy that the camera writes next to a video.
 */
expect class CameraFile(path: String, secondLens: String?, smallCopy: String?) {
    val path: String
    val secondLens: String?
    val smallCopy: String?
}

/** The groups from the values of the bridge: the group, then the places in [paths] of the three files (-1: none). */
internal fun cameraFiles(paths: List<String>, values: IntArray): List<List<CameraFile>> =
    values.asList().chunked(4).groupBy({ it[0] }) { (_, path, secondLens, smallCopy) ->
        CameraFile(paths[path], paths.getOrNull(secondLens), paths.getOrNull(smallCopy))
    }.values.toList()

/**
 * The lens streams of a video of the camera, from the header of its file. See [lensStreams].
 *
 * - [size]: the width of the picture of one lens in the file.
 * - [height]: the height of the picture of one lens. It is less than [size] for a Bullet Time clip (see
 *   [Recording.bandOffset]).
 * - [sideBySide]: one stream has the two lenses side by side, lens 0 on the left: a small copy, or a recording of the ONE X
 *   with 50 frames/s. Else each lens has its own stream.
 * - [rate]: the frame rate as a fraction, for example 30000 and 1001. A slow-motion clip has that of the camera.
 * - [fps]: the frame rate as a number.
 * - [frameCount]: the number of frames that the two lenses have.
 * - [fullRange]: the values go from 0 to 255. Else they go from 16 to 235: change them before the stitch.
 * - [tenBits]: the samples have 10 bits, not 8.
 * - [startS]: the time (s) of the first picture. It is 0 for a file of the camera, but a program that cut the file can leave
 *   a time with only sound before it.
 * - [smallCopy]: the lens pictures are those of a small copy (.lrv).
 */
expect class LensStreams(
    size: Int,
    height: Int,
    sideBySide: Boolean,
    rate: Pair<Long, Long>,
    fps: Double,
    frameCount: Int,
    fullRange: Boolean,
    tenBits: Boolean,
    startS: Double,
    smallCopy: Boolean,
) {
    val size: Int
    val height: Int
    val sideBySide: Boolean
    val rate: Pair<Long, Long>
    val fps: Double
    val frameCount: Int
    val fullRange: Boolean
    val tenBits: Boolean
    val startS: Double
    val smallCopy: Boolean
}

/** The lens streams from the values of the bridge (`stream_values` in `native/src/video.rs`). */
internal fun lensStreams(values: List<Double>): LensStreams = LensStreams(
    size = values[0].toInt(),
    height = values[1].toInt(),
    sideBySide = values[2] != 0.0,
    rate = values[3].toLong() to values[4].toLong(),
    fps = values[5],
    frameCount = values[6].toInt(),
    fullRange = values[7] != 0.0,
    tenBits = values[8] != 0.0,
    startS = values[9],
    smallCopy = values[10] != 0.0,
)

/** The preview that the camera stitched. [rgb] is packed RGB. `equals` compares the array by identity. */
expect class PreviewImage(width: Int, height: Int, rgb: ByteArray) {
    val width: Int
    val height: Int
    val rgb: ByteArray
}

/**
 * The remap planes for ffmpeg. The output is [width] x [height].
 * [x0], [y0], [x1] and [y1] are little-endian `u16` planes (`gray16le`); the value 65535 is outside that lens.
 * [mask] is the blend weight of lens 0 (`gray`). `equals` compares the arrays by identity.
 */
expect class VideoMaps(width: Int, height: Int, x0: ByteArray, y0: ByteArray, x1: ByteArray, y1: ByteArray, mask: ByteArray) {
    val width: Int
    val height: Int
    val x0: ByteArray
    val y0: ByteArray
    val x1: ByteArray
    val y1: ByteArray
    val mask: ByteArray
}

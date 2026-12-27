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

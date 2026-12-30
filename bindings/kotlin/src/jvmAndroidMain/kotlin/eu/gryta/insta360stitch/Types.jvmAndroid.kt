package eu.gryta.insta360stitch

@JvmRecord
actual data class Size actual constructor(actual val width: Int, actual val height: Int)

@JvmRecord
actual data class GpsPoint actual constructor(
    actual val timeMs: Long,
    actual val latitude: Double,
    actual val longitude: Double,
    actual val altitude: Double,
)

@JvmRecord
actual data class CameraFile actual constructor(
    actual val path: String,
    actual val secondLens: String?,
    actual val smallCopy: String?,
)

@JvmRecord
actual data class LensStreams actual constructor(
    actual val size: Int,
    actual val height: Int,
    actual val sideBySide: Boolean,
    actual val rate: Pair<Long, Long>,
    actual val fps: Double,
    actual val frameCount: Int,
    actual val fullRange: Boolean,
    actual val tenBits: Boolean,
    actual val startS: Double,
    actual val smallCopy: Boolean,
)

@JvmRecord
actual data class PreviewImage actual constructor(actual val width: Int, actual val height: Int, actual val rgb: ByteArray)

@JvmRecord
actual data class VideoMaps actual constructor(
    actual val width: Int,
    actual val height: Int,
    actual val x0: ByteArray,
    actual val y0: ByteArray,
    actual val x1: ByteArray,
    actual val y1: ByteArray,
    actual val mask: ByteArray,
)

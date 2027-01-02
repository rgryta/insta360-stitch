package eu.gryta.insta360stitch

// Made-up camera files, the same as in the tests of the Python package (`bindings/python/tests/test_binding.py`).

private const val OFFSET =
    "2_2645.947_2700.400_2678.170_0.717_0.092_89.898_2646.118_8071.690_2674.010_-1.108_0.204_90.231_10752_5376_1137"

// The calibrations of the core tests (`crates/insta360-stitch/tests`).
private const val OFFSET_V6 =
    "2_2.000000_4263.350_4264.290_2702.450_2676.740_0.664_0.009_89.927_0.000000_0.000000_0.000000_0.25607905_1.25865686_0.20002288_-4.78776312_0.00000000_-0.00101437_0.00006524_0.00924580_-0.00165139_-0.00489589_0.00112694_-0.00998045_0.00543739_10752_5376_113_2.000000_4266.190_4266.150_8069.100_2673.990_-1.126_0.323_90.198_0.000380_0.000027_-0.031672_0.25595978_1.21600473_0.49966684_-5.51673508_0.00000000_-0.00276896_-0.00022798_0.00035699_-0.00054427_0.00097417_0.00044130_0.01042031_0.00056042_10752_5376_113_394240"

/** The lens type of the v6 calibration of each newer camera. */
private val newerCameras = mapOf("Insta360 X4" to 71, "Insta360 X4 Air" to 131, "Insta360 X6" to 193)
private val olderCameras = mapOf(
    "Insta360 X3" to "2_2898.440_2982.220_2994.490_0.376_-0.067_90.866_2901.210_8926.540_2994.260_-0.107_0.024_89.756_11904_5952_2887",
    "Insta360 ONE X2" to "2_1482.285_1521.993_1521.620_0.000_0.000_180.000_1482.249_4551.465_1521.741_-0.082_0.129_0.502_6080_3040_3113",
    "Insta360 One2" to "2_1478.714_1524.114_1510.041_0.000_0.000_0.000_1484.618_4549.030_1528.669_0.058_-0.238_179.624_6080_3040_2323",
)

/** The name of each camera, and whether it writes a file for each lens. */
val cameras: Map<String, Boolean> = newerCameras.mapValues { false } + olderCameras.mapValues { true }

private fun littleEndian(value: Long, size: Int) = ByteArray(size) { (value shr 8 * it).toByte() }

private fun varint(value: Long): ByteArray =
    if (value < 0x80) byteArrayOf(value.toByte()) else byteArrayOf((value or 0x80).toByte()) + varint(value shr 7)

fun field(number: Int, value: Long): ByteArray = varint(number * 8L) + varint(value)

fun field(number: Int, value: ByteArray): ByteArray = varint(number * 8L + 2) + varint(value.size.toLong()) + value

private fun record(id: Long, payload: ByteArray) = payload + littleEndian(id, 2) + littleEndian(payload.size.toLong(), 4)

private fun List<ByteArray>.joined() = fold(ByteArray(0), ByteArray::plus)

/** Two samples of the X5, [start] and 1 ms later: the camera is level and does not turn. */
private fun imu(start: Long): ByteArray {
    val sample = listOf(32768L, 32768, 32768 - 1024, 32768, 32768, 32768).map { littleEndian(it, 2) }.joined()
    return List(2) { littleEndian(start + it * 1000, 8) + sample }.joined()
}

/** The same for the ONE X2 and the ONE X: the time in ms, the acceleration in g and the rotation. */
private val olderImu: ByteArray
    get() {
        val sample = listOf(0.0, 0.0, 1.0, 0.0, 0.0, 0.0).map { littleEndian(it.toRawBits(), 8) }.joined()
        return List(2) { littleEndian(7000L + it * 4, 8) + sample }.joined()
    }

/** A stand-in image, then a trailer with the calibration [offset], the motion data and the [extra] metadata. */
fun syntheticFile(extra: ByteArray = ByteArray(0), offset: String = OFFSET, imu: ByteArray = imu(1_000_000)): ByteArray {
    val metadata = field(5, offset.encodeToByteArray()) + field(7, 20260821105307) + extra
    val trailer = record(0x300, imu) + record(0x101, metadata) + ByteArray(72)
    littleEndian(trailer.size.toLong(), 4).copyInto(trailer, trailer.size - 78 + 38)
    "8db42d694ccc418790edff439fe026bf".encodeToByteArray().copyInto(trailer, trailer.size - 32)
    return "stand-in image".encodeToByteArray() + trailer
}

/** A part of a split X5 recording: its first frame is at [start] (µs) of the camera clock. */
fun syntheticPart(start: Long): ByteArray = syntheticFile(field(24, start), imu = imu(start))

/** [syntheticPart] with the header of a video before it: [tracks] video streams with [frames] frames at 30000/1001 fps. */
fun syntheticVideo(start: Long, frames: Int = 3, tracks: Int = 2, width: Int = 2880, height: Int = 2880): ByteArray {
    val entry = box("hvc1", ByteArray(24), u32(width shl 16 or height), ByteArray(50))
    val stbl = box("stbl", fullBox("stsd", u32(1), entry), fullBox("stts", u32(1), u32(frames), u32(1001)))
    val hdlr = fullBox("hdlr", ByteArray(4), "vide".encodeToByteArray(), ByteArray(13))
    val mdhd = fullBox("mdhd", ByteArray(8), u32(30_000), ByteArray(8))
    val trak = box("trak", box("mdia", mdhd, hdlr, box("minf", stbl)))
    return box("moov", *Array(tracks) { trak }) + syntheticPart(start)
}

/** A file of the camera [name], one of [cameras]. */
fun syntheticCamera(name: String, extra: ByteArray = ByteArray(0)): ByteArray {
    val metadata = field(2, name.encodeToByteArray()) + extra
    olderCameras[name]?.let { return syntheticFile(metadata, it, if (name == "Insta360 X3") imu(1_000_000) else olderImu) }
    val lensType = newerCameras.getValue(name)
    val v6 = field(111, OFFSET_V6.replace("_113_", "_${lensType}_").encodeToByteArray())
    return syntheticFile(metadata + v6, OFFSET.replace("_1137", "_${1024 + lensType}"))
}

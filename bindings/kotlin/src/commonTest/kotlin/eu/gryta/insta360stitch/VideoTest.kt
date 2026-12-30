package eu.gryta.insta360stitch

import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.delay
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withContext
import kotlin.math.abs
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Frame [n] of the video of `synthetic_video.yuv`, as `binding_frame` in the tests of the core makes it. */
fun videoFrame(size: Int, n: Int, tenBits: Boolean = false): ByteArray {
    val luma = 2 * size * size
    fun sample(k: Int) = if (k < luma) 40 + (k % size * 7 + k / size * 13 + n * 5) % 150 else 110 + ((k - luma) * 3 + n) % 30
    if (!tenBits) return ByteArray(luma * 3 / 2) { sample(it).toByte() }
    return ByteArray(luma * 3) { (sample(it / 2) * 4 + 1 shr it % 2 * 8).toByte() }
}

private suspend fun VideoStitcher.stitchAll(frames: List<ByteArray>): List<ByteArray> {
    val out = frames.mapNotNull { push(it) }.toMutableList()
    while (true) out.add(finish() ?: return out)
}

/** Processors can give a byte that is different by 1. */
private fun assertAlmostEquals(expected: ByteArray, actual: ByteArray) {
    assertEquals(expected.size, actual.size)
    val different = expected.indices.count { abs((expected[it].toInt() and 255) - (actual[it].toInt() and 255)) > 1 }
    assertTrue(different < 20, "$different bytes are different")
}

class VideoTest {
    private val path = tempFile("VID_1.insv", SYNTHETIC_VIDEO)

    private suspend fun recording(options: RecordingOptions = RecordingOptions()) =
        Recording.open(listOf(RecordingPart(path, 3)), 10.0, options)

    @Test
    fun stitchesAVideoAsTheCoreWithTheDefaultAndWithTheOtherOptions() = runTest {
        recording().use { recording ->
            assertEquals(listOf(3, 0, 3), listOf(recording.frameCount, recording.first, recording.count))
            assertEquals(listOf(3), recording.partFrames)
            assertEquals(listOf(true, true), listOf(recording.fileTimes, recording.toEnd))
            assertNull(recording.bulletTimeCut)
            assertEquals(listOf("the file does not have the time of all frames"), recording.notes.map { it.substringBefore(',') })
            val other = VideoStitcherOptions(
                width = 64, scaledLensSize = 32, smallCopy = true, tenBits = true, seamModel = "builtin", seamMix = true,
                gpu = GpuMode.OFF,
            )
            val stitched = listOf(64 to VideoStitcherOptions(gpu = GpuMode.OFF), 32 to other).flatMap { (size, options) ->
                recording.videoStitcher(64, options).use { video ->
                    assertEquals(listOf(2 * size, size), listOf(video.width, video.height))
                    val frames = List(3) { videoFrame(size, it, options.tenBits) }
                    assertEquals(frames[0].size, video.inputFrameBytes)
                    video.stitchAll(frames).also { out -> assertEquals(List(3) { video.outputFrameBytes }, out.map { it.size }) }
                }
            }
            assertAlmostEquals(SYNTHETIC_VIDEO_FRAMES, stitched.reduce(ByteArray::plus))
        }
    }

    @Test
    fun eachOptionOfAVideoChangesTheFrames() = runTest {
        val frame = videoFrame(64, 2)
        suspend fun stitched(recordingOptions: RecordingOptions, options: VideoStitcherOptions) =
            recording(recordingOptions).use { recording ->
                recording.videoStitcher(64, options.apply { gpu = GpuMode.OFF }).use { it.frame(recording.count - 1, frame) }
            }
        val usual = stitched(RecordingOptions(), VideoStitcherOptions())
        for (options in listOf(RecordingOptions(stabilization = Stabilization.OFF), RecordingOptions(start = 0.0, end = 0.1))) {
            assertFalse(usual.contentEquals(stitched(options, VideoStitcherOptions())))
        }
        for (options in listOf(
            VideoStitcherOptions(seamFlow = false),
            VideoStitcherOptions(colorFusion = false),
            VideoStitcherOptions(seamModel = "builtin"),
            VideoStitcherOptions(smallCopy = true),
        )) {
            assertFalse(usual.contentEquals(stitched(RecordingOptions(), options)))
        }
    }

    @Test
    fun eachOptionOfABulletTimeRecordingDoesItsWork() = runTest {
        val picture = videoFrame(64, 0)
        val file = tempFile("VID_4.insv", SYNTHETIC_BULLET_TIME)

        // The values of the recording, and its frame 120.
        suspend fun stitched(options: RecordingOptions = RecordingOptions()) =
            Recording.open(listOf(RecordingPart(file, 240)), 30.0, options).use { recording ->
                val frame = recording.videoStitcher(64, VideoStitcherOptions(gpu = GpuMode.OFF))
                    .use { it.frame(120 - recording.first, picture) }
                listOf(recording.first, recording.count, recording.toEnd, recording.bulletTimeCut) to frame
            }
        val (cut, usual) = stitched()
        assertEquals(listOf(65, 138, false, 65..202), cut)
        // Without the cut, frame 120 is the same.
        val (all, same) = stitched(RecordingOptions(cameraTrim = false))
        assertEquals(listOf(0, 240, true, null), all)
        assertContentEquals(usual, same)
        for (options in listOf(RecordingOptions(rollingShutter = false), RecordingOptions(bulletTimeView = true))) {
            val (values, frame) = stitched(options)
            assertEquals(cut, values)
            assertFalse(usual.contentEquals(frame))
        }
    }

    @Test
    fun stitchesAVideoOfEachCamera() = runTest {
        suspend fun stitched(part: RecordingPart) = Recording.open(listOf(part), 30.0).use { recording ->
            recording.videoStitcher(64, VideoStitcherOptions(gpu = GpuMode.OFF)).use { it.frame(0, videoFrame(64, 0)) }
        }
        val usual = stitched(RecordingPart(path, 1))
        for ((name, fileForEachLens) in cameras) {
            val file = tempFile("VID_2.insv", syntheticCamera(name))
            val frame = stitched(RecordingPart(file, 1, file.takeIf { fileForEachLens }))
            // The lenses of the camera, not those of the X5.
            assertTrue(frame.any { (it.toInt() and 255) > 100 } && !frame.contentEquals(usual), name)
        }
    }

    @Test
    fun aJumpDoesNotChangeTheSequenceAndASeekStartsItAgain() = runTest {
        val frames = List(3) { videoFrame(64, it) }
        // The video stitcher does not need the recording after its start.
        val video = recording().use { it.videoStitcher(64, VideoStitcherOptions(gpu = GpuMode.OFF)) }
        video.use {
            val expected = video.stitchAll(frames).reduce(ByteArray::plus)
            assertFailsWith<IllegalArgumentException> { video.push(frames[0]) }
            video.seek(0)
            assertNull(video.push(frames[0]))
            val jump = video.frame(2, frames[2])
            assertEquals(video.outputFrameBytes, jump.size)
            assertContentEquals(expected, video.stitchAll(frames.drop(1)).reduce(ByteArray::plus))
            assertContentEquals(jump, video.frame(2, frames[2]))
        }
    }

    @Test
    fun aRecordingJoinsItsPartsAndRefusesWrongFilesAndOptions() = runTest {
        fun part(start: Long) = RecordingPart(tempFile("VID_$start.insv", syntheticPart(start)), 3)
        val (first, second) = part(1_000_000) to part(1_300_000)
        Recording.open(listOf(first, second), 10.0, RecordingOptions(start = 0.2, end = 0.4)).use {
            assertEquals(listOf(2, false), listOf(it.first, it.toEnd))
        }
        val apart = assertFailsWith<IllegalArgumentException> { Recording.open(listOf(first, part(9_000_000)), 10.0) }
        assertTrue("VID_9000000" in apart.message!!, apart.message)
        for (missing in listOf(first.copy(secondLens = "/not/there.insv"), RecordingPart("/not/there.insv", 3))) {
            val error = assertFailsWith<IOException> { Recording.open(listOf(missing), 10.0) }
            assertTrue("there.insv" in error.message!!, error.message)
        }
        val noTrailer = RecordingPart(tempFile("a.insv", ByteArray(500)), 3)
        assertFailsWith<Insta360UnsupportedException> { Recording.open(listOf(noTrailer), 10.0) }
        for ((parts, options) in listOf(
            emptyList<RecordingPart>() to RecordingOptions(),
            listOf(first.copy(frameCount = -3)) to RecordingOptions(),
            listOf(first) to RecordingOptions(bulletTimeView = true),
            listOf(first) to RecordingOptions(start = Double.NaN),
            listOf(first) to RecordingOptions(end = Double.NaN),
        )) {
            assertFailsWith<IllegalArgumentException> { Recording.open(parts, 10.0, options) }
        }
        val joined = Recording.open(listOf(first, second), 10.0)
        assertEquals(listOf(6, 3, 3, 6), listOf(joined.frameCount) + joined.partFrames + joined.count)
        for (options in listOf(
            VideoStitcherOptions(seamMix = true),
            VideoStitcherOptions(width = 126),
            VideoStitcherOptions(width = -1),
            VideoStitcherOptions(scaledLensSize = -1),
        )) {
            assertFailsWith<IllegalArgumentException> { joined.videoStitcher(64, options) }
        }
        assertFailsWith<IllegalArgumentException> { joined.videoStitcher(-64) }
        assertFailsWith<IOException> { joined.videoStitcher(64, VideoStitcherOptions(seamModel = "/not/there.onnx")) }
        joined.videoStitcher(64).use { video ->
            assertFailsWith<IllegalArgumentException> { video.push(ByteArray(10)) }
            assertFailsWith<IllegalArgumentException> { video.push(ByteArray(0)) }
            assertFailsWith<IllegalArgumentException> { video.frame(6, videoFrame(64, 0)) }
            assertFailsWith<IllegalArgumentException> { video.frame(-1, videoFrame(64, 0)) }
            assertFailsWith<IllegalArgumentException> { video.seek(-1) }
        }
        joined.close()
        joined.close()
        assertEquals(6, joined.frameCount)
        assertFailsWith<IllegalStateException> { joined.videoStitcher(64) }
        assertFailsWith<IllegalStateException> { joined.bandOffset(64, 64) }
    }

    @Test
    fun givesTheLensPositionsOfALiveView() = runTest {
        fun assertNear(expected: List<Float>, points: List<Float>) =
            expected.zip(points).forEach { (want, got) -> assertTrue(abs(want - got) < 1e-3, "$got is not $want") }
        // To the centre of the stitched picture, to the opposite side, and to the seam on the right.
        val directions = floatArrayOf(0f, 0f, 1f, 0f, 0f, -2f, 1f, 0f, 0f)
        val video = recording().use { it.liveView(64) }
        var points = video.points(2, directions).asList()
        // Each lens shows its side alone.
        assertEquals(listOf(15f, 0f, 1f), listOf(points.size.toFloat(), points[4], points[9]))
        assertNear(listOf(0.5027f, 0.6437f, 0.5028f, 0.3693f), points.subList(2, 4) + points.subList(5, 7))
        val photo = Insta360File.open(tempFile("IMG_1.insp", SYNTHETIC_X5))
        photo.liveView(64).use { points = it.points(0, directions).asList() }
        assertEquals(listOf(0f, 1f), listOf(points[4], points[9]))
        // At the seam, the two lenses show the direction near their edge.
        assertNear(listOf(0.5109f, 0.0576f, 0.5075f, 0.0658f, 0.5f), points.subList(10, 15))
        assertEquals(0, video.points(0, FloatArray(0)).size)
        for (n in listOf(3, -1)) assertFailsWith<IllegalArgumentException> { video.points(n, directions) }
        assertFailsWith<IllegalArgumentException> { video.points(0, FloatArray(4)) }
        assertFailsWith<Insta360UnsupportedException> { photo.liveView(7) }
        assertFailsWith<IllegalArgumentException> { photo.liveView(-64) }
        recording().use { recording -> assertFailsWith<IllegalArgumentException> { recording.liveView(-64, true) } }
        photo.close()
        assertFailsWith<IllegalStateException> { photo.liveView(64) }
        video.close()
        video.close()
        assertFailsWith<IllegalStateException> { video.points(0, directions) }
    }

    @Test
    fun givesTheRowOfTheBandStreamsOfABulletTimeRecording() = runTest {
        // Field 27: the streams show the lower half of each lens. Field 26: the recording mode.
        val crop = listOf(5376L, 5376, 5312, 2656, 0, 1328).mapIndexed { i, value -> field(i + 1, value) }.reduce(ByteArray::plus)
        val file = tempFile("VID_3.insv", syntheticFile(field(27, crop) + field(26, field(1, 1))))
        Recording.open(listOf(RecordingPart(file, 3)), 10.0).use {
            assertEquals(1440, it.bandOffset(2880, 1440))
            assertNull(it.bandOffset(2880, 2880))
        }
        recording().use { recording ->
            assertFailsWith<Insta360UnsupportedException> { recording.bandOffset(64, 32) }
            assertFailsWith<IllegalArgumentException> { recording.bandOffset(64, -64) }
        }
    }

    @Test
    fun aCallDuringAnotherCallIsAnErrorAndCloseWaitsForTheCall() = runTest {
        val video = recording().use { it.videoStitcher(2048, VideoStitcherOptions(gpu = GpuMode.OFF)) }
        val frame = videoFrame(2048, 0)
        withContext(Dispatchers.Default) {
            val results = List(4) { async { runCatching { video.frame(0, frame) } } }.awaitAll()
            assertTrue(results.any { it.isSuccess })
            for (error in results.mapNotNull { it.exceptionOrNull() }) {
                assertTrue(error is IllegalStateException && "the previous call of the video stitcher" in error.message!!, "$error")
            }
            assertTrue(results.any { it.isFailure }, "no call was during another call: use a larger frame")
            val last = async(start = CoroutineStart.UNDISPATCHED) { video.frame(0, frame) }
            delay(20)
            assertFalse(last.isCompleted, "the call was complete before close(): use a larger frame")
            video.close()
            assertEquals(video.outputFrameBytes, last.await().size)
        }
        video.close()
        assertFailsWith<IllegalStateException> { video.frame(0, frame) }
        assertFailsWith<IllegalStateException> { video.finish() }
        assertFailsWith<IllegalStateException> { video.seek(0) }
    }
}

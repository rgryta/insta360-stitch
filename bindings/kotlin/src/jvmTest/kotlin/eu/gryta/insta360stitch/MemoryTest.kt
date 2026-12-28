package eu.gryta.insta360stitch

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith

class MemoryTest {
    @Test
    fun aFullHeapGivesAnOutOfMemoryError() {
        val options = VideoStitcherOptions(width = 8192, seamFlow = false, colorFusion = false, gpu = GpuMode.OFF)
        Recording.openBlocking(listOf(RecordingPart(tempFile("VID_1.insv", SYNTHETIC_VIDEO), 3)), 10.0).use { recording ->
            recording.videoStitcherBlocking(64, options).use { video ->
                val frame = videoFrame(64, 0)
                val full = mutableListOf<ByteArray>()
                try {
                    while (true) full += ByteArray(4 shl 20)
                } catch (_: OutOfMemoryError) {
                }
                // Space for the test, but not for the output frame of 50 MB.
                repeat(4) { full.removeLast() }
                assertFailsWith<OutOfMemoryError> { video.frameBlocking(0, frame) }
                full.clear()
                assertEquals(video.outputFrameBytes, video.frameBlocking(0, frame).size)
            }
        }
    }
}

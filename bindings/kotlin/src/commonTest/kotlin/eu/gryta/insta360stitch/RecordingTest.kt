package eu.gryta.insta360stitch

import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

class RecordingTest {
    // The values of tests/fixtures/make_synthetic_x5.py.
    @Test
    fun givesTheKindTheMarksAndTheGpsTrackOfARecording() = runTest {
        Insta360File.open(tempFile("VID_1.insv", SYNTHETIC_MARKS)).use { file ->
            assertEquals(listOf(true, false, true), listOf(file.isTimeShift, file.isBulletTime, file.studioDefringes))
            assertEquals(listOf(500.0, 3033.333), file.highlightsMs)
            val raw = file.gpsTrack(false)
            // The two entries before the start of the recording are not in the track.
            val expected = (2..4).map { GpsPoint(1_787_280_785_000 + it * 1000, -33.5 - it / 1024.0, 151.25, 12.5 + it) }
            assertEquals(expected, raw)
            // The filter of Studio is on by default. It keeps the times and moves the positions a little.
            val smooth = file.gpsTrack()
            assertEquals(raw.map { it.timeMs }, smooth.map { it.timeMs })
            assertNotEquals(raw, smooth)
            assertTrue("<trkpt lat=\"-33.501953125\" lon=\"151.25\">" in file.gpx(false)!!)
            assertNotEquals(file.gpx(false), file.gpx())
        }
        Insta360File.open(tempFile("IMG_1.insp", SYNTHETIC_X5)).use { file ->
            assertFalse(file.isTimeShift || file.isBulletTime || file.studioDefringes)
            assertTrue(file.highlightsMs.isEmpty() && file.gpsTrack().isEmpty())
            assertNull(file.gpx())
        }
    }

    @Test
    fun mergesAnHdrBracketAndStitchesIt() = runTest {
        fun photo(gain: Double) = ByteArray(128 * 64 * 3) { (it * 7 % 151 * gain).toInt().coerceAtMost(255).toByte() }
        val bracket = listOf(photo(1.0), photo(0.5), photo(1.6))
        Insta360File.open(tempFile("IMG_1.insp", SYNTHETIC_X5), GpuMode.OFF).use { file ->
            val hdr = file.stitchBracket(bracket, 128, 64)
            assertEquals(128 * 64 * 3, hdr.size)
            assertFalse(hdr.contentEquals(file.stitchPhoto(bracket[0], 128, 64, 3)))
            // The order of the photos does not change the result: the merge sorts them by their brightness.
            assertContentEquals(hdr, file.stitchBracket(bracket.reversed(), 128, 64))
            assertFailsWith<Insta360UnsupportedException> { file.stitchBracket(bracket.take(2), 128, 64) }
            assertFailsWith<IllegalArgumentException> { file.stitchBracket(emptyList(), 128, 64) }
            assertFailsWith<IllegalArgumentException> { file.stitchBracket(bracket, 128, -64) }
            for (wrong in listOf(ByteArray(9), ByteArray(0))) {
                assertFailsWith<IllegalArgumentException> { file.stitchBracket(bracket.take(2) + wrong, 128, 64) }
            }
        }
    }

    /** A white lamp on black with a blue ring: 256 x 128 pixels, planar YUV 4:2:0. */
    private fun lampFrame(tenBits: Boolean): ByteArray {
        val (w, h) = 256 to 128
        fun samples(step: Int, value: (Int) -> Int) =
            (0 until h step step).flatMap { y -> (0 until w step step).map { x -> value((x - 128) * (x - 128) + (y - 64) * (y - 64)) } }
        val ring = 400 until 625
        val frame = samples(1) { if (it < 400) 250 else 30 } + samples(2) { if (it in ring) 190 else 128 } +
            samples(2) { if (it in ring) 140 else 128 }
        if (!tenBits) return ByteArray(frame.size) { frame[it].toByte() }
        return ByteArray(frame.size * 2) { (frame[it / 2] * 4 shr it % 2 * 8).toByte() }
    }

    @Test
    fun theFringeFilterChangesOnlyTheColour() = runTest {
        for (tenBits in listOf(false, true)) {
            val frame = lampFrame(tenBits)
            val input = frame.copyOf()
            val luma = frame.size / 3 * 2
            val filter = Defringer(256, 128, tenBits)
            assertEquals(frame.size, filter.frameBytes)
            val out = filter.apply(frame)
            assertContentEquals(input, frame)
            assertContentEquals(frame.copyOf(luma), out.copyOf(luma))
            assertFalse(frame.contentEquals(out))
            assertFailsWith<IllegalArgumentException> { filter.apply(ByteArray(10)) }
            assertFailsWith<IllegalArgumentException> { filter.apply(ByteArray(0)) }
            filter.close()
            filter.close()
            assertFailsWith<IllegalStateException> { filter.apply(frame) }
        }
        assertFailsWith<IllegalArgumentException> { Defringer(255, 128) }
        assertFailsWith<IllegalArgumentException> { Defringer(-2, 128) }
        assertFailsWith<IllegalArgumentException> { Defringer(Int.MAX_VALUE - 1, Int.MAX_VALUE - 1) }
    }
}

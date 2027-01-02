package eu.gryta.insta360stitch

import kotlinx.coroutines.test.runTest
import kotlin.math.abs
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class FilesTest {
    @Test
    fun groupsTheFilesOfAFolder() {
        val (first, second, lens0, lens1) = listOf("01_100000_00_001", "01_100000_00_002", "02_100000_00_003", "02_100000_10_003")
            .map { "zdjęcia ✓/VID_202601$it.insv" }
        val small = "zdjęcia ✓/LRV_20260101_100000_01_001.lrv"
        assertEquals(
            listOf(listOf(CameraFile(first, null, small), CameraFile(second, null, null)), listOf(CameraFile(lens0, lens1, null))),
            groupFiles(listOf(lens1, small, "notes.txt", second, lens0, first)),
        )
        assertEquals(emptyList(), groupFiles(emptyList()))
    }

    @Test
    fun addsTheMetadataToAStitchedPhoto() = runTest {
        fun segment(marker: Int, data: ByteArray) =
            byteArrayOf(-1, marker.toByte(), (data.size + 2 shr 8).toByte(), (data.size + 2).toByte()) + data
        val start = byteArrayOf(-1, 0xd8.toByte())
        val pixels = segment(0xda, byteArrayOf(1)) + byteArrayOf(5, 6, 7, -1, 0xd9.toByte())
        // The size of the frame: 32 rows of 64 pixels.
        fun photo(width: Int) = start + segment(0xc0, byteArrayOf(8, 0, 32, 0, width.toByte(), 1, 1, 0x11, 0)) + pixels
        val exif = segment(0xe1, "Exif\u0000\u0000MM".encodeToByteArray())
        val source = tempFile("IMG_1.insp", start + exif + pixels)
        val out = addPhotoMetadata(photo(64), source)
        assertContentEquals(start + exif, out.copyOf(start.size + exif.size))
        assertContentEquals(photo(64).drop(2).toByteArray(), out.copyOfRange(out.size - photo(64).size + 2, out.size))
        assertTrue("GPano:FullPanoWidthPixels=\"64\"" in out.decodeToString())
        for (wrong in listOf(photo(63), ByteArray(0), "not a photo".encodeToByteArray())) {
            assertFailsWith<IllegalArgumentException> { addPhotoMetadata(wrong, source) }
        }
        val error = assertFailsWith<IOException> { addPhotoMetadata(photo(64), "/not/there.insp") }
        assertTrue("there.insp" in error.message!!, error.message)
    }

    @Test
    fun givesTheDirectionsOfAView() {
        val mesh = viewDirections(0.0, 0.0, 90.0, 2.0, 3, 5).asList()
        assertEquals(3 * 3 * 5, mesh.size)
        fun assertNear(expected: List<Float>, corner: Int) =
            expected.zip(mesh.subList(3 * corner, 3 * corner + 3)).forEach { (want, got) -> assertTrue(abs(want - got) < 1e-6, "$got is not $want") }
        // The top left corner and the centre: the longer side has the 90 degrees.
        assertNear(listOf(-1f, 0.5f, 1f), 0)
        assertNear(listOf(0f, 0f, 1f), 7)
        for (wrong in listOf(
            { viewDirections(Double.NaN, 0.0, 90.0, 2.0, 3, 3) },
            { viewDirections(0.0, 0.0, 180.0, 2.0, 3, 3) },
            { viewDirections(0.0, 0.0, 90.0, 0.0, 3, 3) },
            { viewDirections(0.0, 0.0, 90.0, 2.0, -3, 3) },
            { viewDirections(0.0, 0.0, 90.0, 2.0, 3, 1) },
            { viewDirections(0.0, 0.0, 90.0, 2.0, Int.MAX_VALUE, Int.MAX_VALUE) },
        )) {
            assertFailsWith<IllegalArgumentException> { wrong() }
        }
    }

    @Test
    fun readsTheLensStreamsFromTheHeaderOfAFile() = runTest {
        val video = tempFile("VID_1.insv", syntheticVideo(1_000_000))
        val fps = 30_000 / 1001.0
        val expected = LensStreams(2880, 2880, false, 30_000L to 1001L, fps, 3, true, false, 0.0, false)
        assertEquals(expected, lensStreams(video))
        val small = tempFile("LRV_1.lrv", syntheticVideo(1_000_000, frames = 5, tracks = 1, width = 1664, height = 832))
        assertEquals(LensStreams(832, 832, true, 30_000L to 1001L, fps, 5, true, false, 0.0, true), lensStreams(small))
        // A file for each lens. The smaller number of frames counts.
        val (lens0, lens1) = listOf(3, 4).map { tempFile("VID_$it.insv", syntheticVideo(1_000_000, frames = it, tracks = 1)) }
        assertEquals(expected, lensStreams(lens0, lens1))
        assertFailsWith<Insta360UnsupportedException> { lensStreams(lens0) }
        assertFailsWith<Insta360UnsupportedException> { lensStreams(tempFile("IMG_1.insp", SYNTHETIC_X5)) }
        for (missing in listOf("/not/there.insv" to null, lens0 to "/not/there.insv")) {
            assertFailsWith<IOException> { lensStreams(missing.first, missing.second) }
        }
    }

    @Test
    fun givesTheCameraAndTheRecordingMode() = runTest {
        Insta360File.open(tempFile("VID_1.insv", SYNTHETIC_MARKS)).use { assertEquals("VIDEO_TIMESHIFT", it.recordingMode) }
        Insta360File.open(tempFile("VID_2.insv", syntheticCamera("Insta360 X4"))).use {
            assertEquals("Insta360 X4", it.camera)
            assertNull(it.recordingMode)
        }
        Insta360File.open(tempFile("VID_3.insv", syntheticFile())).use { assertNull(it.camera) }
    }

    @Test
    fun givesTheStartTimeAndTheHdrMode() = runTest {
        val video = tempFile("VID_4.insv", syntheticFile(field(36, 1_787_280_787_000) + field(97, 2)))
        Insta360File.open(video).use { assertEquals(1_787_280_787_000 to true, it.startTimeMs to it.isHdr) }
        Insta360File.open(tempFile("IMG_4.insp", syntheticFile())).use { assertEquals(null to false, it.startTimeMs to it.isHdr) }
    }

    @Test
    fun aDiveCaseUsesTheLensModelOfTheOption() = runTest {
        val photo = tempFile("IMG_1.insp", syntheticCamera("Insta360 X4", field(68, 3)))
        val raw = ByteArray(64 * 32 * 3) { (it * 7 % 251).toByte() }
        val places = listOf(null, DiveCase.UNDERWATER, DiveCase.ABOVE_WATER)
        val (default, under, above) = places.map { place ->
            Insta360File.open(photo, diveCase = place).use { it.stitchPhoto(raw, 64, 32, 3) }
        }
        assertContentEquals(default, under)
        assertFalse(default.contentEquals(above))
        val video = RecordingPart(tempFile("VID_1.insv", syntheticCamera("Insta360 X4", field(68, 3) + field(24, 1_000_000))), 3)
        val notes = places.map { place ->
            Recording.open(listOf(video), 10.0, RecordingOptions(diveCase = place)).use { it.notes }
        }
        assertEquals(listOf(1, 0, 0), notes.map { list -> list.count { "dive case" in it } })
    }

    @Test
    fun givesTheNameOfTheAccessory() = runTest {
        for ((state, name) in listOf(0L to null, 5L to "Protect_S", 2L to "DivingWater", 99L to null)) {
            Insta360File.open(tempFile("IMG_$state.insp", syntheticFile(field(68, state)))).use {
                assertEquals(name, it.accessory)
                assertEquals(state.toInt(), it.offsetState)
            }
        }
    }

    @Test
    fun aRecordingReadsItsFrameCountAndItsFrameRateFromItsFiles() = runTest {
        val (first, second) = listOf(1_000_000L, 1_100_100).map { tempFile("VID_$it.insv", syntheticVideo(it)) }
        Recording.open(listOf(RecordingPart(first), RecordingPart(second))).use {
            assertEquals(listOf(6, 3, 3), listOf(it.frameCount) + it.partFrames)
            assertEquals(30_000 / 1001.0, it.fps)
            assertEquals(lensStreams(first), it.streams)
        }
        // The values of the caller have priority.
        Recording.open(listOf(RecordingPart(first, 2)), 25.0).use { assertEquals(listOf(2, 25.0), listOf(it.frameCount, it.fps)) }
        val (lens0, lens1) = listOf(3, 4).map { tempFile("VID_$it.insv", syntheticVideo(1_000_000, frames = it, tracks = 1)) }
        Recording.open(listOf(RecordingPart(lens0, secondLens = lens1))).use { assertEquals(3, it.frameCount) }

        // A file without the header of a video.
        val noHeader = tempFile("VID_9.insv", SYNTHETIC_VIDEO)
        Recording.open(listOf(RecordingPart(noHeader, 3)), 10.0).use {
            assertEquals(10.0, it.fps)
            assertNull(it.streams)
        }
        assertFailsWith<Insta360UnsupportedException> { Recording.open(listOf(RecordingPart(noHeader)), 10.0) }
        assertFailsWith<Insta360UnsupportedException> { Recording.open(listOf(RecordingPart(noHeader, 3))) }
        for (count in listOf(0, -1, -3)) {
            assertFailsWith<IllegalArgumentException> { Recording.open(listOf(RecordingPart(first, count))) }
        }
        for (fps in listOf(0.0, -1.0, Double.NaN, Double.POSITIVE_INFINITY)) {
            assertFailsWith<IllegalArgumentException> { Recording.open(listOf(RecordingPart(first)), fps) }
        }
    }

    @Test
    fun aRecordingHasTheMarksAndTheGpsTrackOfItsFiles() = runTest {
        val path = tempFile("VID_1.insv", SYNTHETIC_MARKS)
        val recording = Recording.open(listOf(RecordingPart(path, 3)), 1.0)
        // The recording ends after 3 s, before the second mark.
        assertEquals(listOf(500.0), recording.highlightsMs)
        Insta360File.open(path).use { file ->
            assertEquals(3, recording.gpsTrack(false).size)
            assertEquals(file.gpsTrack(false), recording.gpsTrack(false))
            assertEquals(file.gpsTrack(), recording.gpsTrack())
            assertEquals(file.gpx(false), recording.gpx(false))
            assertEquals(file.gpx(), recording.gpx())
        }
        recording.close()
        assertEquals(listOf(500.0), recording.highlightsMs)
        assertFailsWith<IllegalStateException> { recording.gpsTrack() }
        Recording.open(listOf(RecordingPart(tempFile("VID_2.insv", SYNTHETIC_VIDEO), 3)), 10.0).use {
            assertTrue(it.highlightsMs.isEmpty() && it.gpsTrack().isEmpty())
            assertNull(it.gpx())
        }
    }
}

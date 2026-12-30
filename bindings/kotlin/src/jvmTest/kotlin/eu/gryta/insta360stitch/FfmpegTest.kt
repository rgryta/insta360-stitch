package eu.gryta.insta360stitch

import org.junit.jupiter.api.Assumptions.assumeTrue
import java.io.File
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

/** The arguments of ffmpeg. Two tests run ffmpeg, when it is on the PATH. */
class FfmpegTest {
    private val folder = File(tempFile("empty", ByteArray(0))).parentFile

    /** Runs [command] with the bytes [input] and gives its output. ffmpeg must have no message. */
    private fun run(command: List<String>, input: ByteArray = ByteArray(0)): ByteArray {
        val (stdin, errors) = folder.resolve("stdin").apply { writeBytes(input) } to folder.resolve("errors")
        val process = ProcessBuilder(command).redirectInput(stdin).redirectError(errors).start()
        val out = process.inputStream.readAllBytes()
        assertEquals(0 to "", process.waitFor() to errors.readText())
        return out
    }

    /** A video of 12 frames at 30 fps with sound, and a key frame each 6 frames. */
    private fun video(): File {
        assumeTrue(runCatching { run(listOf("ffmpeg", "-version")) }.isSuccess, "ffmpeg is not on the PATH")
        val lens = "testsrc2=size=64x64:rate=30,format=yuvj420p"
        val mp4 = folder.resolve("lenses.mp4")
        run(
            listOf("ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", lens, "-f", "lavfi", "-i", "$lens,negate") +
                listOf("-f", "lavfi", "-i", "sine=sample_rate=48000", "-map", "0", "-map", "1", "-map", "2") +
                listOf("-c:v", "libx264", "-qp", "0", "-bf", "0", "-g", "6", "-c:a", "aac", "-t", "0.4", mp4.path),
        )
        return mp4
    }

    /** The video [mp4] with the trailer of a camera that started at [start] (µs). */
    private fun recording(mp4: File, start: Long = 1_000_000): String =
        folder.resolve("${mp4.name}.insv").apply { writeBytes(mp4.readBytes() + syntheticPart(start)) }.path

    private fun decode(runs: List<DecoderRun>): ByteArray = runs.map { decoder ->
        run(listOf("ffmpeg") + decoder.args).also { assertEquals(decoder.frameCount * FRAME, it.size) }
    }.fold(ByteArray(0), ByteArray::plus)

    private fun streams(video: String) = run(
        listOf("ffprobe", "-v", "error", "-show_entries", "stream=codec_name,width,height,nb_frames", "-of", "csv=p=0", video),
    ).decodeToString().trim().lines().map { it.trim() }

    @Test
    fun ffmpegDecodesTheRangeAndEncodesTheStitchedFrames() {
        val path = recording(video())
        val all = Recording.openBlocking(listOf(RecordingPart(path))).use { decode(it.decoderArgs()) }
        assertEquals(12 * FRAME, all.size)
        Recording.openBlocking(listOf(RecordingPart(path)), options = RecordingOptions(start = 0.1)).use { recording ->
            assertEquals(listOf(3, 9), listOf(recording.first, recording.count))
            val range = decode(recording.decoderArgs())
            assertContentEquals(all.copyOfRange(3 * FRAME, all.size), range)
            assertContentEquals(all.copyOfRange(5 * FRAME, all.size), decode(recording.decoderArgs(2)))
            assertContentEquals(all.copyOfRange(5 * FRAME, 7 * FRAME), decode(recording.decoderArgs(2, 2)))
            val output = folder.resolve("out.mp4").path
            run(listOf("ffmpeg", "-y") + recording.encoderArgs(output, 128), range)
            assertEquals(listOf("h264,128,64,9"), streams(output).filter { "h264" in it })
            assertTrue(streams(output).any { it.startsWith("aac") })
            val options = EncoderOptions(first = 1, count = 4, video = listOf("-c:v", "mpeg4", "-an"))
            run(listOf("ffmpeg", "-y") + recording.encoderArgs(output, 128, options), range.copyOf(4 * FRAME))
            assertEquals(listOf("mpeg4,128,64,4"), streams(output))
            assertFailsWith<IllegalArgumentException> { recording.encoderArgs(path, 128) }
        }
    }

    @Test
    fun ffmpegDecodesARecordingOfTwoFilesAndJoinsTheirSound() {
        val whole = video()
        val pictures = Recording.openBlocking(listOf(RecordingPart(recording(whole)))).use { decode(it.decoderArgs()) }
        // As the camera: the picture and the sound continue in the next file.
        run(
            listOf("ffmpeg", "-v", "error", "-i", whole.path, "-map", "0", "-c", "copy", "-f", "segment") +
                listOf("-segment_times", "0.2", "-reset_timestamps", "1", folder.resolve("part%d.mp4").path),
        )
        val paths = listOf(1_000_000L, 1_200_000).mapIndexed { i, start -> recording(folder.resolve("part$i.mp4"), start) }
        Recording.openBlocking(paths.map { RecordingPart(it) }).use { recording ->
            assertEquals(listOf(6, 6), recording.decoderArgs().map { it.frameCount })
            val all = decode(recording.decoderArgs())
            assertContentEquals(pictures, all)
            assertContentEquals(all.copyOfRange(5 * FRAME, 7 * FRAME), decode(recording.decoderArgs(5, 2)))
            val output = folder.resolve("out.mp4").path
            // Two files need a sound list.
            assertFailsWith<IllegalArgumentException> { recording.encoderArgs(output, 128) }
            val list = folder.resolve("sound.txt").apply { writeText(recording.soundListBlocking()) }
            run(listOf("ffmpeg", "-y") + recording.encoderArgs(output, 128, EncoderOptions(soundList = list.path)), all)
            assertTrue(streams(output).any { it.startsWith("aac") } && "h264,128,64,12" in streams(output))
        }
    }

    private fun List<String>.after(option: String) = this[indexOf(option) + 1]

    @Test
    fun eachOptionChangesTheArguments() {
        val path = tempFile("VID_ż.insv", syntheticVideo(1_000_000))
        Recording.openBlocking(listOf(RecordingPart(path))).use { recording ->
            val usual = recording.decoderArgs().single()
            assertEquals(3, usual.frameCount)
            assertEquals("file:$path", usual.args.after("-i"))
            assertEquals("yuvj420p", usual.args.after("-pix_fmt"))
            assertTrue("-hwaccel" !in usual.args && "-threads" !in usual.args)
            val options = DecoderOptions(1440, tenBits = true, hwaccel = "auto", threads = 2, args = listOf("-flags", "low_delay"))
            val args = recording.decoderArgs(options = options).single().args
            assertEquals(listOf("yuv420p10le", "auto", "2", "low_delay"), listOf("-pix_fmt", "-hwaccel", "-threads", "-flags").map { args.after(it) })
            assertTrue("scale=1440:2880" in args.after("-filter_complex"))
            val tenBits = recording.encoderArgs("out.mp4", 5760, EncoderOptions(tenBits = true))
            assertTrue("libx265" in tenBits && "file:out.mp4" == tenBits.last(), "$tenBits")
        }
    }

    @Test
    fun aWrongValueIsAnError() {
        val path = tempFile("VID_1.insv", syntheticVideo(1_000_000))
        val recording = Recording.openBlocking(listOf(RecordingPart(path)))
        for ((first, count) in listOf(-1 to null, 3 to null, 4 to null, 0 to 0, 0 to -1, 1 to 3, Int.MAX_VALUE to Int.MAX_VALUE)) {
            assertFailsWith<IllegalArgumentException>("$first $count") { recording.decoderArgs(first, count) }
            assertFailsWith<IllegalArgumentException>("$first $count") {
                recording.encoderArgs("out.mp4", 5760, EncoderOptions(first = first, count = count))
            }
        }
        for (options in listOf(
            DecoderOptions(scaledLensSize = 0),
            DecoderOptions(scaledLensSize = -1),
            DecoderOptions(scaledLensSize = 2882),
            DecoderOptions(threads = -1),
            DecoderOptions(threads = 65_536),
        )) {
            assertFailsWith<IllegalArgumentException> { recording.decoderArgs(options = options) }
        }
        for (width in listOf(-4, 0, 126)) assertFailsWith<IllegalArgumentException> { recording.encoderArgs("out.mp4", width) }
        recording.close()
        assertFailsWith<IllegalStateException> { recording.decoderArgs() }
        // The header of this file has no video.
        Recording.openBlocking(listOf(RecordingPart(tempFile("VID_2.insv", SYNTHETIC_VIDEO), 3)), 10.0).use {
            assertFailsWith<Insta360UnsupportedException> { it.decoderArgs() }
            assertFailsWith<Insta360UnsupportedException> { it.encoderArgs("out.mp4", 128) }
            assertFailsWith<Insta360UnsupportedException> { it.soundListBlocking() }
        }
    }

    private companion object {
        /** The bytes of two lens pictures, and also of an output frame. */
        const val FRAME = 64 * 128 * 3 / 2
    }
}

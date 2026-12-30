package eu.gryta.insta360stitch;

import static org.junit.jupiter.api.Assertions.*;

import java.io.IOException;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.Executors;
import org.junit.jupiter.api.Test;

/** The library as a Java user sees it: blocking calls, futures, try-with-resources and checked exceptions. */
class JavaApiTest {
    private static String syntheticX5() {
        return TestSupport_jvmAndroidKt.tempFile("IMG_1.insp", FixturesKt.getSYNTHETIC_X5());
    }

    @Test
    void blockingFutureAndTryWithResources() throws Exception {
        byte[] pattern = new byte[64 * 32 * 3];
        try (Insta360File file = Insta360File.open(syntheticX5())) {
            assertTrue(file.isStitchable());
            assertNull(file.getUnsupportedReason());
            assertEquals(new Size(2, 2), file.getPreviewSize());
            byte[] whole = file.stitchPhoto(pattern, 64, 32, 3);
            assertEquals(pattern.length, whole.length);
            assertArrayEquals(whole, file.stitchPhotoAsync(pattern, 64, 32, 3).join());
            var executor = Executors.newSingleThreadExecutor();
            assertArrayEquals(whole, file.stitchPhotoAsync(pattern, 64, 32, 3, executor).get());
            executor.shutdown();
            assertEquals(7 * 64 * 3, file.stitchPhotoBand(pattern, 64, 32, 3, 10, 7).length);
            VideoMaps maps = file.videoMaps(64, 64);
            assertEquals(128, maps.width());
            assertEquals(64, file.videoMaps(64, 64, 64).width());
            assertEquals(2, file.preview().width());
        }
    }

    @Test
    void aBandHandlerCanWriteToAStream() throws Exception {
        byte[] pattern = new byte[64 * 32 * 3];
        try (Insta360File file = Insta360File.open(syntheticX5())) {
            var out = new java.io.ByteArrayOutputStream();
            // write(byte[]) has a checked exception: the handler must permit it.
            file.stitchPhotoBands(pattern, 64, 32, 3, 10, (firstRow, band) -> out.write(band));
            assertArrayEquals(file.stitchPhoto(pattern, 64, 32, 3), out.toByteArray());
            out.reset();
            file.stitchPhotoBandsAsync(pattern, 64, 32, 3, 10, (firstRow, band) -> out.write(band)).get();
            assertEquals(pattern.length, out.size());
        }
    }

    @Test
    void isoIsANullableIntegerAndGivesTheDenoiseStrength() throws Exception {
        String manual = TestSupport_jvmAndroidKt.tempFile("VID_1.insv", FixturesKt.getSYNTHETIC_ISO_400());
        try (Insta360File file = Insta360File.open(manual)) {
            assertEquals(Integer.valueOf(400), file.getIso());
        }
        try (Insta360File file = Insta360File.open(syntheticX5())) {
            assertNull(file.getIso());
        }
    }

    @Test
    void recordingBracketAndFringeFilter() throws Exception {
        String marks = TestSupport_jvmAndroidKt.tempFile("VID_1.insv", FixturesKt.getSYNTHETIC_MARKS());
        try (Insta360File file = Insta360File.open(marks)) {
            assertTrue(file.isTimeShift());
            assertEquals(java.util.List.of(500.0, 3033.333), file.getHighlightsMs());
            assertEquals(1_787_280_787_000L, file.gpsTrack().get(0).timeMs());
            assertNotNull(file.gpx());
            byte[][] photos = new byte[3][128 * 64 * 3];
            for (int i = 0; i < 3; i++) java.util.Arrays.fill(photos[i], (byte) (40 + i * 40));
            var bracket = java.util.List.of(photos);
            assertArrayEquals(file.stitchBracket(bracket, 128, 64), file.stitchBracketAsync(bracket, 128, 64).get());
        }
        byte[] frame = new byte[64 * 64 * 3 / 2];
        try (Defringer filter = new Defringer(64, 64)) {
            assertArrayEquals(filter.apply(frame), filter.applyAsync(frame).get());
        }
        try (Defringer filter = new Defringer(64, 64, true)) {
            assertEquals(2 * frame.length, filter.getFrameBytes());
        }
    }

    @Test
    void stitchesAVideoWithBlockingCallsAndFutures() throws Exception {
        String path = TestSupport_jvmAndroidKt.tempFile("VID_1.insv", FixturesKt.getSYNTHETIC_VIDEO());
        var parts = java.util.List.of(new RecordingPart(path, 3));
        RecordingOptions range = new RecordingOptions();
        range.setEnd(0.1);
        try (Recording cut = Recording.openAsync(parts, 10, range).get()) {
            assertEquals(2, cut.getCount());
            assertNull(cut.getBulletTimeCut());
            assertNull(cut.bandOffset(64, 64));
            try (LiveView view = cut.liveView(64)) {
                assertEquals(5, view.points(1, new float[] {0, 0, 1}).length);
            }
        }
        VideoStitcherOptions options = new VideoStitcherOptions();
        options.setGpu(GpuMode.OFF);
        byte[] frame = VideoTestKt.videoFrame(64, 0, false);
        try (Recording recording = Recording.open(parts, 10);
                VideoStitcher video = recording.videoStitcher(64, options);
                VideoStitcher other = recording.videoStitcherAsync(64, options).get()) {
            assertNull(video.getGpu());
            assertEquals("the GPU is off (gpu option)", video.getGpuReason());
            assertArrayEquals(video.frame(1, frame), other.frameAsync(1, frame).get());
            assertNull(video.push(frame));
            assertNull(other.pushAsync(frame).get());
            assertArrayEquals(video.finish(), other.finishAsync().get());
            video.seek(2);
            assertNull(video.push(frame));
        }
        try (Recording recording = Recording.open(parts, 10); VideoStitcher video = recording.videoStitcher(64)) {
            assertNotEquals(video.getGpu() == null, video.getGpuReason() == null);
        }
        ExecutionException e = assertThrows(ExecutionException.class,
                () -> Recording.openAsync(java.util.List.of(new RecordingPart("/not/there.insv", 3)), 10).get());
        assertInstanceOf(IOException.class, e.getCause());
    }

    @Test
    void theFunctionsForFilesAndFfmpeg() throws Exception {
        String path = TestSupport_jvmAndroidKt.tempFile("VID_1.insv", SyntheticFileKt.syntheticVideo(1_000_000, 3, 2, 2880, 2880));
        CameraFile file = Insta360Stitch.groupFiles(java.util.List.of(path)).get(0).get(0);
        assertEquals(path, file.path());
        assertNull(file.secondLens());
        assertTrue(LensStreams.class.isRecord() && CameraFile.class.isRecord() && DecoderRun.class.isRecord());
        LensStreams streams = Insta360Stitch.lensStreams(path);
        assertEquals(1001, streams.rate().getSecond());
        assertEquals(streams, Insta360Stitch.lensStreamsAsync(path).get());
        assertEquals(12, Insta360Stitch.viewDirections(0, 0, 90, 1.5, 2, 2).length);
        assertThrows(IllegalArgumentException.class, () -> Insta360Stitch.addPhotoMetadata(new byte[3], path));
        ExecutionException e = assertThrows(ExecutionException.class, () -> Insta360Stitch.addPhotoMetadataAsync(new byte[3], path).get());
        assertInstanceOf(IllegalArgumentException.class, e.getCause());

        var parts = java.util.List.of(new RecordingPart(path));
        RecordingOptions range = new RecordingOptions();
        range.setEnd(0.04);
        try (Recording recording = Recording.open(parts); Recording cut = Recording.openAsync(parts, null, range).get()) {
            assertEquals(streams, recording.getStreams());
            assertEquals(streams.fps(), recording.getFps());
            assertEquals(2, cut.getCount());
            DecoderOptions decoder = new DecoderOptions();
            decoder.setThreads(1);
            assertEquals(3, recording.decoderArgs().get(0).frameCount());
            assertTrue(recording.decoderArgs(1, null, decoder).get(0).args().contains("-threads"));
            assertEquals(2, recording.decoderArgs(0, 2).get(0).frameCount());
            EncoderOptions encoder = new EncoderOptions();
            encoder.setVideo(java.util.List.of("-an"));
            assertTrue(recording.encoderArgs("out.mp4", 5760, encoder).contains("-an"));
            assertFalse(recording.encoderArgs("out.mp4", 5760).contains("-an"));
            assertTrue(recording.soundList().startsWith("ffconcat"));
            assertEquals(recording.soundList(), recording.soundListAsync().get());
        }
    }

    @Test
    void denoiserBlockingFuturesAndTryWithResources() throws Exception {
        byte[] frame = new byte[64 * 64 * 3 / 2];
        java.util.Arrays.fill(frame, (byte) 100);
        try (Denoiser denoiser = new Denoiser(64, 64)) {
            assertEquals(frame.length, denoiser.getFrameBytes());
            // The frame n - 3 is ready when the frame n has been pushed.
            assertNull(denoiser.push(frame));
            assertNull(denoiser.pushAsync(frame).get());
            assertNull(denoiser.push(frame));
            assertNotNull(denoiser.pushAsync(frame).get());
            int rest = 0;
            for (byte[] out = denoiser.finish(); out != null; out = denoiser.finishAsync().get()) rest++;
            assertEquals(3, rest);
        }
        try (Denoiser denoiser = new Denoiser(64, 64, 2.0f)) {
            assertThrows(IllegalArgumentException.class, () -> denoiser.push(new byte[10]));
        }
        assertThrows(IllegalArgumentException.class, () -> new Denoiser(30, 96));
        try (Denoiser denoiser = Denoiser.createAsync(64, 64).get()) {
            assertEquals(frame.length, denoiser.getFrameBytes());
            assertNotEquals(denoiser.getGpu() == null, denoiser.getGpuReason() == null);
        }
        ExecutionException e = assertThrows(ExecutionException.class, () -> Denoiser.createAsync(30, 96).get());
        assertInstanceOf(IllegalArgumentException.class, e.getCause());
    }

    @Test
    void theCallsWithIoErrorsDeclareIoException() throws IOException {
        // javac refuses a catch of a checked exception that the call in the block does not declare.
        try (Denoiser denoiser = new Denoiser(64, 64)) {
            try {
                assertNull(denoiser.push(new byte[64 * 64 * 3 / 2]));
            } catch (IOException e) {
                fail(e);
            }
            try {
                assertNotNull(denoiser.finish());
            } catch (IOException e) {
                fail(e);
            }
        }
        try (Insta360File file = Insta360File.open(syntheticX5())) {
            try {
                assertEquals(64 * 3, file.stitchPhotoBand(new byte[64 * 32 * 3], 64, 32, 3, 0, 1).length);
            } catch (IOException e) {
                fail(e);
            }
        }
    }

    @Test
    void checkedIoExceptionAndFutures() {
        // IOException is a checked exception for Java: the compiler makes the caller handle it.
        assertThrows(IOException.class, () -> Insta360File.open("/nonexistent/IMG_1.insp"));
        ExecutionException e = assertThrows(ExecutionException.class, () -> Insta360File.openAsync("/nonexistent/x").get());
        assertInstanceOf(IOException.class, e.getCause());
        assertThrows(IOException.class, () -> Insta360Stitch.addSphericalMetadata("/nonexistent/a.mp4", "/nonexistent/b.mp4"));
    }

    @Test
    void moduleFunctionsAndRecords() {
        assertTrue(Insta360Stitch.FFMPEG_FILTER.contains("maskedmerge"));
        assertEquals(480, Insta360Stitch.cameraUtcOffsetMinutes("20260821105307", 1_787_280_787L));
        assertNull(Insta360Stitch.cameraUtcOffsetMinutes("20260821050207", 1_787_280_787L));
        assertTrue(Size.class.isRecord());
        assertTrue(PreviewImage.class.isRecord());
        assertTrue(VideoMaps.class.isRecord());
    }

    @Test
    void cancelledFutureDoesNotBreakTheFile() throws Exception {
        byte[] big = new byte[2048 * 1024 * 3];
        try (Insta360File file = Insta360File.open(syntheticX5())) {
            CompletableFuture<byte[]> future = file.stitchPhotoAsync(big, 2048, 1024, 3);
            future.cancel(true);
            assertEquals(64 * 32 * 3, file.stitchPhoto(new byte[64 * 32 * 3], 64, 32, 3).length);
        }
    }

    @Test
    void noSuspendFormIsVisibleToJava() {
        // javac does not show synthetic methods to Java code. The suspend forms must be synthetic.
        for (Class<?> type : new Class<?>[] {
            Insta360File.class, Insta360File.Companion.class, Insta360Stitch.class, Denoiser.class, Denoiser.Companion.class,
            Defringer.class, Recording.class, Recording.Companion.class, VideoStitcher.class,
        }) {
            for (var method : type.getMethods()) {
                for (var parameter : method.getParameterTypes()) {
                    if (parameter.getName().equals("kotlin.coroutines.Continuation")) {
                        assertTrue(method.isSynthetic(), method.toString());
                    }
                }
            }
        }
    }
}

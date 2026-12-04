package eu.gryta.insta360stitch

import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

class PhotoGpuTest {
    @Test
    fun aFullPhotoTellsTheGpuOrTheReason() = runTest {
        Insta360File.open(tempFile("IMG_1.insp", SYNTHETIC_X5)).use { file ->
            assertNull(file.photoGpu ?: file.photoGpuReason)
            file.stitchPhoto(ByteArray(64 * 32 * 3) { ((it * 7) % 251).toByte() }, 64, 32, 3)
            // A GPU name or the reason for the processor, never both.
            assertTrue((file.photoGpu == null) != (file.photoGpuReason == null), "${file.photoGpu} / ${file.photoGpuReason}")
        }
    }

    @Test
    fun theGpuOffStitchesAndDenoisesOnTheProcessor() = runTest {
        Insta360File.open(tempFile("IMG_1.insp", SYNTHETIC_X5), GpuMode.OFF).use { file ->
            val pattern = ByteArray(64 * 32 * 3) { ((it * 7) % 251).toByte() }
            val whole = file.stitchPhoto(pattern, 64, 32, 3)
            assertNull(file.photoGpu)
            assertEquals("the GPU is off (gpu option)", file.photoGpuReason)
            // The processor gives the bytes of the bands exactly.
            assertContentEquals(whole.copyOfRange(10 * 64 * 3, 17 * 64 * 3), file.stitchPhotoBand(pattern, 64, 32, 3, 10, 7))
        }
        Denoiser(128, 96, gpu = GpuMode.OFF).use { denoiser ->
            assertNull(denoiser.gpu)
            assertEquals("the GPU is off (gpu option)", denoiser.gpuReason)
        }
        Denoiser.create(128, 96, settings = DenoiseSettings(10f, 4), gpu = GpuMode.OFF).use { assertNull(it.gpu) }
    }
}

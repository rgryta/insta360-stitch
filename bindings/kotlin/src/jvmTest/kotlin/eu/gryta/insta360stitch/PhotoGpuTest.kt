package eu.gryta.insta360stitch

import kotlinx.coroutines.test.runTest
import kotlin.test.Test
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
}

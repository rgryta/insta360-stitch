package eu.gryta.insta360stitch

import kotlinx.coroutines.test.runTest
import java.lang.ref.WeakReference
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

class PhotoBandsTest {
    private val pattern = ByteArray(64 * 32 * 3) { ((it * 7) % 251).toByte() }

    @Test
    fun theBridgeDoesNotKeepTheEarlierBands() = runTest {
        Insta360File.open(tempFile("IMG_1.insp", SYNTHETIC_X5)).use { file ->
            val bands = mutableListOf<WeakReference<ByteArray>>()
            var free = false
            file.stitchPhotoBands(pattern, 64, 32, 3, 8) { firstRow, band ->
                bands += WeakReference(band)
                if (firstRow == 24) {
                    // Without a release for each band, all the bands stay in memory: a second copy of the photo.
                    free = (1..50).any {
                        System.gc()
                        Thread.sleep(10)
                        bands.take(2).all { it.get() == null }
                    }
                }
            }
            assertTrue(free, "the first bands are still in memory at the last band")
        }
    }

    @Test
    fun theHandlerCannotCloseTheFile() = runTest {
        Insta360File.open(tempFile("IMG_1.insp", SYNTHETIC_X5)).use { file ->
            // close() waits for the calls that run. In the handler it would wait for its own call.
            val e = assertFailsWith<IllegalStateException> { file.stitchPhotoBands(pattern, 64, 32, 3, 8) { _, _ -> file.close() } }
            assertEquals("a band handler cannot close the file", e.message)
            assertEquals(pattern.size, file.stitchPhoto(pattern, 64, 32, 3).size)
        }
    }
}

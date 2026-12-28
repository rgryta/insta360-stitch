package eu.gryta.insta360stitch

import kotlinx.coroutines.async
import kotlinx.coroutines.job
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertEquals

class CreateOnIoTest {
    @Test
    fun aCancelledCallClosesTheNewObject() = runTest {
        for (cancel in listOf(false, true)) {
            var closed = false
            val creating = async {
                val job = coroutineContext.job
                createOnIo {
                    if (cancel) job.cancel()
                    AutoCloseable { closed = true }
                }
            }
            creating.join()
            assertEquals(cancel, creating.isCancelled)
            assertEquals(cancel, closed)
        }
    }
}

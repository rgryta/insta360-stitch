package eu.gryta.insta360stitch

import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import java.util.concurrent.Executors
import kotlin.test.Test
import kotlin.test.assertNotNull
import kotlin.test.assertNotSame

class CreateOnIoThreadTest {
    // The caller has one thread, as the main thread of an app: the app stops while this thread closes an object.
    @Test
    fun theThreadOfTheCallerDoesNotCloseTheNewObject() = Executors.newSingleThreadExecutor().asCoroutineDispatcher().use { caller ->
        var callerThread: Thread? = null
        var closedBy: Thread? = null
        runBlocking {
            launch(caller) {
                callerThread = Thread.currentThread()
                val job = coroutineContext.job
                createOnIo {
                    job.cancel()
                    AutoCloseable { closedBy = Thread.currentThread() }
                }
            }.join()
        }
        assertNotNull(closedBy)
        assertNotSame(callerThread, closedBy)
    }
}

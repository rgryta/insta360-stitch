package eu.gryta.insta360stitch

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.IO
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext
import kotlin.coroutines.cancellation.CancellationException

/** Makes a native object off the calling thread. If the coroutine is cancelled, [make] continues to its end, and the new object is closed. */
internal suspend fun <T : AutoCloseable> createOnIo(make: () -> T): T {
    var made: T? = null
    try {
        return withContext(Dispatchers.IO) { make().also { made = it } }
    } catch (e: CancellationException) {
        // Not on the thread of the caller: the main thread of an app must not wait for the GPU.
        withContext(NonCancellable + Dispatchers.IO) { made?.close() }
        throw e
    }
}

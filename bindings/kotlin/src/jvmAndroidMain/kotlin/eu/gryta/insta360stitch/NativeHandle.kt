package eu.gryta.insta360stitch

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.lang.ref.Cleaner
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.locks.ReentrantReadWriteLock
import kotlin.concurrent.read
import kotlin.concurrent.write
import kotlin.coroutines.cancellation.CancellationException

/** Frees the native files that the caller did not close. One daemon thread for the library. */
internal val cleaner: Cleaner = Cleaner.create()

/**
 * The pointer to an open native file. Each call holds the read lock. [run] frees the pointer with the write lock:
 * thus it waits for the calls that run, and a call after it throws `IllegalStateException`.
 * The Cleaner holds this object, not the `Insta360File`, thus the file can become unreachable.
 */
internal class NativeHandle(
    private var value: Long,
    private val name: String = "file",
    private val release: (Long) -> Unit = Native::free,
) : Runnable {
    private val lock = ReentrantReadWriteLock()
    private val busy = AtomicBoolean(false)

    fun <T> use(block: (Long) -> T): T = lock.read {
        check(value != 0L) { "the $name is closed" }
        block(value)
    }

    /** [use] for the frames of a video, which have an order: a call during another call is an error. */
    fun <T> useAlone(block: (Long) -> T): T {
        check(busy.compareAndSet(false, true)) { "the previous call of the $name has not finished; await each call" }
        try {
            return use(block)
        } finally {
            busy.set(false)
        }
    }

    /** For `close()`: in a band handler, the write lock would wait for the call that runs the handler, thus forever. */
    fun checkNotInACall() = check(lock.readHoldCount == 0) { "a band handler cannot close the $name" }

    override fun run() = lock.write {
        if (value != 0L) {
            release(value)
            value = 0
        }
    }
}

/** Makes a native object off the calling thread. If the coroutine is cancelled, [make] continues to its end, and the new object is closed. */
internal suspend fun <T : AutoCloseable> createOnIo(make: () -> T): T {
    var made: T? = null
    try {
        return withContext(Dispatchers.IO) { make().also { made = it } }
    } catch (e: CancellationException) {
        made?.close()
        throw e
    }
}

/** Makes a native object on [executor]. If the future is cancelled, [make] continues to its end, and the new object is closed. */
internal fun <T : AutoCloseable> createAsync(executor: Executor, make: () -> T): CompletableFuture<T> {
    val future = CompletableFuture<T>()
    executor.execute {
        try {
            val made = make()
            // A cancelled future does not take the object.
            if (!future.complete(made)) made.close()
        } catch (e: Throwable) {
            future.completeExceptionally(e)
        }
    }
    return future
}

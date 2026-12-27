package eu.gryta.insta360stitch

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean

/** See the common class. Java: `apply` blocks, and `applyAsync` gives a `CompletableFuture`. */
actual class Defringer actual constructor(width: Int, height: Int, tenBits: Boolean) : AutoCloseable {
    actual constructor(width: Int, height: Int) : this(width, height, false)

    private val handle = NativeHandle(Native.defringerNew(width, height, tenBits), "fringe filter", Native::defringerFree)
    private val cleanable = cleaner.register(this, handle)
    private val busy = AtomicBoolean(false)

    actual val frameBytes: Int = frameBytes(width, height, tenBits)

    @JvmSynthetic
    actual suspend fun apply(frame: ByteArray): ByteArray = withContext(Dispatchers.IO) { applyBlocking(frame) }

    /** See the `suspend` form. */
    @JvmName("apply")
    fun applyBlocking(frame: ByteArray): ByteArray {
        check(busy.compareAndSet(false, true)) { "the previous call of the fringe filter has not finished; await each call" }
        try {
            return handle.use { Native.defringerApply(it, frame) }
        } finally {
            busy.set(false)
        }
    }

    @JvmOverloads
    fun applyAsync(frame: ByteArray, executor: Executor = defaultExecutor): CompletableFuture<ByteArray> =
        CompletableFuture.supplyAsync({ applyBlocking(frame) }, executor)

    /** Frees the native memory. It waits for the call that runs. A second `close()` does nothing. */
    actual override fun close() = cleanable.clean()
}

package eu.gryta.insta360stitch

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.coroutines.cancellation.CancellationException

/** The setting of [Denoiser]: the knee and the limit, in levels. See [Insta360File.denoiseSettings]. */
data class DenoiseSettings(val knee: Float, val limit: Int)

/**
 * The block denoise of a stitched video: the temporal filter of Insta360 Studio. Push the frames in order and take
 * the filtered frames in the same order.
 *
 * A frame is planar YUV 4:2:0 with 8 bit samples: `width x height` bytes of Y, then U, then V ([frameBytes] bytes).
 * Each frame is averaged with the 3 frames before and after it, along the motion of each block of 16 x 16 pixels.
 * The filtered frame n is ready when the frame n + 3 has been pushed, and the last 3 frames come out of [finish].
 *
 * The calls must be one after the other, because the frames have an order: a call during another call throws
 * `IllegalStateException`. With a GPU ([gpu]), a frame at 8K needs less time than on the processor (approximately
 * 0.3 s on 12 cores). The result is the same to the byte.
 *
 * The constructor starts the GPU, which can take seconds: use [create] (Kotlin) or [createAsync] (Java) to start it
 * off the calling thread.
 *
 * The denoiser holds native memory: close it after use (`use {}` in Kotlin, try-with-resources in Java). If you do not
 * close it, a `Cleaner` frees the memory after the garbage collector finds the denoiser.
 *
 * This class is for the JVM and Android. Kotlin: use the `suspend` forms. Java: each operation has a blocking form
 * (`push`) and a `CompletableFuture` form (`pushAsync`).
 *
 * @param width the width of a frame in pixels (even, at least 64).
 * @param height the height of a frame in pixels (even, at least 64).
 * @param strength multiplies the knee and the limit of the filter; the default is 1.
 * @param settings the setting of Insta360 Studio ([Insta360File.denoiseSettings]); without it, a fixed setting near
 *   Studio for a normal 8K video.
 * @param gpu the use of the GPU ([GpuMode]); the default is [GpuMode.AUTO].
 * @throws IllegalArgumentException if the size, the strength or the setting is wrong. `push` and `finish` throw
 *   [IOException] if the GPU stops during the filter.
 */
class Denoiser @JvmOverloads constructor(
    val width: Int,
    val height: Int,
    strength: Float = 1.0f,
    settings: DenoiseSettings? = null,
    gpu: GpuMode = GpuMode.AUTO,
) : AutoCloseable {
    private val handle = NativeHandle(
        when (settings) {
            null -> Native.denoiserNew(width, height, strength, gpu == GpuMode.OFF)
            else -> Native.denoiserWithSettings(width, height, strength, settings.knee, settings.limit, gpu == GpuMode.OFF)
        },
        "denoiser",
        Native::denoiserFree,
    )
    private val cleanable = cleaner.register(this, handle)
    private val busy = AtomicBoolean(false)

    /** The number of bytes of a frame: `width * height * 3 / 2`. */
    val frameBytes: Int = Math.toIntExact(width.toLong() * height * 3 / 2)

    /** The name of the GPU that filters the frames, or null when the processor filters them. */
    val gpu: String? = handle.use(Native::denoiserGpu)

    /**
     * Why the processor filters the frames (no GPU, a GPU that cannot do it, [GpuMode.OFF] or
     * `INSTA360_STITCH_NO_GPU`), or null when a GPU filters them.
     */
    val gpuReason: String? = handle.use(Native::denoiserGpuReason)

    /** Adds the next frame. Gives the filtered frame when one is ready, else null. */
    @JvmSynthetic
    suspend fun push(frame: ByteArray): ByteArray? = withContext(Dispatchers.IO) { pushBlocking(frame) }

    /** See the `suspend` form. */
    @JvmName("push")
    @Throws(IOException::class)
    fun pushBlocking(frame: ByteArray): ByteArray? = step { Native.denoiserPush(it, frame) }

    @JvmOverloads
    fun pushAsync(frame: ByteArray, executor: Executor = defaultExecutor): CompletableFuture<ByteArray?> =
        CompletableFuture.supplyAsync({ pushBlocking(frame) }, executor)

    /** Gives the next filtered frame after the last frame has been pushed, or null when there is none. Call it until it gives null. */
    @JvmSynthetic
    suspend fun finish(): ByteArray? = withContext(Dispatchers.IO) { finishBlocking() }

    /** See the `suspend` form. */
    @JvmName("finish")
    @Throws(IOException::class)
    fun finishBlocking(): ByteArray? = step { Native.denoiserFinish(it) }

    @JvmOverloads
    fun finishAsync(executor: Executor = defaultExecutor): CompletableFuture<ByteArray?> =
        CompletableFuture.supplyAsync({ finishBlocking() }, executor)

    private fun step(block: (Long) -> ByteArray?): ByteArray? {
        check(busy.compareAndSet(false, true)) {
            "the previous call of the denoiser has not finished; await each call"
        }
        try {
            return handle.use(block)
        } finally {
            busy.set(false)
        }
    }

    /** Frees the native memory. It waits for the call that runs. A second `close()` does nothing. */
    override fun close() = cleanable.clean()

    companion object {
        /**
         * The constructor, off the calling thread (the start of the GPU can take seconds). If the coroutine is
         * cancelled, the start continues to its end, and the new denoiser is closed.
         */
        @JvmSynthetic
        suspend fun create(
            width: Int,
            height: Int,
            strength: Float = 1.0f,
            settings: DenoiseSettings? = null,
            gpu: GpuMode = GpuMode.AUTO,
        ): Denoiser {
            var made: Denoiser? = null
            try {
                return withContext(Dispatchers.IO) { Denoiser(width, height, strength, settings, gpu).also { made = it } }
            } catch (e: CancellationException) {
                made?.close()
                throw e
            }
        }

        /**
         * The constructor, on [executor]. If the future is cancelled, the start continues to its end, and the new
         * denoiser is closed.
         */
        @JvmStatic
        @JvmOverloads
        fun createAsync(
            width: Int,
            height: Int,
            strength: Float = 1.0f,
            settings: DenoiseSettings? = null,
            executor: Executor = defaultExecutor,
            gpu: GpuMode = GpuMode.AUTO,
        ): CompletableFuture<Denoiser> {
            val future = CompletableFuture<Denoiser>()
            executor.execute {
                try {
                    val made = Denoiser(width, height, strength, settings, gpu)
                    // A cancelled future does not take the denoiser.
                    if (!future.complete(made)) made.close()
                } catch (e: Throwable) {
                    future.completeExceptionally(e)
                }
            }
            return future
        }
    }
}

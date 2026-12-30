package eu.gryta.insta360stitch

actual class LiveView internal constructor(value: Long) : AutoCloseable {
    private val handle = NativeHandle(value, "live view", Native::liveFree)
    private val cleanable = cleaner.register(this, handle)

    actual fun points(n: Int, directions: FloatArray): FloatArray = handle.use { Native.livePoints(it, n, directions) }

    /** Frees the native memory. It waits for the calls that run. A second `close()` does nothing. */
    actual override fun close() = cleanable.clean()
}

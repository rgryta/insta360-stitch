package eu.gryta.insta360stitch

/**
 * The filter for the purple fringes of a stitched video. Give it the frames in order, after the denoise.
 *
 * A frame is planar YUV 4:2:0: `width x height` samples of Y, then U, then V ([frameBytes] bytes). The width and the
 * height are even numbers. A sample has 8 bits, or with `tenBits` 10 bits in two bytes, the low byte first
 * (`yuv420p10le`).
 *
 * The calls must be one after the other, because the frames have an order: a call during another call throws
 * `IllegalStateException`. The filter holds native memory: close it after use.
 */
expect class Defringer(width: Int, height: Int, tenBits: Boolean) : AutoCloseable {
    /** A filter for samples with 8 bits. */
    constructor(width: Int, height: Int)

    /** The number of bytes of a frame. */
    val frameBytes: Int

    /**
     * Gives the next frame without its purple fringes. Only the colour (U and V) changes.
     * @throws IllegalArgumentException if [frame] does not have [frameBytes] bytes.
     */
    suspend fun apply(frame: ByteArray): ByteArray

    /** Frees the native memory. A call after `close()` throws `IllegalStateException`. A second `close()` does nothing. */
    override fun close()
}

/** The number of bytes of a frame. The bridge refuses a size that does not fit in an `Int`. */
internal fun frameBytes(width: Int, height: Int, tenBits: Boolean): Int = width * height * 3 / 2 * if (tenBits) 2 else 1

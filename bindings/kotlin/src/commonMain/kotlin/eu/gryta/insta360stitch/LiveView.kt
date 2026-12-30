package eu.gryta.insta360stitch

/**
 * Gives where the two lens pictures show the directions of a view, to draw a video or a photo on a screen without a
 * stitch of the full sphere. From [Recording.liveView] or [Insta360File.liveView].
 *
 * The app keeps the decoded lens pictures on the GPU and draws a mesh over its screen: with [points], each corner of the
 * mesh gets its position in the two pictures and the weight to mix them. The seam flow and the colour fusion are not in
 * it: at the seam, a stitched frame is better.
 *
 * It holds native memory: close it after use. It does not need the recording or the file.
 */
expect class LiveView : AutoCloseable {
    /**
     * The lens positions of frame [n] of the range (0 for a photo) for the directions of a view.
     *
     * A direction has 3 values, of any length: x (right), y (up) and z (to the centre of the stitched picture). The
     * result has 5 values for each one: x and y in the picture of lens 0, x and y in that of lens 1 (0 to 1, from the top
     * left corner of the lens picture), and the weight of lens 0 (0 to 1). When a weight is 0, the position in that lens
     * has no meaning.
     *
     * The streams of a Bullet Time clip show only the lower half of each lens. Above it, y is less than 0: draw black.
     *
     * It is fast: call it for each frame on the thread that draws. Between two corners of a mesh, a linear interpolation
     * is sufficient when they are not more than 1 degree apart.
     * @throws IllegalArgumentException if [n] is not in the range, or [directions] does not have 3 values for each one.
     */
    fun points(n: Int, directions: FloatArray): FloatArray

    /** Frees the native memory. A call after `close()` throws `IllegalStateException`. A second `close()` does nothing. */
    override fun close()
}

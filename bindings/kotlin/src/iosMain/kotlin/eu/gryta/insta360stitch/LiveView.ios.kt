package eu.gryta.insta360stitch

import cnames.structs.I360LiveView
import eu.gryta.insta360stitch.cinterop.I360_OK
import eu.gryta.insta360stitch.cinterop.i360_live_free
import eu.gryta.insta360stitch.cinterop.i360_live_points
import kotlinx.cinterop.ByteVar
import kotlinx.cinterop.CPointer
import kotlinx.cinterop.CPointerVar
import kotlinx.cinterop.ExperimentalForeignApi
import kotlinx.cinterop.addressOf
import kotlinx.cinterop.alloc
import kotlinx.cinterop.convert
import kotlinx.cinterop.ptr
import kotlinx.cinterop.usePinned
import kotlinx.cinterop.value
import kotlin.experimental.ExperimentalNativeApi
import kotlin.native.ref.Cleaner
import kotlin.native.ref.createCleaner

@OptIn(ExperimentalForeignApi::class, ExperimentalNativeApi::class)
actual class LiveView internal constructor(view: CPointer<I360LiveView>) : AutoCloseable {
    private val handle = NativeHandle(view, "live view") { i360_live_free(it) }

    @Suppress("unused") // Frees the native live view when the caller does not close it.
    private val cleaner: Cleaner = createCleaner(handle) { it.release() }

    @Throws(Exception::class)
    actual fun points(n: Int, directions: FloatArray): FloatArray = handle.use { view ->
        require(directions.size % 3 == 0) { "invalid argument: a direction has 3 values" }
        val points = FloatArray(directions.size / 3 * 5)
        checked { error ->
            // An empty array has no address.
            val status = if (points.isEmpty()) {
                i360_live_points(view, n, null, 0u, null, error)
            } else {
                directions.usePinned { from ->
                    points.usePinned { to ->
                        i360_live_points(view, n, from.addressOf(0), (directions.size / 3).convert(), to.addressOf(0), error)
                    }
                }
            }
            status to points
        }
    }

    actual override fun close() = handle.free()
}

/** The live view that [make] writes. */
@OptIn(ExperimentalForeignApi::class)
internal fun liveView(make: (CPointer<CPointerVar<I360LiveView>>, CPointer<CPointerVar<ByteVar>>) -> Int): LiveView {
    val view = checked { error ->
        val out = alloc<CPointerVar<I360LiveView>>()
        val status = make(out.ptr, error)
        status to if (status == I360_OK) out.value else null
    }
    return LiveView(view!!)
}

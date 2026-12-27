package eu.gryta.insta360stitch

import cnames.structs.I360Defringer
import eu.gryta.insta360stitch.cinterop.I360_OK
import eu.gryta.insta360stitch.cinterop.i360_defringer_apply
import eu.gryta.insta360stitch.cinterop.i360_defringer_free
import eu.gryta.insta360stitch.cinterop.i360_defringer_new
import kotlinx.cinterop.CPointerVar
import kotlinx.cinterop.ExperimentalForeignApi
import kotlinx.cinterop.alloc
import kotlinx.cinterop.convert
import kotlinx.cinterop.ptr
import kotlinx.cinterop.reinterpret
import kotlinx.cinterop.value
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.IO
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.withContext
import kotlin.experimental.ExperimentalNativeApi
import kotlin.native.ref.Cleaner
import kotlin.native.ref.createCleaner

@OptIn(ExperimentalForeignApi::class, ExperimentalNativeApi::class)
actual class Defringer @Throws(Exception::class) actual constructor(width: Int, height: Int, tenBits: Boolean) : AutoCloseable {
    @Throws(Exception::class)
    actual constructor(width: Int, height: Int) : this(width, height, false)

    private val handle = NativeHandle(
        checked { error ->
            val out = alloc<CPointerVar<I360Defringer>>()
            val status = i360_defringer_new(width, height, tenBits, out.ptr, error)
            status to if (status == I360_OK) out.value else null
        },
        "fringe filter",
    ) { i360_defringer_free(it) }

    @Suppress("unused") // Frees the native filter when the caller does not close it.
    private val cleaner: Cleaner = createCleaner(handle) { it.release() }
    private val busy = Mutex()

    actual val frameBytes: Int = frameBytes(width, height, tenBits)

    @Throws(Exception::class)
    actual suspend fun apply(frame: ByteArray): ByteArray = withContext(Dispatchers.IO) {
        check(busy.tryLock()) { "the previous call of the fringe filter has not finished; await each call" }
        try {
            val out = frame.copyOf()
            handle.use { filter ->
                checked { error ->
                    out.pinned { i360_defringer_apply(filter, it?.reinterpret(), out.size.convert(), error) to out }
                }
            }
        } finally {
            busy.unlock()
        }
    }

    actual override fun close() = handle.free()
}

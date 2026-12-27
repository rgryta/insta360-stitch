package eu.gryta.insta360stitch

import kotlinx.cinterop.ByteVar
import kotlinx.cinterop.CPointed
import kotlinx.cinterop.CPointer
import kotlinx.cinterop.ExperimentalForeignApi
import kotlinx.cinterop.addressOf
import kotlinx.cinterop.alloc
import kotlinx.cinterop.nativeHeap
import kotlinx.cinterop.ptr
import kotlinx.cinterop.usePinned
import kotlinx.coroutines.sync.Mutex
import platform.posix.pthread_rwlock_destroy
import platform.posix.pthread_rwlock_init
import platform.posix.pthread_rwlock_rdlock
import platform.posix.pthread_rwlock_t
import platform.posix.pthread_rwlock_unlock
import platform.posix.pthread_rwlock_wrlock

/**
 * The pointer to a native object. Each call holds the read lock. [free] frees the pointer with the write lock:
 * thus it waits for the calls that run, and a call after it throws `IllegalStateException`.
 */
@OptIn(ExperimentalForeignApi::class)
internal class NativeHandle<T : CPointed>(
    private var pointer: CPointer<T>?,
    private val name: String,
    private val freePointer: (CPointer<T>) -> Unit,
) {
    private val lock = nativeHeap.alloc<pthread_rwlock_t>().also { pthread_rwlock_init(it.ptr, null) }
    private val busy = Mutex()

    fun <R> use(block: (CPointer<T>) -> R): R {
        pthread_rwlock_rdlock(lock.ptr)
        try {
            return block(checkNotNull(pointer) { "the $name is closed" })
        } finally {
            pthread_rwlock_unlock(lock.ptr)
        }
    }

    /** [use] for the frames of a video, which have an order: a call during another call is an error. */
    fun <R> useAlone(block: (CPointer<T>) -> R): R {
        check(busy.tryLock()) { "the previous call of the $name has not finished; await each call" }
        try {
            return use(block)
        } finally {
            busy.unlock()
        }
    }

    fun free() {
        pthread_rwlock_wrlock(lock.ptr)
        try {
            pointer?.let(freePointer)
            pointer = null
        } finally {
            pthread_rwlock_unlock(lock.ptr)
        }
    }

    /** Runs one time, when the owner is unreachable: then no call can run. */
    fun release() {
        free()
        pthread_rwlock_destroy(lock.ptr)
        nativeHeap.free(lock.rawPtr)
    }
}

/** Pins [this] for [block]. An empty array gives a null pointer: the C API accepts it with the length 0. */
@OptIn(ExperimentalForeignApi::class)
internal inline fun <T> ByteArray.pinned(block: (CPointer<ByteVar>?) -> T): T =
    if (isEmpty()) block(null) else usePinned { block(it.addressOf(0)) }

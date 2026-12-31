@file:JvmName("OpenFiles")

package eu.gryta.insta360stitch

import android.os.ParcelFileDescriptor
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.lang.ref.Reference
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executor

/** The path with which the native library reads a file that is open. */
internal val ParcelFileDescriptor.path: String get() = "/proc/self/fd/$fd"

/**
 * As [lensStreams] with a path, for files that are open, for example from `contentResolver.openFileDescriptor(uri, "r")`.
 * Their file position does not change. Java: `OpenFiles.lensStreams(file)`.
 */
@JvmSynthetic
suspend fun lensStreams(file: ParcelFileDescriptor, secondLens: ParcelFileDescriptor? = null): LensStreams =
    withContext(Dispatchers.IO) { lensStreamsBlocking(file, secondLens) }

/** See the `suspend` form. */
@JvmName("lensStreams")
@JvmOverloads
@Throws(IOException::class)
fun lensStreamsBlocking(file: ParcelFileDescriptor, secondLens: ParcelFileDescriptor? = null): LensStreams = try {
    lensStreamsBlocking(file.path, secondLens?.path)
} finally {
    // Else Android can close them during the read, when the app does not use them again.
    Reference.reachabilityFence(file)
    Reference.reachabilityFence(secondLens)
}

@JvmOverloads
fun lensStreamsAsync(
    file: ParcelFileDescriptor,
    secondLens: ParcelFileDescriptor? = null,
    executor: Executor = defaultExecutor,
): CompletableFuture<LensStreams> = CompletableFuture.supplyAsync({ lensStreamsBlocking(file, secondLens) }, executor)

/**
 * As [addPhotoMetadata] with a path, for a photo of the camera that is open. Its file position does not change. Java:
 * `OpenFiles.addPhotoMetadata(jpeg, source)`.
 */
@JvmSynthetic
suspend fun addPhotoMetadata(jpeg: ByteArray, source: ParcelFileDescriptor): ByteArray =
    withContext(Dispatchers.IO) { addPhotoMetadataBlocking(jpeg, source) }

/** See the `suspend` form. */
@JvmName("addPhotoMetadata")
@Throws(IOException::class)
fun addPhotoMetadataBlocking(jpeg: ByteArray, source: ParcelFileDescriptor): ByteArray = try {
    addPhotoMetadataBlocking(jpeg, source.path)
} finally {
    Reference.reachabilityFence(source)
}

@JvmOverloads
fun addPhotoMetadataAsync(
    jpeg: ByteArray,
    source: ParcelFileDescriptor,
    executor: Executor = defaultExecutor,
): CompletableFuture<ByteArray> = CompletableFuture.supplyAsync({ addPhotoMetadataBlocking(jpeg, source) }, executor)

@file:JvmName("Insta360Stitch")

package eu.gryta.insta360stitch

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executor

@JvmSynthetic
actual suspend fun addSphericalMetadata(input: String, output: String) =
    withContext(Dispatchers.IO) { addSphericalMetadataBlocking(input, output) }

/** See the `suspend` form. */
@JvmName("addSphericalMetadata")
@Throws(IOException::class)
fun addSphericalMetadataBlocking(input: String, output: String) = Native.addSphericalMetadata(input, output)

@JvmOverloads
fun addSphericalMetadataAsync(input: String, output: String, executor: Executor = defaultExecutor): CompletableFuture<Void?> =
    CompletableFuture.runAsync({ addSphericalMetadataBlocking(input, output) }, executor)

actual fun groupFiles(paths: List<String>): List<List<CameraFile>> = cameraFiles(paths, Native.groupFiles(paths.toTypedArray()))

@JvmSynthetic
actual suspend fun lensStreams(path: String, secondLens: String?): LensStreams =
    withContext(Dispatchers.IO) { lensStreamsBlocking(path, secondLens) }

/** See the `suspend` form. */
@JvmName("lensStreams")
@JvmOverloads
@Throws(IOException::class)
fun lensStreamsBlocking(path: String, secondLens: String? = null): LensStreams = lensStreams(Native.lensStreams(path, secondLens).asList())

@JvmOverloads
fun lensStreamsAsync(path: String, secondLens: String? = null, executor: Executor = defaultExecutor): CompletableFuture<LensStreams> =
    CompletableFuture.supplyAsync({ lensStreamsBlocking(path, secondLens) }, executor)

@JvmSynthetic
actual suspend fun addPhotoMetadata(jpeg: ByteArray, sourcePath: String): ByteArray =
    withContext(Dispatchers.IO) { addPhotoMetadataBlocking(jpeg, sourcePath) }

/** See the `suspend` form. */
@JvmName("addPhotoMetadata")
@Throws(IOException::class)
fun addPhotoMetadataBlocking(jpeg: ByteArray, sourcePath: String): ByteArray = Native.addPhotoMetadata(jpeg, sourcePath)

@JvmOverloads
fun addPhotoMetadataAsync(jpeg: ByteArray, sourcePath: String, executor: Executor = defaultExecutor): CompletableFuture<ByteArray> =
    CompletableFuture.supplyAsync({ addPhotoMetadataBlocking(jpeg, sourcePath) }, executor)

actual fun viewDirections(yaw: Double, pitch: Double, fov: Double, aspect: Double, columns: Int, rows: Int): FloatArray =
    Native.viewDirections(yaw, pitch, fov, aspect, columns, rows)

actual fun cameraUtcOffsetMinutes(localTime: String, utcUnixSeconds: Long): Int? =
    Native.cameraUtcOffsetMinutes(localTime, utcUnixSeconds).takeIf { it != Int.MIN_VALUE }

@JvmField
actual val FFMPEG_FILTER: String = Native.ffmpegFilter()

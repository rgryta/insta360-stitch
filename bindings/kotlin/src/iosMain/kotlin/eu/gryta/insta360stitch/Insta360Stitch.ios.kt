package eu.gryta.insta360stitch

import eu.gryta.insta360stitch.cinterop.I360Buffer
import eu.gryta.insta360stitch.cinterop.I360_OK
import eu.gryta.insta360stitch.cinterop.i360_add_photo_metadata
import eu.gryta.insta360stitch.cinterop.i360_add_spherical_metadata
import eu.gryta.insta360stitch.cinterop.i360_buffer_free
import eu.gryta.insta360stitch.cinterop.i360_camera_utc_offset_minutes
import eu.gryta.insta360stitch.cinterop.i360_ffmpeg_filter
import eu.gryta.insta360stitch.cinterop.i360_group_files
import eu.gryta.insta360stitch.cinterop.i360_lens_streams
import eu.gryta.insta360stitch.cinterop.i360_view_directions
import kotlinx.cinterop.ByteVar
import kotlinx.cinterop.CPointerVar
import kotlinx.cinterop.DoubleVar
import kotlinx.cinterop.ExperimentalForeignApi
import kotlinx.cinterop.FloatVar
import kotlinx.cinterop.IntVar
import kotlinx.cinterop.ULongVar
import kotlinx.cinterop.alloc
import kotlinx.cinterop.allocArray
import kotlinx.cinterop.convert
import kotlinx.cinterop.cstr
import kotlinx.cinterop.get
import kotlinx.cinterop.memScoped
import kotlinx.cinterop.ptr
import kotlinx.cinterop.readValue
import kotlinx.cinterop.reinterpret
import kotlinx.cinterop.set
import kotlinx.cinterop.toKString
import kotlinx.cinterop.value
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.IO
import kotlinx.coroutines.withContext

@OptIn(ExperimentalForeignApi::class)
@Throws(Exception::class)
actual suspend fun addSphericalMetadata(input: String, output: String): Unit = withContext(Dispatchers.IO) {
    checked { error -> i360_add_spherical_metadata(input, output, error) to Unit }
}

@OptIn(ExperimentalForeignApi::class)
actual fun groupFiles(paths: List<String>): List<List<CameraFile>> = cameraFiles(
    paths,
    checked { error ->
        // One more element: an empty list then gives no null pointer.
        val names = allocArray<CPointerVar<ByteVar>>(paths.size + 1)
        paths.forEachIndexed { i, path -> names[i] = path.cstr.getPointer(this) }
        val out = allocArray<IntVar>(4 * paths.size + 1)
        val size = alloc<ULongVar>()
        val status = i360_group_files(names, paths.size.convert(), out, size.ptr, error)
        status to if (status == I360_OK) IntArray(size.value.toInt()) { out[it] } else IntArray(0)
    },
)

@OptIn(ExperimentalForeignApi::class)
@Throws(Exception::class)
actual suspend fun lensStreams(path: String, secondLens: String?): LensStreams = withContext(Dispatchers.IO) {
    val values = checked { error ->
        val out = allocArray<DoubleVar>(11)
        val status = i360_lens_streams(path, secondLens, out, error)
        status to if (status == I360_OK) List(11) { out[it] } else emptyList<Double>()
    }
    lensStreams(values)
}

@OptIn(ExperimentalForeignApi::class)
@Throws(Exception::class)
actual suspend fun addPhotoMetadata(jpeg: ByteArray, sourcePath: String): ByteArray = withContext(Dispatchers.IO) {
    checked { error ->
        val out = alloc<I360Buffer>()
        val status = jpeg.pinned { i360_add_photo_metadata(it?.reinterpret(), jpeg.size.convert(), sourcePath, out.ptr, error) }
        status to if (status == I360_OK) out.bytes().also { i360_buffer_free(out.readValue()) } else null
    }!!
}

@OptIn(ExperimentalForeignApi::class)
@Throws(Exception::class)
actual fun viewDirections(yaw: Double, pitch: Double, fov: Double, aspect: Double, columns: Int, rows: Int): FloatArray =
    checked { error ->
        val out = alloc<I360Buffer>()
        val status = i360_view_directions(yaw, pitch, fov, aspect, columns, rows, out.ptr, error)
        status to if (status == I360_OK) {
            val values = out.data!!.reinterpret<FloatVar>()
            FloatArray((out.len / 4u).toInt()) { values[it] }.also { i360_buffer_free(out.readValue()) }
        } else {
            null
        }
    }!!

@OptIn(ExperimentalForeignApi::class)
actual fun cameraUtcOffsetMinutes(localTime: String, utcUnixSeconds: Long): Int? = memScoped {
    val minutes = alloc<IntVar>()
    if (i360_camera_utc_offset_minutes(localTime, utcUnixSeconds, minutes.ptr)) minutes.value else null
}

@OptIn(ExperimentalForeignApi::class)
actual val FFMPEG_FILTER: String = i360_ffmpeg_filter()!!.toKString()

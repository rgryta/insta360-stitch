package eu.gryta.insta360stitch

import cnames.structs.I360File
import eu.gryta.insta360stitch.cinterop.I360Buffer
import eu.gryta.insta360stitch.cinterop.I360VideoMaps
import eu.gryta.insta360stitch.cinterop.I360_OK
import eu.gryta.insta360stitch.cinterop.i360_buffer_free
import eu.gryta.insta360stitch.cinterop.i360_camera
import eu.gryta.insta360stitch.cinterop.i360_free
import eu.gryta.insta360stitch.cinterop.i360_gps_track
import eu.gryta.insta360stitch.cinterop.i360_gpx
import eu.gryta.insta360stitch.cinterop.i360_highlights_ms
import eu.gryta.insta360stitch.cinterop.i360_is_bullet_time
import eu.gryta.insta360stitch.cinterop.i360_is_pure_video
import eu.gryta.insta360stitch.cinterop.i360_is_time_shift
import eu.gryta.insta360stitch.cinterop.i360_studio_defringes
import eu.gryta.insta360stitch.cinterop.i360_studio_denoises
import eu.gryta.insta360stitch.cinterop.i360_iso
import eu.gryta.insta360stitch.cinterop.i360_live_new_photo
import eu.gryta.insta360stitch.cinterop.i360_local_time
import eu.gryta.insta360stitch.cinterop.i360_offset_state
import eu.gryta.insta360stitch.cinterop.i360_open
import eu.gryta.insta360stitch.cinterop.i360_preview
import eu.gryta.insta360stitch.cinterop.i360_preview_size
import eu.gryta.insta360stitch.cinterop.i360_recording_mode
import eu.gryta.insta360stitch.cinterop.i360_stitch_bracket
import eu.gryta.insta360stitch.cinterop.i360_stitch_into
import eu.gryta.insta360stitch.cinterop.i360_unsupported_reason
import eu.gryta.insta360stitch.cinterop.i360_video_maps
import eu.gryta.insta360stitch.cinterop.i360_video_maps_free
import kotlinx.cinterop.ByteVar
import kotlinx.cinterop.CPointer
import kotlinx.cinterop.CPointerVar
import kotlinx.cinterop.DoubleVar
import kotlinx.cinterop.ExperimentalForeignApi
import kotlinx.cinterop.UByteVar
import kotlinx.cinterop.UIntVar
import kotlinx.cinterop.ULongVar
import kotlinx.cinterop.addressOf
import kotlinx.cinterop.alloc
import kotlinx.cinterop.allocArray
import kotlinx.cinterop.convert
import kotlinx.cinterop.memScoped
import kotlinx.cinterop.pin
import kotlinx.cinterop.ptr
import kotlinx.cinterop.readBytes
import kotlinx.cinterop.readValue
import kotlinx.cinterop.reinterpret
import kotlinx.cinterop.set
import kotlinx.cinterop.usePinned
import kotlinx.cinterop.value
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.IO
import kotlinx.coroutines.withContext
import kotlin.experimental.ExperimentalNativeApi
import kotlin.native.ref.Cleaner
import kotlin.native.ref.createCleaner

@OptIn(ExperimentalForeignApi::class)
internal fun I360Buffer.bytes(): ByteArray = data?.reinterpret<ByteVar>()?.readBytes(len.toInt()) ?: ByteArray(0)

/** Asks [read] for the number of values, then for the values. */
@OptIn(ExperimentalForeignApi::class)
internal inline fun doubles(read: (CPointer<DoubleVar>?, ULong) -> ULong): DoubleArray {
    val values = DoubleArray(read(null, 0u).toInt())
    if (values.isNotEmpty()) values.usePinned { read(it.addressOf(0), values.size.convert()) }
    return values
}

/** The text that [write] writes, or null. */
@OptIn(ExperimentalForeignApi::class)
internal inline fun text(write: (CPointer<CPointerVar<ByteVar>>, CPointer<CPointerVar<ByteVar>>) -> Int): String? = checked { error ->
    val out = alloc<CPointerVar<ByteVar>>()
    val status = write(out.ptr, error)
    status to if (status == I360_OK) out.value.takeString() else null
}

// `@Throws` gives the exceptions to a Swift caller as errors. Without it, they end the app.
@OptIn(ExperimentalForeignApi::class, ExperimentalNativeApi::class)
actual class Insta360File private constructor(file: CPointer<I360File>) : AutoCloseable {
    private val handle = NativeHandle(file, "file") { i360_free(it) }

    @Suppress("unused") // Frees the native file when the caller does not close it.
    private val cleaner: Cleaner = createCleaner(handle) { it.release() }

    actual val stitchable: Boolean get() = unsupportedReason == null
    actual val unsupportedReason: String? get() = handle.use { i360_unsupported_reason(it).takeString() }
    actual val localTime: String? get() = handle.use { i360_local_time(it).takeString() }
    actual val camera: String? get() = handle.use { i360_camera(it).takeString() }
    actual val recordingMode: String? get() = handle.use { i360_recording_mode(it).takeString() }
    actual val offsetState: Int get() = handle.use { i360_offset_state(it) }
    actual val isPureVideo: Boolean get() = handle.use { i360_is_pure_video(it) }
    actual val studioDenoises: Boolean get() = handle.use { i360_studio_denoises(it) }
    actual val studioDefringes: Boolean get() = handle.use { i360_studio_defringes(it) }
    actual val isTimeShift: Boolean get() = handle.use { i360_is_time_shift(it) }
    actual val isBulletTime: Boolean get() = handle.use { i360_is_bullet_time(it) }
    actual val highlightsMs: List<Double>
        get() = handle.use { file -> doubles { out, size -> i360_highlights_ms(file, out, size) } }.asList()

    actual fun gpsTrack(smooth: Boolean): List<GpsPoint> =
        gpsPoints(handle.use { file -> doubles { out, size -> i360_gps_track(file, smooth, out, size) } })

    actual fun gpsTrack(): List<GpsPoint> = gpsTrack(true)

    @Throws(Exception::class)
    actual fun gpx(smooth: Boolean): String? = handle.use { file -> text { out, error -> i360_gpx(file, smooth, out, error) } }

    @Throws(Exception::class)
    actual fun gpx(): String? = gpx(true)

    actual val iso: Int? get() = handle.use { i360_iso(it).toInt() }.takeIf { it > 0 }
    actual val previewSize: Size?
        get() = handle.use { file ->
            memScoped {
                val (width, height) = alloc<UIntVar>() to alloc<UIntVar>()
                if (i360_preview_size(file, width.ptr, height.ptr)) Size(width.value.toInt(), height.value.toInt()) else null
            }
        }

    @Throws(Exception::class)
    actual suspend fun preview(): PreviewImage = withContext(Dispatchers.IO) {
        handle.use { file ->
            checked { error ->
                val out = alloc<I360Buffer>()
                val status = i360_preview(file, out.ptr, error)
                status to if (status == 0) {
                    PreviewImage(out.width.toInt(), out.height.toInt(), out.bytes()).also { i360_buffer_free(out.readValue()) }
                } else {
                    null
                }
            }!!
        }
    }

    @Throws(Exception::class)
    actual suspend fun stitchPhoto(raw: ByteArray, width: Int, height: Int, channels: Int): ByteArray =
        stitchPhotoBand(raw, width, height, channels, 0, height)

    @Throws(Exception::class)
    actual suspend fun stitchPhotoBand(
        raw: ByteArray,
        width: Int,
        height: Int,
        channels: Int,
        firstRow: Int,
        rows: Int,
    ): ByteArray = withContext(Dispatchers.IO) {
        // Before the output, which can have 220 MB. A wrong size of the photo is the first error, as on the JVM.
        if (raw.size.toLong() == height.toLong() * width * channels) {
            unsupportedReason?.let { throw Insta360UnsupportedException(it) }
        }
        // A band is never larger than the photo. A larger or negative size gives an empty output, without a large
        // allocation: the bridge then reports the error.
        val size = rows.toLong() * width * channels
        val out = ByteArray(if (size in 0..raw.size) size.toInt() else 0)
        handle.use { file ->
            checked { error ->
                raw.pinned { input ->
                    out.pinned { output ->
                        val status = i360_stitch_into(
                            file, input?.reinterpret(), raw.size.convert(), width, height, channels, firstRow, rows,
                            output?.reinterpret(), out.size.convert(), error,
                        )
                        status to out
                    }
                }
            }
        }
    }

    // The C API reads the pinned photo without a copy, thus a band call for each band costs nothing extra.
    // shortcut: the bands use the seam cache of the file, which tells photos apart by a sample of their bytes. Add
    // a C function with a callback if two photos ever differ only between the samples.
    @Throws(Exception::class)
    actual suspend fun stitchPhotoBands(
        raw: ByteArray,
        width: Int,
        height: Int,
        channels: Int,
        rowsPerBand: Int,
        onBand: PhotoBandHandler,
    ) = withContext(Dispatchers.IO) {
        requireRowsPerBand(rowsPerBand)
        var row = 0
        // One call also for a height of 0 or less: the bridge then reports the error.
        do {
            val rows = minOf(rowsPerBand, height - row)
            onBand.onBand(row, stitchPhotoBand(raw, width, height, channels, row, rows))
            row += rows
        } while (row < height)
    }

    @Throws(Exception::class)
    actual suspend fun stitchBracket(exposures: List<ByteArray>, width: Int, height: Int): ByteArray =
        withContext(Dispatchers.IO) {
            val pins = exposures.map { it.pin() }
            try {
                handle.use { file ->
                    checked { error ->
                        // The arrays have one more element: a list without photos then gives no null pointer.
                        val raws = allocArray<CPointerVar<UByteVar>>(pins.size + 1)
                        val sizes = allocArray<ULongVar>(pins.size + 1)
                        pins.forEachIndexed { i, pin ->
                            // An empty array has no address.
                            raws[i] = if (exposures[i].isEmpty()) null else pin.addressOf(0).reinterpret()
                            sizes[i] = exposures[i].size.toULong()
                        }
                        val out = alloc<I360Buffer>()
                        val status = i360_stitch_bracket(file, raws, sizes, pins.size, width, height, out.ptr, error)
                        status to if (status == I360_OK) out.bytes().also { i360_buffer_free(out.readValue()) } else null
                    }!!
                }
            } finally {
                pins.forEach { it.unpin() }
            }
        }

    @Throws(Exception::class)
    actual suspend fun videoMaps(lensWidth: Int, lensHeight: Int): VideoMaps = videoMaps(lensWidth, lensHeight, null)

    @Throws(Exception::class)
    actual suspend fun videoMaps(lensWidth: Int, lensHeight: Int, width: Int?): VideoMaps = withContext(Dispatchers.IO) {
        // -1 is the default width in the bridge. A negative width from the caller is an error there.
        require(width != -1) { "invalid argument: width must not be negative, it is -1" }
        handle.use { file ->
            checked { error ->
                val out = alloc<I360VideoMaps>()
                val status = i360_video_maps(file, lensWidth, lensHeight, width ?: -1, out.ptr, error)
                status to if (status == 0) {
                    VideoMaps(
                        out.width.toInt(), out.height.toInt(),
                        out.x0.bytes(), out.y0.bytes(), out.x1.bytes(), out.y1.bytes(), out.mask.bytes(),
                    ).also { i360_video_maps_free(out.readValue()) }
                } else {
                    null
                }
            }!!
        }
    }

    @Throws(Exception::class)
    actual fun liveView(lensSize: Int): LiveView = handle.use { file ->
        liveView { out, error -> i360_live_new_photo(file, lensSize, out, error) }
    }

    actual override fun close() = handle.free()

    actual companion object {
        // The C library has no GPU: the processor does the work for each value of gpu.
        @Throws(Exception::class)
        actual suspend fun open(path: String, gpu: GpuMode): Insta360File = createOnIo {
            checked { error ->
                val out = alloc<CPointerVar<I360File>>()
                val status = i360_open(path, out.ptr, error)
                // Only a successful open gives a file: a failed one must not wrap (and later free) a pointer.
                status to if (status == I360_OK) out.value?.let { Insta360File(it) } else null
            }!!
        }
    }
}

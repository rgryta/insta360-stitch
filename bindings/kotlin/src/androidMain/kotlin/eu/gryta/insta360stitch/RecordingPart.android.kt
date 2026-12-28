@file:JvmName("RecordingParts")

package eu.gryta.insta360stitch

import android.os.ParcelFileDescriptor

/**
 * A file of a recording that is open, for example from `contentResolver.openFileDescriptor(uri, "r")`: for `content://`
 * files. Close [file] and [secondLens] after [Recording.open] is complete. Their file position does not change.
 * Java: `RecordingParts.of(file, frameCount)`.
 */
@JvmName("of")
@JvmOverloads
fun RecordingPart(file: ParcelFileDescriptor, frameCount: Int, secondLens: ParcelFileDescriptor? = null): RecordingPart {
    val path = { open: ParcelFileDescriptor -> "/proc/self/fd/${open.fd}" }
    return RecordingPart(path(file), frameCount, secondLens?.let(path)).also { it.openFiles = listOf(file, secondLens) }
}

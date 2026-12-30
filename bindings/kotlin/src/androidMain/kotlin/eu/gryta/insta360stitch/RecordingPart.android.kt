@file:JvmName("RecordingParts")

package eu.gryta.insta360stitch

import android.os.ParcelFileDescriptor

/**
 * A file of a recording that is open, for example from `contentResolver.openFileDescriptor(uri, "r")`: for `content://`
 * files. Close [file] and [secondLens] after [Recording.open] is complete. Their file position does not change.
 * Java: `RecordingParts.of(file)`.
 *
 * The arguments of [Recording.decoderArgs] and [Recording.encoderArgs] have the numbers of the descriptors: keep the files
 * open while ffmpeg reads them, in the process of the app. ffmpeg and [Recording.soundList] open the files again by these
 * numbers, and Android can refuse it. Then copy the files to the cache folder of the app.
 */
@JvmName("of")
@JvmOverloads
fun RecordingPart(file: ParcelFileDescriptor, frameCount: Int? = null, secondLens: ParcelFileDescriptor? = null): RecordingPart {
    val path = { open: ParcelFileDescriptor -> "/proc/self/fd/${open.fd}" }
    return RecordingPart(path(file), frameCount, secondLens?.let(path)).also { it.openFiles = listOf(file, secondLens) }
}

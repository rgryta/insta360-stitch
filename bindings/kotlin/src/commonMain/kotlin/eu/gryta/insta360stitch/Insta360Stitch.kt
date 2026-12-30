package eu.gryta.insta360stitch

/**
 * Copies the MP4 file at [input] to [output] and adds the 360 video metadata (Spherical Video V1 and V2).
 * It also moves the `moov` box to the start, the same as ffmpeg `-movflags +faststart`.
 * Give ffmpeg an output without `+faststart`, then use this function. [output] must be a different file.
 * The function writes a temporary file next to [output] and renames it. Thus, after an error, [output] did not change.
 * It refuses a fragmented MP4 file. It also refuses a file a little smaller than 4 GB with 32-bit data offsets.
 */
expect suspend fun addSphericalMetadata(input: String, output: String)

/**
 * Groups the files of camera folders by their names, without a look into the files. Each group is one recording or one shot.
 * A long video has more than one file, in the order of the recording. The photos of an HDR bracket or a burst have one group
 * too: [Insta360File.recordingMode] tells which it is.
 *
 * Files with another extension than .insv, .insp and .lrv are not in the result. A file that does not belong to another one
 * is a group of one file, also a file with a name that is not from the camera. The groups are in the order of their names.
 */
expect fun groupFiles(paths: List<String>): List<List<CameraFile>>

/**
 * Reads the size, the frame rate and the number of frames of the lens streams from the header of the video file [path].
 * [secondLens] is the file with lens 1, when each lens has its own file.
 * @throws IOException if the read fails.
 * @throws Insta360UnsupportedException if the header does not have the video of a 360 camera.
 */
expect suspend fun lensStreams(path: String, secondLens: String? = null): LensStreams

/**
 * Adds the metadata to the JPEG file [jpeg] of a stitched photo, without a new encode: the packet that makes other programs
 * show it in 360 degrees, and the EXIF data (the time and the GPS position) of [sourcePath], the photo of the camera. It
 * replaces an XMP packet and EXIF data that the file has. Gives the new file.
 * @throws IllegalArgumentException if [jpeg] is not a JPEG file that is two times as wide as high.
 * @throws IOException if the read of [sourcePath] fails.
 */
expect suspend fun addPhotoMetadata(jpeg: ByteArray, sourcePath: String): ByteArray

/**
 * The directions of a view for [LiveView.points]: a mesh of [columns] x [rows] corners over the screen, row by row from the
 * top left corner. The corners at the edges are on the edges of the screen. All angles are in degrees.
 *
 * [yaw] turns the view to the right and [pitch] turns it up. With 0 and 0, it looks to the centre of the stitched picture.
 * [fov] is the field of view of the longer side of the screen (more than 0 and less than 180), and [aspect] is its width
 * divided by its height.
 * @throws IllegalArgumentException if a value is wrong.
 */
expect fun viewDirections(yaw: Double, pitch: Double, fov: Double, aspect: Double, columns: Int, rows: Int): FloatArray

/**
 * Gives the UTC offset of the camera in minutes, from the camera clock ([localTime], `YYYYMMDDhhmmss`) and the same
 * time in UTC. It gives null if the difference is not a real time zone. In that condition, the camera clock is wrong.
 */
expect fun cameraUtcOffsetMinutes(localTime: String, utcUnixSeconds: Long): Int?

/**
 * The ffmpeg `-filter_complex` for [Insta360File.videoMaps]. Input 0 is the .insv file.
 * Inputs 1 to 4 are x0, y0, x1 and y1 (`gray16le`). Input 5 is the mask (`gray`).
 * The X3, the ONE X2 and the ONE X write one file for each lens. Give the `_00_` file as input 0 and the `_10_` file as
 * input 6, and replace `[0:v:0]` with `[6:v:0]` and then `[0:v:1]` with `[0:v:0]`.
 */
expect val FFMPEG_FILTER: String

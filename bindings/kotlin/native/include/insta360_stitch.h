/*
 * The C API of the insta360-stitch bridge, for Kotlin/Native (iOS). src/capi.rs implements it.
 *
 * Each function that can fail returns a status (I360_OK or an error code) and writes the error message to *error.
 * Free the message with i360_string_free. A null pointer or a string that is not UTF-8 is I360_INVALID_ARGUMENT.
 * After a failure, do not read or free *out: only the functions whose comment says so set it to NULL.
 */
#ifndef INSTA360_STITCH_H
#define INSTA360_STITCH_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define I360_OK 0
/* The library cannot stitch the file. A retry will not help. */
#define I360_UNSUPPORTED 1
/* A read operation failed. A retry can help. */
#define I360_IO 2
/* The calling code gave a wrong value. */
#define I360_INVALID_ARGUMENT 3
/* An internal error. */
#define I360_PANIC 4

typedef struct I360File I360File;
typedef struct I360Defringer I360Defringer;
typedef struct I360Recording I360Recording;
typedef struct I360Video I360Video;
typedef struct I360LiveView I360LiveView;

/* Bytes that the library allocated. Free them with i360_buffer_free. */
typedef struct I360Buffer {
    uint8_t *data;
    size_t len;
    uint32_t width;
    uint32_t height;
} I360Buffer;

/* The remap planes: x0, y0, x1 and y1 are little-endian uint16 planes, mask is the blend weight of lens 0. */
typedef struct I360VideoMaps {
    uint32_t width;
    uint32_t height;
    I360Buffer x0;
    I360Buffer y0;
    I360Buffer x1;
    I360Buffer y1;
    I360Buffer mask;
} I360VideoMaps;

/* A file of a recording. frame_count is -1 for that of the header of the file. second_lens is NULL, or the file with lens 1 when each lens has its own file. */
typedef struct I360RecordingPart {
    const char *path;
    int32_t frame_count;
    const char *second_lens;
} I360RecordingPart;

/* stabilization is "lock", "follow", "off" or NULL (the default of Studio). start and end are in seconds, or NaN. */
typedef struct I360RecordingOptions {
    const char *stabilization;
    double start;
    double end;
    bool rolling_shutter;
    bool camera_trim;
    bool bullet_time_view;
} I360RecordingOptions;

/* seam_model is "builtin", the path of an ONNX file or NULL. width and scaled_lens_size are -1 for the default. */
typedef struct I360VideoOptions {
    const char *seam_model;
    int32_t width;
    int32_t scaled_lens_size;
    bool small_copy;
    bool ten_bits;
    bool seam_flow;
    bool color_fusion;
    bool seam_mix;
} I360VideoOptions;

/* Writes NULL to *out first: after a failure, *out is NULL. */
int32_t i360_open(const char *path, I360File **out, char **error);
/* Free a file one time, after all other calls on it are complete. */
void i360_free(I360File *file);

/* These give a string to free with i360_string_free, or NULL. */
char *i360_unsupported_reason(const I360File *file);
char *i360_local_time(const I360File *file);
char *i360_camera(const I360File *file);
char *i360_recording_mode(const I360File *file);
int32_t i360_offset_state(const I360File *file);
/* True for a PUREVIDEO (night) recording: the camera already filters its noise in time. */
bool i360_is_pure_video(const I360File *file);
/* True when Insta360 Studio denoises this video (not when the camera chip already filtered it in time). */
bool i360_studio_denoises(const I360File *file);
/* True when Insta360 Studio removes the purple fringes of this video: the camera asks for it. */
bool i360_studio_defringes(const I360File *file);
bool i360_is_time_shift(const I360File *file);
bool i360_is_bullet_time(const I360File *file);
/* These write at most len values to out and give the number of values. A NULL out only gives the number.
 * The highlight marks are in ms from the first frame. A GPS point has 4 values: the UTC time in ms, the latitude, the
 * longitude and the altitude in m. */
size_t i360_highlights_ms(const I360File *file, double *out, size_t len);
size_t i360_gps_track(const I360File *file, bool smooth, double *out, size_t len);
/* Writes the text of a GPX file, to free with i360_string_free, or NULL for a file without GPS data. */
int32_t i360_gpx(const I360File *file, bool smooth, char **out, char **error);
/* The ISO that was set by hand, or 0 for auto exposure. */
uint32_t i360_iso(const I360File *file);
bool i360_preview_size(const I360File *file, uint32_t *width, uint32_t *height);

int32_t i360_preview(const I360File *file, I360Buffer *out, char **error);
/* Stitches the rows first_row to first_row + rows - 1 into out (rows * width * channels bytes).
 * A NULL buffer with the length 0 is an empty buffer. */
int32_t i360_stitch_into(const I360File *file, const uint8_t *raw, size_t raw_len, int32_t width, int32_t height,
                         int32_t channels, int32_t first_row, int32_t rows, uint8_t *out, size_t out_len,
                         char **error);
/* Merges the count photos of an HDR bracket (RGB) and stitches the result. */
int32_t i360_stitch_bracket(const I360File *file, const uint8_t *const *raws, const size_t *raw_lens, int32_t count,
                            int32_t width, int32_t height, I360Buffer *out, char **error);
/* width -1 is the default width (2 * lens_width). */
int32_t i360_video_maps(const I360File *file, int32_t lens_width, int32_t lens_height, int32_t width,
                        I360VideoMaps *out, char **error);
/* Groups the files of camera folders by their names. For each file of a group, it writes 4 values to out, which has space
 * for 4 * count values: the number of the group, then the places in paths of the file, of its second lens and of its small
 * copy (-1 for none). It writes the number of values to *len. */
int32_t i360_group_files(const char *const *paths, size_t count, int32_t *out, size_t *len, char **error);
/* Adds the 360 metadata and the EXIF data of the photo of the camera at source to the JPEG file of a stitched photo. */
int32_t i360_add_photo_metadata(const uint8_t *jpeg, size_t len, const char *source, I360Buffer *out, char **error);
/* The directions of a view for i360_live_points, for columns x rows corners: out->data has 3 float values for each one. */
int32_t i360_view_directions(double yaw, double pitch, double fov, double aspect, int32_t columns, int32_t rows,
                             I360Buffer *out, char **error);
/* Reads the lens streams from the header of a video. second_lens is NULL, or the file with lens 1. It writes 11 values to
 * out: the size, the height, side_by_side, the two numbers of the frame rate, the frames for each second, the number of
 * frames, full_range, ten_bits, the start (s) and small_copy. */
int32_t i360_lens_streams(const char *path, const char *second_lens, double *out, char **error);
int32_t i360_add_spherical_metadata(const char *input, const char *output, char **error);
bool i360_camera_utc_offset_minutes(const char *local_time, int64_t utc_unix_seconds, int32_t *minutes);
/* Do not free this string. */
const char *i360_ffmpeg_filter(void);

/* The filter for the purple fringes of a video (planar YUV 4:2:0). After a failure, *out is NULL. */
int32_t i360_defringer_new(int32_t width, int32_t height, bool ten_bits, I360Defringer **out, char **error);
/* Filters the next frame in its buffer. */
int32_t i360_defringer_apply(const I360Defringer *filter, uint8_t *frame, size_t len, char **error);
/* Free a filter one time, after all other calls on it are complete. */
void i360_defringer_free(I360Defringer *filter);

/* Reads the camera data of a video recording of one or more files. fps is NaN for the frame rate of the first file. After a
 * failure, *out is NULL. */
int32_t i360_recording_open(const I360RecordingPart *parts, size_t count, double fps,
                            const I360RecordingOptions *options, I360Recording **out, char **error);
/* Free a recording one time, after all other calls on it are complete. A video stitcher does not need it. */
void i360_recording_free(I360Recording *recording);
/* Writes at most len values to out and gives the number of values. A NULL out only gives the number. The values: the
 * number of frames, the first frame and the number of frames of the range, file_times, to_end, the first and the last
 * frame of the Bullet Time cut (-1 for no cut), then the number of frames of each part. */
size_t i360_recording_info(const I360Recording *recording, int32_t *out, size_t len);
/* As i360_recording_info: the frame rate, then the values of i360_lens_streams if the header of the first file has them. */
size_t i360_recording_streams(const I360Recording *recording, double *out, size_t len);
/* As the functions of a file, for all the files of the recording. The marks are in ms of the output. */
size_t i360_recording_highlights_ms(const I360Recording *recording, double *out, size_t len);
size_t i360_recording_gps_track(const I360Recording *recording, bool smooth, double *out, size_t len);
int32_t i360_recording_gpx(const I360Recording *recording, bool smooth, char **out, char **error);
/* The message index for the user, to free with i360_string_free, or NULL after the last one. */
char *i360_recording_note(const I360Recording *recording, int32_t index);
/* Writes the row of a lens stream in its square, or -1 for a square stream. */
int32_t i360_recording_band_offset(const I360Recording *recording, int32_t lens_width, int32_t lens_height,
                                   int32_t *row, char **error);

/* A live view: where the lens pictures show the directions of a view. lens_size is the size of the lens streams of a
 * recording, or the height of a photo. After a failure, *out is NULL. */
int32_t i360_live_new(const I360Recording *recording, int32_t lens_size, bool small_copy, I360LiveView **out,
                      char **error);
int32_t i360_live_new_photo(const I360File *file, int32_t lens_size, I360LiveView **out, char **error);
/* Free a live view one time, after all other calls on it are complete. It does not need the recording or the file. */
void i360_live_free(I360LiveView *view);
/* Frame n of the range (0 for a photo). For each of the count directions (3 values: right, up, to the centre of the
 * stitched picture), it writes 5 values: x and y in lens 0, x and y in lens 1 (0 to 1), the weight of lens 0. */
int32_t i360_live_points(const I360LiveView *view, int32_t n, const float *directions, size_t count, float *out,
                         char **error);

/* Stitches the frames of a recording on the processor. After a failure, *out is NULL. */
int32_t i360_video_new(const I360Recording *recording, int32_t lens_size, const I360VideoOptions *options,
                       I360Video **out, char **error);
/* Free a video stitcher one time, after all other calls on it are complete. */
void i360_video_free(I360Video *video);
/* 4 values, as i360_recording_info: the width and the height of an output frame, then the number of bytes of an input
 * frame and of an output frame. */
size_t i360_video_sizes(const I360Video *video, int32_t *out, size_t len);
/* These write a stitched frame to *out, to free with i360_buffer_free. When none is ready, out->data is NULL. */
int32_t i360_video_push(const I360Video *video, const uint8_t *frame, size_t len, I360Buffer *out, char **error);
int32_t i360_video_finish(const I360Video *video, I360Buffer *out, char **error);
int32_t i360_video_frame(const I360Video *video, int32_t n, const uint8_t *frame, size_t len, I360Buffer *out,
                         char **error);
/* The next frame of i360_video_push is frame n of the range. */
int32_t i360_video_seek(const I360Video *video, int32_t n, char **error);

void i360_string_free(char *value);
void i360_buffer_free(I360Buffer buffer);
void i360_video_maps_free(I360VideoMaps maps);

#endif

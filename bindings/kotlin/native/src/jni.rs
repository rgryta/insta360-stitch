//! The JNI functions of `eu.gryta.insta360stitch.Native`, for Android and the JVM.
//! Each function maps a failure to a Java exception, the same way: see `ThrowJava`.

use jni::errors::ErrorPolicy;
use jni::objects::{
    JByteArray, JClass, JDoubleArray, JFloatArray, JIntArray, JObject, JObjectArray, JString,
    JValue,
};
use jni::strings::JNIString;
use jni::sys::{jboolean, jdouble, jfloat, jint, jlong, jsize};
use jni::{jni_sig, jni_str, Env, EnvUnowned};

/// The `gpuOff` argument of the open and denoiser functions.
fn gpu_mode(off: jboolean) -> core::GpuMode {
    if off {
        core::GpuMode::Off
    } else {
        core::GpuMode::Auto
    }
}

use crate::{
    add_spherical_metadata, core, gps_values, guarded, photo_band, size,
    video::{self, live_points, seconds, Part, RecordingHandle, VideoArgs, VideoHandle},
    DefringeHandle, DenoiseHandle, Failure, Handle,
};

/// The rows of one band in `stitch`.
const BAND_ROWS: usize = 64;

/// A failure in a JNI function: from the bridge, or from a JNI call.
enum JniFailure {
    Bridge(Failure),
    Jni(jni::errors::Error),
}

impl From<jni::errors::Error> for JniFailure {
    fn from(error: jni::errors::Error) -> Self {
        JniFailure::Jni(error)
    }
}

impl From<core::Error> for JniFailure {
    fn from(error: core::Error) -> Self {
        JniFailure::Bridge(Failure::Core(error))
    }
}

impl From<Failure> for JniFailure {
    fn from(failure: Failure) -> Self {
        JniFailure::Bridge(failure)
    }
}

type JniResult<T> = Result<T, JniFailure>;

/// Throws the Java exception for a failure, then returns the default value (0 or null) to Java.
/// - unsupported: `Insta360UnsupportedException` (the reason), i/o: `IOException`, invalid argument:
///   `IllegalArgumentException`, panic: `IllegalStateException`, no space in the Java heap: `OutOfMemoryError`.
/// - The messages are the same as in the Node.js package.
struct ThrowJava;

fn throw(env: &mut Env, class: &jni::strings::JNIStr, message: String) -> jni::errors::Result<()> {
    if !env.exception_check() {
        // `find_class` uses the class loader of `Native`. `throw_new` with a name uses the context class loader of the
        // thread first: that can give the class of another copy of the library, which the caller cannot catch.
        let class = env.find_class(class)?;
        // throw_new gives Err(JavaException) after it throws. The exception then goes to Java, as necessary.
        let _ = env.throw_new(class, JNIString::from(message));
    }
    Ok(())
}

impl<T: Default> ErrorPolicy<T, JniFailure> for ThrowJava {
    type Captures<'unowned_env_local: 'native_method, 'native_method> = ();

    fn on_error<'unowned_env_local: 'native_method, 'native_method>(
        env: &mut Env<'unowned_env_local>,
        _cap: &mut (),
        failure: JniFailure,
    ) -> jni::errors::Result<T> {
        match failure {
            JniFailure::Bridge(Failure::Core(core::Error::Unsupported(reason))) => throw(
                env,
                jni_str!("eu/gryta/insta360stitch/Insta360UnsupportedException"),
                reason,
            )?,
            JniFailure::Bridge(Failure::Core(error @ core::Error::Io(_))) => {
                throw(env, jni_str!("java/io/IOException"), error.to_string())?
            }
            JniFailure::Bridge(Failure::Core(core::Error::InvalidArgument(reason))) => throw(
                env,
                jni_str!("java/lang/IllegalArgumentException"),
                format!("invalid argument: {reason}"),
            )?,
            JniFailure::Bridge(Failure::Panic) => panic_exception(env)?,
            JniFailure::Jni(jni::errors::Error::JniCall(jni::errors::JniError::NoMemory)) => throw(
                env,
                jni_str!("java/lang/OutOfMemoryError"),
                "no space for an array of the stitcher in the Java heap".into(),
            )?,
            // A JNI error has a pending Java exception, or it is an error in the bridge.
            JniFailure::Jni(error) => throw(
                env,
                jni_str!("java/lang/IllegalStateException"),
                format!("internal error: {error}"),
            )?,
        }
        Ok(T::default())
    }

    fn on_panic<'unowned_env_local: 'native_method, 'native_method>(
        env: &mut Env<'unowned_env_local>,
        _cap: &mut (),
        _payload: Box<dyn std::any::Any + Send + 'static>,
    ) -> jni::errors::Result<T> {
        panic_exception(env)?;
        Ok(T::default())
    }
}

fn panic_exception(env: &mut Env) -> jni::errors::Result<()> {
    throw(
        env,
        jni_str!("java/lang/IllegalStateException"),
        "internal error: the stitcher panicked".into(),
    )
}

/// Gives the handle that Kotlin keeps. Kotlin guarantees that it is not freed during the call.
fn handle<'a>(handle: jlong) -> &'a Handle {
    // SAFETY: `handle` comes from `open`, and Kotlin frees it only after all calls on it are complete.
    unsafe { &*(handle as *const Handle) }
}

/// Gives the denoiser that Kotlin keeps. Kotlin guarantees that it is not freed during the call.
fn denoiser<'a>(handle: jlong) -> &'a DenoiseHandle {
    // SAFETY: `handle` comes from `denoiserNew`, and Kotlin frees it only after all calls on it are complete.
    unsafe { &*(handle as *const DenoiseHandle) }
}

fn optional_string<'local>(
    env: &mut Env<'local>,
    value: Option<&str>,
) -> JniResult<JString<'local>> {
    Ok(match value {
        Some(value) => env.new_string(value)?,
        None => JString::default(),
    })
}

/// See `keep_library_loaded`.
#[cfg(windows)]
#[unsafe(no_mangle)]
pub extern "system" fn JNI_OnLoad(
    _vm: *mut jni::sys::JavaVM,
    _reserved: *mut std::ffi::c_void,
) -> jint {
    insta360_stitch::keep_library_loaded();
    jni::sys::JNI_VERSION_1_8
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_open<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    path: JString<'local>,
    gpu_off: jboolean,
) -> jlong {
    env.with_env(|env| -> JniResult<jlong> {
        let path = path.try_to_string(env)?;
        let handle = guarded(|| Handle::open(path, gpu_mode(gpu_off)))?;
        Ok(Box::into_raw(Box::new(handle)) as jlong)
    })
    .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_free<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) {
    if handle != 0 {
        // SAFETY: `handle` comes from `open`, and Kotlin calls `free` one time, after all other calls.
        drop(unsafe { Box::from_raw(handle as *mut Handle) });
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_unsupportedReason<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> JString<'local> {
    env.with_env(|env| optional_string(env, handle(file).unsupported_reason()))
        .resolve::<ThrowJava>()
}

/// The name of the GPU that stitched the last full photo, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_photoGpu<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> JString<'local> {
    let gpu = handle(file).stitcher.photo_gpu().and_then(Result::ok);
    env.with_env(|env| optional_string(env, gpu.as_deref()))
        .resolve::<ThrowJava>()
}

/// Why the processor stitched the last full photo, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_photoGpuReason<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> JString<'local> {
    let reason = handle(file).stitcher.photo_gpu().and_then(Result::err);
    env.with_env(|env| optional_string(env, reason.as_deref()))
        .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_localTime<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> JString<'local> {
    env.with_env(|env| optional_string(env, handle(file).local_time()))
        .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_camera<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> JString<'local> {
    env.with_env(|env| optional_string(env, handle(file).camera()))
        .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_recordingMode<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> JString<'local> {
    env.with_env(|env| optional_string(env, handle(file).recording_mode()))
        .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_offsetState<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> jint {
    handle(file).offset_state()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_isPureVideo<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> jboolean {
    handle(file).is_pure_video()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_studioDenoises<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> jboolean {
    handle(file).studio_denoises()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_studioDefringes<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> jboolean {
    handle(file).stitcher.trailer.studio_defringes()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_isTimeShift<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> jboolean {
    handle(file).stitcher.trailer.is_time_shift()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_isBulletTime<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> jboolean {
    handle(file).stitcher.trailer.is_bullet_time()
}

fn double_array<'local>(env: &mut Env<'local>, values: &[f64]) -> JniResult<JDoubleArray<'local>> {
    let array = env.new_double_array(values.len())?;
    array.set_region(env, 0, values)?;
    Ok(array)
}

fn float_array<'local>(env: &mut Env<'local>, values: &[f32]) -> JniResult<JFloatArray<'local>> {
    let array = env.new_float_array(values.len())?;
    array.set_region(env, 0, values)?;
    Ok(array)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_highlightsMs<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> JDoubleArray<'local> {
    env.with_env(|env| double_array(env, &handle(file).stitcher.trailer.highlights_ms()))
        .resolve::<ThrowJava>()
}

/// Gives 4 values for each point: the UTC time (ms), the latitude, the longitude and the altitude.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_gpsTrack<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
    smooth: jboolean,
) -> JDoubleArray<'local> {
    env.with_env(|env| double_array(env, &handle(file).gps_track(smooth)))
        .resolve::<ThrowJava>()
}

/// Gives the text of a GPX file, or null for a file without GPS data.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_gpx<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
    smooth: jboolean,
) -> JString<'local> {
    env.with_env(|env| {
        let gpx = guarded(|| handle(file).gpx(smooth))?;
        optional_string(env, gpx.as_deref())
    })
    .resolve::<ThrowJava>()
}

/// Gives the ISO that was set by hand, or 0 for auto exposure.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_iso<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> jint {
    handle(file).iso()
}

/// Gives the denoise setting of Studio as `[knee, limit]`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_denoiseSettings<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
    lens_size: jint,
    fps: jdouble,
) -> JFloatArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let (knee, limit) = guarded(|| handle(file).denoise_settings(lens_size, fps))?;
        float_array(env, &[knee, limit as jfloat])
    })
    .resolve::<ThrowJava>()
}

/// Gives `[width, height]`, or null if the trailer has no preview.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_previewSize<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
) -> JIntArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        Ok(match handle(file).preview_size() {
            Some((width, height)) => {
                let array = env.new_int_array(2)?;
                array.set_region(env, 0, &[width as jint, height as jint])?;
                array
            }
            None => Default::default(),
        })
    })
    .resolve::<ThrowJava>()
}

/// Gives the RGB data of the preview, and writes `[width, height]` into `size`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_preview<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
    size: JIntArray<'local>,
) -> JByteArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let (width, height, rgb) = guarded(|| handle(file).preview())?;
        size.set_region(env, 0, &[width as jint, height as jint])?;
        Ok(env.byte_array_from_slice(&rgb)?)
    })
    .resolve::<ThrowJava>()
}

/// Stitches the rows `firstRow` to `firstRow + rows - 1` of the photo. The full photo is `0, height`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_stitch<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
    raw: JByteArray<'local>,
    width: jint,
    height: jint,
    channels: jint,
    first_row: jint,
    rows: jint,
) -> JByteArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        // One copy into Rust. A critical section would stop the garbage collector during the stitch.
        let raw = env.convert_byte_array(&raw)?;
        let file = handle(file);
        // Check all the arguments before Java makes the output array.
        let (source, (first_row, rows), len) = guarded(|| {
            let (source, band) = photo_band(&raw, width, height, channels, first_row, rows)?;
            let len = core::photo_len(&source, Some(band))?;
            if let Some(reason) = file.stitcher.unsupported_reason() {
                return Err(core::Error::Unsupported(reason.into()).into());
            }
            Ok((source, band, len))
        })?;
        let out = env.new_byte_array(len)?;
        let row_len = source.width * source.channels;
        let copy = |row: usize, band: &[u8]| -> JniResult<()> {
            // SAFETY: i8 and u8 have the same size and alignment. jni's byte_array_from_slice does the same cast.
            let bytes =
                unsafe { std::slice::from_raw_parts(band.as_ptr().cast::<i8>(), band.len()) };
            out.set_region(env, ((row - first_row) * row_len) as jsize, bytes)?;
            Ok(())
        };
        // Stitch in bands into a small buffer, thus Rust does not hold a second full copy of the photo. A full photo
        // goes to the GPU when there is one; it makes its own seam: the cache of the `Stitcher` is for band calls,
        // and its fingerprint can give a full photo the seam of an earlier photo.
        if first_row == 0 && rows == source.height {
            file.stitcher.photo_bands(&source, BAND_ROWS, copy)?;
            return Ok(out);
        }
        let end = first_row + rows;
        let mut buffer = vec![0; rows.min(BAND_ROWS) * row_len];
        let mut row = first_row;
        while row < end {
            let band = &mut buffer[..(end - row).min(BAND_ROWS) * row_len];
            guarded(|| Ok(file.stitcher.photo_into(&source, row, band)?))?;
            copy(row, band)?;
            row += band.len() / row_len;
        }
        Ok(out)
    })
    .resolve::<ThrowJava>()
}

/// Merges the photos of an HDR bracket (RGB) and stitches the result.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_stitchBracket<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
    raws: JObjectArray<'local, JByteArray<'local>>,
    width: jint,
    height: jint,
) -> JByteArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let mut photos = Vec::new();
        for i in 0..raws.len(env)? {
            let raw = raws.get_element(env, i)?;
            photos.push(env.convert_byte_array(&raw)?.into());
        }
        let out = guarded(|| handle(file).stitch_bracket(photos, width, height))?;
        Ok(env.byte_array_from_slice(&out)?)
    })
    .resolve::<ThrowJava>()
}

/// Stitches the full photo and calls `onBand(firstRow, band)` for each band of `rowsPerBand` rows.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_stitchBands<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
    raw: JByteArray<'local>,
    width: jint,
    height: jint,
    channels: jint,
    rows_per_band: jint,
    on_band: JObject<'local>,
) {
    env.with_env(|env| -> JniResult<()> {
        // One copy into Rust for the full photo, see `stitch`.
        let raw = env.convert_byte_array(&raw)?;
        let (source, _) = photo_band(&raw, width, height, channels, 0, height)?;
        let rows = size(rows_per_band, "rowsPerBand")?;
        handle(file)
            .stitcher
            .photo_bands(&source, rows, |first_row, band| {
                // The frame releases each band after its call. Else all the bands stay in memory until the return.
                env.with_local_frame(4, |env| -> JniResult<()> {
                    let band = env.byte_array_from_slice(band)?;
                    let args = [JValue::Int(first_row as jint), JValue::Object(&band)];
                    env.call_method(&on_band, jni_str!("onBand"), jni_sig!("(I[B)V"), &args)?;
                    Ok(())
                })
            })
    })
    .resolve::<ThrowJava>()
}

/// Gives the planes x0, y0, x1, y1 and the mask, and writes `[width, height]` into `size`.
/// `width` is -1 for the default width (`2 * lensWidth`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_videoMaps<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
    lens_width: jint,
    lens_height: jint,
    width: jint,
    size: JIntArray<'local>,
) -> JObjectArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let width = (width != -1).then_some(width);
        let maps = guarded(|| handle(file).video_maps(lens_width, lens_height, width))?;
        size.set_region(env, 0, &[maps.width as jint, maps.height as jint])?;
        let planes = env.new_object_array(5, jni_str!("[B"), JObject::null())?;
        // Each plane is released after its copy into Java, thus only one is held two times.
        for (i, plane) in maps.planes.into_iter().chain([maps.mask]).enumerate() {
            let array = env.byte_array_from_slice(&plane)?;
            planes.set_element(env, i, &array)?;
        }
        Ok(planes)
    })
    .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_addSphericalMetadata<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    input: JString<'local>,
    output: JString<'local>,
) {
    env.with_env(|env| -> JniResult<()> {
        let (input, output) = (input.try_to_string(env)?, output.try_to_string(env)?);
        Ok(guarded(|| add_spherical_metadata(&input, &output))?)
    })
    .resolve::<ThrowJava>()
}

/// See `video::group_files`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_groupFiles<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    paths: JObjectArray<'local, JString<'local>>,
) -> JIntArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let paths = strings(env, &paths)?;
        let values = guarded(|| Ok(video::group_files(&paths)))?;
        int_array(env, &values)
    })
    .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_addPhotoMetadata<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    jpeg: JByteArray<'local>,
    source: JString<'local>,
) -> JByteArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let (jpeg, source) = (env.convert_byte_array(&jpeg)?, source.try_to_string(env)?);
        let out = guarded(|| video::add_photo_metadata(&jpeg, &source))?;
        Ok(env.byte_array_from_slice(&out)?)
    })
    .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_viewDirections<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    yaw: jdouble,
    pitch: jdouble,
    fov: jdouble,
    aspect: jdouble,
    columns: jint,
    rows: jint,
) -> JFloatArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let mesh = guarded(|| video::view_directions(yaw, pitch, fov, aspect, columns, rows))?;
        float_array(env, &mesh)
    })
    .resolve::<ThrowJava>()
}

/// See `video::lens_streams`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_lensStreams<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    path: JString<'local>,
    second_lens: JString<'local>,
) -> JDoubleArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let path = path.try_to_string(env)?;
        let second_lens = string_or_none(env, &second_lens)?;
        let streams = guarded(|| video::lens_streams(&path, second_lens.as_deref()))?;
        double_array(env, &streams)
    })
    .resolve::<ThrowJava>()
}

/// Gives the UTC offset of the camera in minutes, or `Int.MIN_VALUE` if the difference is not a real time zone.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_cameraUtcOffsetMinutes<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    local_time: JString<'local>,
    utc_unix_seconds: jlong,
) -> jint {
    env.with_env(|env| -> JniResult<jint> {
        let local_time = local_time.try_to_string(env)?;
        Ok(core::camera_utc_offset_minutes(&local_time, utc_unix_seconds).unwrap_or(jint::MIN))
    })
    .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_ffmpegFilter<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    env.with_env(|env| -> JniResult<_> { Ok(env.new_string(core::FFMPEG_FILTER)?) })
        .resolve::<ThrowJava>()
}

/// With `has_settings`, the filter uses `knee` and `limit` (from `denoiseSettings`), times `strength`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_denoiserNew<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    width: jint,
    height: jint,
    strength: jfloat,
    has_settings: jboolean,
    knee: jfloat,
    limit: jint,
    gpu_off: jboolean,
    ten_bits: jboolean,
) -> jlong {
    env.with_env(|_env| -> JniResult<jlong> {
        let (settings, gpu) = (has_settings.then_some((knee, limit)), gpu_mode(gpu_off));
        let denoiser =
            guarded(|| DenoiseHandle::new(width, height, strength, settings, gpu, ten_bits))?;
        Ok(Box::into_raw(Box::new(denoiser)) as jlong)
    })
    .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_denoiserFree<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) {
    if handle != 0 {
        // SAFETY: `handle` comes from `denoiserNew`, and Kotlin calls `denoiserFree` one time, after all other calls.
        drop(unsafe { Box::from_raw(handle as *mut DenoiseHandle) });
    }
}

/// The name of the GPU that filters the frames, or null when the processor filters them.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_denoiserGpu<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) -> JString<'local> {
    env.with_env(|env| optional_string(env, denoiser(handle).gpu.as_deref()))
        .resolve::<ThrowJava>()
}

/// Why the processor filters the frames, or null when a GPU filters them.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_denoiserGpuReason<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) -> JString<'local> {
    env.with_env(|env| optional_string(env, denoiser(handle).gpu_reason.as_deref()))
        .resolve::<ThrowJava>()
}

/// Pushes a frame. Gives the filtered frame, or null when none is ready.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_denoiserPush<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
    frame: JByteArray<'local>,
) -> JByteArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        // One copy into Rust. A critical section would stop the garbage collector during the filter.
        let frame = env.convert_byte_array(&frame)?;
        let out = guarded(|| denoiser(handle).step(Some(&frame)))?;
        optional_bytes(env, out)
    })
    .resolve::<ThrowJava>()
}

/// Gives the next filtered frame after the last frame, or null when there is none.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_denoiserFinish<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) -> JByteArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let out = guarded(|| denoiser(handle).step(None))?;
        optional_bytes(env, out)
    })
    .resolve::<ThrowJava>()
}

/// Reads the trailer from an open file descriptor (Android `content://` files). The bridge duplicates the
/// descriptor, thus the caller can close its `ParcelFileDescriptor` after the call.
#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_openFd<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    fd: jint,
    gpu_off: jboolean,
) -> jlong {
    env.with_env(|_env| -> JniResult<jlong> {
        let handle = guarded(|| Handle::open_fd(fd, gpu_mode(gpu_off)))?;
        Ok(Box::into_raw(Box::new(handle)) as jlong)
    })
    .resolve::<ThrowJava>()
}

/// Stitches the `source` bitmap into the `output` bitmap (both `ARGB_8888`, the same size), without a copy.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_stitchBitmap<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
    source: JObject<'local>,
    output: JObject<'local>,
) {
    use crate::bitmap::LockedBitmap;
    env.with_env(|env| -> JniResult<()> {
        let raw = env.get_raw();
        Ok(guarded(|| {
            // SAFETY: the env and the two bitmaps are valid during this native method call. The locks end in it.
            let source = unsafe { LockedBitmap::lock(raw, source.as_raw(), "source") }?;
            let mut output = unsafe { LockedBitmap::lock(raw, output.as_raw(), "output") }?;
            if (output.width, output.height) != (source.width, source.height) {
                return Err(crate::invalid(
                    "the output bitmap must have the size of the source bitmap",
                ));
            }
            let photo = core::Image {
                width: source.width,
                height: source.height,
                channels: 4,
                data: source.bytes(),
            };
            handle(file).stitch_into(&photo, (0, source.height), output.bytes_mut())
        })?)
    })
    .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_defringerNew<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    width: jint,
    height: jint,
    ten_bits: jboolean,
) -> jlong {
    env.with_env(|_env| -> JniResult<jlong> {
        let filter = guarded(|| DefringeHandle::new(width, height, ten_bits))?;
        Ok(Box::into_raw(Box::new(filter)) as jlong)
    })
    .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_defringerFree<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) {
    if handle != 0 {
        // SAFETY: `handle` comes from `defringerNew`, and Kotlin calls `defringerFree` one time, after all other calls.
        drop(unsafe { Box::from_raw(handle as *mut DefringeHandle) });
    }
}

/// Gives the filtered frame in a new array.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_defringerApply<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
    frame: JByteArray<'local>,
) -> JByteArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let mut frame = env.convert_byte_array(&frame)?;
        // SAFETY: `handle` comes from `defringerNew`, and Kotlin frees it only after all calls on it are complete.
        let filter = unsafe { &*(handle as *const DefringeHandle) };
        guarded(|| filter.apply(&mut frame))?;
        Ok(env.byte_array_from_slice(&frame)?)
    })
    .resolve::<ThrowJava>()
}

/// Gives the recording that Kotlin keeps. Kotlin guarantees that it is not freed during the call.
fn recording<'a>(handle: jlong) -> &'a RecordingHandle {
    // SAFETY: `handle` comes from `recordingOpen`, and Kotlin frees it only after all calls on it are complete.
    unsafe { &*(handle as *const RecordingHandle) }
}

/// Gives the video stitcher that Kotlin keeps. Kotlin guarantees that it is not freed during the call.
fn video<'a>(handle: jlong) -> &'a VideoHandle {
    // SAFETY: `handle` comes from `videoNew`, and Kotlin frees it only after all calls on it are complete.
    unsafe { &*(handle as *const VideoHandle) }
}

fn string_or_none(env: &mut Env, value: &JString) -> JniResult<Option<String>> {
    Ok(match value.is_null() {
        true => None,
        false => Some(value.try_to_string(env)?),
    })
}

fn strings(env: &mut Env, array: &JObjectArray<JString>) -> JniResult<Vec<String>> {
    let mut values = Vec::new();
    for i in 0..array.len(env)? {
        let value = array.get_element(env, i)?;
        values.push(value.try_to_string(env)?);
        // Do not collect the references until the return.
        env.delete_local_ref(value);
    }
    Ok(values)
}

fn string_array<'local>(
    env: &mut Env<'local>,
    values: &[String],
) -> JniResult<JObjectArray<'local, JString<'local>>> {
    let array = env.new_object_type_array::<JString>(values.len(), JString::default())?;
    for (i, value) in values.iter().enumerate() {
        let value = env.new_string(value)?;
        array.set_element(env, i, &value)?;
        env.delete_local_ref(value);
    }
    Ok(array)
}

fn int_array<'local>(env: &mut Env<'local>, values: &[i32]) -> JniResult<JIntArray<'local>> {
    let array = env.new_int_array(values.len())?;
    array.set_region(env, 0, values)?;
    Ok(array)
}

fn optional_bytes<'local>(
    env: &mut Env<'local>,
    value: Option<Vec<u8>>,
) -> JniResult<JByteArray<'local>> {
    Ok(match value {
        Some(value) => env.byte_array_from_slice(&value)?,
        None => Default::default(),
    })
}

/// Reads a recording. The three arrays have one element for each file. `fps`, `start` and `end` are NaN for no value, a
/// number of frames is -1 for no value.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_recordingOpen<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    paths: JObjectArray<'local, JString<'local>>,
    frame_counts: JIntArray<'local>,
    second_lenses: JObjectArray<'local, JString<'local>>,
    fps: jdouble,
    stabilization: JString<'local>,
    rolling_shutter: jboolean,
    start: jdouble,
    end: jdouble,
    camera_trim: jboolean,
    bullet_time_view: jboolean,
) -> jlong {
    env.with_env(|env| -> JniResult<jlong> {
        let mut frames = vec![0; paths.len(env)?];
        frame_counts.get_region(env, 0, &mut frames)?;
        let mut parts: Vec<Part> = Vec::new();
        for (i, frames) in frames.into_iter().enumerate() {
            let (path, second) = (
                paths.get_element(env, i)?,
                second_lenses.get_element(env, i)?,
            );
            parts.push((
                path.try_to_string(env)?,
                frames,
                string_or_none(env, &second)?,
            ));
            // A recording can have many files: do not collect the references until the return.
            env.delete_local_ref(path);
            env.delete_local_ref(second);
        }
        let stabilization = string_or_none(env, &stabilization)?;
        let options = core::RecordingOptions {
            stabilization: None,
            rolling_shutter,
            start: seconds(start),
            end: seconds(end),
            camera_trim,
            bullet_time_view,
        };
        let (fps, stabilization) = (seconds(fps), stabilization.as_deref());
        let recording = guarded(|| RecordingHandle::open(parts, fps, stabilization, options))?;
        Ok(Box::into_raw(Box::new(recording)) as jlong)
    })
    .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_recordingFree<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) {
    if handle != 0 {
        // SAFETY: `handle` comes from `recordingOpen`, and Kotlin calls this one time, after all other calls.
        drop(unsafe { Box::from_raw(handle as *mut RecordingHandle) });
    }
}

/// See `RecordingHandle::info`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_recordingInfo<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) -> JIntArray<'local> {
    env.with_env(|env| int_array(env, &recording(handle).info))
        .resolve::<ThrowJava>()
}

/// Gives the message `index` for the user, or null after the last one.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_recordingNote<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
    index: jint,
) -> JString<'local> {
    let note = recording(handle).recording.notes.get(index as usize);
    env.with_env(|env| optional_string(env, note.map(String::as_str)))
        .resolve::<ThrowJava>()
}

/// See `RecordingHandle::streams`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_recordingStreams<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) -> JDoubleArray<'local> {
    env.with_env(|env| double_array(env, &recording(handle).streams()))
        .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_recordingHighlightsMs<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) -> JDoubleArray<'local> {
    env.with_env(|env| double_array(env, &recording(handle).recording.highlights_ms()))
        .resolve::<ThrowJava>()
}

/// As `gpsTrack`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_recordingGpsTrack<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
    smooth: jboolean,
) -> JDoubleArray<'local> {
    let track = || gps_values(&recording(handle).recording.gps_track(smooth));
    env.with_env(|env| double_array(env, &track()))
        .resolve::<ThrowJava>()
}

/// As `gpx`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_recordingGpx<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
    smooth: jboolean,
) -> JString<'local> {
    env.with_env(|env| {
        let gpx = guarded(|| Ok(recording(handle).recording.gpx(smooth)?))?;
        optional_string(env, gpx.as_deref())
    })
    .resolve::<ThrowJava>()
}

/// Gives the arguments of each run of ffmpeg, and writes the number of frames of each run into `frame_counts`, which has
/// one element for each file. `count`, `scaled_lens_size` and `threads` are -1 for no value.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_recordingDecoderArgs<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
    first: jint,
    count: jint,
    scaled_lens_size: jint,
    ten_bits: jboolean,
    hwaccel: JString<'local>,
    threads: jint,
    args: JObjectArray<'local, JString<'local>>,
    frame_counts: JIntArray<'local>,
) -> JObjectArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let options = video::DecoderArgs {
            scaled_lens_size,
            ten_bits,
            hwaccel: string_or_none(env, &hwaccel)?,
            threads,
            args: strings(env, &args)?,
        };
        let (args, counts) = guarded(|| recording(handle).decoder_args(first, count, options))?;
        frame_counts.set_region(env, 0, &counts)?;
        let class = jni_str!("[Ljava/lang/String;");
        let runs = env.new_object_array(args.len() as jsize, class, JObject::null())?;
        for (i, args) in args.iter().enumerate() {
            let args = string_array(env, args)?;
            runs.set_element(env, i, &args)?;
            env.delete_local_ref(args);
        }
        Ok(runs)
    })
    .resolve::<ThrowJava>()
}

/// `count` is -1 for no value.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_recordingEncoderArgs<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
    output: JString<'local>,
    width: jint,
    first: jint,
    count: jint,
    ten_bits: jboolean,
    video: JObjectArray<'local, JString<'local>>,
    sound_list: JString<'local>,
) -> JObjectArray<'local, JString<'local>> {
    env.with_env(|env| -> JniResult<_> {
        let (output, video) = (output.try_to_string(env)?, strings(env, &video)?);
        let sound_list = string_or_none(env, &sound_list)?;
        let list = sound_list.as_deref();
        let args = guarded(|| {
            recording(handle).encoder_args(&output, width, first, count, ten_bits, video, list)
        })?;
        string_array(env, &args)
    })
    .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_recordingSoundList<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) -> JString<'local> {
    env.with_env(|env| -> JniResult<_> {
        let list = guarded(|| recording(handle).sound_list())?;
        Ok(env.new_string(list)?)
    })
    .resolve::<ThrowJava>()
}

/// Gives the row of a lens stream in its square, or -1 for a square stream.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_recordingBandOffset<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
    lens_width: jint,
    lens_height: jint,
) -> jint {
    env.with_env(|_env| -> JniResult<jint> {
        Ok(guarded(|| {
            recording(handle).band_offset(lens_width, lens_height)
        })?)
    })
    .resolve::<ThrowJava>()
}

/// A video stitcher for a recording. `width` and `scaledLensSize` are -1 for no value.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_videoNew<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
    lens_size: jint,
    width: jint,
    scaled_lens_size: jint,
    small_copy: jboolean,
    ten_bits: jboolean,
    seam_flow: jboolean,
    color_fusion: jboolean,
    seam_model: JString<'local>,
    seam_mix: jboolean,
    gpu_off: jboolean,
) -> jlong {
    env.with_env(|env| -> JniResult<jlong> {
        let args = VideoArgs {
            width,
            scaled_lens_size,
            seam_model: string_or_none(env, &seam_model)?,
        };
        let frames = core::FrameOptions {
            small_copy,
            ten_bits,
            seam_mix,
            ..Default::default()
        };
        let options = core::VideoStitcherOptions {
            seam_flow,
            color_fusion,
            gpu: gpu_mode(gpu_off),
        };
        let video =
            guarded(|| recording(handle).video_stitcher(lens_size, args, frames, &options))?;
        Ok(Box::into_raw(Box::new(video)) as jlong)
    })
    .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_videoFree<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) {
    if handle != 0 {
        // SAFETY: `handle` comes from `videoNew`, and Kotlin calls `videoFree` one time, after all other calls.
        drop(unsafe { Box::from_raw(handle as *mut VideoHandle) });
    }
}

/// A live view of a recording.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_liveNew<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
    lens_size: jint,
    small_copy: jboolean,
) -> jlong {
    env.with_env(|_env| -> JniResult<jlong> {
        let live = guarded(|| recording(handle).live_view(lens_size, small_copy))?;
        Ok(Box::into_raw(Box::new(live)) as jlong)
    })
    .resolve::<ThrowJava>()
}

/// A live view of a photo.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_liveNewPhoto<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    file: jlong,
    lens_size: jint,
) -> jlong {
    env.with_env(|_env| -> JniResult<jlong> {
        let live = guarded(|| handle(file).live_view(lens_size))?;
        Ok(Box::into_raw(Box::new(live)) as jlong)
    })
    .resolve::<ThrowJava>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_liveFree<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) {
    if handle != 0 {
        // SAFETY: `handle` comes from `liveNew` or `liveNewPhoto`, and Kotlin calls `liveFree` one time, after all other calls.
        drop(unsafe { Box::from_raw(handle as *mut core::LiveView) });
    }
}

/// See `live_points`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_livePoints<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
    n: jint,
    directions: JFloatArray<'local>,
) -> JFloatArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let mut values = vec![0.0; directions.len(env)?];
        directions.get_region(env, 0, &mut values)?;
        // SAFETY: a pointer from `liveNew` or `liveNewPhoto` that is not freed: Kotlin holds the read lock during this call.
        let live = unsafe { &*(handle as *const core::LiveView) };
        let points = guarded(|| live_points(live, n, &values))?;
        float_array(env, &points)
    })
    .resolve::<ThrowJava>()
}

/// See `VideoHandle::sizes`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_videoSizes<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) -> JIntArray<'local> {
    env.with_env(|env| int_array(env, &video(handle).sizes))
        .resolve::<ThrowJava>()
}

/// The name of the GPU that stitches the frames, or null when the processor stitches them.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_videoGpu<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) -> JString<'local> {
    env.with_env(|env| optional_string(env, video(handle).gpu.as_deref()))
        .resolve::<ThrowJava>()
}

/// Why the processor stitches the frames, or null when a GPU stitches them.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_videoGpuReason<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) -> JString<'local> {
    env.with_env(|env| optional_string(env, video(handle).gpu_reason.as_deref()))
        .resolve::<ThrowJava>()
}

/// Pushes a frame. Gives the next stitched frame, or null when none is ready.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_videoPush<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
    frame: JByteArray<'local>,
) -> JByteArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let frame = env.convert_byte_array(&frame)?;
        let out = guarded(|| video(handle).step(Some(frame)))?;
        optional_bytes(env, out)
    })
    .resolve::<ThrowJava>()
}

/// Gives the next stitched frame after the last frame, or null when there is none.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_videoFinish<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
) -> JByteArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let out = guarded(|| video(handle).step(None))?;
        optional_bytes(env, out)
    })
    .resolve::<ThrowJava>()
}

/// Stitches frame `n` of the range at once.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_videoFrame<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
    n: jint,
    frame: JByteArray<'local>,
) -> JByteArray<'local> {
    env.with_env(|env| -> JniResult<_> {
        let frame = env.convert_byte_array(&frame)?;
        let out = guarded(|| video(handle).frame(n, &frame))?;
        optional_bytes(env, Some(out))
    })
    .resolve::<ThrowJava>()
}

/// Starts the sequence again at frame `n` of the range.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_videoSeek<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    handle: jlong,
    n: jint,
) {
    env.with_env(|_env| -> JniResult<()> { Ok(guarded(|| video(handle).seek(n))?) })
        .resolve::<ThrowJava>()
}

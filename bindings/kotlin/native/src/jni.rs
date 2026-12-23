//! The JNI functions of `eu.gryta.insta360stitch.Native`, for Android and the JVM.
//! Each function maps a failure to a Java exception, the same way: see `ThrowJava`.

use jni::errors::ErrorPolicy;
use jni::objects::{
    JByteArray, JClass, JFloatArray, JIntArray, JObject, JObjectArray, JString, JValue,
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
    add_spherical_metadata, core, guarded, photo_band, size, DenoiseHandle, Failure, Handle,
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
///   `IllegalArgumentException`, panic: `IllegalStateException`.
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

/// Keeps the library in memory until the process ends. The JVM releases the library after the garbage collector finds
/// its class loader (a hot reload in a server). But the worker threads of the stitch run until the process ends: Windows
/// then removes the code that they run, and the process crashes.
#[cfg(windows)]
#[unsafe(no_mangle)]
pub extern "system" fn JNI_OnLoad(
    _vm: *mut jni::sys::JavaVM,
    _reserved: *mut std::ffi::c_void,
) -> jint {
    use std::ffi::c_void;
    const PIN: u32 = 1;
    const FROM_ADDRESS: u32 = 4;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleExW(flags: u32, address: *const c_void, module: *mut *mut c_void) -> i32;
    }
    let mut module = std::ptr::null_mut();
    // SAFETY: the address is in this library, and `module` is a valid output.
    unsafe { GetModuleHandleExW(PIN | FROM_ADDRESS, JNI_OnLoad as *const c_void, &mut module) };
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
        let array = env.new_float_array(2)?;
        array.set_region(env, 0, &[knee, limit as jfloat])?;
        Ok(array)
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

#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_denoiserNew<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    width: jint,
    height: jint,
    strength: jfloat,
    gpu_off: jboolean,
) -> jlong {
    env.with_env(|_env| -> JniResult<jlong> {
        let denoiser =
            guarded(|| DenoiseHandle::new(width, height, strength, None, gpu_mode(gpu_off)))?;
        Ok(Box::into_raw(Box::new(denoiser)) as jlong)
    })
    .resolve::<ThrowJava>()
}

/// A denoiser with the setting `knee` and `limit` (from `denoiseSettings`), times `strength`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_eu_gryta_insta360stitch_Native_denoiserWithSettings<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    width: jint,
    height: jint,
    strength: jfloat,
    knee: jfloat,
    limit: jint,
    gpu_off: jboolean,
) -> jlong {
    env.with_env(|_env| -> JniResult<jlong> {
        let settings = Some((knee, limit));
        let denoiser =
            guarded(|| DenoiseHandle::new(width, height, strength, settings, gpu_mode(gpu_off)))?;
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
        Ok(match guarded(|| denoiser(handle).step(Some(&frame)))? {
            Some(out) => env.byte_array_from_slice(&out)?,
            None => Default::default(),
        })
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
        Ok(match guarded(|| denoiser(handle).step(None))? {
            Some(out) => env.byte_array_from_slice(&out)?,
            None => Default::default(),
        })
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
            let (width, height) = (source.width, source.height);
            handle(file).stitch_into(source.bytes(), width, height, 4, output.bytes_mut())
        })?)
    })
    .resolve::<ThrowJava>()
}

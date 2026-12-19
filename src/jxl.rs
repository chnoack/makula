//! Lossy JPEG XL encoding with libjxl, the reference library (BSD-3),
//! loaded when first needed: Makula starts without it, and takes any
//! release from 0.7 on.
//!
//! The binding covers only what encoding one 8-bit sRGB image takes. Its
//! structs mirror libjxl's headers (`jxl/codestream_header.h`,
//! `jxl/types.h`, `jxl/color_encoding.h`), which are stable across
//! versions: `JxlBasicInfo` keeps 100 bytes of padding for that, and the
//! tests check its size and defaults against the library.

use std::ffi::{CStr, CString, c_void};
use std::sync::OnceLock;

/// `JxlBasicInfo`.
#[repr(C)]
#[derive(Clone, Copy)]
struct BasicInfo {
    have_container: i32,
    xsize: u32,
    ysize: u32,
    bits_per_sample: u32,
    exponent_bits_per_sample: u32,
    intensity_target: f32,
    min_nits: f32,
    relative_to_max_display: i32,
    linear_below: f32,
    uses_original_profile: i32,
    have_preview: i32,
    have_animation: i32,
    orientation: i32,
    num_color_channels: u32,
    num_extra_channels: u32,
    alpha_bits: u32,
    alpha_exponent_bits: u32,
    alpha_premultiplied: i32,
    preview: [u32; 2],
    animation_tps_numerator: u32,
    animation_tps_denominator: u32,
    animation_num_loops: u32,
    animation_have_timecodes: i32,
    intrinsic_xsize: u32,
    intrinsic_ysize: u32,
    padding: [u8; 100],
}

/// `JxlPixelFormat`.
#[repr(C)]
struct PixelFormat {
    num_channels: u32,
    data_type: i32,
    endianness: i32,
    align: usize,
}

/// `JxlColorEncoding`, only ever filled in by libjxl: 104 bytes in
/// libjxl 0.13, with room to spare.
#[repr(C, align(8))]
struct ColorEncoding([u8; 256]);

/// `JXL_TYPE_UINT8`.
const TYPE_UINT8: i32 = 2;
/// `JXL_NATIVE_ENDIAN`.
const NATIVE_ENDIAN: i32 = 0;
/// `JXL_ENC_SUCCESS`, `JXL_ENC_NEED_MORE_OUTPUT`.
const SUCCESS: i32 = 0;
const NEED_MORE_OUTPUT: i32 = 2;

type Runner =
    unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, *const c_void, u32, u32) -> i32;

/// The libjxl functions Makula uses, from `libjxl` and `libjxl_threads`.
struct Api {
    encoder_create: unsafe extern "C" fn(*const c_void) -> *mut c_void,
    encoder_destroy: unsafe extern "C" fn(*mut c_void),
    init_basic_info: unsafe extern "C" fn(*mut BasicInfo),
    set_basic_info: unsafe extern "C" fn(*mut c_void, *const BasicInfo) -> i32,
    color_encoding_set_to_srgb: unsafe extern "C" fn(*mut ColorEncoding, i32),
    set_color_encoding: unsafe extern "C" fn(*mut c_void, *const ColorEncoding) -> i32,
    frame_settings_create: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void,
    set_frame_distance: unsafe extern "C" fn(*mut c_void, f32) -> i32,
    add_image_frame:
        unsafe extern "C" fn(*const c_void, *const PixelFormat, *const c_void, usize) -> i32,
    close_input: unsafe extern "C" fn(*mut c_void),
    process_output: unsafe extern "C" fn(*mut c_void, *mut *mut u8, *mut usize) -> i32,
    set_parallel_runner: unsafe extern "C" fn(*mut c_void, Runner, *mut c_void) -> i32,
    runner_create: unsafe extern "C" fn(*const c_void, usize) -> *mut c_void,
    runner_destroy: unsafe extern "C" fn(*mut c_void),
    runner_default_workers: unsafe extern "C" fn() -> usize,
    runner: Runner,
}

/// Where to look for the two libraries: the releases from newest to
/// oldest, each its `libjxl` and `libjxl_threads`.
fn candidates() -> Vec<(String, String)> {
    let mut names = Vec::new();
    // As named by its releases, then as linked by the developer files.
    let versions = (7..=30).rev().map(|minor| format!("0.{minor}"));
    if cfg!(target_os = "macos") {
        // Homebrew's folders, which macOS does not search by itself.
        for folder in ["", "/opt/homebrew/lib/", "/usr/local/lib/"] {
            for version in versions.clone() {
                names.push((
                    format!("{folder}libjxl.{version}.dylib"),
                    format!("{folder}libjxl_threads.{version}.dylib"),
                ));
            }
            names.push((
                format!("{folder}libjxl.dylib"),
                format!("{folder}libjxl_threads.dylib"),
            ));
        }
    } else {
        for version in versions {
            names.push((
                format!("libjxl.so.{version}"),
                format!("libjxl_threads.so.{version}"),
            ));
        }
        names.push(("libjxl.so".into(), "libjxl_threads.so".into()));
    }
    names
}

/// Open the library `name`, kept open for good.
fn open(name: &str) -> Option<*mut c_void> {
    let name = CString::new(name).ok()?;
    // SAFETY: `name` is a C string; libjxl runs no code that cares where
    // it is loaded from when it is.
    let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    (!handle.is_null()).then_some(handle)
}

/// The address of `symbol` in `library`.
fn symbol(library: *mut c_void, symbol: &CStr) -> Result<*mut c_void, String> {
    // SAFETY: `library` is a handle `open` returned, never closed.
    let address = unsafe { libc::dlsym(library, symbol.as_ptr()) };
    if address.is_null() {
        Err(format!(
            "the installed libjxl lacks {}",
            symbol.to_string_lossy()
        ))
    } else {
        Ok(address)
    }
}

impl Api {
    /// The libjxl functions, loaded on first use.
    fn get() -> Result<&'static Api, String> {
        static API: OnceLock<Result<Api, String>> = OnceLock::new();
        API.get_or_init(|| {
            let (jxl, threads) = candidates()
                .iter()
                .find_map(|(jxl, threads)| Some((open(jxl)?, open(threads)?)))
                .ok_or("Saving as JPEG XL needs libjxl, which is not installed")?;
            Self::load(jxl, threads)
        })
        .as_ref()
        .map_err(Clone::clone)
    }

    // Each function's type is that of the field it goes into.
    #[allow(clippy::missing_transmute_annotations)]
    fn load(jxl: *mut c_void, threads: *mut c_void) -> Result<Api, String> {
        macro_rules! load {
            ($library:expr, $name:literal) => {
                // SAFETY: the symbol is libjxl's function of that name,
                // whose C signature the field it goes into declares.
                unsafe { std::mem::transmute::<*mut c_void, _>(symbol($library, $name)?) }
            };
        }
        Ok(Api {
            encoder_create: load!(jxl, c"JxlEncoderCreate"),
            encoder_destroy: load!(jxl, c"JxlEncoderDestroy"),
            init_basic_info: load!(jxl, c"JxlEncoderInitBasicInfo"),
            set_basic_info: load!(jxl, c"JxlEncoderSetBasicInfo"),
            color_encoding_set_to_srgb: load!(jxl, c"JxlColorEncodingSetToSRGB"),
            set_color_encoding: load!(jxl, c"JxlEncoderSetColorEncoding"),
            frame_settings_create: load!(jxl, c"JxlEncoderFrameSettingsCreate"),
            set_frame_distance: load!(jxl, c"JxlEncoderSetFrameDistance"),
            add_image_frame: load!(jxl, c"JxlEncoderAddImageFrame"),
            close_input: load!(jxl, c"JxlEncoderCloseInput"),
            process_output: load!(jxl, c"JxlEncoderProcessOutput"),
            set_parallel_runner: load!(jxl, c"JxlEncoderSetParallelRunner"),
            runner_create: load!(threads, c"JxlThreadParallelRunnerCreate"),
            runner_destroy: load!(threads, c"JxlThreadParallelRunnerDestroy"),
            runner_default_workers: load!(
                threads,
                c"JxlThreadParallelRunnerDefaultNumWorkerThreads"
            ),
            runner: load!(threads, c"JxlThreadParallelRunner"),
        })
    }
}

/// The Butteraugli distance for `quality` (0 to 100), as `cjxl` and
/// `JxlEncoderDistanceFromQuality` (libjxl 0.9 on) map it.
fn distance_from_quality(quality: f32) -> f32 {
    if quality >= 100.0 {
        0.0
    } else if quality >= 30.0 {
        0.1 + (100.0 - quality) * 0.09
    } else {
        53.0 / 3000.0 * quality * quality - 23.0 / 20.0 * quality + 25.0
    }
}

/// An encoder and its worker threads, freed when dropped.
struct Encoder {
    api: &'static Api,
    encoder: *mut c_void,
    runner: *mut c_void,
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: both were created by libjxl, are freed only here, and the
        // encoder, which uses the runner, goes first.
        unsafe {
            if !self.encoder.is_null() {
                (self.api.encoder_destroy)(self.encoder);
            }
            if !self.runner.is_null() {
                (self.api.runner_destroy)(self.runner);
            }
        }
    }
}

/// Encode `pixels`, `width` × `height` 8-bit sRGB RGB rows without
/// padding, as a JPEG XL codestream at `quality` (0 to 100, as in `cjxl`).
pub fn encode(width: usize, height: usize, pixels: &[u8], quality: f32) -> Result<Vec<u8>, String> {
    let fail = |step: &str| Err(format!("JPEG XL encoding failed ({step})"));
    let (Ok(xsize), Ok(ysize)) = (u32::try_from(width), u32::try_from(height)) else {
        return fail("size");
    };
    if width == 0 || height == 0 || pixels.len() != width * height * 3 {
        return fail("size");
    }
    let api = Api::get()?;
    // SAFETY: every pointer handed to libjxl is either one it returned
    // (owned by `Encoder`, freed on drop, used only while it lives) or
    // points into a local or `pixels`/`out`, alive across the call; the
    // structs mirror libjxl's (checked by the tests). `pixels` holds exactly
    // the bytes the pixel format describes (checked above), and libjxl
    // copies them in `JxlEncoderAddImageFrame`.
    unsafe {
        let mut encoder = Encoder {
            api,
            encoder: (api.encoder_create)(std::ptr::null()),
            runner: std::ptr::null_mut(),
        };
        if encoder.encoder.is_null() {
            return fail("create");
        }
        encoder.runner = (api.runner_create)(std::ptr::null(), (api.runner_default_workers)());
        if !encoder.runner.is_null()
            && (api.set_parallel_runner)(encoder.encoder, api.runner, encoder.runner) != SUCCESS
        {
            return fail("threads");
        }

        let mut info = std::mem::MaybeUninit::<BasicInfo>::zeroed().assume_init();
        (api.init_basic_info)(&mut info);
        info.xsize = xsize;
        info.ysize = ysize;
        info.bits_per_sample = 8;
        info.num_color_channels = 3;
        // Lossy: in libjxl's own (XYB) colors.
        info.uses_original_profile = 0;
        if (api.set_basic_info)(encoder.encoder, &info) != SUCCESS {
            return fail("header");
        }
        let mut color = ColorEncoding([0; 256]);
        (api.color_encoding_set_to_srgb)(&mut color, 0);
        if (api.set_color_encoding)(encoder.encoder, &color) != SUCCESS {
            return fail("colors");
        }
        let settings = (api.frame_settings_create)(encoder.encoder, std::ptr::null());
        if settings.is_null()
            || (api.set_frame_distance)(settings, distance_from_quality(quality)) != SUCCESS
        {
            return fail("quality");
        }
        let format = PixelFormat {
            num_channels: 3,
            data_type: TYPE_UINT8,
            endianness: NATIVE_ENDIAN,
            align: 0,
        };
        if (api.add_image_frame)(settings, &format, pixels.as_ptr().cast(), pixels.len()) != SUCCESS
        {
            return fail("image");
        }
        (api.close_input)(encoder.encoder);

        let mut out = vec![0u8; (pixels.len() / 8).max(4096)];
        let mut used = 0;
        loop {
            let mut next = out.as_mut_ptr().add(used);
            let mut avail = out.len() - used;
            let status = (api.process_output)(encoder.encoder, &mut next, &mut avail);
            used = out.len() - avail;
            match status {
                SUCCESS => break,
                NEED_MORE_OUTPUT => out.resize(out.len() * 2, 0),
                _ => return fail("output"),
            }
        }
        out.truncate(used);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_structs_match_libjxl() {
        // Sizes as libjxl 0.13 (and earlier) compile them.
        assert_eq!(std::mem::size_of::<BasicInfo>(), 204);
        assert_eq!(std::mem::offset_of!(BasicInfo, num_color_channels), 52);
        assert_eq!(std::mem::offset_of!(BasicInfo, intrinsic_xsize), 96);
        assert_eq!(std::mem::size_of::<PixelFormat>(), 24);
        // libjxl fills in the defaults where they belong.
        let api = Api::get().unwrap();
        // SAFETY: as in `encode`.
        let info = unsafe {
            let mut info = std::mem::MaybeUninit::<BasicInfo>::zeroed().assume_init();
            (api.init_basic_info)(&mut info);
            info
        };
        assert_eq!((info.bits_per_sample, info.num_color_channels), (8, 3));
        assert_eq!(
            (info.animation_tps_numerator, info.animation_tps_denominator),
            (10, 1)
        );
        assert!(info.padding.iter().all(|&b| b == 0));
    }

    #[test]
    fn maps_quality_as_libjxl_does() {
        // Compared with libjxl's own mapping, where it has one (0.9 on).
        let jxl = candidates().iter().find_map(|(jxl, _)| open(jxl)).unwrap();
        let Ok(theirs) = symbol(jxl, c"JxlEncoderDistanceFromQuality") else {
            return;
        };
        // SAFETY: libjxl's `float JxlEncoderDistanceFromQuality(float)`.
        let theirs: unsafe extern "C" fn(f32) -> f32 = unsafe { std::mem::transmute(theirs) };
        for quality in [0.0, 10.0, 29.5, 30.0, 50.0, 75.0, 90.0, 99.9, 100.0, 120.0] {
            let expected = unsafe { theirs(quality) };
            assert!(
                (distance_from_quality(quality) - expected).abs() < 1e-4,
                "{quality}: {} vs {expected}",
                distance_from_quality(quality)
            );
        }
    }

    #[test]
    fn bad_sizes_fail() {
        assert!(encode(0, 1, &[], 75.0).is_err());
        assert!(encode(2, 2, &[0; 11], 75.0).is_err());
    }

    #[test]
    fn encodes_a_codestream() {
        let pixels: Vec<u8> = (0..64 * 64 * 3).map(|i| (i % 251) as u8).collect();
        let bytes = encode(64, 64, &pixels, 75.0).unwrap();
        assert_eq!(&bytes[..2], [0xff, 0x0a]);
    }
}

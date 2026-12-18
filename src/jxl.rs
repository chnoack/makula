//! Lossy JPEG XL encoding with libjxl, the reference library (BSD-3), found
//! with pkg-config at build time (see `build.rs`).
//!
//! The binding covers only what encoding one 8-bit sRGB image takes. Its
//! structs mirror libjxl's headers (`jxl/codestream_header.h`,
//! `jxl/types.h`, `jxl/color_encoding.h`), which are stable across
//! versions: `JxlBasicInfo` keeps 100 bytes of padding for that, and the
//! tests check its size and defaults against the library.

use std::ffi::c_void;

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

#[link(name = "jxl")]
unsafe extern "C" {
    fn JxlEncoderCreate(memory_manager: *const c_void) -> *mut c_void;
    fn JxlEncoderDestroy(encoder: *mut c_void);
    fn JxlEncoderInitBasicInfo(info: *mut BasicInfo);
    fn JxlEncoderSetBasicInfo(encoder: *mut c_void, info: *const BasicInfo) -> i32;
    fn JxlColorEncodingSetToSRGB(color: *mut ColorEncoding, is_gray: i32);
    fn JxlEncoderSetColorEncoding(encoder: *mut c_void, color: *const ColorEncoding) -> i32;
    fn JxlEncoderFrameSettingsCreate(encoder: *mut c_void, source: *const c_void) -> *mut c_void;
    fn JxlEncoderSetFrameDistance(settings: *mut c_void, distance: f32) -> i32;
    fn JxlEncoderDistanceFromQuality(quality: f32) -> f32;
    fn JxlEncoderAddImageFrame(
        settings: *const c_void,
        format: *const PixelFormat,
        buffer: *const c_void,
        size: usize,
    ) -> i32;
    fn JxlEncoderCloseInput(encoder: *mut c_void);
    fn JxlEncoderProcessOutput(
        encoder: *mut c_void,
        next_out: *mut *mut u8,
        avail_out: *mut usize,
    ) -> i32;
    fn JxlEncoderSetParallelRunner(
        encoder: *mut c_void,
        runner: Runner,
        opaque: *mut c_void,
    ) -> i32;
}

#[link(name = "jxl_threads")]
unsafe extern "C" {
    fn JxlThreadParallelRunnerCreate(memory_manager: *const c_void, workers: usize) -> *mut c_void;
    fn JxlThreadParallelRunnerDestroy(runner: *mut c_void);
    fn JxlThreadParallelRunnerDefaultNumWorkerThreads() -> usize;
    fn JxlThreadParallelRunner(
        runner: *mut c_void,
        opaque: *mut c_void,
        init: *const c_void,
        func: *const c_void,
        start: u32,
        end: u32,
    ) -> i32;
}

/// An encoder and its worker threads, freed when dropped.
struct Encoder {
    encoder: *mut c_void,
    runner: *mut c_void,
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: both were created by libjxl, are freed only here, and the
        // encoder, which uses the runner, goes first.
        unsafe {
            if !self.encoder.is_null() {
                JxlEncoderDestroy(self.encoder);
            }
            if !self.runner.is_null() {
                JxlThreadParallelRunnerDestroy(self.runner);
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
    // SAFETY: every pointer handed to libjxl is either one it returned
    // (owned by `Encoder`, freed on drop, used only while it lives) or
    // points into a local or `pixels`/`out`, alive across the call; the
    // structs mirror libjxl's (checked by the tests). `pixels` holds exactly
    // the bytes the pixel format describes (checked above), and libjxl
    // copies them in `JxlEncoderAddImageFrame`.
    unsafe {
        let mut encoder = Encoder {
            encoder: JxlEncoderCreate(std::ptr::null()),
            runner: std::ptr::null_mut(),
        };
        if encoder.encoder.is_null() {
            return fail("create");
        }
        encoder.runner = JxlThreadParallelRunnerCreate(
            std::ptr::null(),
            JxlThreadParallelRunnerDefaultNumWorkerThreads(),
        );
        if !encoder.runner.is_null()
            && JxlEncoderSetParallelRunner(encoder.encoder, JxlThreadParallelRunner, encoder.runner)
                != SUCCESS
        {
            return fail("threads");
        }

        let mut info = std::mem::MaybeUninit::<BasicInfo>::zeroed().assume_init();
        JxlEncoderInitBasicInfo(&mut info);
        info.xsize = xsize;
        info.ysize = ysize;
        info.bits_per_sample = 8;
        info.num_color_channels = 3;
        // Lossy: in libjxl's own (XYB) colors.
        info.uses_original_profile = 0;
        if JxlEncoderSetBasicInfo(encoder.encoder, &info) != SUCCESS {
            return fail("header");
        }
        let mut color = ColorEncoding([0; 256]);
        JxlColorEncodingSetToSRGB(&mut color, 0);
        if JxlEncoderSetColorEncoding(encoder.encoder, &color) != SUCCESS {
            return fail("colors");
        }
        let settings = JxlEncoderFrameSettingsCreate(encoder.encoder, std::ptr::null());
        if settings.is_null()
            || JxlEncoderSetFrameDistance(settings, JxlEncoderDistanceFromQuality(quality))
                != SUCCESS
        {
            return fail("quality");
        }
        let format = PixelFormat {
            num_channels: 3,
            data_type: TYPE_UINT8,
            endianness: NATIVE_ENDIAN,
            align: 0,
        };
        if JxlEncoderAddImageFrame(settings, &format, pixels.as_ptr().cast(), pixels.len())
            != SUCCESS
        {
            return fail("image");
        }
        JxlEncoderCloseInput(encoder.encoder);

        let mut out = vec![0u8; (pixels.len() / 8).max(4096)];
        let mut used = 0;
        loop {
            let mut next = out.as_mut_ptr().add(used);
            let mut avail = out.len() - used;
            let status = JxlEncoderProcessOutput(encoder.encoder, &mut next, &mut avail);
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
        // SAFETY: as in `encode`.
        let info = unsafe {
            let mut info = std::mem::MaybeUninit::<BasicInfo>::zeroed().assume_init();
            JxlEncoderInitBasicInfo(&mut info);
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

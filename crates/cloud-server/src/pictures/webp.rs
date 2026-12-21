//! Lossy WebP encoding through `libwebp` ([ADR 0081] § 3, [ADR 0083]): the one place where the server calls C.
//!
//! [`encode_rgba`] wraps `WebPEncodeRGBA`, libwebp's simple encoding API, and frees its output with `WebPFree`. The
//! input is always pixels that the server decoded or rendered itself, in a buffer whose size this module checks
//! before the call.
//!
//! [ADR 0081]: ../../../../docs/decisions/0081-s3-owner-decisions-the-fold-sgdb-images-profile-pictures-avatars-and-the-audit-log-view.md
//! [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md

// The FFI calls of this module; the rest of the crate stays free of unsafe code.
#![allow(unsafe_code)]

use std::ffi::c_int;

/// The quality of every stored size ([ADR 0083]).
///
/// [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md
pub const QUALITY: f32 = 80.0;

/// Encodes `rgba` (straight alpha, 8 bits a channel, rows without padding) of `width` by `height` pixels as lossy WebP
/// with its alpha channel, at `quality` (0 to 100). `None` when the buffer does not match the size, a side is 0 or
/// larger than WebP allows, or libwebp fails.
pub fn encode_rgba(rgba: &[u8], width: u32, height: u32, quality: f32) -> Option<Vec<u8>> {
    // WebP's own limit is 16383 a side; the server only encodes 512 and less.
    const MAX_SIDE: u32 = 16383;
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return None;
    }
    let stride = width.checked_mul(4)?;
    let expected = usize::try_from(u64::from(stride) * u64::from(height)).ok()?;
    if rgba.len() != expected {
        return None;
    }
    let (width, height, stride) = (
        c_int::try_from(width).ok()?,
        c_int::try_from(height).ok()?,
        c_int::try_from(stride).ok()?,
    );
    let mut output: *mut u8 = std::ptr::null_mut();
    // SAFETY: `rgba` holds `stride * height` bytes, checked above, and libwebp only reads them. `output` is a valid
    // place for the pointer that libwebp allocates; it is freed below with `WebPFree`, whatever the result.
    let len = unsafe {
        libwebp_sys::WebPEncodeRGBA(rgba.as_ptr(), width, height, stride, quality, &mut output)
    };
    if output.is_null() {
        return None;
    }
    // SAFETY: on success libwebp wrote `len` bytes at `output`; on failure `len` is 0 and nothing is read.
    let bytes = (len > 0).then(|| unsafe { std::slice::from_raw_parts(output, len) }.to_vec());
    // SAFETY: `output` was allocated by libwebp and is freed exactly once.
    unsafe { libwebp_sys::WebPFree(output.cast()) };
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_lossy_webp_with_alpha_that_decodes_back() {
        let (width, height) = (32u32, 16u32);
        let mut rgba = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let alpha = if x < width / 2 { 255 } else { 0 };
                rgba.extend_from_slice(&[(x * 8) as u8, (y * 16) as u8, 128, alpha]);
            }
        }
        let webp = encode_rgba(&rgba, width, height, QUALITY).unwrap();
        assert_eq!(&webp[..4], b"RIFF");
        assert_eq!(&webp[8..12], b"WEBP");
        // Lossy (`VP8 `), with an alpha chunk: the extended format.
        assert_eq!(&webp[12..16], b"VP8X");
        assert!(webp.windows(4).any(|w| w == b"ALPH"));
        assert!(webp.windows(4).any(|w| w == b"VP8 "));
        let decoded = image::load_from_memory_with_format(&webp, image::ImageFormat::WebP)
            .unwrap()
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (width, height));
        assert_eq!(decoded.get_pixel(0, 0).0[3], 255);
        assert_eq!(decoded.get_pixel(width - 1, 0).0[3], 0);
    }

    #[test]
    fn refuses_a_buffer_that_does_not_match_the_size() {
        let rgba = vec![0u8; 4 * 4 * 4];
        assert!(encode_rgba(&rgba, 4, 4, QUALITY).is_some());
        assert!(encode_rgba(&rgba, 4, 5, QUALITY).is_none());
        assert!(encode_rgba(&rgba[1..], 4, 4, QUALITY).is_none());
        assert!(encode_rgba(&[], 0, 0, QUALITY).is_none());
        assert!(encode_rgba(&rgba, 0, 16, QUALITY).is_none());
        assert!(encode_rgba(&rgba, 16384, 1, QUALITY).is_none());
    }
}

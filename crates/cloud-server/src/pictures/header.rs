//! The width and height that a raster's header declares, read from the bytes alone ([ADR 0083] § Reading the input):
//! no decoder runs, nothing is allocated or decompressed, so [`super::check_input`] can refuse a decompression bomb on
//! the request's own task, before a conversion slot is taken. The decoder checks the size again with its limits
//! ([`super::convert::raster_square`]).
//!
//! - PNG: the `IHDR` chunk, which must come first.
//! - JPEG: the first start-of-frame segment (`SOF0` to `SOF15`, not `DHT`, `JPG` or `DAC`), found by walking the
//!   segments from the start; an `SOS` or `EOI` before it is invalid.
//! - WebP: the first chunk, `VP8 ` (lossy), `VP8L` (lossless) or `VP8X` (extended: the canvas size).
//!
//! [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md

use super::{ConvertError, SourceType};

fn be16(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_be_bytes(
        bytes.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn le16(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_le_bytes(
        bytes.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn le24(bytes: &[u8], at: usize) -> Option<u32> {
    let b = bytes.get(at..at + 3)?;
    Some(u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16)
}

fn png(bytes: &[u8]) -> Option<(u32, u32)> {
    // Signature (8), then the first chunk: length (4), type (4), width (4), height (4).
    if bytes.get(12..16)? != b"IHDR" {
        return None;
    }
    Some((be32(bytes, 16)?, be32(bytes, 20)?))
}

fn jpeg(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        if *bytes.get(at)? != 0xFF {
            return None;
        }
        // Fill bytes before a marker.
        while *bytes.get(at + 1)? == 0xFF {
            at += 1;
        }
        let marker = *bytes.get(at + 1)?;
        match marker {
            // Markers without a segment.
            0x01 | 0xD0..=0xD7 => at += 2,
            // The image data or the end, before any frame.
            0xD9 | 0xDA => return None,
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                // Length (2), precision (1), height (2), width (2).
                return Some((be16(bytes, at + 7)?, be16(bytes, at + 5)?));
            }
            _ => {
                let length = usize::try_from(be16(bytes, at + 2)?).ok()?;
                if length < 2 {
                    return None;
                }
                at += 2 + length;
            }
        }
    }
}

fn webp(bytes: &[u8]) -> Option<(u32, u32)> {
    // `RIFF`, size, `WEBP`, then the first chunk: its type (4) and size (4), then its data at 20.
    match bytes.get(12..16)? {
        b"VP8 " => {
            // Frame tag (3), start code (3), then width and height (14 bits each, and 2 bits of scale).
            if bytes.get(23..26)? != [0x9D, 0x01, 0x2A] {
                return None;
            }
            Some((le16(bytes, 26)? & 0x3FFF, le16(bytes, 28)? & 0x3FFF))
        }
        b"VP8L" => {
            // Signature 0x2F, then width - 1 and height - 1 in 14 bits each.
            if *bytes.get(20)? != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes(bytes.get(21..25)?.try_into().ok()?);
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        b"VP8X" => {
            // Flags (1), reserved (3), canvas width - 1 and height - 1 (24 bits each).
            Some((le24(bytes, 24)? + 1, le24(bytes, 27)? + 1))
        }
        _ => None,
    }
}

/// The declared width and height of a raster. `422 pictures.invalid` for a header that cannot be read.
pub fn dimensions(source: SourceType, bytes: &[u8]) -> Result<(u32, u32), ConvertError> {
    match source {
        SourceType::Png => png(bytes),
        SourceType::Jpeg => jpeg(bytes),
        SourceType::Webp => webp(bytes),
        SourceType::Svg => None,
    }
    .ok_or(ConvertError::Invalid)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{DynamicImage, ImageFormat, RgbaImage};

    use super::*;

    fn encoded(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
        let image = DynamicImage::ImageRgba8(RgbaImage::new(width, height));
        let image = if format == ImageFormat::Jpeg {
            DynamicImage::ImageRgb8(image.to_rgb8())
        } else {
            image
        };
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, format).unwrap();
        bytes.into_inner()
    }

    #[test]
    fn reads_the_size_that_the_encoders_wrote() {
        for (source, format) in [
            (SourceType::Png, ImageFormat::Png),
            (SourceType::Jpeg, ImageFormat::Jpeg),
            (SourceType::Webp, ImageFormat::WebP),
        ] {
            for (width, height) in [(1, 1), (300, 200), (17, 4000)] {
                let bytes = encoded(width, height, format);
                assert_eq!(
                    dimensions(source, &bytes),
                    Ok((width, height)),
                    "{format:?}"
                );
            }
        }
        // A lossy WebP, as libwebp writes it, and an extended one (with alpha).
        let lossy = super::super::webp::encode_rgba(&vec![255; 30 * 20 * 4], 30, 20, 80.0).unwrap();
        assert_eq!(&lossy[12..16], b"VP8 ");
        assert_eq!(dimensions(SourceType::Webp, &lossy), Ok((30, 20)));
        let mut rgba = vec![255; 30 * 20 * 4];
        rgba[3] = 0;
        let extended = super::super::webp::encode_rgba(&rgba, 30, 20, 80.0).unwrap();
        assert_eq!(&extended[12..16], b"VP8X");
        assert_eq!(dimensions(SourceType::Webp, &extended), Ok((30, 20)));
    }

    #[test]
    fn a_jpeg_frame_after_other_segments_is_found_and_a_broken_one_is_invalid() {
        let jpeg = encoded(40, 30, ImageFormat::Jpeg);
        // An APP1 segment and fill bytes before the rest.
        let mut padded = vec![
            0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x06, b'E', b'x', b'i', b'f', 0xFF, 0xFF,
        ];
        padded.extend_from_slice(&jpeg[2..]);
        assert_eq!(dimensions(SourceType::Jpeg, &padded), Ok((40, 30)));
        for broken in [
            vec![0xFF, 0xD8],
            vec![0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02],
            vec![0xFF, 0xD8, 0xFF, 0xD9],
            vec![0xFF, 0xD8, 0x00],
            vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x01],
            vec![0xFF, 0xD8, 0xFF, 0xE0, 0xFF, 0xFF],
            vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08],
        ] {
            assert_eq!(
                dimensions(SourceType::Jpeg, &broken),
                Err(ConvertError::Invalid),
                "{broken:?}"
            );
        }
    }

    #[test]
    fn short_or_wrong_headers_are_invalid() {
        for (source, bytes) in [
            (SourceType::Png, b"\x89PNG\r\n\x1a\n".to_vec()),
            (
                SourceType::Png,
                b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIDAT\x00\x00\x00\x01\x00\x00\x00\x01".to_vec(),
            ),
            (SourceType::Webp, b"RIFF\x00\x00\x00\x00WEBP".to_vec()),
            (
                SourceType::Webp,
                b"RIFF\x00\x00\x00\x00WEBPALPH\x00\x00\x00\x00".to_vec(),
            ),
            (
                SourceType::Webp,
                b"RIFF\x00\x00\x00\x00WEBPVP8L\x05\x00\x00\x00\x00\x00\x00\x00\x00".to_vec(),
            ),
            (SourceType::Svg, b"<svg/>".to_vec()),
        ] {
            assert_eq!(dimensions(source, &bytes), Err(ConvertError::Invalid));
        }
        // A VP8X canvas of 16384 by 1: read as it is, for the side check to refuse.
        let mut vp8x = b"RIFF\x00\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x10\x00\x00\x00".to_vec();
        vp8x.extend_from_slice(&[0xFF, 0x3F, 0x00, 0x00, 0x00, 0x00]);
        assert_eq!(dimensions(SourceType::Webp, &vp8x), Ok((16384, 1)));
    }
}

//! The raster side of a conversion and the steps that every input shares: the crop square ([`fit_crop`]), the raster
//! decoding ([`raster_square`]), premultiplied scaling and the WebP files of each size ([`encode_sizes`]). See the
//! parent module's docs.

use std::io::Cursor;

use image::{
    DynamicImage, ImageBuffer, ImageDecoder, ImageFormat, ImageReader, Limits, Pixel, Rgba,
    RgbaImage,
    imageops::{self, FilterType},
    metadata::Orientation,
};
use protocol::{PICTURE_MAX_SIDE, PictureCrop, PictureSize};

use super::{ConvertError, Converted, SourceType, check_side, webp};

/// The most bytes a decoder may allocate for one input ([ADR 0083]): 320 MiB.
///
/// [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md
pub const MAX_DECODE_ALLOC: u64 = 320 * 1024 * 1024;

/// The side of the largest stored size, which every smaller one is scaled from.
pub const LARGEST: u32 = 512;

/// A square in pixels of an image: its top left corner and its side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Square {
    pub x: u32,
    pub y: u32,
    pub size: u32,
}

/// The square to keep of an image of `width` by `height` pixels (both at least 1). Without a crop the centred square
/// of the shorter side. A crop that reaches past the image is shrunk to the shorter side and then moved into the image
/// ([ADR 0083]), never refused. A crop's `size` is at least 1 ([`PictureCrop::check`]); 0 is treated as 1.
///
/// [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md
pub fn fit_crop(width: u32, height: u32, crop: Option<PictureCrop>) -> Square {
    let side = width.min(height).max(1);
    match crop {
        None => Square {
            x: (width.saturating_sub(side)) / 2,
            y: (height.saturating_sub(side)) / 2,
            size: side,
        },
        Some(crop) => {
            let size = crop.size.clamp(1, side);
            Square {
                x: crop.x.min(width.saturating_sub(size)),
                y: crop.y.min(height.saturating_sub(size)),
                size,
            }
        }
    }
}

fn format_of(source: SourceType) -> Result<ImageFormat, ConvertError> {
    match source {
        SourceType::Jpeg => Ok(ImageFormat::Jpeg),
        SourceType::Png => Ok(ImageFormat::Png),
        SourceType::Webp => Ok(ImageFormat::WebP),
        SourceType::Svg => Err(ConvertError::Invalid),
    }
}

/// The decoders' limits ([ADR 0083]): [`PICTURE_MAX_SIDE`] a side and [`MAX_DECODE_ALLOC`].
///
/// [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md
fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(PICTURE_MAX_SIDE);
    limits.max_image_height = Some(PICTURE_MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits
}

/// A decoder of `bytes` in `source`'s format, with [`limits`]: no pixel is decoded yet.
fn decoder(source: SourceType, bytes: &[u8]) -> Result<impl ImageDecoder + use<'_>, ConvertError> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format_of(source)?);
    reader.limits(limits());
    reader.into_decoder().map_err(|_| ConvertError::Invalid)
}

/// Where the shown square `square` of an image is in the image as stored, before `orientation` is applied. The stored
/// image is `width` by `height` pixels; a square stays a square of the same side.
pub fn stored_origin(
    orientation: Orientation,
    width: u32,
    height: u32,
    square: Square,
) -> (u32, u32) {
    let Square { x, y, size } = square;
    // `w - a - size`, never below 0 (the square is inside the shown image, so it never is).
    let back = |whole: u32, a: u32| whole.saturating_sub(a).saturating_sub(size);
    match orientation {
        Orientation::NoTransforms => (x, y),
        // Shown (X, Y) comes from stored (Y, height - 1 - X).
        Orientation::Rotate90 => (y, back(height, x)),
        Orientation::Rotate180 => (back(width, x), back(height, y)),
        // Shown (X, Y) comes from stored (width - 1 - Y, X).
        Orientation::Rotate270 => (back(width, y), x),
        Orientation::FlipHorizontal => (back(width, x), y),
        Orientation::FlipVertical => (x, back(height, y)),
        // A transpose: shown (X, Y) comes from stored (Y, X).
        Orientation::Rotate90FlipH => (y, x),
        Orientation::Rotate270FlipH => (back(width, y), back(height, x)),
    }
}

/// `true` for the orientations that swap the width and the height.
fn swaps_sides(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

/// Decodes a raster and returns the crop square scaled to [`LARGEST`] pixels, premultiplied. See the module docs.
///
/// Memory: the decoded image is the one large buffer. The crop square is read through a view of it
/// ([`imageops::crop_imm`]), scaled straight to [`LARGEST`] in the decoded pixel type, and only the small result is
/// oriented and made RGBA with 8 bits a channel. An image with alpha is premultiplied in place first, only inside the
/// square. The scaling's own buffer is the square's width by [`LARGEST`] rows of 32-bit float RGBA (64 MiB for a side
/// of 8192). The decoder's working memory (zune-jpeg's coefficients of a progressive JPEG, say) is not counted by
/// [`MAX_DECODE_ALLOC`]; the worker process's address space limit bounds it ([`super::worker`]).
///
/// A 16-bit image takes twice the bytes of an 8-bit one, so [`MAX_DECODE_ALLOC`] refuses the largest ones (an 8192 by
/// 8192 RGB PNG with 16 bits a channel needs 384 MiB): `422 pictures.invalid`. That is accepted: such a file is rare
/// as a profile picture, and the browser can send it smaller.
pub fn raster_square(
    source: SourceType,
    bytes: &[u8],
    crop: Option<PictureCrop>,
) -> Result<RgbaImage, ConvertError> {
    let mut decoder = decoder(source, bytes)?;
    let (width, height) = decoder.dimensions();
    check_side(width)?;
    check_side(height)?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    // The output buffer counts against the allocation limit, as `ImageReader::decode` does it.
    let mut rest = limits();
    rest.reserve(decoder.total_bytes())
        .map_err(|_| ConvertError::Invalid)?;
    decoder
        .set_limits(rest)
        .map_err(|_| ConvertError::Invalid)?;
    // The first frame of an animated PNG or WebP: the decoders' still image.
    let image = DynamicImage::from_decoder(decoder).map_err(|_| ConvertError::Invalid)?;

    let (shown_width, shown_height) = if swaps_sides(orientation) {
        (height, width)
    } else {
        (width, height)
    };
    let square = fit_crop(shown_width, shown_height, crop);
    let (x, y) = stored_origin(orientation, width, height, square);
    let mut largest = scaled_square(
        image,
        Square {
            x,
            y,
            size: square.size,
        },
    );
    // A square stays a square: orienting the small one is the same as orienting the large one first.
    largest.apply_orientation(orientation);
    Ok(largest.into_rgba8())
}

/// The square `square` of `image` (in stored pixels), scaled to [`LARGEST`] with Lanczos3, premultiplied, in the
/// decoded pixel type where it can be. See [`raster_square`].
fn scaled_square(image: DynamicImage, square: Square) -> DynamicImage {
    let Square { x, y, size } = square;
    macro_rules! scaled {
        ($buffer:expr, $variant:path) => {
            $variant(imageops::resize(
                &*imageops::crop_imm(&$buffer, x, y, size, size),
                LARGEST,
                LARGEST,
                FilterType::Lanczos3,
            ))
        };
    }
    match image {
        DynamicImage::ImageLuma8(buffer) => scaled!(buffer, DynamicImage::ImageLuma8),
        DynamicImage::ImageRgb8(buffer) => scaled!(buffer, DynamicImage::ImageRgb8),
        DynamicImage::ImageLuma16(buffer) => scaled!(buffer, DynamicImage::ImageLuma16),
        DynamicImage::ImageRgb16(buffer) => scaled!(buffer, DynamicImage::ImageRgb16),
        DynamicImage::ImageRgb32F(buffer) => scaled!(buffer, DynamicImage::ImageRgb32F),
        DynamicImage::ImageLumaA8(mut buffer) => {
            premultiply_square(&mut buffer, square);
            scaled!(buffer, DynamicImage::ImageLumaA8)
        }
        DynamicImage::ImageRgba8(mut buffer) => {
            premultiply_square(&mut buffer, square);
            scaled!(buffer, DynamicImage::ImageRgba8)
        }
        // 16-bit or float with alpha (PNG only, and small enough for the allocation limit): the square becomes RGBA
        // with 8 bits a channel first, a copy of the square only.
        other => {
            let mut part = other.crop_imm(x, y, size, size).into_rgba8();
            drop(other);
            premultiply(&mut part);
            DynamicImage::ImageRgba8(scale(&part, LARGEST))
        }
    }
}

/// Straight alpha to premultiplied, in place, for the pixels of `square` only. The alpha is the last channel.
fn premultiply_square<P: Pixel<Subpixel = u8>>(
    image: &mut ImageBuffer<P, Vec<u8>>,
    square: Square,
) {
    let channels = usize::from(P::CHANNEL_COUNT);
    let width = image.width() as usize;
    let (x, y, size) = (square.x as usize, square.y as usize, square.size as usize);
    let raw: &mut [u8] = image;
    for row in y..y + size {
        let start = (row * width + x) * channels;
        for pixel in raw[start..start + size * channels].chunks_exact_mut(channels) {
            premultiply_pixel(pixel);
        }
    }
}

/// One pixel of 8-bit channels, the alpha last, from straight to premultiplied alpha.
fn premultiply_pixel(pixel: &mut [u8]) {
    let Some((&mut alpha, colors)) = pixel.split_last_mut() else {
        return;
    };
    let alpha = u16::from(alpha);
    for channel in colors {
        *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
    }
}

/// Scales a square to `side` pixels with Lanczos3 (the same image when it has that size already).
pub fn scale(image: &RgbaImage, side: u32) -> RgbaImage {
    if image.dimensions() == (side, side) {
        image.clone()
    } else {
        image::imageops::resize(image, side, side, FilterType::Lanczos3)
    }
}

/// Straight alpha to premultiplied, in place.
pub fn premultiply(image: &mut RgbaImage) {
    for Rgba(pixel) in image.pixels_mut() {
        premultiply_pixel(pixel);
    }
}

/// Premultiplied alpha to straight, in place. A colour channel above the alpha (Lanczos3 rings a little) is cut to
/// it first.
pub fn demultiply(image: &mut RgbaImage) {
    for Rgba(pixel) in image.pixels_mut() {
        let alpha = pixel[3];
        if alpha == 0 {
            pixel[..3].fill(0);
            continue;
        }
        let alpha16 = u16::from(alpha);
        for channel in &mut pixel[..3] {
            let value = u16::from((*channel).min(alpha));
            *channel = ((value * 255 + alpha16 / 2) / alpha16) as u8;
        }
    }
}

/// The WebP files of every size from the [`LARGEST`] square (premultiplied): each smaller size is scaled from it, then
/// every size is made straight and encoded.
pub fn encode_sizes(largest: RgbaImage) -> Result<Converted, ConvertError> {
    if largest.dimensions() != (LARGEST, LARGEST) {
        return Err(ConvertError::Invalid);
    }
    let mut files = Vec::with_capacity(PictureSize::ALL.len());
    for size in PictureSize::ALL {
        let mut pixels = scale(&largest, size.as_px());
        demultiply(&mut pixels);
        let (width, height) = pixels.dimensions();
        let webp = webp::encode_rgba(pixels.as_raw(), width, height, webp::QUALITY)
            .ok_or(ConvertError::Invalid)?;
        files.push((size, webp));
    }
    Ok(Converted { files })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crop(x: u32, y: u32, size: u32) -> Option<PictureCrop> {
        Some(PictureCrop { x, y, size })
    }

    fn square(x: u32, y: u32, size: u32) -> Square {
        Square { x, y, size }
    }

    #[test]
    fn without_a_crop_the_centred_square_of_the_shorter_side() {
        assert_eq!(fit_crop(300, 200, None), square(50, 0, 200));
        assert_eq!(fit_crop(200, 301, None), square(0, 50, 200));
        assert_eq!(fit_crop(64, 64, None), square(0, 0, 64));
        assert_eq!(fit_crop(1, 8192, None), square(0, 4095, 1));
    }

    #[test]
    fn a_crop_inside_is_kept_and_one_past_the_edge_is_moved_and_shrunk() {
        assert_eq!(fit_crop(300, 200, crop(10, 20, 100)), square(10, 20, 100));
        assert_eq!(fit_crop(300, 200, crop(100, 0, 200)), square(100, 0, 200));
        // Moved back in.
        assert_eq!(
            fit_crop(300, 200, crop(250, 150, 100)),
            square(200, 100, 100)
        );
        // Shrunk to the shorter side, then moved.
        assert_eq!(fit_crop(300, 200, crop(0, 0, 201)), square(0, 0, 200));
        assert_eq!(
            fit_crop(300, 200, crop(299, 199, 5000)),
            square(100, 0, 200)
        );
        assert_eq!(
            fit_crop(300, 200, crop(u32::MAX, u32::MAX, u32::MAX)),
            square(100, 0, 200)
        );
        // A size of 0 never reaches here (`422`), but would be one pixel.
        assert_eq!(fit_crop(300, 200, crop(5, 5, 0)), square(5, 5, 1));
    }

    #[test]
    fn the_stored_origin_matches_what_the_orientation_shows() {
        // A small image where every pixel is different, so a wrong origin shows.
        let (width, height) = (7u32, 5u32);
        let stored = DynamicImage::ImageRgba8(RgbaImage::from_fn(width, height, |x, y| {
            Rgba([x as u8 * 30, y as u8 * 40, (x * height + y) as u8, 255])
        }));
        for orientation in [
            Orientation::NoTransforms,
            Orientation::Rotate90,
            Orientation::Rotate180,
            Orientation::Rotate270,
            Orientation::FlipHorizontal,
            Orientation::FlipVertical,
            Orientation::Rotate90FlipH,
            Orientation::Rotate270FlipH,
        ] {
            let mut shown = stored.clone();
            shown.apply_orientation(orientation);
            let (shown_width, shown_height) = (shown.width(), shown.height());
            assert_eq!(
                swaps_sides(orientation),
                (shown_width, shown_height) == (height, width)
            );
            for size in 1..=shown_width.min(shown_height) {
                for y in 0..=shown_height - size {
                    for x in 0..=shown_width - size {
                        let wanted = shown.crop_imm(x, y, size, size).to_rgba8();
                        let (sx, sy) =
                            stored_origin(orientation, width, height, square(x, y, size));
                        let mut got = stored.crop_imm(sx, sy, size, size);
                        got.apply_orientation(orientation);
                        assert_eq!(got.to_rgba8(), wanted, "{orientation:?} {x} {y} {size}");
                    }
                }
            }
        }
    }

    #[test]
    fn premultiplying_and_back_keeps_opaque_and_clears_transparent_pixels() {
        let mut image = RgbaImage::from_vec(
            3,
            1,
            vec![200, 100, 50, 255, 200, 100, 50, 0, 255, 255, 255, 128],
        )
        .unwrap();
        premultiply(&mut image);
        assert_eq!(image.get_pixel(0, 0).0, [200, 100, 50, 255]);
        assert_eq!(image.get_pixel(1, 0).0, [0, 0, 0, 0]);
        assert_eq!(image.get_pixel(2, 0).0, [128, 128, 128, 128]);
        // A ringing channel above the alpha is cut.
        image.get_pixel_mut(2, 0).0[0] = 140;
        demultiply(&mut image);
        assert_eq!(image.get_pixel(0, 0).0, [200, 100, 50, 255]);
        assert_eq!(image.get_pixel(1, 0).0, [0, 0, 0, 0]);
        assert_eq!(image.get_pixel(2, 0).0, [255, 255, 255, 128]);
    }

    #[test]
    fn encode_sizes_makes_four_webp_files_of_the_right_sides() {
        let largest = RgbaImage::from_pixel(LARGEST, LARGEST, Rgba([10, 200, 30, 255]));
        let converted = encode_sizes(largest).unwrap();
        let sizes: Vec<PictureSize> = converted.files.iter().map(|(size, _)| *size).collect();
        assert_eq!(sizes, PictureSize::ALL);
        for (size, bytes) in &converted.files {
            let decoded = image::load_from_memory_with_format(bytes, ImageFormat::WebP)
                .unwrap()
                .to_rgba8();
            assert_eq!(decoded.dimensions(), (size.as_px(), size.as_px()));
            let pixel = decoded.get_pixel(size.as_px() / 2, size.as_px() / 2).0;
            assert!(
                pixel[1] > 150 && pixel[0] < 60 && pixel[3] == 255,
                "{pixel:?}"
            );
        }
        assert_eq!(
            encode_sizes(RgbaImage::new(256, 256)),
            Err(ConvertError::Invalid)
        );
    }
}

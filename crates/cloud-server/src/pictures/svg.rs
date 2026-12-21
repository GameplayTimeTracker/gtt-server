//! The SVG side of a conversion ([ADR 0083] § Reading the input): an SVG is untrusted, so it is checked as XML before
//! `usvg` sees it, and rendered with nothing from outside.
//!
//! - At most [`PICTURE_SVG_MAX_BYTES`], UTF-8 (no SVGZ: `usvg` is built without it).
//! - Parsed once by `roxmltree` with DTDs refused: a `DOCTYPE` is an error, so no entity is declared or expanded.
//!   The parse stops at [`MAX_XML_NODES`] nodes of any kind.
//! - At most [`MAX_DEPTH`] levels of nesting (the root element is level 1) and [`MAX_ELEMENTS`] elements, counted on
//!   that tree; `usvg` also gets [`MAX_DEPTH`] as its own limit, which counts the copies that `use` makes.
//! - `usvg` converts the same tree, with no resource folder and an image resolver that resolves nothing: an `<image>`
//!   or `<feImage>` that names a file, a URL or a `data:` URL is left out, so no file is read and no embedded image
//!   is decoded outside the server's limits. `usvg` runs no script and fetches nothing.
//! - `usvg` is built without text support, so it has no font database at all (the ADR's "empty font database"):
//!   text is not drawn, and is no error.
//! - The intrinsic size must be 1 to 8192 a side (after rounding to whole pixels), like a raster. Only the crop
//!   square is rendered, straight into a 512 by 512 pixmap.
//!
//! [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md

use image::RgbaImage;
use protocol::{PICTURE_MAX_SIDE, PICTURE_SVG_MAX_BYTES, PictureCrop};
use resvg::{
    tiny_skia::{Pixmap, Transform},
    usvg::{self, ImageHrefResolver, roxmltree},
};

use super::{
    ConvertError,
    convert::{LARGEST, fit_crop},
};

/// The most levels of nesting of an SVG; the root element is level 1.
pub const MAX_DEPTH: u32 = 64;

/// The most elements of an SVG.
pub const MAX_ELEMENTS: usize = 10_000;

/// The most XML nodes of any kind (elements, text, comments) that the parser reads before it gives up: room for
/// [`MAX_ELEMENTS`] with text and comments between them, and a bound on the parser's memory.
pub const MAX_XML_NODES: u32 = 100_000;

/// The usvg options: nothing from outside. See the module docs.
fn options() -> usvg::Options<'static> {
    usvg::Options {
        resources_dir: None,
        image_href_resolver: ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        max_depth: MAX_DEPTH,
        ..usvg::Options::default()
    }
}

/// Parses an SVG and checks it against the limits of the module docs.
fn parse(bytes: &[u8]) -> Result<roxmltree::Document<'_>, ConvertError> {
    if bytes.len() as u64 > PICTURE_SVG_MAX_BYTES {
        return Err(ConvertError::Invalid);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ConvertError::Invalid)?;
    let document = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_XML_NODES,
            ..roxmltree::ParsingOptions::default()
        },
    )
    .map_err(|_| ConvertError::Invalid)?;
    check_limits(&document)?;
    Ok(document)
}

/// [`MAX_DEPTH`] and [`MAX_ELEMENTS`], walked without recursion, and never deeper than the limit.
fn check_limits(document: &roxmltree::Document<'_>) -> Result<(), ConvertError> {
    let mut elements = 0usize;
    let mut stack = vec![(document.root_element(), 1u32)];
    while let Some((node, depth)) = stack.pop() {
        elements += 1;
        if elements > MAX_ELEMENTS || depth > MAX_DEPTH {
            return Err(ConvertError::Invalid);
        }
        stack.extend(
            node.children()
                .filter(roxmltree::Node::is_element)
                .map(|child| (child, depth + 1)),
        );
    }
    Ok(())
}

/// One side of the intrinsic size in whole pixels: 1 to [`PICTURE_MAX_SIDE`].
fn side(value: f32) -> Result<u32, ConvertError> {
    let rounded = value.round();
    if rounded.is_finite() && rounded >= 1.0 && rounded <= PICTURE_MAX_SIDE as f32 {
        Ok(rounded as u32)
    } else {
        Err(ConvertError::Invalid)
    }
}

/// Renders the crop square of an SVG into a [`LARGEST`] by [`LARGEST`] image, premultiplied. See the module docs.
pub fn render(bytes: &[u8], crop: Option<PictureCrop>) -> Result<RgbaImage, ConvertError> {
    let document = parse(bytes)?;
    let tree =
        usvg::Tree::from_xmltree(&document, &options()).map_err(|_| ConvertError::Invalid)?;
    drop(document);
    let size = tree.size();
    let (width, height) = (side(size.width())?, side(size.height())?);
    let square = fit_crop(width, height, crop);
    let scale = LARGEST as f32 / square.size as f32;
    let transform = Transform::from_row(
        scale,
        0.0,
        0.0,
        scale,
        -(square.x as f32) * scale,
        -(square.y as f32) * scale,
    );
    let mut pixmap = Pixmap::new(LARGEST, LARGEST).ok_or(ConvertError::Invalid)?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    RgbaImage::from_raw(LARGEST, LARGEST, pixmap.take()).ok_or(ConvertError::Invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svg(body: &str) -> String {
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">{body}</svg>"#)
    }

    fn nested(levels: usize) -> String {
        let mut text =
            String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">"#);
        text.push_str(&"<g>".repeat(levels - 1));
        text.push_str(&"</g>".repeat(levels - 1));
        text.push_str("</svg>");
        text
    }

    #[test]
    fn the_depth_and_element_limits_are_exact() {
        assert!(parse(nested(64).as_bytes()).is_ok());
        assert_eq!(
            parse(nested(65).as_bytes()).err(),
            Some(ConvertError::Invalid)
        );
        let many = |count: usize| svg(&"<rect/>".repeat(count - 1));
        assert!(parse(many(MAX_ELEMENTS).as_bytes()).is_ok());
        assert_eq!(
            parse(many(MAX_ELEMENTS + 1).as_bytes()).err(),
            Some(ConvertError::Invalid)
        );
    }

    #[test]
    fn a_very_deep_document_is_refused_without_a_stack_overflow() {
        // As deep as fits in 1 MiB.
        let levels = 140_000;
        let text = nested(levels);
        assert!(text.len() as u64 <= PICTURE_SVG_MAX_BYTES);
        assert_eq!(parse(text.as_bytes()).err(), Some(ConvertError::Invalid));
        // Under the node limit too.
        let text = nested(60_000);
        assert_eq!(parse(text.as_bytes()).err(), Some(ConvertError::Invalid));
    }

    #[test]
    fn a_doctype_is_refused_even_without_entities() {
        let plain = svg("");
        assert!(parse(plain.as_bytes()).is_ok());
        let doctype = format!("<!DOCTYPE svg>{plain}");
        assert_eq!(parse(doctype.as_bytes()).err(), Some(ConvertError::Invalid));
    }

    #[test]
    fn the_intrinsic_size_must_be_1_to_8192_pixels() {
        assert_eq!(side(1.0), Ok(1));
        assert_eq!(side(0.6), Ok(1));
        assert_eq!(side(8192.4), Ok(8192));
        assert_eq!(side(0.4), Err(ConvertError::Invalid));
        assert_eq!(side(8192.6), Err(ConvertError::Invalid));
        assert_eq!(side(f32::NAN), Err(ConvertError::Invalid));
        assert_eq!(side(f32::INFINITY), Err(ConvertError::Invalid));
    }
}

//! The SVG side of a conversion ([ADR 0083] § Reading the input): an SVG is untrusted, so it is checked as XML before
//! `usvg` sees it, and rendered with nothing from outside.
//!
//! - At most [`PICTURE_SVG_MAX_BYTES`], UTF-8 (no SVGZ: `usvg` is built without it).
//! - Parsed once by `roxmltree` with DTDs refused: a `DOCTYPE` is an error, so no entity is declared or expanded.
//!   The parse stops at [`MAX_XML_NODES`] nodes of any kind.
//! - At most [`MAX_DEPTH`] levels of nesting (the root element is level 1) and [`MAX_ELEMENTS`] elements, counted on
//!   that tree as written. `usvg` also gets [`MAX_DEPTH`] as its own limit, on its own tree, where each `use` adds
//!   levels for its copy: a deep chain of `use` is refused there, but the limit says nothing about how many copies
//!   there are.
//! - The copies: [`MAX_ELEMENTS`] also bounds the elements counted with every `use` replaced by what it refers to,
//!   still on the XML ([`expanded_elements`]), so 4 levels of 20 `use` (160 000 copies from a few hundred bytes) are
//!   refused before `usvg` makes them. A `use` that refers to itself or to an element around it is refused too.
//! - After `usvg` built its tree, the nodes of that tree are counted, with the copies of `use`, the clip paths, masks,
//!   patterns and filter primitives ([`tree_nodes`]): more than [`MAX_ELEMENTS`] is refused before anything is drawn.
//! - None of this bounds the time of the drawing itself (a filter on a large region, say): the conversion runs in a
//!   worker process with a CPU and a wall-clock limit ([`super::worker`]).
//! - `usvg` converts the same tree, with no resource folder and an image resolver that resolves nothing: an `<image>`
//!   or `<feImage>` that names a file, a URL or a `data:` URL is left out, so no file is read and no embedded image
//!   is decoded outside the server's limits. `usvg` runs no script and fetches nothing.
//! - `usvg` is built without text support, so it has no font database at all (the ADR's "empty font database"):
//!   text is not drawn, and is no error.
//! - The intrinsic size must be 1 to 8192 a side (after rounding to whole pixels), like a raster. Only the crop
//!   square is rendered, straight into a 512 by 512 pixmap.
//!
//! [ADR 0083]: ../../../../docs/decisions/0083-profile-pictures-files-conversion-history-and-sync.md

use std::collections::HashMap;

use image::RgbaImage;
use protocol::{PICTURE_MAX_SIDE, PICTURE_SVG_MAX_BYTES, PictureCrop};
use resvg::{
    tiny_skia::{Pixmap, Transform},
    usvg::{self, Group, ImageHrefResolver, Node, roxmltree},
};

use super::{
    ConvertError,
    convert::{LARGEST, fit_crop},
};

/// The most levels of nesting of an SVG; the root element is level 1.
pub const MAX_DEPTH: u32 = 64;

/// The most elements of an SVG: as written, with the copies of `use` ([`expanded_elements`]), and the nodes of
/// `usvg`'s tree ([`tree_nodes`]).
pub const MAX_ELEMENTS: usize = 10_000;

/// The deepest nesting of `usvg`'s tree, with the clip paths, masks and patterns inside one another, that
/// [`tree_nodes`] walks: far above what [`MAX_DEPTH`] lets `usvg` build.
const MAX_TREE_DEPTH: u32 = 1024;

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
    if expanded_elements(&document)? > MAX_ELEMENTS {
        return Err(ConvertError::Invalid);
    }
    Ok(document)
}

/// The element that a `use` refers to, as `usvg` finds it: `href` without a namespace first, then `xlink:href`, and
/// only a `#id` in this document.
fn use_target<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    ids: &HashMap<&'a str, roxmltree::Node<'a, 'input>>,
) -> Option<roxmltree::Node<'a, 'input>> {
    const XLINK: &str = "http://www.w3.org/1999/xlink";
    let value = node
        .attributes()
        .find(|a| a.name() == "href" && a.namespace().is_none())
        .or_else(|| {
            node.attributes()
                .find(|a| a.name() == "href" && a.namespace() == Some(XLINK))
        })?
        .value();
    let id = value.trim().strip_prefix('#')?;
    ids.get(id).copied()
}

/// The elements of the document with every `use` counted as itself plus the elements of what it refers to (which may
/// hold more `use`): how many elements `usvg` would make at most. Saturates above [`MAX_ELEMENTS`]. A `use` that
/// refers to itself or to an element around it is [`ConvertError::Invalid`]. Walked without recursion, each element
/// once.
fn expanded_elements(document: &roxmltree::Document<'_>) -> Result<usize, ConvertError> {
    let ids: HashMap<&str, roxmltree::Node<'_, '_>> = document
        .descendants()
        .filter(roxmltree::Node::is_element)
        .filter_map(|node| node.attribute("id").map(|id| (id, node)))
        .collect();
    /// The child elements, and what a `use` refers to.
    fn dependencies<'a, 'input>(
        node: roxmltree::Node<'a, 'input>,
        ids: &HashMap<&'a str, roxmltree::Node<'a, 'input>>,
    ) -> Vec<roxmltree::Node<'a, 'input>> {
        let target = (node.tag_name().name() == "use")
            .then(|| use_target(node, ids))
            .flatten();
        node.children()
            .filter(roxmltree::Node::is_element)
            .chain(target)
            .collect()
    }
    // `None` while the element is being counted: met again then, it is a cycle.
    let mut counts: HashMap<roxmltree::NodeId, Option<usize>> = HashMap::new();
    let mut stack = vec![(document.root_element(), false)];
    while let Some((node, children_done)) = stack.pop() {
        if children_done {
            let total = dependencies(node, &ids)
                .into_iter()
                .map(|dependency| counts.get(&dependency.id()).copied().flatten().unwrap_or(0))
                .fold(1usize, |sum, count| sum.saturating_add(count))
                .min(MAX_ELEMENTS + 1);
            counts.insert(node.id(), Some(total));
            continue;
        }
        match counts.get(&node.id()) {
            Some(Some(_)) => continue,
            Some(None) => return Err(ConvertError::Invalid),
            None => {}
        }
        counts.insert(node.id(), None);
        stack.push((node, true));
        for dependency in dependencies(node, &ids) {
            match counts.get(&dependency.id()) {
                Some(Some(_)) => {}
                Some(None) => return Err(ConvertError::Invalid),
                None => stack.push((dependency, false)),
            }
        }
    }
    Ok(counts
        .get(&document.root_element().id())
        .copied()
        .flatten()
        .unwrap_or(0))
}

/// The nodes of `usvg`'s tree: every node, with the copies that `use` made, and the nodes under the clip paths,
/// masks, patterns and `feImage`s, plus every filter primitive. Stops counting above [`MAX_ELEMENTS`]. `usvg`'s
/// [`MAX_DEPTH`] bounds the nesting, so the recursion is shallow; [`MAX_TREE_DEPTH`] is a second guard.
fn tree_nodes(root: &Group) -> Result<usize, ConvertError> {
    fn walk(group: &Group, depth: u32, count: &mut usize) -> Result<(), ConvertError> {
        if depth > MAX_TREE_DEPTH {
            return Err(ConvertError::Invalid);
        }
        for node in group.children() {
            *count += 1;
            if let Node::Group(inner) = node {
                *count += inner
                    .filters()
                    .iter()
                    .map(|filter| filter.primitives().len())
                    .sum::<usize>();
                walk(inner, depth + 1, count)?;
            }
            if *count > MAX_ELEMENTS {
                return Ok(());
            }
            let mut result = Ok(());
            node.subroots(|subroot| {
                if result.is_ok() && *count <= MAX_ELEMENTS {
                    result = walk(subroot, depth + 1, count);
                }
            });
            result?;
            if *count > MAX_ELEMENTS {
                return Ok(());
            }
        }
        Ok(())
    }
    let mut count = 0;
    walk(root, 0, &mut count)?;
    Ok(count)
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
    if tree_nodes(tree.root())? > MAX_ELEMENTS {
        return Err(ConvertError::Invalid);
    }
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

    /// The S3 review's input: 4 levels of 20 `use` make 160 000 copies of a dashed path from 1.6 KB, which took `usvg`
    /// and `resvg` minutes. It is refused on the XML, before `usvg` makes a copy.
    fn use_bomb(fan: usize, levels: usize) -> String {
        let mut text = String::from(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><defs><path id="l0" d="M0 0 L100 100 L0 100 Z" stroke="red" stroke-width="3" stroke-dasharray="1 1"/>"#,
        );
        for level in 1..=levels {
            text.push_str(&format!(r#"<g id="l{level}">"#));
            for _ in 0..fan {
                text.push_str(&format!(r##"<use href="#l{}"/>"##, level - 1));
            }
            text.push_str("</g>");
        }
        text.push_str(&format!(r##"</defs><use href="#l{levels}"/></svg>"##));
        text
    }

    #[test]
    fn the_copies_of_use_count_against_the_element_limit() {
        let bomb = use_bomb(20, 4);
        assert!(bomb.len() < 2000);
        let started = std::time::Instant::now();
        assert_eq!(parse(bomb.as_bytes()).err(), Some(ConvertError::Invalid));
        assert_eq!(
            render(bomb.as_bytes(), None).err(),
            Some(ConvertError::Invalid)
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        // Fewer copies are fine, and are drawn: 2 levels of 10 make a few hundred elements.
        let small = use_bomb(10, 2);
        let document = parse(small.as_bytes()).unwrap();
        assert!(expanded_elements(&document).unwrap() < MAX_ELEMENTS);
        assert!(render(small.as_bytes(), None).is_ok());
        // `xlink:href` counts too.
        let xlink = use_bomb(20, 4)
            .replace(
                "<svg ",
                r#"<svg xmlns:xlink="http://www.w3.org/1999/xlink" "#,
            )
            .replace("<use href=", "<use xlink:href=");
        assert_eq!(parse(xlink.as_bytes()).err(), Some(ConvertError::Invalid));
    }

    #[test]
    fn a_use_inside_what_it_refers_to_is_refused() {
        for body in [
            r##"<g id="a"><use href="#a"/></g>"##,
            r##"<use id="u" href="#u"/>"##,
            r##"<g id="a"><use href="#b"/></g><g id="b"><use href="#a"/></g>"##,
        ] {
            assert_eq!(
                parse(svg(body).as_bytes()).err(),
                Some(ConvertError::Invalid),
                "{body}"
            );
        }
        // One that refers to a sibling, to nothing, or outside the document is fine.
        for body in [
            r##"<rect id="r" width="5" height="5"/><use href="#r"/>"##,
            r##"<use href="#missing"/>"##,
            r##"<use href="other.svg#r"/>"##,
        ] {
            assert!(parse(svg(body).as_bytes()).is_ok(), "{body}");
        }
    }

    #[test]
    fn the_nodes_of_usvgs_tree_are_counted_with_the_markers_it_copies() {
        // A marker of 8 elements on every vertex of a path: few elements as written, many nodes in usvg's tree.
        let with_vertices = |count: usize| {
            let points: Vec<String> = (0..count)
                .map(|i| format!("{} {}", i % 100, i / 100))
                .collect();
            svg(&format!(
                r#"<marker id="m" markerWidth="2" markerHeight="2">{}</marker><polyline fill="none" stroke="black" points="{}" marker-mid="url(#m)"/>"#,
                r#"<rect width="1" height="1"/>"#.repeat(8),
                points.join(" "),
            ))
        };
        let few = with_vertices(100);
        let document = parse(few.as_bytes()).unwrap();
        let tree = usvg::Tree::from_xmltree(&document, &options()).unwrap();
        let nodes = tree_nodes(tree.root()).unwrap();
        assert!((800..2000).contains(&nodes), "{nodes}");
        assert!(render(few.as_bytes(), None).is_ok());
        let many = with_vertices(2000);
        assert!(parse(many.as_bytes()).is_ok(), "fine as written");
        assert_eq!(
            render(many.as_bytes(), None).err(),
            Some(ConvertError::Invalid)
        );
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

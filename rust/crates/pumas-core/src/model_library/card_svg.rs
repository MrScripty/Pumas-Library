//! Checks on the SVG images of model cards.
//!
//! The page shows them with `<img>`, where they run no script and load
//! nothing. It still draws them on its own thread, and parts that refer to
//! other parts let a kilobyte ask for billions of shapes. Such an image is
//! refused before the page sees it.

use super::model_card::{embedded_svg, is_data_address};
use roxmltree::{Document, Node, NodeId, ParsingOptions};
use std::collections::HashMap;

/// The largest SVG text that is checked, and so shown.
pub(super) const MAX_SVG_BYTES: usize = 16 * 1024 * 1024;

/// How many shapes an image of any size may draw, and how many times its own
/// number of elements a large one may.
const MAX_DRAWN: u64 = 200_000;
const MAX_DRAWN_PER_ELEMENT: u64 = 10;

/// How deep SVG images may contain each other.
const MAX_NESTED_IMAGES: usize = 2;

const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";

/// Whether the page can draw the image in reasonable time. The error is the
/// reason, for a person.
pub(crate) fn check_svg(bytes: &[u8]) -> Result<(), String> {
    let (drawn, elements) = measure(bytes, 0)?;
    if drawn > MAX_DRAWN.max(elements.saturating_mul(MAX_DRAWN_PER_ELEMENT)) {
        return Err("The SVG image repeats its parts too many times to be drawn".into());
    }
    Ok(())
}

/// How many elements the image draws, and how many it contains.
fn measure(bytes: &[u8], nested_in: usize) -> Result<(u64, u64), String> {
    if bytes.len() > MAX_SVG_BYTES {
        return Err(format!(
            "The SVG image is larger than {} MiB, so it is not shown",
            MAX_SVG_BYTES / (1024 * 1024)
        ));
    }
    let unreadable = |reason: &str| format!("The SVG image cannot be read: {reason}");
    let text = std::str::from_utf8(bytes).map_err(|_| unreadable("it is not UTF-8 text"))?;
    // The page must read the same characters as this check.
    if let Some(encoding) = declared_encoding(text) {
        if !["utf-8", "utf8", "us-ascii", "iso-8859-1"]
            .iter()
            .any(|known| encoding.eq_ignore_ascii_case(known))
        {
            return Err(unreadable("its text encoding is not supported"));
        }
    }
    let document = Document::parse_with_options(
        text,
        ParsingOptions {
            allow_dtd: true,
            ..ParsingOptions::default()
        },
    )
    .map_err(|error| unreadable(&error.to_string()))?;
    let drawn = Drawing::of(&document, nested_in)?.size(document.root_element().id())?;
    let elements = document.descendants().filter(Node::is_element).count() as u64;
    Ok((drawn, elements))
}

/// The encoding named by the XML declaration.
fn declared_encoding(text: &str) -> Option<&str> {
    let declaration = text
        .trim_start_matches('\u{feff}')
        .strip_prefix("<?xml")?
        .split_once("?>")?
        .0;
    let value = declaration
        .split_once("encoding")?
        .1
        .trim_start()
        .strip_prefix('=')?
        .trim_start();
    let quote = value.chars().next()?;
    value[quote.len_utf8()..]
        .split_once(quote)
        .map(|(name, _)| name)
}

fn unsupported(what: &str) -> String {
    format!("The SVG image uses {what}, which Pumas does not show")
}

/// What each element of an image draws besides itself.
struct Drawing<'a, 'input> {
    document: &'a Document<'input>,
    ids: HashMap<&'a str, NodeId>,
    /// The parts that the style sheet makes a class refer to.
    classes: HashMap<String, Vec<(NodeId, u64)>>,
    /// The most points one shape of the image may have: a marker is drawn at
    /// each of them.
    points: u64,
    /// How many other SVG images this one is inside.
    nested_in: usize,
}

/// The parts one element refers to.
#[derive(Default)]
struct Parts {
    /// Drawn once, in place of the element: `href`.
    once: Vec<NodeId>,
    /// The size of an SVG image inside this one.
    image: u64,
    /// Paint, masks, markers and filters, with how often each may be drawn for
    /// one shape. The elements inside inherit paint, so these count for each
    /// of them.
    each: Vec<(NodeId, u64)>,
}

impl<'a, 'input> Drawing<'a, 'input> {
    fn of(document: &'a Document<'input>, nested_in: usize) -> Result<Self, String> {
        let mut ids = HashMap::new();
        let mut points = 1;
        for node in document.descendants() {
            if node.is_pi() {
                return Err(unsupported("a processing instruction"));
            }
            if !node.is_element() {
                continue;
            }
            if node.tag_name().namespace() == Some("http://www.w3.org/1999/xhtml")
                || node.tag_name().name() == "foreignObject"
            {
                return Err(unsupported("HTML"));
            }
            if let Some(id) = node.attribute("id") {
                ids.entry(id).or_insert(node.id());
            }
            for shape in ["d", "points"] {
                let length = node.attribute(shape).map_or(0, str::len) as u64;
                // A point takes at least two characters.
                points = points.max(length / 2 + 1);
            }
        }
        let mut drawing = Self {
            document,
            ids,
            classes: HashMap::new(),
            points,
            nested_in,
        };
        for style in document
            .descendants()
            .filter(|node| node.has_tag_name((SVG_NAMESPACE, "style")))
        {
            let text = style
                .children()
                .filter(Node::is_text)
                .filter_map(|child| child.text())
                .collect::<String>();
            drawing.read_style_sheet(&text)?;
        }
        Ok(drawing)
    }

    /// Record what the classes of a style sheet refer to. A sheet that refers
    /// to parts in any other way than `.name { ... }` is refused: this reads
    /// CSS only as far as it is sure to agree with the page.
    fn read_style_sheet(&mut self, text: &str) -> Result<(), String> {
        let parts = self.parts_in_css(text)?;
        let lower = text.to_ascii_lowercase();
        if lower.contains("@import") {
            return Err(unsupported("an imported style sheet"));
        }
        if parts.is_empty() {
            return Ok(());
        }
        let unclear = || unsupported("a style sheet that refers to its parts in an unusual way");
        if text.contains(['"', '\'', '@']) || text.contains("/*") {
            return Err(unclear());
        }
        let mut rest = text;
        while let Some((selectors, after)) = rest.split_once('{') {
            let (declarations, after) = after.split_once('}').ok_or_else(unclear)?;
            rest = after;
            if !self.parts_in_css(selectors)?.is_empty() || declarations.contains('{') {
                return Err(unclear());
            }
            let parts = self.parts_in_css(declarations)?;
            if parts.is_empty() {
                continue;
            }
            for selector in selectors.split(',') {
                let class = selector
                    .trim()
                    .strip_prefix('.')
                    .filter(|name| {
                        name.chars().all(|character| {
                            character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
                        })
                    })
                    .ok_or_else(unclear)?;
                self.classes
                    .entry(class.to_owned())
                    .or_default()
                    .extend(&parts);
            }
        }
        if self.parts_in_css(rest)?.is_empty() {
            Ok(())
        } else {
            Err(unclear())
        }
    }

    /// The parts that `url(#id)` names in a CSS value or sheet.
    fn parts_in_css(&self, css: &str) -> Result<Vec<(NodeId, u64)>, String> {
        let lower = css.to_ascii_lowercase();
        // A `data:` address is read without its line breaks and tabs.
        let joined = lower.replace(['\t', '\n', '\r'], "");
        if joined.contains("image/svg") {
            return Err(unsupported("an SVG image in a style"));
        }
        let mut parts = Vec::new();
        for (at, _) in lower.match_indices("url(") {
            let value = css[at + 4..].trim_start();
            let end = match value.chars().next() {
                Some(quote @ ('"' | '\'')) => value[1..].split(quote).next(),
                _ => value.split(')').next(),
            };
            parts.extend(self.part(end.unwrap_or_default())?);
        }
        let times = if lower.contains("marker") {
            self.points
        } else {
            1
        };
        let parts = parts
            .into_iter()
            .map(|part| (part, times))
            .collect::<Vec<_>>();
        // An escape can hide a reference, and a variable can move it.
        if css.contains('\\') || (!parts.is_empty() && css.contains("--")) {
            return Err(unsupported("CSS escapes or variables"));
        }
        Ok(parts)
    }

    /// The part that an address inside the image names.
    fn part(&self, address: &str) -> Result<Option<NodeId>, String> {
        let address = address.trim();
        let Some(id) = address.strip_prefix('#') else {
            // An image loads no other file, but this could be its own address.
            return if address.contains('#') && !is_data_address(address) {
                Err(unsupported("a reference to another file"))
            } else {
                Ok(None)
            };
        };
        if id.contains(|character: char| {
            character == '%' || character.is_whitespace() || character.is_control()
        }) {
            return Err(unsupported("an escaped reference"));
        }
        Ok(self.ids.get(id).copied())
    }

    fn parts(&self, node: Node<'a, 'input>) -> Result<Parts, String> {
        let mut parts = Parts::default();
        let animates = node.attribute("attributeName").map(str::trim);
        if animates.is_some_and(|name| name.ends_with("href") || name == "class") {
            return Err(unsupported("a reference that changes"));
        }
        for attribute in node.attributes() {
            let value = attribute.value();
            if attribute.name() == "href" {
                match (node.tag_name().name(), embedded_svg(value)) {
                    // A link is followed only by a click, and an image has none.
                    ("a", _) => {}
                    ("image" | "feImage", Some(image)) if self.nested_in < MAX_NESTED_IMAGES => {
                        parts.image = measure(&image, self.nested_in + 1)?.0;
                    }
                    (_, Some(_)) => return Err(unsupported("another SVG image in an unusual way")),
                    (_, None) => parts.once.extend(self.part(value)?),
                }
            } else if attribute.namespace().is_none() && attribute.name() == "class" {
                for class in value.split_whitespace() {
                    parts
                        .each
                        .extend(self.classes.get(class).into_iter().flatten());
                }
            } else if attribute.namespace().is_none() {
                let css = if attribute.name().starts_with("marker") {
                    self.parts_in_css(value)?
                        .into_iter()
                        .map(|(part, _)| (part, self.points))
                        .collect()
                } else {
                    self.parts_in_css(value)?
                };
                parts.each.extend(css);
            }
        }
        if animates.is_some() && !parts.each.is_empty() {
            return Err(unsupported("a reference that changes"));
        }
        Ok(parts)
    }

    /// The number of elements drawn for `root`, counting every repetition.
    fn size(&self, root: NodeId) -> Result<u64, String> {
        enum Step {
            Enter(NodeId),
            Leave(NodeId, Parts),
        }
        // `None` while an element is being counted.
        let mut sizes = HashMap::<NodeId, Option<u64>>::new();
        let mut steps = vec![Step::Enter(root)];
        while let Some(step) = steps.pop() {
            match step {
                Step::Enter(id) => {
                    match sizes.get(&id) {
                        Some(Some(_)) => continue,
                        Some(None) => return Err(unsupported("a part that contains itself")),
                        None => {}
                    }
                    let Some(node) = self.document.get_node(id) else {
                        continue;
                    };
                    let parts = self.parts(node)?;
                    sizes.insert(id, None);
                    let inside = parts
                        .once
                        .iter()
                        .copied()
                        .chain(parts.each.iter().map(|(part, _)| *part))
                        .chain(elements_in(node))
                        .collect::<Vec<_>>();
                    steps.push(Step::Leave(id, parts));
                    steps.extend(inside.into_iter().map(Step::Enter));
                }
                Step::Leave(id, parts) => {
                    let size = |id: &NodeId| sizes.get(id).copied().flatten().unwrap_or(0);
                    let inside = self.document.get_node(id).into_iter().flat_map(elements_in);
                    let own = inside
                        .chain(parts.once)
                        .fold(parts.image.saturating_add(1), |total, id| {
                            total.saturating_add(size(&id))
                        });
                    let each = parts.each.iter().fold(1_u64, |total, (id, times)| {
                        total.saturating_add(size(id).saturating_mul(*times))
                    });
                    sizes.insert(id, Some(own.saturating_mul(each)));
                }
            }
        }
        Ok(sizes.get(&root).copied().flatten().unwrap_or(0))
    }
}

fn elements_in<'a, 'input: 'a>(node: Node<'a, 'input>) -> impl Iterator<Item = NodeId> + 'a {
    node.children()
        .filter(Node::is_element)
        .map(|child| child.id())
}

#[cfg(test)]
#[path = "card_svg_tests.rs"]
mod tests;

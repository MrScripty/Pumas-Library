//! Checks on the SVG images of model cards.
//!
//! The page shows them with `<img>`, where they run no script and load
//! nothing. It still draws them on its own thread, and parts that refer to
//! other parts let a kilobyte ask for billions of shapes. This does not try
//! to predict what the page draws. It accepts only images whose parts are not
//! nested, which bounds what they can repeat, and refuses the rest.

use super::model_card::{embedded_svg, is_data_address};
use roxmltree::{Document, Node, NodeId, ParsingOptions};
use std::collections::{HashMap, HashSet};

/// The largest SVG text that is checked, and so shown.
pub(super) const MAX_SVG_BYTES: usize = 8 * 1024 * 1024;

/// How many shapes an image of any size may draw at most, and how many times
/// its own number of elements a large one may.
const MAX_DRAWN: u64 = 20_000;
const MAX_DRAWN_PER_ELEMENT: u64 = 10;

/// The XML reader compares each attribute of an element with the others, and
/// copies namespaces to the elements inside.
const MAX_ATTRIBUTES: usize = 1_000;
const MAX_NAMESPACES: usize = 1_000;

/// How deep SVG images may contain each other.
const MAX_NESTED_IMAGES: usize = 2;

/// Whether the page can draw the image in reasonable time. The error is the
/// reason, for a person.
pub(crate) fn check_svg(bytes: &[u8]) -> Result<(), String> {
    drawn(bytes, 0).map(|_| ())
}

fn unreadable(reason: &str) -> String {
    format!("The SVG image cannot be read: {reason}")
}

fn unsupported(what: &str) -> String {
    format!("The SVG image uses {what}, which Pumas does not show")
}

/// The most shapes the image can draw, when that is within the limit.
fn drawn(bytes: &[u8], nested_in: usize) -> Result<u64, String> {
    if bytes.len() > MAX_SVG_BYTES {
        return Err(format!(
            "The SVG image is larger than {} MiB, so it is not shown",
            MAX_SVG_BYTES / (1024 * 1024)
        ));
    }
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
    // The page applies these; the reader here does not.
    if text.contains("<!ATTLIST") || text.contains("<!ENTITY") {
        return Err(unsupported("its own document type"));
    }
    // `<` cannot be written inside a tag, so this counts at least the
    // attributes of every one.
    if text
        .split('<')
        .any(|tag| tag.bytes().filter(|byte| *byte == b'=').count() > MAX_ATTRIBUTES)
        || text.matches("xmlns").count() > MAX_NAMESPACES
    {
        return Err(unsupported("too many attributes"));
    }
    let document = Document::parse_with_options(
        text,
        ParsingOptions {
            allow_dtd: true,
            ..ParsingOptions::default()
        },
    )
    .map_err(|error| unreadable(&error.to_string()))?;
    Image::read(&document, nested_in)?.drawn()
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

/// An SVG document with what its elements refer to.
struct Image<'a, 'input> {
    document: &'a Document<'input>,
    ids: HashMap<&'a str, Node<'a, 'input>>,
    /// Shapes each element with an image inside draws besides itself.
    inside: HashMap<NodeId, u64>,
    /// Everything that something refers to, except gradients: they are
    /// colours and draw nothing.
    parts: HashSet<NodeId>,
    /// Elements that refer to a part with elements in it, and whether the
    /// elements inside them inherit the reference.
    referring: HashMap<NodeId, bool>,
    /// How many references by `href` there are.
    copies: u64,
}

impl<'a, 'input> Image<'a, 'input> {
    fn read(document: &'a Document<'input>, nested_in: usize) -> Result<Self, String> {
        let mut image = Self {
            document,
            ids: HashMap::new(),
            inside: HashMap::new(),
            parts: HashSet::new(),
            referring: HashMap::new(),
            copies: 0,
        };
        for node in document.descendants() {
            if node.is_pi() {
                return Err(unsupported("a processing instruction"));
            }
            if node.tag_name().namespace() == Some("http://www.w3.org/1999/xhtml")
                || node.tag_name().name() == "foreignObject"
            {
                return Err(unsupported("HTML"));
            }
            if let Some(id) = node.attribute("id") {
                image.ids.entry(id).or_insert(node);
            }
        }
        let mut classes = HashSet::new();
        for style in image.elements().filter(|node| name(*node) == "style") {
            let sheet = style
                .children()
                .filter(Node::is_text)
                .filter_map(|text| text.text())
                .collect::<String>();
            image.read_style_sheet(&sheet, &mut classes)?;
        }
        for node in document.descendants().filter(Node::is_element) {
            image.read_element(node, &classes, nested_in)?;
        }
        Ok(image)
    }

    fn elements(&self) -> impl Iterator<Item = Node<'a, 'input>> {
        self.document.descendants().filter(Node::is_element)
    }

    fn read_element(
        &mut self,
        node: Node<'a, 'input>,
        classes: &HashSet<String>,
        nested_in: usize,
    ) -> Result<(), String> {
        let animates = node.attribute("attributeName").map(str::trim);
        if animates.is_some_and(|name| name.ends_with("href") || ["class", "style"].contains(&name))
        {
            return Err(unsupported("a reference that changes"));
        }
        for attribute in node.attributes() {
            let value = attribute.value();
            if attribute.name() == "href" {
                match (name(node), embedded_svg(value)) {
                    // A link is followed only by a click, and an image has none.
                    ("a", _) => {}
                    ("image" | "feImage", Some(inside)) if nested_in < MAX_NESTED_IMAGES => {
                        self.inside
                            .insert(node.id(), drawn(&inside, nested_in + 1)?);
                    }
                    (_, Some(_)) => return Err(unsupported("another SVG image in an unusual way")),
                    (_, None) => {
                        self.copies += 1;
                        if let Some(part) = self.part(value)? {
                            self.refer(node, part, false);
                        }
                    }
                }
            } else if attribute.namespace().is_none() {
                if attribute.name() == "class"
                    && value
                        .split_whitespace()
                        .any(|class| classes.contains(class))
                {
                    self.referring.insert(node.id(), true);
                }
                let parts = self.parts_in_css(value)?;
                if animates.is_some() && !parts.is_empty() {
                    return Err(unsupported("a reference that changes"));
                }
                let inherited = !["clip-path", "mask", "filter"].contains(&attribute.name());
                for part in parts {
                    self.refer(node, part, inherited);
                }
            }
        }
        Ok(())
    }

    fn refer(&mut self, node: Node<'a, 'input>, part: Node<'a, 'input>, inherited: bool) {
        if is_gradient(part) {
            return;
        }
        self.parts.insert(part.id());
        if part.first_element_child().is_some() {
            *self.referring.entry(node.id()).or_default() |= inherited;
        }
    }

    /// Note the classes that a style sheet makes refer to parts. A sheet that
    /// refers to them in any other way than `.name { ... }` is refused: this
    /// reads CSS only as far as it is sure to agree with the page.
    fn read_style_sheet(
        &mut self,
        sheet: &str,
        classes: &mut HashSet<String>,
    ) -> Result<(), String> {
        if sheet.to_ascii_lowercase().contains("@import") {
            return Err(unsupported("an imported style sheet"));
        }
        let mut parts = self.parts_in_css(sheet)?;
        parts.retain(|part| !is_gradient(*part));
        if parts.is_empty() {
            return Ok(());
        }
        let unclear = || unsupported("a style sheet that refers to its parts in an unusual way");
        if sheet.contains(['"', '\'', '@']) || sheet.contains("/*") {
            return Err(unclear());
        }
        self.parts.extend(parts.iter().map(Node::id));
        // Every `}` ends a rule, so what a reference applies to is what
        // stands between it and the one before.
        for rule in sheet.split('}').filter(|rule| rule.contains('#')) {
            let (selectors, declarations) = rule.split_once('{').ok_or_else(unclear)?;
            if declarations.contains('{') || selectors.contains('(') {
                return Err(unclear());
            }
            if !declarations.to_ascii_lowercase().contains("url(") {
                continue;
            }
            for selector in selectors.split(',') {
                let class = selector.trim().strip_prefix('.').filter(|name| {
                    name.chars().all(|character| {
                        character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
                    })
                });
                classes.insert(class.ok_or_else(unclear)?.to_owned());
            }
        }
        Ok(())
    }

    /// The parts that `url(#id)` names in a CSS value or sheet, each once.
    fn parts_in_css(&self, css: &str) -> Result<Vec<Node<'a, 'input>>, String> {
        let lower = css.to_ascii_lowercase();
        // A `data:` address is read without its line breaks and tabs.
        if lower.replace(['\t', '\n', '\r'], "").contains("image/svg") {
            return Err(unsupported("an SVG image in a style"));
        }
        let mut seen = HashSet::new();
        let mut parts = Vec::new();
        for (at, _) in lower.match_indices("url(") {
            let value = css[at + 4..].trim_start();
            let address = match value.chars().next() {
                Some(quote @ ('"' | '\'')) => value[1..].split(quote).next(),
                _ => value.split(')').next(),
            };
            if let Some(part) = self.part(address.unwrap_or_default())? {
                if seen.insert(part.id()) {
                    parts.push(part);
                }
            }
        }
        // An escape can hide a reference, and a variable can move it.
        if css.contains('\\') || (!parts.is_empty() && css.contains("--")) {
            return Err(unsupported("CSS escapes or variables"));
        }
        Ok(parts)
    }

    /// The part that an address inside the image names.
    fn part(&self, address: &str) -> Result<Option<Node<'a, 'input>>, String> {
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

    /// The most shapes the image can draw. No part with elements in it is
    /// repeated inside another, so each shape draws a part at most once for
    /// each of its points, and each element of a part at most one more.
    fn drawn(&self) -> Result<u64, String> {
        let nested = || unsupported("parts inside other parts");
        let weight = |node: Node<'_, '_>| {
            self.inside
                .get(&node.id())
                .map_or(1, |inside| inside.saturating_add(1))
        };
        let (mut largest, mut largest_single) = (1_u64, 1_u64);
        let mut measured = 0_u64;
        let elements = self.elements().count() as u64;
        for part in self
            .parts
            .iter()
            .filter_map(|id| self.document.get_node(*id))
        {
            if part.first_element_child().is_none() {
                if self.referring.contains_key(&part.id()) {
                    return Err(nested());
                }
                largest_single = largest_single.max(weight(part));
                continue;
            }
            let mut size = 0_u64;
            for node in part.descendants().filter(Node::is_element) {
                if self.referring.contains_key(&node.id()) {
                    return Err(nested());
                }
                size = size.saturating_add(weight(node));
                measured += 1;
            }
            // What a part draws inherits from what the part stands in.
            for outer in part.ancestors().skip(1) {
                if self.referring.get(&outer.id()) == Some(&true) {
                    return Err(nested());
                }
                measured += 1;
            }
            largest = largest.max(size);
            // Parts that stand inside each other are measured again.
            if measured
                > elements
                    .saturating_mul(MAX_DRAWN_PER_ELEMENT)
                    .max(MAX_DRAWN)
            {
                return Err(nested());
            }
        }
        let mut shapes = self
            .elements()
            .fold(0_u64, |total, node| total.saturating_add(weight(node)));
        if self.elements().any(|node| name(node) == "marker") {
            shapes = shapes.saturating_add(self.points()?);
        }
        let drawn = shapes
            .saturating_mul(largest)
            .saturating_mul(largest_single);
        if drawn > MAX_DRAWN.max(elements.saturating_mul(MAX_DRAWN_PER_ELEMENT)) {
            return Err("The SVG image repeats its parts too many times to be drawn".into());
        }
        Ok(drawn)
    }

    /// The most points that markers can be drawn at.
    fn points(&self) -> Result<u64, String> {
        let (mut total, mut most) = (0_u64, 0_u64);
        for node in self.elements() {
            let animated = node.attribute("attributeName").map(str::trim);
            let mut styles = node.attribute("style").into_iter().chain(
                node.children()
                    .filter(|child| name(node) == "style" && child.is_text())
                    .filter_map(|child| child.text()),
            );
            if animated.is_some_and(|name| ["d", "points"].contains(&name))
                || styles.any(|css| css.to_ascii_lowercase().contains("path("))
            {
                return Err(unsupported("markers on a shape that changes"));
            }
            for shape in ["d", "points"] {
                // A point takes at least two characters.
                let points = node.attribute(shape).map_or(0, |path| path.len() / 2 + 1) as u64;
                total = total.saturating_add(points);
                most = most.max(points);
            }
        }
        Ok(total.saturating_add(self.copies.saturating_mul(most)))
    }
}

fn name<'a>(node: Node<'a, '_>) -> &'a str {
    node.tag_name().name()
}

fn is_gradient(node: Node<'_, '_>) -> bool {
    matches!(name(node), "linearGradient" | "radialGradient")
}

#[cfg(test)]
#[path = "card_svg_tests.rs"]
mod tests;

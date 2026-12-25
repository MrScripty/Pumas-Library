//! Checks on the SVG images of model cards.
//!
//! The page shows them with `<img>`, where they run no script and load
//! nothing. It still draws them on its own thread, and SVG has many ways for
//! a small file to ask for endless drawing. This is a list of what is
//! allowed: shapes, text, gradients, clips, masks, embedded pictures, plain
//! blurs and shadows, and `<use>` of a single shape, as in badges, icons and
//! charts. Everything else that repeats or changes other parts (groups in
//! `<use>`, patterns, markers, dashes, animation) is refused, so what an
//! image draws stays in proportion to its size.

use super::model_card::embedded_svg;
use roxmltree::{Document, Node, NodeId, ParsingOptions};
use std::collections::{HashMap, HashSet};

/// The largest SVG text that is checked, and so shown.
pub(super) const MAX_SVG_BYTES: usize = 2 * 1024 * 1024;

/// How much an image may draw, in bytes of its own text: gradients, clips and
/// masks count again for everything they apply to.
const DRAWN_BYTES: usize = 64 * 1024;
const DRAWN_PER_BYTE: usize = 4;

/// Text is laid out as a whole, which takes longer the more there is.
const MAX_TEXT_BYTES: usize = 64 * 1024;

/// What drawing through a clip or a mask costs besides the clip itself.
const COVER_COST: usize = 512;

/// What one step of a filter costs, and how many steps one may take when each
/// step is counted again wherever its result is used.
const FILTER_STEP_COST: usize = 4096;
const MAX_FILTER_STEPS: usize = 16;

/// The page looks up every font an image names again for each size, weight and
/// language of text, so names, weights and the like count together.
const MAX_FONTS: usize = 16;

const MAX_DEPTH: usize = 256;

/// The XML reader compares each attribute of an element with the others, and
/// copies namespaces to the elements inside.
const MAX_ATTRIBUTES: usize = 1_000;
const MAX_NAMESPACES: usize = 1_000;

/// How deep SVG images may contain each other.
const MAX_NESTED_IMAGES: usize = 2;

const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
const XHTML_NAMESPACE: &str = "http://www.w3.org/1999/xhtml";

const ALLOWED_ELEMENTS: &[&str] = &[
    "svg",
    "g",
    "a",
    "defs",
    "title",
    "desc",
    "metadata",
    "style",
    "path",
    "rect",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "text",
    "tspan",
    "image",
    "linearGradient",
    "radialGradient",
    "stop",
    "clipPath",
    "mask",
    "use",
    "filter",
    "feMerge",
    "feMergeNode",
    "feComponentTransfer",
    "feFuncR",
    "feFuncG",
    "feFuncB",
    "feFuncA",
];

/// The steps of a filter whose work depends only on the area they cover.
const FILTER_STEPS: &[&str] = &[
    "feGaussianBlur",
    "feDropShadow",
    "feFlood",
    "feBlend",
    "feColorMatrix",
    "feOffset",
    "feComposite",
    "feMerge",
    "feComponentTransfer",
];

/// The shapes `<use>` may repeat.
const SHAPES: &[&str] = &[
    "path", "rect", "circle", "ellipse", "line", "polyline", "polygon",
];

/// The properties that may refer to a part of the image.
const PAINT: &[&str] = &["fill", "stroke"];
const COVER: &[&str] = &["clip-path", "mask"];

/// Whether the page can draw the image in reasonable time. The error is the
/// reason, for a person.
pub(crate) fn check_svg(bytes: &[u8]) -> Result<(), String> {
    drawn_bytes(bytes, 0, &mut Fonts::default()).map(|_| ())
}

fn unreadable(reason: &str) -> String {
    format!("The SVG image cannot be read: {reason}")
}

fn unsupported(what: &str) -> String {
    format!("The SVG image uses {what}, which Pumas does not show")
}

/// How much the image draws, when that is within the limit.
fn drawn_bytes(bytes: &[u8], nested_in: usize, fonts: &mut Fonts) -> Result<usize, String> {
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
    let many_attributes =
        |tag: &str| tag.bytes().filter(|byte| *byte == b'=').count() > MAX_ATTRIBUTES;
    if text.split('<').any(many_attributes) || text.matches("xmlns").count() > MAX_NAMESPACES {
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
    let drawn = measure(&document, nested_in, fonts)?;
    if drawn > DRAWN_BYTES.saturating_add(bytes.len().saturating_mul(DRAWN_PER_BYTE)) {
        return Err("The SVG image applies its parts too many times to be drawn".into());
    }
    Ok(drawn)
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

/// What an element draws with.
#[derive(Default)]
struct Element {
    depth: usize,
    /// It is a clip or a mask, or stands in one.
    covers: bool,
    /// A filter applies to it or around it.
    filtered: bool,
    /// The size of the gradients it and everything around it name: paint is
    /// inherited.
    paint: usize,
    /// Its own text and attributes, and an image inside it.
    own: usize,
}

fn measure(document: &Document<'_>, nested_in: usize, fonts: &mut Fonts) -> Result<usize, String> {
    let mut ids = HashMap::new();
    let mut styles = Styles::default();
    let mut text_bytes = 0_usize;
    for node in document.descendants() {
        if node.is_pi() {
            return Err(unsupported("a processing instruction"));
        }
        let shown = node
            .parent()
            .is_some_and(|parent| matches!(parent.tag_name().name(), "text" | "tspan" | "a"));
        if node.is_text() && shown {
            text_bytes = text_bytes.saturating_add(node.text().map_or(0, str::len));
        }
        if node.has_tag_name((SVG_NAMESPACE, "style")) {
            let sheet = node.children().filter(Node::is_text);
            styles.add(
                &sheet.filter_map(|child| child.text()).collect::<String>(),
                fonts,
            )?;
        }
        if let Some(id) = node.attribute("id") {
            ids.entry(id).or_insert(node);
        }
    }
    if text_bytes > MAX_TEXT_BYTES {
        return Err(unsupported("more text than a picture needs"));
    }

    // Parents come before what is inside them.
    let mut elements = HashMap::<NodeId, Element>::new();
    let mut covers = Vec::new();
    let mut total = 0_usize;
    for node in document.descendants().filter(Node::is_element) {
        let around = node.parent().and_then(|parent| elements.get(&parent.id()));
        let mut element = Element {
            depth: around.map_or(0, |around| around.depth) + 1,
            covers: around.is_some_and(|around| around.covers) || is_cover(node),
            filtered: around.is_some_and(|around| around.filtered),
            paint: around.map_or(0, |around| around.paint),
            own: node
                .children()
                .filter(Node::is_text)
                .filter_map(|child| child.text())
                .map(str::len)
                .sum(),
        };
        if element.depth > MAX_DEPTH {
            return Err(unsupported("too many levels"));
        }
        allow_element(node)?;
        for reference in references(node)? {
            let Some(part) = ids.get(reference.id).copied() else {
                continue;
            };
            if reference.property == "filter" {
                if element.filtered {
                    return Err(unsupported("a filter inside another"));
                }
                if part.tag_name().name() == "filter" {
                    element.filtered = true;
                    element.own = element
                        .own
                        .saturating_add(part.range().len())
                        .saturating_add(filter_steps(part)?.saturating_mul(FILTER_STEP_COST));
                }
            } else if COVER.contains(&reference.property) {
                if element.covers {
                    return Err(unsupported("a clip or mask inside another"));
                }
                if is_cover(part) {
                    covers.push(part);
                }
            } else if is_gradient(part) {
                element.paint = element.paint.saturating_add(gradient_size(part, &ids)?);
            }
        }
        element.own = element.own.saturating_add(styles.bytes_for(node));
        if node.tag_name().namespace() == Some(SVG_NAMESPACE) {
            for attribute in node.attributes() {
                match attribute.name() {
                    "style" => fonts.add_css(attribute.value())?,
                    name => fonts.add(name, attribute.value())?,
                }
            }
        }
        for attribute in node.attributes() {
            element.own = element.own.saturating_add(attribute.value().len());
            if attribute.name() == "href" && node.tag_name().name() == "use" {
                element.own = element
                    .own
                    .saturating_add(repeated_shape(attribute.value(), &ids)?);
            } else if attribute.name() == "href" {
                element.own = element.own.saturating_add(check_address(
                    node,
                    attribute.value(),
                    nested_in,
                    fonts,
                )?);
            }
        }
        total = total.saturating_add(size(&element));
        elements.insert(node.id(), element);
    }
    // A clip or mask is drawn once for each element that names it.
    let mut cover_sizes = HashMap::new();
    for cover in covers {
        let drawn = *cover_sizes.entry(cover.id()).or_insert_with(|| {
            cover
                .descendants()
                .filter_map(|node| elements.get(&node.id()))
                .fold(0_usize, |total, element| {
                    total.saturating_add(size(element))
                })
        });
        total = total.saturating_add(drawn).saturating_add(COVER_COST);
    }
    Ok(total)
}

/// An element costs something however short it is.
fn size(element: &Element) -> usize {
    element.own.saturating_add(element.paint).saturating_add(32)
}

fn is_gradient(node: Node<'_, '_>) -> bool {
    matches!(node.tag_name().name(), "linearGradient" | "radialGradient")
}

fn is_cover(node: Node<'_, '_>) -> bool {
    matches!(node.tag_name().name(), "clipPath" | "mask")
}

/// The size of the shape a `<use>` repeats. It brings nothing but itself.
fn repeated_shape(address: &str, ids: &HashMap<&str, Node<'_, '_>>) -> Result<usize, String> {
    let id = address
        .trim()
        .strip_prefix('#')
        .filter(|id| is_plain_id(id))
        .ok_or_else(|| unsupported("a reference written in an unusual way"))?;
    let Some(shape) = ids.get(id) else {
        return Ok(0);
    };
    if !SHAPES.contains(&shape.tag_name().name())
        || shape.children().any(|child| child.is_element())
        || !references(*shape)?.is_empty()
    {
        return Err(unsupported("<use> of more than a plain shape"));
    }
    Ok(shape.range().len())
}

/// How many steps a filter takes, when every use of a result is worked out
/// again.
fn filter_steps(filter: Node<'_, '_>) -> Result<usize, String> {
    let mut named = HashMap::<&str, usize>::new();
    let mut previous = 1_usize;
    for step in filter.children().filter(Node::is_element) {
        let name = step.tag_name().name();
        if !FILTER_STEPS.contains(&name) {
            continue;
        }
        let input = |node: Node<'_, '_>, attribute: &str| match node.attribute(attribute) {
            Some("SourceGraphic" | "SourceAlpha") => 1,
            // An unknown name is the previous result.
            Some(name) => named.get(name).copied().unwrap_or(1).max(previous),
            None => previous,
        };
        let steps = match name {
            "feMerge" => step
                .children()
                .filter(Node::is_element)
                .fold(1_usize, |steps, node| {
                    steps.saturating_add(input(node, "in"))
                }),
            "feFlood" => 1,
            "feBlend" | "feComposite" => input(step, "in")
                .saturating_add(input(step, "in2"))
                .saturating_add(1),
            _ => input(step, "in").saturating_add(1),
        };
        if steps > MAX_FILTER_STEPS {
            return Err(unsupported("a filter with too many steps"));
        }
        if let Some(result) = step.attribute("result") {
            let known = named.entry(result).or_default();
            *known = steps.max(*known);
        }
        previous = steps;
    }
    Ok(previous)
}

/// The size of a gradient with the one it takes its stops from.
fn gradient_size(
    gradient: Node<'_, '_>,
    ids: &HashMap<&str, Node<'_, '_>>,
) -> Result<usize, String> {
    let own = |node: Node<'_, '_>| node.range().len();
    let base = |node: Node<'_, '_>| {
        node.attributes()
            .find(|attribute| attribute.name() == "href")
            .and_then(|attribute| ids.get(attribute.value().trim().trim_start_matches('#')))
            .map(|base| (base.id(), base.range().len(), *base))
    };
    match base(gradient) {
        None => Ok(own(gradient)),
        Some((_, size, next)) if base(next).is_none() => Ok(own(gradient).saturating_add(size)),
        Some(_) => Err(unsupported("a long chain of gradients")),
    }
}

fn allow_element(node: Node<'_, '_>) -> Result<(), String> {
    let name = node.tag_name().name();
    match node.tag_name().namespace() {
        Some(SVG_NAMESPACE) if ALLOWED_ELEMENTS.contains(&name) || FILTER_STEPS.contains(&name) => {
        }
        Some(SVG_NAMESPACE) => return Err(unsupported(&format!("<{name}>"))),
        Some(XHTML_NAMESPACE) => return Err(unsupported("HTML")),
        // An editor's own notes: the page does not draw them.
        _ => return Ok(()),
    }
    Ok(())
}

/// What the style sheets of an image add to the elements they apply to.
#[derive(Default)]
struct Styles {
    /// The bytes of the rules that name a tag, class, id or `*`.
    named: HashMap<String, usize>,
}

/// What an image, with those inside it, chooses fonts by, in lower case.
#[derive(Default)]
struct Fonts(HashSet<(String, String)>);

impl Fonts {
    /// Add those of one property.
    fn add(&mut self, property: &str, value: &str) -> Result<(), String> {
        let property = property.trim().to_ascii_lowercase();
        let named = ["font", "font-family"].contains(&property.as_str());
        let changes =
            (property.starts_with("font-") && property != "font-size") || property == "lang";
        if !named && !changes {
            return Ok(());
        }
        for (at, value) in value.split(',').enumerate() {
            // Only these separate names in CSS; other spaces are part of one.
            let value = value.trim_matches([' ', '\t', '\n', '\r', '\u{c}']);
            if !named && ["", "normal", "none"].contains(&value) {
                continue;
            }
            // Spaces inside the quotes are part of the name.
            let name = ['"', '\'']
                .iter()
                .find_map(|quote| value.strip_prefix(*quote)?.strip_suffix(*quote))
                .unwrap_or(value);
            let kind = if named { "" } else { property.as_str() };
            self.0.insert((kind.to_owned(), name.to_lowercase()));
            if at >= MAX_FONTS || self.0.len() > MAX_FONTS {
                return Err(unsupported("too many fonts"));
            }
        }
        Ok(())
    }

    /// Add those of properties written as in a style.
    fn add_css(&mut self, css: &str) -> Result<(), String> {
        css.split(';')
            .filter_map(|property| property.split_once(':'))
            .try_for_each(|(name, value)| self.add(name, value))
    }
}

impl Styles {
    /// Add a sheet. Its rules may name elements only by themselves, not by
    /// what stands around them.
    fn add(&mut self, sheet: &str, fonts: &mut Fonts) -> Result<(), String> {
        let sheet = &with_theme_rules(sheet)?;
        allow_css(sheet)?;
        let mut rules = sheet.split('}').collect::<Vec<_>>();
        if rules.pop().is_some_and(|rest| !rest.trim().is_empty()) {
            return Err(unsupported("an unfinished style sheet"));
        }
        for rule in rules {
            let unusual = || unsupported("a style sheet written in an unusual way");
            let (selectors, properties) = rule.split_once('{').ok_or_else(unusual)?;
            if properties.contains('{') {
                return Err(unusual());
            }
            fonts.add_css(properties)?;
            for selector in selectors.split(',').map(str::trim) {
                let plain = |character: char| {
                    character.is_ascii_alphanumeric() || "-_.#*".contains(character)
                };
                if selector.is_empty() || !selector.chars().all(plain) {
                    return Err(unsupported("a style for elements inside others"));
                }
                // Counted for every name in it, so at least where it applies.
                let mut rest = selector;
                while !rest.is_empty() {
                    let end = rest[1..].find(['.', '#']).map_or(rest.len(), |at| at + 1);
                    let bytes = self.named.entry(rest[..end].to_owned()).or_default();
                    *bytes = bytes.saturating_add(rule.len());
                    rest = &rest[end..];
                }
            }
        }
        Ok(())
    }

    /// The bytes of the rules that may apply to an element.
    fn bytes_for(&self, node: Node<'_, '_>) -> usize {
        if self.named.is_empty() {
            return 0;
        }
        let of = |name: &str| self.named.get(name).copied().unwrap_or(0);
        let classes = node.attribute("class").unwrap_or_default();
        let id = node.attribute("id").unwrap_or_default();
        classes
            .split_ascii_whitespace()
            .map(|class| of(&format!(".{class}")))
            .fold(
                of("*")
                    .saturating_add(of(node.tag_name().name()))
                    .saturating_add(of(&format!("#{id}"))),
                usize::saturating_add,
            )
    }
}

/// The sheet with the rules for a light or a dark theme written like the
/// others. Icons use them, and every other `@` rule is refused later.
fn with_theme_rules(sheet: &str) -> Result<String, String> {
    let unusual = || unsupported("a style sheet written in an unusual way");
    if !sheet.contains("@media") {
        return Ok(sheet.to_owned());
    }
    // Braces are only what they seem without these.
    if sheet.contains("/*") || sheet.contains('\\') || !has_plain_strings(sheet) {
        return Err(unusual());
    }
    let mut flat = String::new();
    let mut rest = sheet;
    while let Some((before, media)) = rest.split_once("@media") {
        if !before.trim_end().is_empty() && !before.trim_end().ends_with('}') {
            return Err(unusual());
        }
        flat.push_str(before);
        let (query, body) = media.split_once('{').ok_or_else(unusual)?;
        let query = query.split_whitespace().collect::<String>();
        if !["dark", "light"]
            .iter()
            .any(|theme| query == format!("(prefers-color-scheme:{theme})"))
        {
            return Err(unsupported("an \"@media\" rule"));
        }
        let mut open = 1_usize;
        let end = body.find(|character| {
            match character {
                '{' => open += 1,
                '}' => open -= 1,
                _ => {}
            }
            open == 0
        });
        let end = end.ok_or_else(unusual)?;
        let (body, after) = (&body[..end], &body[end + 1..]);
        if !body.trim_end().is_empty() && !body.trim_end().ends_with('}') {
            return Err(unusual());
        }
        flat.push_str(body);
        rest = after;
    }
    flat.push_str(rest);
    Ok(flat)
}

/// Whether every quoted string ends, and holds nothing that would end it or
/// its property elsewhere.
fn has_plain_strings(css: &str) -> bool {
    let mut quote = None;
    for character in css.chars() {
        match quote {
            None if matches!(character, '"' | '\'') => quote = Some(character),
            Some(open) if character == open => quote = None,
            Some(_) if "\n\r\u{c};:{}()".contains(character) => return false,
            _ => {}
        }
    }
    quote.is_none()
}

/// The functions a style may use: colours and transforms.
const FUNCTIONS: &[&str] = &[
    "rgb",
    "rgba",
    "hsl",
    "hsla",
    "matrix",
    "translate",
    "translatex",
    "translatey",
    "scale",
    "scalex",
    "scaley",
    "rotate",
    "skewx",
    "skewy",
];

/// Allow CSS that refers to nothing and asks for nothing slow. It looks for
/// words, so there is no reading of the rules that the page could disagree
/// with.
fn allow_css(css: &str) -> Result<(), String> {
    let mut lower = css.to_ascii_lowercase();
    lower.retain(|character| !character.is_ascii_whitespace());
    // Editors write out these; neither asks for anything.
    let lower = lower
        .replace("stroke-dasharray:none", ";")
        .replace("image-rendering:", ";")
        .replace("color-interpolation-filters:", ";");
    const REFUSED: &[&str] = &[
        "\\",
        "/*",
        "[",
        "]",
        "@",
        "url",
        "image",
        "filter",
        "shadow",
        "dasharray",
        "animation",
        "--",
        "-webkit-",
    ];
    if let Some(word) = REFUSED.iter().find(|word| lower.contains(**word)) {
        return Err(unsupported(&format!("\"{word}\" in a style")));
    }
    if !has_plain_strings(css) {
        return Err(unsupported("an unusual text in a style"));
    }
    let mut parts = lower.split('(').peekable();
    while let Some(part) = parts.next() {
        let Some(after) = parts.peek() else { break };
        let start = part
            .rfind(|character: char| !character.is_ascii_alphanumeric())
            .map_or(0, |at| at + 1);
        let closed = after
            .split_once(')')
            .is_some_and(|(inside, _)| !inside.contains(['{', '}', ';', '"', '\'']));
        if !closed || !FUNCTIONS.contains(&&part[start..]) {
            return Err(unsupported("a function in a style"));
        }
    }
    Ok(())
}

/// A part that an element names.
struct Reference<'a> {
    id: &'a str,
    property: &'static str,
}

/// The parts that an element's own properties name.
fn references<'a>(node: Node<'a, '_>) -> Result<Vec<Reference<'a>>, String> {
    let mut found = Vec::new();
    if node.tag_name().namespace() != Some(SVG_NAMESPACE) {
        return Ok(found);
    }
    for attribute in node.attributes() {
        if attribute.namespace().is_some() {
            continue;
        }
        let (name, value) = (attribute.name(), attribute.value());
        if name == "style" {
            // Without quotes, comments and escapes, `;` separates properties.
            if value.contains("url(")
                && !value.contains(['"', '\'', '\\', '{', '}'])
                && !value.contains("/*")
            {
                let mut rest = String::new();
                for property in value.split(';') {
                    let (name, value) = property.split_once(':').unwrap_or((property, ""));
                    match reference(name.trim(), value)? {
                        Some(reference) => found.push(reference),
                        None => {
                            rest.push_str(property);
                            rest.push(';');
                        }
                    }
                }
                allow_css(&rest)?;
            } else {
                allow_css(value)?;
            }
        } else if let Some(reference) = reference(name, value)? {
            found.push(reference);
        } else if name == "stroke-dasharray" && !["none", "0", ""].contains(&value.trim()) {
            return Err(unsupported(name));
        }
    }
    Ok(found)
}

/// Read `url(#id)`, with a colour after it or not, as the value of a property
/// that may refer to a part.
fn reference<'a>(property: &str, value: &'a str) -> Result<Option<Reference<'a>>, String> {
    let Some(property) = PAINT
        .iter()
        .chain(COVER)
        .chain(&["filter"])
        .find(|known| **known == property)
        .copied()
    else {
        return Ok(None);
    };
    if !value.contains(['(', '\\']) || value.trim_start().starts_with("rgb") {
        return Ok(None);
    }
    let unusual = || unsupported("a reference written in an unusual way");
    let (id, after) = value
        .trim()
        .strip_prefix("url(#")
        .and_then(|rest| rest.split_once(')'))
        .ok_or_else(unusual)?;
    let colour = |character: char| character.is_alphanumeric() || " #".contains(character);
    if !is_plain_id(id) || !after.chars().all(colour) {
        return Err(unusual());
    }
    Ok(Some(Reference { id, property }))
}

/// Whether an id means the same however it is read: no escapes, no spaces.
fn is_plain_id(id: &str) -> bool {
    id.chars()
        .all(|character| character.is_alphanumeric() || "-_.:".contains(character))
}

/// Check what an `href` leads to. The answer is the size of an SVG image
/// inside this one.
fn check_address(
    node: Node<'_, '_>,
    address: &str,
    nested_in: usize,
    fonts: &mut Fonts,
) -> Result<usize, String> {
    // A link is followed only by a click, and an image has none.
    if node.tag_name().name() == "a" {
        return Ok(0);
    }
    if is_gradient(node) {
        return match address.trim().strip_prefix('#') {
            Some(id) if is_plain_id(id) => Ok(0),
            _ => Err(unsupported("a reference written in an unusual way")),
        };
    }
    match embedded_svg(address) {
        Some(_) if nested_in >= MAX_NESTED_IMAGES => {
            Err(unsupported("images inside images inside images"))
        }
        Some(image) => drawn_bytes(&image, nested_in + 1, fonts),
        None => Ok(0),
    }
}

#[cfg(test)]
#[path = "card_svg_tests.rs"]
mod tests;

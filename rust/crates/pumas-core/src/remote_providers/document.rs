//! A small reader for published price pages: headings, anchors, paragraphs
//! and tables, from Markdown (with HTML tables in it) or HTML.
//!
//! It is not a general Markdown or HTML parser. It keeps only the text and
//! structure a price table is found by, and treats the page as untrusted:
//! nothing is executed, fetched or followed.

use std::collections::HashMap;

use crate::plugins::remote_provider::DocumentFormat;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Block {
    Heading {
        text: String,
        anchor: Option<String>,
    },
    /// A named place (`<a id="...">`).
    Anchor(String),
    /// Text as written, with its line breaks.
    Paragraph(String),
    Table(Table),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Table {
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

pub(super) fn parse(text: &str, format: DocumentFormat) -> Vec<Block> {
    match format {
        DocumentFormat::Markdown => markdown(text),
        DocumentFormat::Html => html(text),
    }
}

fn markdown(text: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut lines = text.lines().peekable();
    let mut fenced = false;
    fn flush(paragraph: &mut Vec<&str>, blocks: &mut Vec<Block>) {
        let text = paragraph.join("\n").trim().to_string();
        paragraph.clear();
        if !text.is_empty() {
            blocks.push(Block::Paragraph(text));
        }
    }
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            flush(&mut paragraph, &mut blocks);
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        if trimmed.is_empty() {
            flush(&mut paragraph, &mut blocks);
            continue;
        }
        if let Some(heading) = heading(trimmed) {
            flush(&mut paragraph, &mut blocks);
            blocks.push(heading);
            continue;
        }
        if trimmed.starts_with('|') {
            flush(&mut paragraph, &mut blocks);
            let mut rows = vec![pipe_row(trimmed)];
            while let Some(next) = lines.next_if(|next| next.trim().starts_with('|')) {
                rows.push(pipe_row(next.trim()));
            }
            if let Some(table) = pipe_table(rows) {
                blocks.push(Block::Table(table));
            }
            continue;
        }
        if trimmed.starts_with("<table") {
            flush(&mut paragraph, &mut blocks);
            let mut source = line.to_string();
            let mut ended = line.contains("</table>");
            while let Some(next) = lines.next_if(|_| !ended) {
                source.push('\n');
                source.push_str(next);
                ended = next.contains("</table>");
            }
            blocks.extend(html(&source));
            continue;
        }
        if trimmed.starts_with("<a id=") && trimmed.ends_with("</a>") {
            flush(&mut paragraph, &mut blocks);
            blocks.extend(html(trimmed));
            continue;
        }
        paragraph.push(line);
    }
    flush(&mut paragraph, &mut blocks);
    blocks
}

/// `## Text {#anchor}`.
fn heading(line: &str) -> Option<Block> {
    let text = line.trim_start_matches('#');
    if text.len() == line.len() || !text.starts_with(' ') {
        return None;
    }
    let text = text.trim();
    let (text, anchor) = match text.rsplit_once("{#") {
        Some((before, anchor)) if anchor.ends_with('}') => (
            before.trim_end(),
            Some(anchor.trim_end_matches('}').to_string()),
        ),
        _ => (text, None),
    };
    Some(Block::Heading {
        text: plain(text),
        anchor,
    })
}

/// The cells of one `| a | b |` line. `\|` is a bar in a cell.
fn pipe_row(line: &str) -> Vec<String> {
    let inner = line.strip_prefix('|').unwrap_or(line);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut cells = vec![String::new()];
    let mut escaped = false;
    for ch in inner.chars() {
        match ch {
            '|' if !escaped => cells.push(String::new()),
            '\\' if !escaped => {
                escaped = true;
                continue;
            }
            _ => {
                let cell = cells.last_mut().expect("a row has a cell");
                if escaped && ch != '|' {
                    cell.push('\\');
                }
                cell.push(ch);
            }
        }
        escaped = false;
    }
    cells.iter().map(|cell| cell.trim().to_string()).collect()
}

fn pipe_table(rows: Vec<Vec<String>>) -> Option<Table> {
    let mut rows = rows.into_iter();
    let header = rows.next()?;
    let is_rule = |row: &Vec<String>| {
        row.iter()
            .all(|cell| cell.contains('-') && cell.chars().all(|ch| matches!(ch, '-' | ':' | ' ')))
    };
    // A header is followed by its rule; without one this is no table.
    rows.next().filter(is_rule)?;
    Some(Table {
        header: header.iter().map(|cell| plain(cell)).collect(),
        rows: rows.collect(),
    })
}

/// Tags that do not end the text around them.
const INLINE: &[&str] = &[
    "a", "abbr", "b", "br", "code", "em", "i", "small", "span", "strong", "sub", "sup", "u", "wbr",
];

/// Elements whose content is not page text.
const SKIPPED: &[&str] = &["script", "style", "svg", "template", "noscript"];

fn html(source: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut text = String::new();
    let mut table: Option<HtmlTable> = None;
    let mut in_heading = false;
    let mut rest = source;
    while !rest.is_empty() {
        let Some((before, tag, after)) = next_tag(rest) else {
            push_text(&mut text, table.as_mut(), rest);
            break;
        };
        push_text(&mut text, table.as_mut(), before);
        rest = after;
        let name = tag.name.as_str();
        if SKIPPED.contains(&name) && !tag.closing && !tag.self_closing {
            rest = after_element(rest, name);
            continue;
        }
        if name == "sup" && !tag.closing {
            // Footnote marks are no part of a value.
            rest = after_element(rest, name);
            continue;
        }
        if name == "br" {
            push_text(&mut text, table.as_mut(), "\n");
            continue;
        }
        if let Some(open) = table.as_mut() {
            match (name, tag.closing) {
                ("tr", false) => open.end_row(),
                ("td" | "th", false) => open.start_cell(),
                ("td" | "th", true) => open.end_cell(),
                ("table", true) => {
                    let done = table.take().expect("a table is open");
                    blocks.extend(done.finish().map(Block::Table));
                }
                _ => {}
            }
            continue;
        }
        if INLINE.contains(&name) {
            if let Some(id) = tag.id.filter(|_| name == "a" && !tag.closing) {
                flush_text(&mut text, &mut blocks, in_heading);
                blocks.push(Block::Anchor(id));
            }
            continue;
        }
        flush_text(&mut text, &mut blocks, in_heading);
        let is_heading =
            name.len() == 2 && name.starts_with('h') && name.as_bytes()[1].is_ascii_digit();
        in_heading = is_heading && !tag.closing;
        if let Some(id) = tag.id.filter(|_| !tag.closing) {
            blocks.push(Block::Anchor(id));
        }
        if name == "table" && !tag.closing {
            table = Some(HtmlTable::default());
        }
    }
    flush_text(&mut text, &mut blocks, in_heading);
    blocks
}

fn push_text(text: &mut String, table: Option<&mut HtmlTable>, more: &str) {
    match table {
        Some(table) => {
            if let Some(cell) = &mut table.cell {
                cell.push_str(more);
            }
        }
        None => text.push_str(more),
    }
}

fn flush_text(text: &mut String, blocks: &mut Vec<Block>, heading: bool) {
    let content = unescape(text).trim().to_string();
    text.clear();
    if content.is_empty() {
        return;
    }
    blocks.push(if heading {
        Block::Heading {
            text: flat(&content),
            anchor: None,
        }
    } else {
        Block::Paragraph(content)
    });
}

#[derive(Default)]
struct HtmlTable {
    rows: Vec<Vec<String>>,
    row: Vec<String>,
    cell: Option<String>,
}

impl HtmlTable {
    fn start_cell(&mut self) {
        self.end_cell();
        self.cell = Some(String::new());
    }

    fn end_cell(&mut self) {
        if let Some(cell) = self.cell.take() {
            self.row.push(unescape(&cell).trim().to_string());
        }
    }

    fn end_row(&mut self) {
        self.end_cell();
        if !self.row.is_empty() {
            self.rows.push(std::mem::take(&mut self.row));
        }
    }

    fn finish(mut self) -> Option<Table> {
        self.end_row();
        let mut rows = self.rows.into_iter();
        let header = rows.next()?;
        Some(Table {
            header: header.iter().map(|cell| plain(cell)).collect(),
            rows: rows.collect(),
        })
    }
}

struct Tag {
    name: String,
    closing: bool,
    self_closing: bool,
    id: Option<String>,
}

/// The text before the next tag, the tag, and what follows it. `<` that
/// starts no tag (`<= 200k`) is text.
fn next_tag(source: &str) -> Option<(&str, Tag, &str)> {
    let mut from = 0;
    loop {
        let start = from + source[from..].find('<')?;
        let body = &source[start + 1..];
        if let Some(comment) = body.strip_prefix("!--") {
            let end = comment.find("-->").map_or(comment.len(), |end| end + 3);
            // A comment breaks nothing around it, like an inline tag.
            let tag = Tag {
                name: "span".to_string(),
                closing: true,
                self_closing: true,
                id: None,
            };
            return Some((&source[..start], tag, &comment[end..]));
        }
        let closing = body.starts_with('/');
        let named = body.strip_prefix('/').unwrap_or(body);
        if named.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '!') {
            let end = tag_end(body)?;
            let inner = &body[..end];
            let name: String = named
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '!')
                .collect::<String>()
                .to_ascii_lowercase();
            return Some((
                &source[..start],
                Tag {
                    closing,
                    self_closing: inner.ends_with('/'),
                    id: attribute(inner, "id"),
                    name,
                },
                &body[end + 1..],
            ));
        }
        from = start + 1;
    }
}

/// Where a tag's `>` is, skipping quoted attribute values.
fn tag_end(body: &str) -> Option<usize> {
    let mut quote = None;
    for (at, ch) in body.char_indices() {
        match (quote, ch) {
            (None, '>') => return Some(at),
            (None, '"' | '\'') => quote = Some(ch),
            (Some(open), _) if open == ch => quote = None,
            _ => {}
        }
    }
    None
}

fn attribute(inner: &str, name: &str) -> Option<String> {
    let mut from = 0;
    while let Some(found) = inner[from..].find(name) {
        let at = from + found;
        let starts = inner[..at].ends_with(|ch: char| ch.is_ascii_whitespace());
        let rest = inner[at + name.len()..].trim_start();
        if let Some(value) = rest.strip_prefix('=').filter(|_| starts) {
            let value = value.trim_start();
            let quote = value.chars().next()?;
            if quote == '"' || quote == '\'' {
                return value[1..].split(quote).next().map(unescape);
            }
            return value
                .split(|ch: char| ch.is_ascii_whitespace() || ch == '/')
                .next()
                .map(unescape);
        }
        from = at + name.len();
    }
    None
}

/// What follows the end of the open element `name`.
fn after_element<'a>(rest: &'a str, name: &str) -> &'a str {
    let mut from = rest;
    while let Some((_, tag, after)) = next_tag(from) {
        from = after;
        if tag.closing && tag.name == name {
            return from;
        }
    }
    ""
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        // The longest entity read here is `&#x10FFFF;`.
        let end = rest
            .char_indices()
            .take(12)
            .find_map(|(at, ch)| (ch == ';').then_some(at));
        let decoded = end.and_then(|end| {
            let name = &rest[1..end];
            let ch = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                "le" => '≤',
                "ge" => '≥',
                "ndash" => '–',
                "mdash" => '—',
                "copy" => '©',
                _ => {
                    let number = name.strip_prefix('#')?;
                    let code = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => number.parse().ok()?,
                    };
                    char::from_u32(code).map(|ch| if ch == '\u{a0}' { ' ' } else { ch })?
                }
            };
            Some((ch, end + 1))
        });
        match decoded {
            Some((ch, length)) => {
                out.push(ch);
                rest = &rest[length..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// One line, with single spaces.
pub(super) fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Markdown text without its markup, on one line: links become their text,
/// footnote marks, emphasis and inline tags go.
pub(super) fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    loop {
        match next_tag(rest) {
            Some((before, tag, after)) => {
                out.push_str(before);
                rest = after;
                if tag.name == "sup" && !tag.closing {
                    rest = after_element(rest, "sup");
                } else if tag.name == "br" {
                    out.push(' ');
                }
            }
            None => {
                out.push_str(rest);
                break;
            }
        }
    }
    let out = without_links(&unescape(&out));
    flat(&out.replace("**", "").replace('`', ""))
}

/// Where each bracket of one kind is closed, by the byte it opens at.
fn pairs(text: &str, open: char, close: char) -> HashMap<usize, usize> {
    let mut waiting = Vec::new();
    let mut pairs = HashMap::new();
    for (at, ch) in text.char_indices() {
        if ch == open {
            waiting.push(at);
        } else if ch == close {
            if let Some(start) = waiting.pop() {
                pairs.insert(start, at);
            }
        }
    }
    pairs
}

/// `[text](target)` as `text`, for text and targets that hold brackets. One
/// pass, without recursion: the page decides how deep links are nested.
fn without_links(text: &str) -> String {
    let brackets = pairs(text, '[', ']');
    let parentheses = pairs(text, '(', ')');
    let mut out = String::with_capacity(text.len());
    // Where the text of each link being read ends, and where its target does.
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut skip_to = 0;
    for (at, ch) in text.char_indices() {
        if at < skip_to {
            continue;
        }
        if let Some((_, after)) = open.pop_if(|(end, _)| *end == at) {
            skip_to = after;
            continue;
        }
        let limit = open.last().map_or(text.len(), |(end, _)| *end);
        let link = (ch == '[')
            .then(|| brackets.get(&at))
            .flatten()
            .and_then(|end| Some((*end, *parentheses.get(&(end + 1))?)))
            .filter(|(_, target_end)| *target_end < limit);
        match link {
            Some((end, target_end)) => open.push((end, target_end + 1)),
            None => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_gives_headings_anchors_paragraphs_and_tables() {
        let blocks = parse(
            "# Prices {#top}\n\n<a id=\"tokens\"></a>\n\nFirst line\nsecond *line*\n\n\
             | Model | In |\n| :-- | --: |\n| One ([note (deep)](https://a.org/x_(y))) | $1<sup>2</sup> |\n\
             ```\n| not | a table |\n```\nStandard\n",
            DocumentFormat::Markdown,
        );
        assert_eq!(
            blocks,
            [
                Block::Heading {
                    text: "Prices".into(),
                    anchor: Some("top".into())
                },
                Block::Anchor("tokens".into()),
                Block::Paragraph("First line\nsecond *line*".into()),
                Block::Table(Table {
                    header: vec!["Model".into(), "In".into()],
                    rows: vec![vec![
                        "One ([note (deep)](https://a.org/x_(y)))".into(),
                        "$1<sup>2</sup>".into()
                    ]],
                }),
                Block::Paragraph("Standard".into()),
            ]
        );
        assert_eq!(
            plain("One ([note (deep)](https://a.org/x_(y)))"),
            "One (note (deep))"
        );
        assert_eq!(plain("**$1** / MTok<sup>2</sup>"), "$1 / MTok");
    }

    #[test]
    fn html_gives_text_without_scripts_and_keeps_line_breaks_in_cells() {
        let blocks = parse(
            "<script>let a = '<table>';</script><section id=\"p\"><h2 class=\"x\">Model  pricing</h2>\
             <p>Per million&nbsp;tokens.</p><table><thead><tr><th>Model</th><th>In</th></tr></thead>\
             <tr><td><a href=\"/m?a=1&amp;b=2\" title=\"a > b\">one</a></td>\
             <td>$1, prompts <= 200k<br>$2, prompts &gt; 200k</td></tr></table></section>",
            DocumentFormat::Html,
        );
        assert_eq!(
            blocks,
            [
                Block::Anchor("p".into()),
                Block::Heading {
                    text: "Model pricing".into(),
                    anchor: None
                },
                Block::Paragraph("Per million tokens.".into()),
                Block::Table(Table {
                    header: vec!["Model".into(), "In".into()],
                    rows: vec![vec![
                        "one".into(),
                        "$1, prompts <= 200k\n$2, prompts > 200k".into()
                    ]],
                }),
            ]
        );
    }

    #[test]
    fn nested_links_become_their_text() {
        for (text, expected) in [
            ("[a](b) c", "a c"),
            ("[a [b](c) d](e)", "a b d"),
            ("[a](b", "[a](b"),
            ("[a] (b)", "[a] (b)"),
            ("[a [b](c] d)](e)", "[a b](e)"),
            ("x [é](ü) ]y", "x é ]y"),
        ] {
            assert_eq!(plain(text), expected, "{text}");
        }
    }

    #[test]
    fn a_hostile_page_is_read_in_little_stack_and_time() {
        let many = 200_000;
        let pages = [
            format!("{}a{}", "[".repeat(many), "](b)".repeat(many)),
            "[".repeat(many),
            "[a](".repeat(many),
            format!("<table>\n{}", "<tr>\n".repeat(many)),
            "<a id=x></a><a id=\"".repeat(many),
            "<sup>".repeat(many),
            "&".repeat(many),
        ];
        // A thread of 256 KiB, far below what recursion would need.
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let started = std::time::Instant::now();
                for page in &pages {
                    plain(page);
                    parse(page, DocumentFormat::Markdown);
                    parse(page, DocumentFormat::Html);
                }
                assert!(started.elapsed().as_secs() < 60);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn broken_input_never_panics() {
        for text in [
            "",
            "<",
            "<a",
            "<a id=",
            "<a id='x",
            "<table><tr><td>",
            "|",
            "| a |",
            "&#xFFFFFFFF; &nope; & é;",
            "[a](b",
            "[[a]",
            "<!--",
            "<script>",
            "#",
            "é<ü>&é",
        ] {
            for format in [DocumentFormat::Markdown, DocumentFormat::Html] {
                parse(text, format);
            }
            plain(text);
        }
    }
}

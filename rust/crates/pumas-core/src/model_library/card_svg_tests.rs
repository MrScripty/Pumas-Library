use super::check_svg;

fn svg(content: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">{content}</svg>"#
    )
}

fn refused(content: &str) -> bool {
    check_svg(svg(content).as_bytes()).is_err()
}

fn embedded(image: &str) -> String {
    format!("data:image/svg+xml,{}", urlencoding::encode(image))
}

/// Groups of ten references each, `levels` deep.
fn nested(levels: usize, reference: impl Fn(usize) -> String) -> String {
    let mut content = String::from(r#"<rect id="a0" width="1" height="1"/>"#);
    for level in 1..=levels {
        let inside = reference(level - 1).repeat(10);
        content.push_str(&format!(r#"<g id="a{level}">{inside}</g>"#));
    }
    content
}

#[test]
fn ordinary_images_are_shown() {
    for image in [
        r#"<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd"><svg xmlns="http://www.w3.org/2000/svg"/>"#.to_owned(),
        // A badge.
        svg(r##"<linearGradient id="s" x2="0"><stop offset="0"/></linearGradient><clipPath id="r"><rect width="9"/></clipPath><g clip-path="url(#r)"><rect fill="url(#s)"/></g><a xlink:href="#r"><text>build</text></a>"##),
        // A plot: one glyph used again and again.
        svg(&format!(
            r##"<defs><path id="g" d="M0 0L1 1"/></defs>{}"##,
            r##"<use xlink:href="#g" x="1"/>"##.repeat(5_000)
        )),
        // An export with a style sheet.
        svg(r##"<style>.cls-1,.cls-2{fill:url(#p);} .b{fill:red}</style><linearGradient id="p"><stop/></linearGradient><linearGradient id="q" xlink:href="#p"/><path class="cls-1"/>"##),
        // Arrow heads.
        svg(r##"<marker id="m"><path d="M0 0"/></marker><path marker-end="url(#m)" d="M0 0L9 9"/>"##),
        // A badge with a logo, which is an SVG of its own.
        svg(&format!(r##"<image href="{}"/>"##, embedded(&svg("<path/>")))),
        // Large but flat.
        svg(&"<rect/>".repeat(100_000)),
        // A Figma export: a clip around everything, and a picture as paint.
        svg(r##"<g clip-path="url(#c)"><rect fill="url(#p)"/><g mask="url(#m)"><path fill="url(#g)"/></g></g><defs><pattern id="p"><use xlink:href="#i"/></pattern><mask id="m"><path fill="url(#g)"/></mask><linearGradient id="g"><stop/></linearGradient><clipPath id="c"><rect/></clipPath><image id="i" xlink:href="data:image/png;base64,AAAA"/></defs>"##),
        // Clip paths made by a style sheet, with a class of their own inside.
        svg(r##"<style>.a{fill:none}.b,.c{clip-path:url(#p)}</style><clipPath id="p"><rect class="a"/></clipPath><g class="b"><g class="c"/></g>"##),
    ] {
        assert_eq!(check_svg(image.as_bytes()), Ok(()), "{:.300}", image);
    }
}

#[test]
fn images_that_repeat_their_parts_without_end_are_refused() {
    for reference in [
        r##"<use href="#aN"/>"##,
        r##"<use xlink:href=" #aN "/>"##,
        r##"<use href="&#35;aN"/>"##,
        r##"<rect fill="url(#aN)"/>"##,
        r##"<rect style="mask: URL( '#aN' )"/>"##,
    ] {
        let image = nested(3, |level| reference.replace('N', &level.to_string()));
        assert!(refused(&image), "{reference}");
    }
    // One part, many times.
    let many = "<rect/>".repeat(1_000);
    let uses = r##"<use href="#p"/>"##.repeat(100);
    assert!(refused(&format!(r##"<g id="p">{many}</g>{uses}"##)));
    // A part inherits the paint of what it stands in.
    let mut standing = String::from(r#"<marker id="a0"><path d="M0 0"/></marker>"#);
    for level in 1..9 {
        let paths = r#"<path d="M0 0L1 1"/>"#.repeat(9);
        standing.push_str(&format!(
            r##"<g marker-end="url(#a{})"><marker id="a{level}">{paths}</marker></g>"##,
            level - 1
        ));
    }
    assert!(refused(&standing));
    // Paint is inherited by everything inside.
    assert!(refused(&format!(
        r##"<pattern id="p">{many}</pattern><g fill="url(#p)">{many}</g>"##
    )));
    // A marker is drawn at every point.
    let line = "L1 1".repeat(1_000);
    assert!(refused(&format!(
        r##"<marker id="m">{many}</marker><path marker-mid="url(#m)" d="M0 0{line}"/>"##
    )));
    // In an image inside the image, and images inside images.
    let bomb = svg(&nested(8, |level| format!(r##"<use href="#a{level}"/>"##)));
    assert!(refused(&format!(
        r##"<image href="{}"/>"##,
        embedded(&bomb)
    )));
    for address in [
        format!(" {}", embedded(&bomb)),
        embedded(&bomb).replace("data", "da&#10;ta"),
        "data:image/svg+xml;base64,not base64!".to_owned(),
    ] {
        assert!(refused(&format!(r##"<image href="{address}"/>"##)));
    }
    let mut inside = svg("");
    for _ in 0..4 {
        inside = svg(&format!(r##"<image href="{}"/>"##, embedded(&inside)));
    }
    assert!(check_svg(inside.as_bytes()).is_err());
    // Through a style sheet.
    let mut sheet = String::new();
    let mut content = String::from(r#"<g id="a0"><rect/></g>"#);
    for level in 1..=8 {
        sheet.push_str(&format!(".c{level}{{fill:url(#a{})}}", level - 1));
        let inside = format!(r#"<rect class="c{level}"/>"#).repeat(10);
        content.push_str(&format!(r#"<pattern id="a{level}">{inside}</pattern>"#));
    }
    assert!(refused(&format!("<style>{sheet}</style>{content}")));
}

#[test]
fn what_the_check_cannot_follow_is_refused() {
    let part = r##"<g id="a"><rect/></g><g id="a)"/>"##;
    for content in [
        r##"<g id="b"><use href="#b"/></g>"##,
        r##"<use href="#%61"/>"##,
        r##"<rect fill="u\72l(#a)"/>"##,
        r##"<rect style="--p: url(#a); fill: var(--p)"/>"##,
        r##"<use href="other.svg#a"/>"##,
        r##"<use><set attributeName="href" to="#a"/></use>"##,
        r##"<marker/><path><set attributeName="d" to="M0 0L1 1"/></path>"##,
        r##"<marker/><style>path{d:path("M0 0L1 1")}</style>"##,
        r##"<rect><animate attributeName="fill" values="url(#a);red"/></rect>"##,
        r##"<use href="data:image/svg+xml,%3Csvg/%3E"/>"##,
        r##"<rect style="mask: url('data:image/s&#9;vg+xml,x')"/>"##,
        r##"<foreignObject><p xmlns="http://www.w3.org/1999/xhtml">x</p></foreignObject>"##,
        r##"<style>rect{fill:url(#a)}</style>"##,
        r##"<style>.a .b{fill:url(#a)}</style>"##,
        r##"<style>.a{x:"}.b{";fill:url(#a)}</style>"##,
        r##"<style>@import url(data:text/css,x);</style>"##,
        r##"<?xml-stylesheet href="data:text/css,x"?>"##,
    ] {
        assert!(refused(&format!("{part}{content}")), "{content}");
    }
    assert!(refused("<rect>"), "not well formed");
    assert!(check_svg(b"\xff\xfe<\0s\0v\0g\0").is_err());
    let hidden =
        r#"<?xml version="1.0" encoding='ISO-2022-JP'?><svg xmlns="http://www.w3.org/2000/svg"/>"#;
    assert!(check_svg(hidden.as_bytes()).is_err());
}

#[test]
fn the_check_itself_stays_cheap() {
    let started = std::time::Instant::now();
    let rules = ".a{fill:url(#p)}".repeat(20_000);
    let classes = "a ".repeat(100_000);
    let numbered = |count: usize, item: &dyn Fn(usize) -> String| {
        (0..count).map(item).collect::<Vec<_>>().concat()
    };
    let attributes = numbered(60_000, &|at| format!(" a{at}='>'"));
    let namespaces = numbered(5_000, &|at| format!(r#"<g xmlns:n{at}="n:{at}">"#));
    let parts = numbered(3_000, &|at| {
        format!(r##"<g id="p{at}"><use href="#p{at}"/>"##)
    });
    for content in [
        format!(r#"<style>{rules}</style><g id="p"><g/></g><g class="{classes}"/>"#),
        format!("<g{attributes}/>"),
        format!("{namespaces}{}", "</g>".repeat(5_000)),
        format!("{parts}{}", "</g>".repeat(3_000)),
    ] {
        let _ = check_svg(svg(&content).as_bytes());
    }
    // Without the limits each of these takes gigabytes or minutes.
    assert!(started.elapsed() < std::time::Duration::from_secs(60));

    let defaults = r##"<!DOCTYPE svg [<!ATTLIST g fill CDATA "url(#p)">]><svg xmlns="http://www.w3.org/2000/svg"/>"##;
    assert!(check_svg(defaults.as_bytes()).is_err());
}

#[test]
fn deep_images_do_not_exhaust_the_stack() {
    let deep = format!("{}{}", "<g>".repeat(200_000), "</g>".repeat(200_000));
    // Whatever the answer is, there is one.
    let _ = check_svg(svg(&deep).as_bytes());
}

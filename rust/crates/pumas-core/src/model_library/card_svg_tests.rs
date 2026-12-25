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

#[test]
fn ordinary_images_are_shown() {
    for image in [
        r#"<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd"><svg xmlns="http://www.w3.org/2000/svg"/>"#.to_owned(),
        // A badge, with a logo that is an SVG of its own.
        svg(&format!(
            r##"<linearGradient id="s" x2="0"><stop offset="0"/></linearGradient><clipPath id="r"><rect width="9"/></clipPath><g clip-path="url(#r)"><rect fill="url(#s)"/></g><a xlink:href="#r"><text>build</text></a><image href="{}"/>"##,
            embedded(&svg("<path/>"))
        )),
        // A drawing by Inkscape.
        svg(r##"<metadata><r:RDF xmlns:r="r:"/></metadata><linearGradient id="a"><stop style="stop-color:#fff"/></linearGradient><linearGradient id="b" xlink:href="#a"/><path style="fill:url(#b);stroke:none;stroke-dasharray:none;image-rendering:auto"/>"##),
        // Exports by Illustrator and Figma.
        svg(r##"<style type="text/css"> .a , .b{fill:#fff;font-family:'A-B';} rect.a{fill:rgba(1, 2, 3, .5)} </style><path class="a" fill="url(#g) none"/><g mask="url(#m)"><path/></g><mask id="m"><path fill="url(#g)"/></mask><linearGradient id="g"><stop/></linearGradient>"##),
        // The blur in the badges of shields.io, and a shadow.
        svg(r##"<filter id="blur"><feGaussianBlur stdDeviation="16"/></filter><g filter="url(#blur)"><path/></g><filter id="d"><feGaussianBlur in="SourceAlpha" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter><rect style="filter:url(#d)"/>"##),
        // The icons in the cards of LiquidAI.
        svg("<style>path{stroke:#000}@media (prefers-color-scheme:dark){path{stroke:#d1d5dc}} g{fill:red}</style><path/>"),
        // Letters drawn by Matplotlib.
        svg(&format!(r##"<defs><path id="d-31" d="{}"/></defs>{}"##, "M 1 2 ".repeat(30), r##"<g style="stroke-width:0.8"><use xlink:href="#d-31" x="3"/></g>"##.repeat(150))),
        // Large but flat.
        svg(&r#"<rect fill="rgb(1, 2, 3)"/>"#.repeat(50_000)),
    ] {
        assert_eq!(check_svg(image.as_bytes()), Ok(()), "{image:.300}");
    }
}

#[test]
fn what_repeats_or_changes_parts_is_refused() {
    let parts = r##"<g id="a"><rect/></g><linearGradient id="g"/><mask id="m"/>"##;
    for content in [
        r##"<use href="#a"/>"##,
        r##"<path id="u" mask="url(#m)"/><use href="#u"/>"##,
        r##"<text id="t">long</text><use href="#t"/>"##,
        r##"<use href="#%61"/>"##,
        r##"<symbol/>"##,
        r##"<pattern/>"##,
        r##"<marker/>"##,
        r##"<filter><feTurbulence/></filter>"##,
        r##"<filter><feImage href="#a"/></filter>"##,
        r##"<filter id="f"/><g filter="url(#f)"><rect filter="url(#f)"/></g>"##,
        r##"<textPath/>"##,
        r##"<rect><set attributeName="fill" to="url(#g)"/></rect>"##,
        r##"<foreignObject/>"##,
        r##"<p xmlns="http://www.w3.org/1999/xhtml"/>"##,
        r##"<?xml-stylesheet href="data:text/css,x"?>"##,
        // Styles.
        r##"<style>rect{fill:url(#g)}</style>"##,
        r##"<style>rect{fill:u\72l(#g)}</style>"##,
        r##"<style>@media (prefers-color-scheme:dark){g rect{x:1}}</style>"##,
        r##"<style>@media (prefers-color-scheme:dark){rect{x:1}</style>"##,
        r##"<style>@media (prefers-color-scheme:dark){g{x:1}g}rect{x:1}</style>"##,
        r##"<style>@media (min-width:1px){rect{x:1}}</style>"##,
        r##"<style>@media (prefers-color-scheme:dark){@media (prefers-color-scheme:dark){rect{x:1}}}</style>"##,
        r##"<style>g @media (prefers-color-scheme:dark){rect{x:1}}</style>"##,
        r##"<style>@import "x";</style>"##,
        r##"<style>g{FILTER: blur(9px)}</style>"##,
        r##"<style>path{stroke-dasharray:none;stroke-dasharray:.001}</style>"##,
        r##"<style>text{text-shadow:0 0 9px}</style>"##,
        r##"<style>rect~rect{x:1}</style>"##,
        r##"<style>g rect{x:1}</style>"##,
        r##"<style>rect:nth-child(2){x:1}</style>"##,
        r##"<style>rect{clip-path:polygon(0 0)}</style>"##,
        r##"<style>rect{fill:rgb(}g rect{x:)}</style>"##,
        r##"<style>rect{x:"}g rect{x:"}</style>"##,
        r##"<style>rect{x:[}g rect{x:]}</style>"##,
        r##"<style>rect{x:/*}g rect{x:*/1}</style>"##,
        r##"<style>rect{fill:red</style>"##,
        r##"<text style="-webkit-locale:'xx'"/>"##,
        r##"<style>g{--a:x;fill:var(--a)}</style>"##,
        r##"<style>g:has(rect){fill:red}</style>"##,
        r##"<rect style="--p: url(#g); fill: var(--p)"/>"##,
        r##"<rect style="fill:url(#g);font-family:'x'"/>"##,
        r##"<rect style="mask: url('data:image/s&#9;vg+xml,x')"/>"##,
        // Attributes.
        r##"<path stroke-dasharray=".001"/>"##,
        r##"<g filter="blur(9px)"/>"##,
        r##"<rect fill="u\72l(#g)"/>"##,
        r##"<rect fill="url(#%67)"/>"##,
        r##"<rect mask="url(#m), url(#m)"/>"##,
        r##"<linearGradient href="#%67"/>"##,
        // Nesting.
        r##"<mask id="n"><g mask="url(#m)"/></mask>"##,
        r##"<linearGradient id="h" href="#g"/><linearGradient id="i" href="#h"/><rect fill="url(#i)"/>"##,
    ] {
        assert!(refused(&format!("{parts}{content}")), "{content}");
    }
    let mut inside = svg("");
    for _ in 0..3 {
        inside = svg(&format!(r##"<image href="{}"/>"##, embedded(&inside)));
    }
    assert!(check_svg(inside.as_bytes()).is_err());
}

#[test]
fn applying_a_part_counts_every_time() {
    let stops = "<stop/>".repeat(1_000);
    let shapes = "<rect/>".repeat(1_000);
    let uses = |attribute: &str| format!("<g {attribute}/>").repeat(1_000);
    for content in [
        // Paint is inherited by everything inside.
        format!(
            r##"<linearGradient id="g">{stops}</linearGradient><g fill="url(#g)">{shapes}</g>"##
        ),
        format!(
            r##"<mask id="m">{shapes}</mask>{}"##,
            uses(r##"mask="url(#m)""##)
        ),
        format!(
            r##"<clipPath id="m">{shapes}</clipPath>{}"##,
            uses(r##"style="clip-path:url(#m)""##)
        ),
        // A mask inherits from what it stands in.
        format!(
            r##"<linearGradient id="g">{stops}</linearGradient><g fill="url(#g)"><mask id="m"><rect/></mask></g>{}"##,
            uses(r##"mask="url(#m)""##)
        ),
        format!(
            r##"<path id="p" d="{}"/>{}"##,
            "M0 0".repeat(1_000),
            r##"<use href="#p"/>"##.repeat(1_000)
        ),
        format!(
            r##"<filter id="f"><feGaussianBlur/></filter>{}"##,
            uses(r##"filter="url(#f)""##)
        ),
        // A style applies to every element it names, and a sheet may have many.
        format!("<style>{}</style>{shapes}", "rect{x:1}".repeat(1_000)),
        format!(
            r##"<style>{}</style>{}"##,
            "*,#a,g.b.c{x:1}".repeat(1_000),
            r##"<g class="c d"/>"##.repeat(1_000)
        ),
        format!(
            r##"<filter id="f">{}</filter>{}"##,
            "<feFlood/>".repeat(10_000),
            r##"<g filter="url(#f)"/>"##.repeat(150)
        ),
        // Each step uses the one before twice.
        format!(
            r##"<filter id="f">{}</filter><rect filter="url(#f)"/>"##,
            r##"<feBlend in="r" in2="r" result="r"/>"##.repeat(10)
        ),
        format!(
            r##"<mask id="m"><text>{}</text></mask>{}"##,
            "x".repeat(10_000),
            uses(r##"mask="url(#m)""##)
        ),
    ] {
        assert!(refused(&content), "{content:.200}");
    }
    assert!(refused(&format!("<text>{}</text>", "x".repeat(100_000))));
}

#[test]
fn an_image_names_only_a_few_fonts() {
    let names = |from: usize, count: usize| {
        (from..from + count)
            .map(|at| format!("'Font {at}'"))
            .collect::<Vec<_>>()
            .join(",")
    };
    for content in [
        format!(r#"<text font-family="{}"/>"#, names(0, 16)),
        format!(
            r#"<text style="font: 9px {0}"/><style>g{{font-family:{0}}}</style>"#,
            names(0, 9)
        ),
    ] {
        assert!(!refused(&content), "{content}");
    }
    for content in [
        format!(r#"<text font-family="{}"/>"#, names(0, 17)),
        format!(r#"<text font-family="{}"/>"#, "a,".repeat(17)),
        format!(r#"<text style="fill:red; FONT : 9px {}"/>"#, names(0, 17)),
        format!("<style>g{{font-family:{}}}</style>", names(0, 17)),
        format!(r#"<style>g{{font-family:";",{}}}</style>"#, names(0, 17)),
        (0..17)
            .map(|at| format!(r#"<text font-family="F{at}"/>"#))
            .collect(),
        (0..17)
            .map(|at| format!(r#"<text font-family="'{}q'"/>"#, " ".repeat(at)))
            .collect(),
        ('\u{2000}'..='\u{200a}')
            .chain('\u{3000}'..='\u{3006}')
            .map(|space| format!(r#"<text font-family="{space}q"/>"#))
            .collect(),
        (0..17)
            .map(|at| format!(r#"<text font-weight="{}"/>"#, 100 + at))
            .collect(),
        (0..17)
            .map(|at| format!(r#"<text style="font-stretch:{at}%"/>"#))
            .collect(),
        (0..17)
            .map(|at| format!(r#"<text xml:lang="q{at}"/>"#))
            .collect(),
        (0..17)
            .map(|at| svg(&format!(r#"<text font-family="F{at}"/>"#)))
            .map(|image| format!(r#"<image href="{}"/>"#, embedded(&image)))
            .collect(),
    ] {
        assert!(refused(&content), "{content}");
    }
}

#[test]
fn unreadable_images_are_refused() {
    assert!(refused("<rect>"), "not well formed");
    assert!(check_svg(b"\xff\xfe<\0s\0v\0g\0").is_err());
    for image in [
        r##"<?xml version="1.0" encoding='ISO-2022-JP'?><svg xmlns="http://www.w3.org/2000/svg"/>"##,
        r##"<!DOCTYPE svg [<!ATTLIST g fill CDATA "url(#p)">]><svg xmlns="http://www.w3.org/2000/svg"/>"##,
    ] {
        assert!(check_svg(image.as_bytes()).is_err(), "{image}");
    }
    let undecodable = "data:image/svg+xml;base64,not base64!";
    assert!(refused(&format!(r##"<image href=" {undecodable}"/>"##)));
}

#[test]
fn the_check_itself_stays_cheap() {
    let numbered = |count: usize, item: &dyn Fn(usize) -> String| {
        (0..count).map(item).collect::<Vec<_>>().concat()
    };
    let started = std::time::Instant::now();
    for content in [
        format!("<g{}/>", numbered(60_000, &|at| format!(" a{at}='>'"))),
        numbered(5_000, &|at| format!(r#"<g xmlns:n{at}="n:{at}">"#)),
        format!("{}{}", "<g>".repeat(200_000), "</g>".repeat(200_000)),
        format!(r#"<rect fill="{}"/>"#, "url(".repeat(400_000)),
        format!(r#"<rect style="{}"/>"#, "fill:url(#".repeat(150_000)),
        format!(
            r##"{}{}"##,
            numbered(200, &|at| format!(r#"<mask id="m{at}">"#)),
            "</mask>".repeat(200)
        ) + &numbered(20_000, &|at| {
            format!(r##"<g mask="url(#m{})"/>"##, at % 200)
        }),
    ] {
        assert!(refused(&content), "{content:.100}");
    }
    // Each of these once took gigabytes or minutes.
    assert!(started.elapsed() < std::time::Duration::from_secs(60));
}

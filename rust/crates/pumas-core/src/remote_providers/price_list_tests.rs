//! The shipped table mappings over invented pages with each provider's
//! layout. No name or price here is a real one.

use super::*;
use crate::plugins::manifest::PluginManifest;
use crate::plugins::remote_provider::{PriceListSource, PriceUnit, PricingSource, RemoteModality};

fn source(json: &str) -> PriceListSource {
    let manifest = PluginManifest::decode("shipped.json", json).unwrap();
    match &manifest.as_remote_provider().unwrap().remote.pricing {
        PricingSource::PriceList(list) => list.clone(),
        other => panic!("{other:?} is no price list"),
    }
}

fn openai() -> PriceListSource {
    source(include_str!(
        "../../../../../launcher-data/plugins/openai.json"
    ))
}

fn anthropic() -> PriceListSource {
    source(include_str!(
        "../../../../../launcher-data/plugins/anthropic.json"
    ))
}

fn ollama() -> PriceListSource {
    source(include_str!(
        "../../../../../launcher-data/plugins/ollama-cloud.json"
    ))
}

fn read(source: &PriceListSource, page: &str) -> PriceListReading {
    read_rows(page, source.format, source.rows.as_ref().unwrap())
}

/// `unit amount [condition]` for each price of a row.
fn prices(reading: &PriceListReading, name: &str) -> Vec<String> {
    reading.rows[name]
        .prices
        .iter()
        .map(|price| {
            let condition = price
                .condition
                .as_ref()
                .map(|condition| format!(" [{}]", condition.description))
                .unwrap_or_default();
            assert_eq!(price.per, 1_000_000);
            format!("{:?} {}{condition}", price.unit, price.amount)
        })
        .collect()
}

pub(crate) const ANTHROPIC_PAGE: &str = include_str!("fixtures/anthropic-pricing.md");
pub(crate) const OPENAI_PAGE: &str = include_str!("fixtures/openai-pricing.md");
pub(crate) const OLLAMA_PAGE: &str = include_str!("fixtures/ollama-pricing.html");

#[test]
fn anthropic_rows_join_by_name_with_cache_batch_and_length_prices() {
    let reading = read(&anthropic(), ANTHROPIC_PAGE);
    assert_eq!(reading.problems, Vec::<String>::new());
    assert_eq!(
        prices(&reading, "Example Large 1"),
        [
            "InputToken 7",
            "CacheWriteToken 8.75 [5-minute cache]",
            "CacheWriteToken 14 [1-hour cache]",
            "CachedInputToken 0.7",
            "OutputToken 35",
            "InputToken 14 [Fast mode]",
            "OutputToken 70 [Fast mode]",
            "InputToken 3.5 [Batch]",
            "OutputToken 17.5 [Batch]",
        ]
    );
    // Notes about the model are no conditions of its price.
    assert_eq!(prices(&reading, "Example Old 1").len(), 5);
    let small = &reading.rows["Example Small 2"].prices;
    let limits: Vec<_> = small
        .iter()
        .filter(|price| price.unit == PriceUnit::InputToken)
        .map(|price| {
            let condition = price.condition.as_ref().unwrap();
            (
                price.amount.as_str(),
                condition.prompt_tokens_up_to,
                condition.prompt_tokens_over,
            )
        })
        .collect();
    assert_eq!(
        limits,
        [("0.3", Some(50_000), None), ("0.9", None, Some(50_000))]
    );
}

#[test]
fn openai_tables_give_context_tiers_modalities_and_the_stated_length() {
    let reading = read(&openai(), OPENAI_PAGE);
    let base = &reading.rows["example-base"].prices;
    let input: Vec<_> = base
        .iter()
        .filter(|price| price.unit == PriceUnit::InputToken)
        .map(|price| {
            let condition = price.condition.as_ref().unwrap();
            (
                price.amount.as_str(),
                condition.tier.as_deref(),
                condition.prompt_tokens_up_to,
                condition.prompt_tokens_over,
            )
        })
        .collect();
    assert_eq!(
        input,
        [
            ("3", None, Some(123_000), None),
            ("6", None, None, Some(123_000)),
            ("1.5", Some("Batch"), Some(123_000), None),
            ("3", Some("Batch"), None, Some(123_000)),
        ]
    );
    // `-` is no price, and `(<123K context length)` is a note.
    assert_eq!(
        prices(&reading, "example-noted"),
        [
            "InputToken 2 [short context]",
            "OutputToken 8 [short context]"
        ]
    );
    assert_eq!(
        prices(&reading, "example-mini"),
        ["InputToken 0.5", "OutputToken 2", "CachedInputToken 0.05"]
    );
    let image = &reading.rows["example-image"];
    let by_modality: Vec<_> = image
        .prices
        .iter()
        .map(|price| {
            (
                price.amount.as_str(),
                price.condition.as_ref().unwrap().modalities.clone(),
            )
        })
        .collect();
    assert_eq!(
        by_modality,
        [
            ("9", vec![RemoteModality::Image]),
            ("31", vec![RemoteModality::Image]),
            ("5.5", vec![RemoteModality::Text]),
        ]
    );
    // A price in a unit Pumas does not read is named, not dropped.
    let listen = &reading.rows["example-listen"];
    assert!(listen.prices.is_empty());
    assert_eq!(
        listen.unread.notes,
        ["Estimated cost: $0.02 / minute (not a unit Pumas reads)"]
    );
}

#[test]
fn ollama_rows_join_with_and_without_the_tag_and_off_peak_is_a_condition() {
    let list = ollama();
    let reading = read(&list, OLLAMA_PAGE);
    assert_eq!(reading.problems, Vec::<String>::new());
    assert_eq!(
        prices(&reading, "example-a"),
        [
            "InputToken 0.4",
            "CachedInputToken 0.04",
            "OutputToken 1.6",
            "InputToken 0.2 [Off-Peak: Off-peak pricing applies outside 12:00 and 18:00 UTC]",
            "OutputToken 0.8 [Off-Peak: Off-peak pricing applies outside 12:00 and 18:00 UTC]",
        ]
    );
    let entries = [
        ("example-a:70b", None),
        ("example-b:120b", None),
        ("example-c:1b", None),
        ("example-c:2b", None),
        ("example-d", None),
    ];
    let joined = join(&reading, &list.rows.as_ref().unwrap().join, &entries);
    assert_eq!(joined[0].as_ref().unwrap().prices.len(), 5, "without tag");
    assert_eq!(joined[1].as_ref().unwrap().prices[0].amount, "2", "exact");
    for ambiguous in &joined[2..4] {
        assert!(
            ambiguous.as_ref().unwrap_err().contains("fits 2 models"),
            "{ambiguous:?}"
        );
    }
    assert!(joined[4].as_ref().unwrap_err().contains("has no row"));
}

#[test]
fn a_page_that_changed_gives_reasons_and_no_guess() {
    let list = anthropic();
    let gone = read(&list, "# Something else\n\nNo tables.\n");
    assert!(gone.rows.is_empty());
    assert_eq!(gone.problems.len(), 3);
    assert!(gone.problems[0].contains("no table was found under \"Model pricing\""));

    let renamed = read(
        &list,
        &ANTHROPIC_PAGE.replace("Base input tokens", "Input (new)"),
    );
    assert!(renamed.problems[0].contains("columns this manifest does not declare"));
    assert!(renamed.rows["Example Large 1"]
        .prices
        .iter()
        .all(|price| price.condition.as_ref().is_some_and(|c| c.tier.is_some())));

    let qualified = read(
        &list,
        &ANTHROPIC_PAGE.replace("limited availability", "doubled on Sundays"),
    );
    let row = &qualified.rows["Example Limited 1"];
    assert!(row.prices.is_empty());
    assert!(
        row.unread.notes[0].contains("doubled on Sundays"),
        "{row:?}"
    );

    let unit = read(&list, &ANTHROPIC_PAGE.replace("$7 / MTok", "$7 / KTok"));
    let row = &unit.rows["Example Large 1"];
    assert!(row.unread.notes[0].contains("$7 / KTok"), "{row:?}");
    assert!(!row
        .prices
        .iter()
        .any(|price| price.unit == PriceUnit::InputToken && price.condition.is_none()));
}

#[test]
fn a_page_that_no_longer_states_its_scale_gives_no_price() {
    let reading = read(
        &ollama(),
        &OLLAMA_PAGE.replace("per million tokens", "per thousand tokens"),
    );
    assert!(reading.rows.is_empty());
    assert!(reading.problems[0].contains("scale of its prices is unknown"));
}

#[test]
fn a_length_the_page_does_not_state_leaves_those_prices_unread() {
    let reading = read(
        &openai(),
        &OPENAI_PAGE.replace("up to 123,000 input", "up to many input"),
    );
    let row = &reading.rows["example-base"];
    assert!(row.prices.is_empty(), "{row:?}");
    assert!(row.unread.notes[0].contains("no longer states"), "{row:?}");
    // Prices that need no length are still read.
    assert_eq!(prices(&reading, "example-mini").len(), 3);
}

#[test]
fn a_table_of_an_undeclared_tier_is_never_read_as_the_standard_price() {
    let page = OPENAI_PAGE.replace(
        "<a id=\"image-generation\"></a>\n\nStandard",
        "<a id=\"image-generation\"></a>\n\nPriority",
    );
    assert_ne!(page, OPENAI_PAGE);
    let reading = read(&openai(), &page);
    assert!(!reading.rows.contains_key("example-image"));
    assert!(reading
        .problems
        .iter()
        .any(|problem| problem.contains("\"image-generation\", \"Standard\"")));
}

/// Comparing each table with each anchor would take minutes here.
#[test]
fn many_anchors_beside_many_tables_are_read_quickly() {
    let many = 100_000;
    let anchors: String = (0..many)
        .map(|at| format!("<a id=\"x{at}\"></a>\n\n"))
        .collect();
    let table = "| Model | Other |\n| --- | --- |\n| a | b |\n\n";
    let page = format!("{anchors}{}", table.repeat(many));
    assert!(read(&openai(), &page).rows.is_empty());
}

#[test]
fn a_row_says_which_model_does_paid_work_by_itself() {
    let unasked = |page: &str, name: &str| read(&openai(), page).rows[name].unasked.is_some();
    assert!(unasked(OPENAI_PAGE, "example-search"));
    // "Research" holds the letters and not the word.
    assert!(!unasked(OPENAI_PAGE, "example-research"));
    assert!(!unasked(OPENAI_PAGE, "example-mini"));
    let renamed = OPENAI_PAGE.replace("| Search |", "| <a id=\"s\"></a>Web search models |");
    assert_ne!(renamed, OPENAI_PAGE);
    assert!(unasked(&renamed, "example-search"));
}

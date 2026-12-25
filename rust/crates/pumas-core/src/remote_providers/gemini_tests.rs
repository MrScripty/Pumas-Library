//! Google's page layout, with invented names and prices.

use super::*;

pub(crate) const PAGE: &str = include_str!("fixtures/gemini-pricing.md");

fn read(page: &str) -> PriceListReading {
    read_price_list(page, DocumentFormat::Markdown)
}

#[test]
fn a_section_gives_its_models_prices_by_modality_length_date_and_tier() {
    let reading = read(PAGE);
    assert_eq!(reading.problems, Vec::<String>::new());
    let row = &reading.rows["example-flash"];
    assert_eq!(row, &reading.rows["example-flash-alias"]);
    let stated: Vec<String> = row
        .prices
        .iter()
        .map(|price| {
            format!(
                "{:?} {} [{}]",
                price.unit,
                price.amount,
                price
                    .condition
                    .as_ref()
                    .map_or("", |condition| condition.description.as_str())
            )
        })
        .collect();
    assert_eq!(
        stated,
        [
            "InputToken 2 [text / image / video]",
            "InputToken 3 [audio]",
            "OutputToken 8 [prompts <= 200k]",
            "OutputToken 12 [prompts > 200k]",
            "CachedInputToken 0.2 [through December 31, 2026]",
            "CachedInputToken 0.3 [starting January 1, 2027]",
            "CacheStorageTokenHour 1 []",
            "InputToken 1 [Batch]",
            "OutputToken 4 [Batch, text and thinking]",
            "OutputToken 30 [Batch, images]",
        ]
    );
    let conditions: Vec<_> = row
        .prices
        .iter()
        .filter_map(|price| price.condition.as_ref())
        .collect();
    assert_eq!(
        conditions[0].modalities,
        [
            RemoteModality::Text,
            RemoteModality::Image,
            RemoteModality::Video
        ]
    );
    assert_eq!(conditions[2].prompt_tokens_up_to, Some(200_000));
    assert_eq!(conditions[3].prompt_tokens_over, Some(200_000));
    assert_eq!(conditions[4].valid_through.as_deref(), Some("2026-12-31"));
    assert_eq!(conditions[5].valid_from.as_deref(), Some("2027-01-01"));
    assert_eq!(conditions[6].tier.as_deref(), Some("Batch"));
    // A price that depends on a free allowance is named, not applied.
    assert_eq!(row.unread.notes.len(), 1);
    assert!(row.unread.notes[0].starts_with("Grounding with Google Search: "));
}

#[test]
fn prices_that_are_not_per_token_are_named_as_unread() {
    let reading = read(PAGE);
    let row = &reading.rows["example-song"];
    assert!(row.prices.is_empty());
    assert_eq!(
        row.unread.notes,
        ["Example Song (full): $0.09 per song (Paid Tier, per request in USD)"]
    );
}

#[test]
fn a_line_with_an_unknown_part_is_unread_whole() {
    let reading = read(&PAGE.replace("(audio)", "(audio on weekdays)"));
    let row = &reading.rows["example-flash"];
    assert!(row
        .unread
        .notes
        .contains(&"Input price: $3.00 or $0.005/min (audio on weekdays)".to_string()));
    assert!(!row.prices.iter().any(|price| price.amount == "3"));
}

#[test]
fn a_page_without_the_known_columns_says_so() {
    let reading = read(&PAGE.replace("per 1M tokens in USD", "per 1K tokens in USD"));
    assert!(reading.problems[0].contains("has no table with the columns"));
    assert!(reading.rows["example-flash"].prices.is_empty());
}

#[test]
fn a_remark_on_a_row_that_is_not_known_leaves_it_unread() {
    let page = PAGE.replace(
        "<td>Output price</td>",
        "<td>Output price (long context)</td>",
    );
    assert_ne!(page, PAGE);
    let reading = read(&page);
    let noted = reading.rows.values().any(|row| {
        row.unread
            .notes
            .iter()
            .any(|note| note.contains("long context"))
    });
    assert!(noted, "{reading:?}");
}

#[test]
fn a_page_that_repeats_long_names_is_read_in_little_memory() {
    let many = 20_000;
    let long = "x".repeat(200_000);
    let table = "| Feature | Free |\n| --- | --- |\n| a | b |\n\n";
    let ids: String = (0..many).map(|at| format!("`m{at}`, ")).collect();
    for page in [
        format!("## {long}\n\n{}", table.repeat(many)),
        format!(
            "## One\n\n*[`one`](x) {ids}*\n\n{long}\n\n{}",
            table.repeat(many)
        ),
    ] {
        read(&page);
    }
}

#[test]
fn a_row_can_name_the_modalities_its_price_covers() {
    use RemoteModality::{Audio, Image, Text, Video};
    let page = PAGE.replace(
        "<td>Output price</td>",
        "<td>Output price (text, image, video, PDF)</td>",
    );
    let covered = read(&page)
        .rows
        .values()
        .flat_map(|row| row.prices.clone())
        .filter_map(|price| price.condition)
        .any(|condition| condition.modalities == [Text, Image, Video]);
    assert!(covered);
    // A line says it more closely than its row's name.
    let line = |text, row: &[RemoteModality]| {
        let (_, _, condition) = read_line(text, PriceUnit::InputToken, row)?;
        Some(condition?.modalities)
    };
    let row = [Text, Image, Video];
    assert_eq!(line("$0.30 (audio)", &row), Some(vec![Audio]));
    assert_eq!(line("$0.30", &row), Some(row.to_vec()));
    assert_eq!(line("$0.30 (audio)", &[Image]), None);
    assert_eq!(modalities_in("audio, PDF"), Some(vec![Audio]));
    assert_eq!(modalities_in("PDF"), None);
}

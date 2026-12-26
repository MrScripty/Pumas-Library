use super::super::pricing::{Missing, OldPrice, PriceCondition, Unread, UnreadPrice, UtcWindow};
use super::*;
use std::collections::BTreeMap;

fn price(unit: PriceUnit, amount: &str, condition: Option<PriceCondition>) -> Price {
    Price {
        unit,
        per: if unit.is_token() { 1_000_000 } else { 1 },
        amount: amount.into(),
        condition,
        old: None,
    }
}

fn pricing(prices: Vec<Price>) -> ModelPricing {
    ModelPricing {
        source: PriceOrigin::PriceList,
        source_url: None,
        currency: "USD".into(),
        observed_at: "2026-12-25T00:00:00Z".into(),
        prices,
        unread: Vec::new(),
        unread_prices: Vec::new(),
        stale_reason: None,
    }
}

fn shape(input: u64, output: u64) -> RequestShape {
    RequestShape {
        input_tokens: Ok(input),
        output_tokens: Ok(output),
        input_images: 0,
        images: 0,
        media: BTreeSet::new(),
        output: BTreeSet::new(),
        cache_writes: CacheWrites::None,
        tier: None,
        uncounted: None,
        unmetered: None,
    }
}

fn bound(pricing: &ModelPricing, shape: &RequestShape) -> Result<String, String> {
    let quote = Quote::new(Some(pricing), shape, Utc::now());
    upper_bound(quote.as_ref(), shape, "USD", None)
        .cost
        .map(|cost| cost.to_string())
}

fn text() -> Vec<Price> {
    vec![
        price(PriceUnit::InputToken, "3", None),
        price(PriceUnit::CachedInputToken, "0.30", None),
        price(PriceUnit::OutputToken, "15", None),
    ]
}

fn when(condition: PriceCondition) -> Option<PriceCondition> {
    Some(PriceCondition {
        description: "stated".into(),
        ..condition
    })
}

#[test]
fn a_bound_is_the_most_the_request_can_use() {
    let plain = pricing(text());
    assert_eq!(bound(&plain, &shape(1_000, 100)).unwrap(), "0.0045");
    // Nothing states the output's length, or the model has no output price.
    let endless = RequestShape {
        output_tokens: Err("max_tokens is not set".into()),
        ..shape(1, 1)
    };
    assert_eq!(
        bound(&plain, &endless).unwrap_err(),
        "max_tokens is not set"
    );
    let input_only = pricing(text()[..1].to_vec());
    assert_eq!(bound(&input_only, &shape(1_000, 0)).unwrap(), "0.003");
    assert!(bound(&input_only, &shape(1_000, 1))
        .unwrap_err()
        .contains("no price for output tokens"));
    // An old price does not bound what the request costs today.
    let old = ModelPricing {
        stale_reason: Some("the page moved".into()),
        ..plain.clone()
    };
    assert!(bound(&old, &shape(1, 1))
        .unwrap_err()
        .contains("page moved"));
    // Nor is it what the request did cost.
    let used = Used {
        input_tokens: 1,
        output_tokens: 1,
        ..Default::default()
    };
    let quote = Quote::new(Some(&old), &shape(1, 1), Utc::now()).unwrap();
    let cost = quote.cost(&used).unwrap();
    assert_eq!((cost.amount, cost.source), (None, CostSource::Unknown));
    let none = upper_bound(None, &shape(1, 1), "USD", Some("not listed"));
    assert!(none.cost.unwrap_err().contains("(not listed)"));
    let free = ModelPricing {
        source: PriceOrigin::Free,
        ..pricing(vec![])
    };
    assert_eq!(bound(&free, &endless).unwrap(), "0.00");
}

#[test]
fn the_highest_price_the_request_can_reach_is_reserved() {
    let mut prices = text();
    let long = when(PriceCondition {
        prompt_tokens_over: Some(200_000),
        ..Default::default()
    });
    let peak = when(PriceCondition {
        utc_window: Some(UtcWindow {
            start: "12:00".into(),
            end: "18:00".into(),
            days: vec![],
        }),
        ..Default::default()
    });
    let kept = |seconds| {
        when(PriceCondition {
            cache_ttl_seconds: Some(seconds),
            ..Default::default()
        })
    };
    let audio = when(PriceCondition {
        modalities: vec![RemoteModality::Audio],
        ..Default::default()
    });
    let fast = when(PriceCondition {
        tier: Some("Fast mode".into()),
        ..Default::default()
    });
    prices.extend([
        price(PriceUnit::InputToken, "6", long),
        price(PriceUnit::OutputToken, "20", peak),
        price(PriceUnit::CacheWriteToken, "3.75", kept(300)),
        price(PriceUnit::CacheWriteToken, "7", kept(3600)),
        price(PriceUnit::InputToken, "50", audio),
        price(PriceUnit::InputToken, "30", fast.clone()),
        price(PriceUnit::OutputToken, "150", fast.clone()),
        price(PriceUnit::Request, "0.01", None),
        price(PriceUnit::Request, "0.02", fast),
    ]);
    let prices = pricing(prices);
    let million = shape(100_000, 0);
    let cost = |shape: RequestShape| bound(&prices, &shape).unwrap();
    // 0.30 for the prompt and 0.01 for the request.
    assert_eq!(cost(million.clone()), "0.31");
    assert_eq!(cost(shape(300_000, 0)), "1.81");
    assert_eq!(cost(shape(0, 1_000)), "0.03");
    let writes = |cache_writes| RequestShape {
        cache_writes,
        ..million.clone()
    };
    assert_eq!(cost(writes(CacheWrites::Short)), "0.385");
    assert_eq!(cost(writes(CacheWrites::Asked)), "0.71");
    assert_eq!(
        cost(RequestShape {
            media: [RemoteModality::Audio].into(),
            ..million.clone()
        }),
        "5.01"
    );
    let tier = |tier: &str| RequestShape {
        tier: Some(tier.into()),
        ..shape(100_000, 1_000)
    };
    assert_eq!(cost(tier("fast")), "3.17");
    let refused = bound(&prices, &tier("priority")).unwrap_err();
    assert!(refused.contains("\"priority\" tier"), "{refused}");

    let quote = Quote::new(Some(&prices), &million, Utc::now()).unwrap();
    let cap = |unit, per| quote.price_for(unit, per);
    assert_eq!(cap(PriceUnit::InputToken, 1_000_000).unwrap(), "3");
    assert_eq!(cap(PriceUnit::InputToken, 1).unwrap(), "0.000003");
    assert_eq!(cap(PriceUnit::Request, 1).unwrap(), "0.01");
    assert_eq!(cap(PriceUnit::OutputImage, 1), None);
}

#[test]
fn a_cost_is_computed_from_what_was_used() {
    let mut prices = text();
    prices.push(price(
        PriceUnit::InputToken,
        "6",
        when(PriceCondition {
            prompt_tokens_over: Some(200_000),
            ..Default::default()
        }),
    ));
    let prices = pricing(prices);
    let quote = Quote::new(Some(&prices), &shape(1_000_000, 100), Utc::now()).unwrap();
    let used = Used {
        input_tokens: 100_000,
        cached_input_tokens: 40_000,
        output_tokens: 2_000,
        reasoning_tokens: 500,
        ..Default::default()
    };
    // 60,000 at 3, 40,000 at 0.30 and 2,000 at 15: not the longer prompt's.
    let cost = quote.cost(&used).unwrap();
    assert_eq!(cost.amount.unwrap().to_string(), "0.222");
    assert_eq!(cost.source, CostSource::Computed);
    assert_eq!(cost.prices.unwrap().origin, PriceOrigin::PriceList);
    // A written cache has no price here, so it costs what input does.
    let written = Used {
        cache_write_tokens: 60_000,
        ..used.clone()
    };
    assert_eq!(
        quote.cost(&written).unwrap().amount,
        quote.cost(&used).unwrap().amount
    );
    let elsewhere = Used {
        tier: ServedTier::Named("priority".into()),
        ..used.clone()
    };
    assert!(quote.cost(&elsewhere).is_err());
    let absurd = Used {
        output_tokens: u64::MAX,
        ..used
    };
    assert!(quote.cost(&absurd).unwrap_err().contains("too large"));
}

#[test]
fn an_answer_that_can_hold_images_has_no_bound_for_them() {
    let images = |shape: &RequestShape| upper_bound(None, shape, "USD", None).images;
    let answer = RequestShape {
        output: [RemoteModality::Text, RemoteModality::Image].into(),
        ..shape(500, 100)
    };
    assert!(images(&answer).unwrap_err().contains("any number"));
    assert_eq!(images(&shape(500, 100)), Ok(0));
    let two = RequestShape {
        images: 2,
        ..answer
    };
    assert_eq!(images(&two), Ok(2));
}

#[test]
fn images_made_are_priced_each() {
    let prices = pricing(vec![price(PriceUnit::OutputImage, "0.04", None)]);
    let two = RequestShape {
        images: 2,
        ..shape(500, 0)
    };
    assert_eq!(bound(&prices, &two).unwrap(), "0.08");
    let quote = Quote::new(Some(&prices), &two, Utc::now()).unwrap();
    let used = Used {
        images: 2,
        input_tokens: 9,
        ..Default::default()
    };
    let cost = quote.cost(&used).unwrap();
    assert_eq!(cost.amount.unwrap().to_string(), "0.08");
}

#[test]
fn a_prompt_longer_than_the_prices_reach_has_no_bound() {
    let up_to = |tokens| {
        when(PriceCondition {
            prompt_tokens_up_to: Some(tokens),
            ..Default::default()
        })
    };
    let over = |tokens| {
        when(PriceCondition {
            prompt_tokens_over: Some(tokens),
            ..Default::default()
        })
    };
    let short = vec![
        price(PriceUnit::InputToken, "3", up_to(123_000)),
        price(PriceUnit::OutputToken, "12", up_to(123_000)),
    ];
    let mut prices = pricing(short);
    assert!(bound(&prices, &shape(123_000, 1_000)).is_ok());
    let refused = bound(&prices, &shape(1_000_000, 1_000)).unwrap_err();
    assert!(refused.contains("a prompt of 123001 tokens"), "{refused}");
    // Prices that leave out some lengths.
    prices.prices.extend([
        price(PriceUnit::InputToken, "6", over(200_000)),
        price(PriceUnit::OutputToken, "24", over(200_000)),
    ]);
    let refused = bound(&prices, &shape(1_000_000, 1_000)).unwrap_err();
    assert!(refused.contains("a prompt of 123001 tokens"), "{refused}");
    prices.prices.truncate(2);
    prices.prices.extend([
        price(PriceUnit::InputToken, "6", over(123_000)),
        price(PriceUnit::OutputToken, "24", over(123_000)),
    ]);
    assert_eq!(bound(&prices, &shape(1_000_000, 1_000)).unwrap(), "6.024");
    // An earlier price counts only where the prompt can reach it.
    prices.prices[2].old = Some(OldPrice {
        observed_at: "2026-01-01T00:00:00Z".into(),
        reason: "the cell says ask".into(),
    });
    assert!(bound(&prices, &shape(100_000, 1_000)).is_ok());
    let refused = bound(&prices, &shape(1_000_000, 1_000)).unwrap_err();
    assert!(refused.contains("the cell says ask"), "{refused}");
    // A standard price of the unit is there and could not be read.
    let unread = ModelPricing {
        unread: vec!["long prompts: ask".into()],
        unread_prices: vec![UnreadPrice {
            unit: Some(PriceUnit::InputToken),
            tier: None,
            only_media: false,
            reason: "long prompts: ask".into(),
        }],
        ..pricing(text())
    };
    let refused = bound(&unread, &shape(1, 1)).unwrap_err();
    assert!(refused.contains("long prompts: ask"), "{refused}");
}

#[test]
fn what_an_answer_can_hold_besides_text_is_reserved_at_its_own_price() {
    let kind = |modality| {
        when(PriceCondition {
            modalities: vec![modality],
            ..Default::default()
        })
    };
    let mut prices = text();
    prices.push(price(
        PriceUnit::OutputToken,
        "80",
        kind(RemoteModality::Audio),
    ));
    let prices = pricing(prices);
    let of = |output: &[RemoteModality]| RequestShape {
        output: output.iter().copied().collect(),
        ..shape(0, 1_000_000)
    };
    assert_eq!(bound(&prices, &of(&[])).unwrap(), "15.00");
    let both = of(&[RemoteModality::Text, RemoteModality::Audio]);
    assert_eq!(bound(&prices, &both).unwrap(), "80.00");
    assert_eq!(
        bound(&prices, &of(&[RemoteModality::Audio])).unwrap(),
        "80.00"
    );
    // The answer does not say how many of its tokens were text.
    let used = Used {
        output_tokens: 10,
        ..Default::default()
    };
    let quote = |shape| Quote::new(Some(&prices), shape, Utc::now()).unwrap();
    assert!(quote(&both).cost(&used).is_err());
    assert!(quote(&of(&[])).cost(&used).is_ok());
}

#[test]
fn no_answer_within_the_shape_costs_more_than_its_bound() {
    let condition = |over, up_to, ttl| {
        when(PriceCondition {
            prompt_tokens_over: over,
            prompt_tokens_up_to: up_to,
            cache_ttl_seconds: ttl,
            ..Default::default()
        })
    };
    let mut prices = Vec::new();
    for (over, up_to, times) in [(None, Some(1_000), 1), (Some(1_000), None, 2)] {
        let mut add = |unit, amount: u32, ttl| {
            let amount = (amount * times).to_string();
            prices.push(price(unit, &amount, condition(over, up_to, ttl)));
        };
        add(PriceUnit::InputToken, 4, None);
        add(PriceUnit::CachedInputToken, 1, None);
        // No price for the shortest time that others have.
        add(PriceUnit::CacheWriteToken, 5, Some(1_800));
        add(PriceUnit::CacheWriteToken, 8, Some(43_200));
        add(PriceUnit::OutputToken, 20, None);
        add(PriceUnit::ReasoningToken, 25, None);
    }
    prices.push(price(PriceUnit::Request, "0.001", None));
    let prices = pricing(prices);
    for writes in [CacheWrites::Short, CacheWrites::Asked] {
        for (most_in, most_out) in [(900, 0), (1_000, 700), (1_001, 700), (5_000, 9)] {
            let shape = RequestShape {
                cache_writes: writes,
                ..shape(most_in, most_out)
            };
            let quote = Quote::new(Some(&prices), &shape, Utc::now());
            let most = upper_bound(quote.as_ref(), &shape, "USD", None)
                .cost
                .unwrap();
            for input in [0, 1, 1_000, 1_001, most_in] {
                for part in 0..=4 {
                    let input = input.min(most_in);
                    let written = input * part / 4;
                    let used = Used {
                        input_tokens: input,
                        cached_input_tokens: input - written,
                        cache_write_tokens: written,
                        output_tokens: most_out,
                        reasoning_tokens: most_out * part / 4,
                        ..Default::default()
                    };
                    let cost = quote.as_ref().unwrap().cost(&used).unwrap();
                    assert!(cost.amount.unwrap() <= most, "{used:?}");
                }
            }
        }
    }
    let short = RequestShape {
        cache_writes: CacheWrites::Short,
        ..shape(1_000, 0)
    };
    assert_eq!(bound(&prices, &short).unwrap(), "0.006");
}

#[test]
fn tokens_cheaper_than_a_nano_do_not_cost_more_in_parts() {
    // A tenth of a nano for each token.
    let prices = pricing(vec![
        price(PriceUnit::InputToken, "0.0001", None),
        price(PriceUnit::OutputToken, "0.0001", None),
    ]);
    assert_eq!(bound(&prices, &shape(2, 2)).unwrap(), "0.000000001");
    let quote = Quote::new(Some(&prices), &shape(2, 2), Utc::now()).unwrap();
    let used = Used {
        input_tokens: 2,
        cached_input_tokens: 1,
        output_tokens: 2,
        reasoning_tokens: 1,
        ..Default::default()
    };
    let cost = quote.cost(&used).unwrap().amount.unwrap();
    assert_eq!(cost.to_string(), "0.000000001");
}

fn tiered(tier: &str) -> Option<PriceCondition> {
    when(PriceCondition {
        tier: Some(tier.into()),
        ..Default::default()
    })
}

fn kept_for(seconds: u64) -> Option<PriceCondition> {
    when(PriceCondition {
        cache_ttl_seconds: Some(seconds),
        ..Default::default()
    })
}

#[test]
fn what_a_tier_does_not_state_is_not_guessed() {
    // Writing to the cache costs more than input, and the fast tier's table
    // does not say how much.
    let prices = pricing(vec![
        price(PriceUnit::InputToken, "5", None),
        price(PriceUnit::CacheWriteToken, "10", kept_for(3_600)),
        price(PriceUnit::OutputToken, "25", None),
        price(PriceUnit::InputToken, "10", tiered("Fast mode")),
        price(PriceUnit::OutputToken, "50", tiered("Fast mode")),
    ]);
    let fast = |cache_writes| RequestShape {
        cache_writes,
        tier: Some("fast".into()),
        ..shape(1_000_000, 0)
    };
    assert_eq!(bound(&prices, &fast(CacheWrites::None)).unwrap(), "10.00");
    let refused = bound(&prices, &fast(CacheWrites::Asked)).unwrap_err();
    assert!(refused.contains("cache"), "{refused}");
    let quote = Quote::new(Some(&prices), &fast(CacheWrites::None), Utc::now()).unwrap();
    let mut used = Used {
        input_tokens: 1_000_000,
        ..Default::default()
    };
    let cost = |used: &Used| {
        quote
            .cost(used)
            .map(|cost| cost.amount.unwrap().to_string())
    };
    assert_eq!(cost(&used).unwrap(), "10.00");
    used.cache_write_tokens = 1;
    assert!(cost(&used).is_err());
    // An answer that says it was the standard tier is priced as that.
    used.tier = ServedTier::Standard;
    used.cache_write_tokens = 0;
    assert_eq!(cost(&used).unwrap(), "5.00");
    // A price of the tier that could not be read.
    let mut prices = prices;
    prices.unread_prices.push(UnreadPrice {
        unit: Some(PriceUnit::OutputToken),
        tier: Some("Fast mode".into()),
        only_media: false,
        reason: "the cell says ask".into(),
    });
    let refused = bound(
        &prices,
        &RequestShape {
            output_tokens: Ok(1),
            ..fast(CacheWrites::None)
        },
    );
    assert!(refused.unwrap_err().contains("the cell says ask"));
    assert!(bound(&prices, &shape(1, 1)).is_ok());
}

#[test]
fn a_charge_of_an_unknown_kind_leaves_no_bound() {
    let prices = ModelPricing {
        unread_prices: vec![UnreadPrice {
            unit: None,
            tier: None,
            only_media: false,
            reason: "per_message: 0.05 (not a price Pumas knows)".into(),
        }],
        ..pricing(text())
    };
    let refused = bound(&prices, &shape(1, 1)).unwrap_err();
    assert!(refused.contains("per_message: 0.05"), "{refused}");
    let quote = Quote::new(Some(&prices), &shape(1, 1), Utc::now()).unwrap();
    assert!(quote.cost(&Used::default()).is_err());
    // What a price for media could be bears on any answer that can hold some.
    let prices = ModelPricing {
        unread_prices: vec![UnreadPrice {
            unit: None,
            tier: None,
            only_media: true,
            reason: "image_output: 0.03 (unclear)".into(),
        }],
        ..pricing(text())
    };
    let picture = RequestShape {
        output: [RemoteModality::Text, RemoteModality::Image].into(),
        ..shape(1, 1)
    };
    assert!(bound(&prices, &shape(1, 1)).is_ok());
    assert!(bound(&prices, &picture).is_err());
    // Also when the shape only counts the images.
    for (images, input_images) in [(1, 0), (0, 1)] {
        let counted = RequestShape {
            images,
            input_images,
            ..shape(1, 1)
        };
        assert!(bound(&prices, &counted).is_err());
    }
}

#[test]
fn the_shortest_cache_time_is_that_of_the_prompt_s_own_length() {
    let write = |over, up_to, ttl| {
        when(PriceCondition {
            prompt_tokens_over: over,
            prompt_tokens_up_to: up_to,
            cache_ttl_seconds: Some(ttl),
            ..Default::default()
        })
    };
    let prices = pricing(vec![
        price(PriceUnit::InputToken, "3", None),
        price(PriceUnit::OutputToken, "3", None),
        price(
            PriceUnit::CacheWriteToken,
            "4",
            write(None, Some(1_000), 300),
        ),
        price(
            PriceUnit::CacheWriteToken,
            "9",
            write(Some(1_000), None, 1_800),
        ),
    ]);
    let shape = RequestShape {
        cache_writes: CacheWrites::Short,
        ..shape(1_000_000, 0)
    };
    assert_eq!(bound(&prices, &shape).unwrap(), "9.00");
    let quote = Quote::new(Some(&prices), &shape, Utc::now()).unwrap();
    let used = Used {
        input_tokens: 1_000_000,
        cache_write_tokens: 1_000_000,
        ..Default::default()
    };
    let cost = quote.cost(&used).unwrap().amount.unwrap();
    assert_eq!(cost.to_string(), "9.00");
}

#[test]
fn a_cost_is_not_computed_with_an_earlier_price() {
    let mut prices = pricing(text());
    prices.prices[1].old = Some(OldPrice {
        observed_at: "2026-01-01T00:00:00Z".into(),
        reason: "the cell says ask".into(),
    });
    let quote = Quote::new(Some(&prices), &shape(10, 1), Utc::now()).unwrap();
    let mut used = Used {
        input_tokens: 10,
        ..Default::default()
    };
    assert!(quote.cost(&used).is_ok());
    used.cached_input_tokens = 1;
    assert!(quote.cost(&used).unwrap_err().contains("the cell says ask"));
}

#[test]
fn a_condition_known_only_in_words_is_not_relied_on() {
    let off_peak = || when(PriceCondition::default());
    let mut prices = pricing(vec![
        price(PriceUnit::InputToken, "1", off_peak()),
        price(PriceUnit::OutputToken, "2", off_peak()),
    ]);
    let refused = bound(&prices, &shape(1_000_000, 0)).unwrap_err();
    assert!(refused.contains("no price for input"), "{refused}");
    prices.prices.extend(text());
    assert_eq!(bound(&prices, &shape(1_000_000, 0)).unwrap(), "3.00");
}

#[test]
fn images_can_be_charged_as_output_tokens() {
    let prices = pricing(text());
    let picture = |output| RequestShape {
        images: 1,
        output: [RemoteModality::Image].into(),
        ..shape(0, output)
    };
    assert_eq!(bound(&prices, &picture(1_000_000)).unwrap(), "15.00");
    assert!(bound(&prices, &picture(0)).is_err());
    let quote = Quote::new(Some(&prices), &picture(1_000), Utc::now()).unwrap();
    let mut used = Used {
        input_tokens: 1,
        images: 1,
        ..Default::default()
    };
    assert!(quote.cost(&used).is_err());
    used.output_tokens = 1_000;
    assert!(quote.cost(&used).is_ok());
}

#[test]
fn an_image_price_that_a_tier_lacks_is_not_left_out() {
    let prices = pricing(vec![
        price(PriceUnit::OutputImage, "0.04", None),
        price(PriceUnit::OutputToken, "2", None),
        price(PriceUnit::OutputToken, "4", tiered("Fast mode")),
        price(PriceUnit::CacheWriteToken, "2", None),
    ]);
    let picture = |tier: Option<&str>| RequestShape {
        images: 1,
        tier: tier.map(str::to_owned),
        ..shape(0, 1_000)
    };
    assert_eq!(bound(&prices, &picture(None)).unwrap(), "0.042");
    let fast = picture(Some("fast"));
    assert!(bound(&prices, &fast).unwrap_err().contains("image"));
    let quote = Quote::new(Some(&prices), &fast, Utc::now()).unwrap();
    let used = Used {
        images: 1,
        output_tokens: 1_000,
        ..Default::default()
    };
    assert!(quote.cost(&used).is_err());
    // A price for writing counts also where input has none.
    let written = RequestShape {
        cache_writes: CacheWrites::Short,
        input_tokens: Ok(1_000_000),
        ..picture(None)
    };
    assert_eq!(bound(&prices, &written).unwrap(), "2.042");
}

#[test]
fn a_part_of_the_page_that_is_missing_counts_for_models_that_can_be_in_it() {
    let lacks = |by_modality: bool| {
        let missing = |reason: &str, by_modality| Missing {
            reason: reason.into(),
            by_modality,
        };
        let fast = Some("Fast mode".to_owned());
        BTreeMap::from([
            (
                (PriceUnit::InputToken, None),
                missing("no table", by_modality),
            ),
            (
                (PriceUnit::CacheWriteToken, None),
                missing("no table", false),
            ),
            (
                (PriceUnit::InputToken, fast),
                missing("no fast table", false),
            ),
        ])
    };
    let with = |by_modality: bool, prices: Vec<Price>| ModelPricing {
        unread_prices: Unread::default().prices(&lacks(by_modality), &prices),
        ..pricing(prices)
    };
    let request = |tier: Option<&str>, media: &[RemoteModality]| RequestShape {
        cache_writes: CacheWrites::Short,
        tier: tier.map(str::to_owned),
        media: media.iter().copied().collect(),
        ..shape(1_000, 0)
    };
    // The row of this one was read, so it is in no other table of the tier.
    let row = vec![
        price(PriceUnit::InputToken, "3", None),
        price(PriceUnit::OutputToken, "15", None),
    ];
    let own = with(false, row.clone());
    assert!(bound(&own, &request(None, &[])).is_ok());
    assert!(bound(&own, &request(None, &[RemoteModality::Image])).is_ok());
    let fast = bound(&own, &request(Some("fast"), &[])).unwrap_err();
    assert!(fast.contains("no fast table"), "{fast}");
    // Its prices for audio can be in a table of their own.
    let own = with(true, row);
    assert!(bound(&own, &request(None, &[])).is_ok());
    let audio = bound(&own, &request(None, &[RemoteModality::Audio])).unwrap_err();
    assert!(audio.contains("no table"), "{audio}");
}

#[test]
fn text_and_images_in_one_answer_cost_what_each_costs() {
    let images = when(PriceCondition {
        modalities: vec![RemoteModality::Image],
        ..Default::default()
    });
    let prices = pricing(vec![
        price(PriceUnit::InputToken, "1", None),
        price(PriceUnit::OutputToken, "10", None),
        price(PriceUnit::OutputToken, "100", images),
    ]);
    let both = RequestShape {
        output: [RemoteModality::Text, RemoteModality::Image].into(),
        ..shape(1_000, 2_000)
    };
    assert_eq!(bound(&prices, &both).unwrap(), "0.201");
    let quote = Quote::new(Some(&prices), &both, Utc::now()).unwrap();
    let cost = |image_tokens| {
        let used = Used {
            input_tokens: 1_000,
            output_tokens: 2_000,
            reasoning_tokens: 500,
            image_tokens,
            ..Default::default()
        };
        quote
            .cost(&used)
            .map(|cost| cost.amount.unwrap().to_string())
    };
    assert_eq!(cost(Some(0)).unwrap(), "0.021");
    assert_eq!(cost(Some(1_000)).unwrap(), "0.111");
    // Which tokens were which is not known.
    assert!(cost(None).is_err());
}

#[test]
fn figures_that_leave_out_a_charge_are_no_cost() {
    let plain = pricing(text());
    let used = Used {
        input_tokens: 1_000,
        output_tokens: 100,
        ..Used::default()
    };
    let cost = |shape: &RequestShape| {
        let quote = Quote::new(Some(&plain), shape, Utc::now()).unwrap();
        quote.cost(&used).unwrap()
    };
    assert!(cost(&shape(1_000, 100)).amount.is_some());
    let searches = RequestShape {
        unmetered: Some("it searches the web".into()),
        ..shape(1_000, 100)
    };
    let unknown = cost(&searches);
    assert_eq!(
        (unknown.amount, unknown.source),
        (None, CostSource::Unknown)
    );
}

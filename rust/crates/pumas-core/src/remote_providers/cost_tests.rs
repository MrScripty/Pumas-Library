use super::super::pricing::{PriceCondition, UtcWindow};
use super::*;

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
        cache_writes: CacheWrites::None,
        tier: None,
        uncounted: None,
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
        price(PriceUnit::OutputToken, "150", fast),
        price(PriceUnit::Request, "0.01", None),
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
    assert!(bound(&prices, &tier("fast")).is_ok());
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
        tier: Some("priority".into()),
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

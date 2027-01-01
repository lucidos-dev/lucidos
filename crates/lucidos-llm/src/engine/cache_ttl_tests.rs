use super::*;
use crate::engine::types::ApiUsage;

fn write(written: u32) -> ApiUsage {
    ApiUsage {
        input_tokens: written + 10,
        cache_creation_tokens: written,
        ..Default::default()
    }
}

#[test]
fn an_anthropic_split_reports_the_shortest_lifetime_written() {
    let cases = [
        ("all to the 5-minute cache", 0, CacheLifetime::FiveMinutes),
        ("all to the 1-hour cache", 5_000, CacheLifetime::OneHour),
        ("some to each", 4_000, CacheLifetime::FiveMinutes),
    ];
    for (label, written_1h, expected) in cases {
        let usage = ApiUsage {
            cache_creation_1h_tokens: Some(written_1h),
            ..write(5_000)
        };
        assert_eq!(
            CacheTtl::of_write(&usage),
            CacheTtl::Reported(expected),
            "{label}"
        );
    }
}

#[test]
fn an_openai_split_reports_the_shortest_lifetime_written() {
    let cases = [
        ("all 30 minutes", 5_000, 0, CacheLifetime::ThirtyMinutes),
        ("all 12 hours", 0, 5_000, CacheLifetime::TwelveHours),
        ("some to each", 1_000, 4_000, CacheLifetime::ThirtyMinutes),
    ];
    for (label, written_30m, written_12h, expected) in cases {
        let usage = ApiUsage {
            cache_creation_30m_tokens: Some(written_30m),
            cache_creation_12h_tokens: Some(written_12h),
            ..write(5_000)
        };
        assert_eq!(
            CacheTtl::of_write(&usage),
            CacheTtl::Reported(expected),
            "{label}"
        );
    }
}

#[test]
fn an_openai_split_that_leaves_a_rest_is_unknown() {
    let usage = ApiUsage {
        cache_creation_30m_tokens: Some(3_000),
        cache_creation_12h_tokens: Some(0),
        ..write(5_000)
    };
    assert_eq!(CacheTtl::of_write(&usage), CacheTtl::Unknown);
}

#[test]
fn a_split_claiming_more_than_the_write_is_unknown() {
    let usage = ApiUsage {
        cache_creation_30m_tokens: Some(5_000),
        cache_creation_12h_tokens: Some(4_000),
        ..write(5_000)
    };
    assert_eq!(CacheTtl::of_write(&usage), CacheTtl::Unknown);
}

#[test]
fn a_requested_ttl_stands_in_only_for_a_missing_split() {
    let requested = ApiUsage {
        cache_creation_requested_ttl: Some(CacheLifetime::FiveMinutes),
        ..write(5_000)
    };
    assert_eq!(
        CacheTtl::of_write(&requested),
        CacheTtl::Requested(CacheLifetime::FiveMinutes)
    );
    let reported = ApiUsage {
        cache_creation_1h_tokens: Some(5_000),
        ..requested
    };
    assert_eq!(
        CacheTtl::of_write(&reported),
        CacheTtl::Reported(CacheLifetime::OneHour)
    );
}

#[test]
fn a_write_with_no_evidence_is_unknown() {
    assert_eq!(CacheTtl::of_write(&write(5_000)), CacheTtl::Unknown);
    let no_write = ApiUsage {
        cache_creation_1h_tokens: Some(0),
        ..write(0)
    };
    assert_eq!(CacheTtl::of_write(&no_write), CacheTtl::Unknown);
}

#[test]
fn a_stored_row_with_only_the_1h_split_still_reads_its_ttl() {
    let stored = serde_json::json!({
        "input_tokens": 5_010,
        "output_tokens": 5,
        "cache_read_tokens": 0,
        "cache_creation_tokens": 5_000,
        "cache_creation_1h_tokens": 5_000
    });
    let usage: ApiUsage = serde_json::from_value(stored).unwrap();
    assert_eq!(
        CacheTtl::of_write(&usage),
        CacheTtl::Reported(CacheLifetime::OneHour)
    );
}

#[test]
fn a_stored_block_missing_other_counts_still_reads_its_ttl() {
    let stored = serde_json::json!({
        "input_tokens": 1000,
        "cache_creation_tokens": 1000,
        "cache_creation_30m_tokens": 1000,
        "cache_creation_12h_tokens": 0
    });
    let split: WriteSplit = serde_json::from_value(stored).unwrap();
    assert_eq!(
        CacheTtl::of_write(split),
        CacheTtl::Reported(CacheLifetime::ThirtyMinutes)
    );
    let empty: WriteSplit = serde_json::from_value(serde_json::json!({})).unwrap();
    assert_eq!(CacheTtl::of_write(empty), CacheTtl::Unknown);
}

#[test]
fn a_write_costs_its_lifetimes_rate_and_an_unknown_one_the_plain_rate() {
    let cache = crate::llm::model_prices::CacheShares {
        read: 0.1,
        write_5m: 1.25,
        write_1h: 2.0,
        write_12h: 3.0,
    };
    for (ttl, share) in [
        (CacheTtl::Reported(CacheLifetime::OneHour), cache.write_1h),
        (CacheTtl::Requested(CacheLifetime::OneHour), cache.write_1h),
        (
            CacheTtl::Reported(CacheLifetime::TwelveHours),
            cache.write_12h,
        ),
        (
            CacheTtl::Reported(CacheLifetime::FiveMinutes),
            cache.write_5m,
        ),
        (CacheTtl::Unknown, cache.write_5m),
    ] {
        assert_eq!(ttl.write_share(cache), share, "{ttl:?}");
    }
}

#[test]
fn a_lifetime_serializes_as_its_short_name() {
    for (lifetime, wire) in [
        (CacheLifetime::FiveMinutes, "5m"),
        (CacheLifetime::ThirtyMinutes, "30m"),
        (CacheLifetime::OneHour, "1h"),
        (CacheLifetime::TwelveHours, "12h"),
    ] {
        assert_eq!(serde_json::to_value(lifetime).unwrap(), wire);
    }
}

#[test]
fn each_cap_sits_inside_its_lifetime() {
    let minutes = |words: &str| -> u32 {
        let (n, unit) = words.split_once(' ').expect("a number and a unit");
        let n: u32 = n.parse().expect("a number");
        if unit.starts_with("hour") {
            n * 60
        } else {
            n
        }
    };
    for lifetime in CacheLifetime::ALL {
        assert!(
            minutes(lifetime.blocking_cap_words()) < minutes(lifetime.lifetime_words()),
            "{lifetime:?}"
        );
        assert_eq!(
            f64::from(minutes(lifetime.lifetime_words()) * 60),
            lifetime.lifetime_secs(),
            "{lifetime:?}"
        );
    }
}

#[test]
fn the_usage_carries_the_write_split_and_requested_ttl() {
    use crate::engine::model_call::usage_from_response;
    use crate::llm::provider::LlmResponse;
    let base = ApiUsage {
        input_tokens: 16_500,
        output_tokens: 9,
        cache_creation_tokens: 16_000,
        ..ApiUsage::default()
    };
    let usage_of = |usage: ApiUsage| {
        usage_from_response(&LlmResponse {
            usage: Some(usage),
            ..LlmResponse::default()
        })
        .expect("usage")
    };
    let thirty = usage_of(ApiUsage {
        cache_creation_30m_tokens: Some(1_000),
        cache_creation_12h_tokens: Some(15_000),
        ..base
    });
    assert_eq!(thirty.cache_creation_30m_tokens, Some(1_000));
    assert_eq!(thirty.cache_creation_12h_tokens, Some(15_000));
    assert_eq!(
        CacheTtl::of_write(&thirty),
        CacheTtl::Reported(CacheLifetime::ThirtyMinutes)
    );
    let twelve = usage_of(ApiUsage {
        cache_creation_12h_tokens: Some(16_000),
        ..base
    });
    assert_eq!(
        CacheTtl::of_write(&twelve),
        CacheTtl::Reported(CacheLifetime::TwelveHours)
    );
    let requested = usage_of(ApiUsage {
        cache_creation_requested_ttl: Some(CacheLifetime::FiveMinutes),
        ..base
    });
    assert_eq!(
        CacheTtl::of_write(&requested),
        CacheTtl::Requested(CacheLifetime::FiveMinutes)
    );
    assert_eq!(CacheTtl::of_write(&usage_of(base)), CacheTtl::Unknown);
}

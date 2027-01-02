use serde::Deserialize;

use crate::llm::api_usage::ApiUsage;
pub use crate::llm::cache_lifetime::CacheLifetime;
use crate::llm::model_prices::CacheShares;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheTtl {
    Reported(CacheLifetime),
    Requested(CacheLifetime),
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct WriteSplit {
    cache_creation_tokens: u32,
    cache_creation_1h_tokens: Option<u32>,
    cache_creation_30m_tokens: Option<u32>,
    cache_creation_12h_tokens: Option<u32>,
    cache_creation_requested_ttl: Option<CacheLifetime>,
}

impl From<&ApiUsage> for WriteSplit {
    fn from(usage: &ApiUsage) -> Self {
        Self {
            cache_creation_tokens: usage.cache_creation_tokens,
            cache_creation_1h_tokens: usage.cache_creation_1h_tokens,
            cache_creation_30m_tokens: usage.cache_creation_30m_tokens,
            cache_creation_12h_tokens: usage.cache_creation_12h_tokens,
            cache_creation_requested_ttl: usage.cache_creation_requested_ttl,
        }
    }
}

impl CacheTtl {
    pub fn of_write(usage: impl Into<WriteSplit>) -> Self {
        let usage: WriteSplit = usage.into();
        let written = usage.cache_creation_tokens;
        if written == 0 {
            return Self::Unknown;
        }
        let parts = [
            (
                CacheLifetime::ThirtyMinutes,
                usage.cache_creation_30m_tokens,
            ),
            (CacheLifetime::OneHour, usage.cache_creation_1h_tokens),
            (CacheLifetime::TwelveHours, usage.cache_creation_12h_tokens),
        ];
        if parts.iter().all(|(_, part)| part.is_none()) {
            return match usage.cache_creation_requested_ttl {
                Some(lifetime) => Self::Requested(lifetime),
                None => Self::Unknown,
            };
        }
        let named: u64 = parts
            .iter()
            .filter_map(|(_, part)| *part)
            .map(u64::from)
            .sum();
        let Some(rest) = u64::from(written).checked_sub(named) else {
            return Self::Unknown;
        };
        let shortest_named = parts
            .iter()
            .filter(|(_, part)| part.is_some_and(|n| n > 0))
            .map(|(lifetime, _)| *lifetime)
            .min();
        match (rest, usage.cache_creation_1h_tokens) {
            (0, _) => shortest_named.map_or(Self::Unknown, Self::Reported),
            (_, Some(_)) => Self::Reported(CacheLifetime::FiveMinutes),
            (_, None) => Self::Unknown,
        }
    }

    /// INVARIANT: A write with no known lifetime bills at the plain write rate,
    /// as `ApiUsage::usd_on` prices one.
    pub fn write_share(self, cache: CacheShares) -> f64 {
        self.lifetime()
            .map_or(cache.write_5m, |lifetime| lifetime.write_share(cache))
    }

    pub fn lifetime(self) -> Option<CacheLifetime> {
        match self {
            Self::Reported(lifetime) | Self::Requested(lifetime) => Some(lifetime),
            Self::Unknown => None,
        }
    }
}

pub use lucidos_events::core::technical_literacy::*;

use sqlx::PgPool;

use crate::core::prefs;

/// INVARIANT: The level this workspace stored, or `None`.
///
/// A missing row, an unknown value and a failed read all resolve to `None`. A
/// turn that fails on a bad row is worse than one that runs without the level.
///
/// Reads the raw row rather than the handle's value, because the retired
/// [`MERGED_EVERYDAY_ID`] is no catalog value and still has to parse.
pub async fn read(pool: &PgPool) -> Option<TechnicalLiteracy> {
    let raw = prefs::TECHNICAL_LITERACY.stored(pool).await?;
    if raw.trim().is_empty() || raw.trim() == NOT_SET_ID {
        return None;
    }
    let level = TechnicalLiteracy::parse(&raw);
    if level.is_none() {
        crate::log_legacy!(
            "[TechnicalLiteracy] '{}' holds unknown level '{}'. Leaving it unset",
            prefs::TECHNICAL_LITERACY.key(),
            raw
        );
    }
    level
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_resolves_levels_and_degrades_every_bad_row_to_unset() {
        let (pool, db_name) = crate::test_support::setup_test_db().await;
        let seed = |value: &'static str| {
            let pool = pool.clone();
            async move {
                let key = prefs::TECHNICAL_LITERACY.key();
                crate::test_support::seed_preference(&pool, key, value)
                    .await
                    .unwrap()
            }
        };

        assert_eq!(read(&pool).await, None);

        seed("technical").await;
        assert_eq!(read(&pool).await, Some(TechnicalLiteracy::Technical));

        seed(MERGED_EVERYDAY_ID).await;
        assert_eq!(read(&pool).await, Some(TechnicalLiteracy::NonTechnical));

        seed("   ").await;
        assert_eq!(read(&pool).await, None);

        seed(NOT_SET_ID).await;
        assert_eq!(read(&pool).await, None);

        seed("wizard").await;
        assert_eq!(read(&pool).await, None);

        pool.close().await;
        crate::test_support::teardown_test_db(&db_name).await;
    }

    mod guard_tests {
        use super::*;

        #[test]
        fn the_setup_interview_offers_exactly_the_levels_the_engine_reads() {
            let repo = crate::paths::repo_root().expect("repo root resolves under cargo test");
            let knowhow = std::fs::read_to_string(repo.join("system-knowhow/setup-interview.md"))
                .expect("the setup interview knowhow ships");
            assert!(knowhow.contains(prefs::TECHNICAL_LITERACY.key()));
            for level in TechnicalLiteracy::ALL {
                let row = format!(
                    "| {} | {} | `{}` |",
                    level.card_label(),
                    level.card_line(),
                    level.id()
                );
                assert!(
                    knowhow.contains(&row),
                    "the literacy card lacks the row {row}"
                );
            }
            assert!(!knowhow.contains(&format!("`{MERGED_EVERYDAY_ID}`")));
        }
    }
}

pub use lucidos_events::engine::thread_lifecycle::*;

#[cfg(test)]
mod migration_guard_tests {
    use super::*;
    use crate::engine::thread_events::UnproposedReason;

    fn check_values(migration: &str, column: &str) -> Vec<String> {
        let from = migration
            .find(&format!("{column} IN ("))
            .unwrap_or_else(|| panic!("no CHECK list for {column}"));
        let list = &migration[from..];
        let list = &list[list.find('(').unwrap() + 1..list.find(')').unwrap()];
        list.split(',')
            .map(|v| v.trim().trim_matches('\'').to_string())
            .collect()
    }

    const CHANGE_STATE_MIGRATION: &str = include_str!(
        "../../../lucidos-store/migrations/20261009125328_coding_agent_change_state.sql"
    );

    const UNPROPOSED_REASON_MIGRATION: &str = include_str!(
        "../../../lucidos-store/migrations/20261125082512_allow_hook_refused_reason.sql"
    );

    #[test]
    fn the_migration_check_lists_equal_the_rust_enums() {
        let kinds: Vec<String> = ChangeStateKind::ALL
            .iter()
            .map(|k| k.as_str().to_string())
            .collect();
        assert_eq!(
            check_values(CHANGE_STATE_MIGRATION, "coding_agent_change_state"),
            kinds
        );
        let reasons: Vec<String> = UnproposedReason::ALL
            .iter()
            .map(|r| r.as_str().to_string())
            .collect();
        assert_eq!(
            check_values(
                UNPROPOSED_REASON_MIGRATION,
                "coding_agent_unproposed_reason"
            ),
            reasons
        );
    }
}

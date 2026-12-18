use crate::core::prefs;
use crate::engine::thread_lifecycle::awaits_owner_answer_sql;
pub use lucidos_core::engine::boot_types::{ActiveThread, ActiveThreads, BuildDeferral};
use sqlx::PgPool;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;

pub(crate) static ACTIVE_CODING_THREADS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT thread_id AS id, COALESCE(title, 'Coding thread') AS title, status AS state, \
         COUNT(*) OVER () AS total FROM thread_summaries \
         WHERE is_coding_agent \
           AND ((status = 'running' AND NOT keep_alive_turn) \
                OR status = 'paused' \
                OR {awaits_answer} \
                OR live_event_wait_count > 0) \
         ORDER BY thread_id LIMIT 3",
        awaits_answer = awaits_owner_answer_sql(""),
    )
});

pub async fn active_coding_threads(pool: &PgPool) -> Result<ActiveThreads, sqlx::Error> {
    let threads: Vec<ActiveThread> = sqlx::query_as(&ACTIVE_CODING_THREADS_SQL)
        .fetch_all(pool)
        .await?;
    Ok(ActiveThreads {
        count: threads.first().map_or(0, |t| t.total),
        threads,
    })
}

#[doc(hidden)]
pub fn build_deferral(pref: Option<&str>, active: Option<ActiveThreads>) -> BuildDeferral {
    match (pref, active) {
        (Some("while-coding"), Some(active)) if active.count > 0 => BuildDeferral::Defer(active),
        _ => BuildDeferral::Admit,
    }
}

pub async fn automatic_build_deferral(pool: &PgPool) -> BuildDeferral {
    let result = async {
        let pref = prefs::DEFER_VERSION_BUILDS.try_read(pool).await?;
        let active = if pref == "while-coding" {
            Some(active_coding_threads(pool).await?)
        } else {
            None
        };
        Ok::<_, sqlx::Error>(build_deferral(Some(&pref), active))
    }
    .await;
    match result {
        Ok(deferral) => deferral,
        Err(error) => {
            log_unreadable_once(&error);
            BuildDeferral::Admit
        }
    }
}

pub fn log_unreadable_once(error: &sqlx::Error) {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        log_legacy!(
            "[Rebuild] build hold unreadable; admitting automatic builds: {}",
            error
        );
    }
}

#[derive(Clone, Debug, Default)]
pub enum BuildRequest {
    #[default]
    None,
    Started,
    Deferred(i64),
}

impl From<BuildDeferral> for BuildRequest {
    fn from(deferral: BuildDeferral) -> Self {
        match deferral {
            BuildDeferral::Admit => Self::Started,
            BuildDeferral::Defer(active) => Self::Deferred(active.count),
        }
    }
}

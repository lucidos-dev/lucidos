//! Below-the-leaf browser persistence tables (`headless_blocked`, `browser_logins`).

use sqlx::PgPool;

pub struct HeadlessBlocklist;

impl HeadlessBlocklist {
    pub async fn is_blocked(pool: &PgPool, domain: &str) -> Result<Option<String>, sqlx::Error> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT reason FROM headless_blocked WHERE domain = $1")
                .bind(domain)
                .fetch_optional(pool)
                .await?;
        Ok(row.map(|r| r.0))
    }

    pub async fn block(pool: &PgPool, domain: &str, reason: &str) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO headless_blocked (domain, reason) VALUES ($1, $2)
             ON CONFLICT (domain) DO UPDATE SET reason = $2, created_at = NOW()",
        )
        .bind(domain)
        .bind(reason)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn clear(pool: &PgPool) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM headless_blocked")
            .execute(pool)
            .await?;
        Ok(())
    }
}

/// INVARIANT: Tracks sites the user has logged into via the persistent browser profile.
///
/// Deliberately NOT surfaced to the LLM: the table is populated from whatever
/// the user's persistent browser profile happens to hold a session for, which
/// is unfiltered browsing data. The prompt section that listed it was removed
/// (see the note in `engine::chat::process::system_prompt`, and
/// `.claude/rules/no-private-data.md`). It exists so `browser_forget_login`
/// can act on a domain the user names explicitly.
pub struct BrowserLogins;

impl BrowserLogins {
    pub async fn record(pool: &PgPool, domain: &str, label: &str) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO browser_logins (domain, label) VALUES ($1, $2)
             ON CONFLICT (domain) DO UPDATE SET label = $2, logged_in_at = NOW()",
        )
        .bind(domain)
        .bind(label)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn remove(pool: &PgPool, domain: &str) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM browser_logins WHERE domain = $1")
            .bind(domain)
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn clear(pool: &PgPool) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM browser_logins")
            .execute(pool)
            .await?;
        Ok(())
    }
}

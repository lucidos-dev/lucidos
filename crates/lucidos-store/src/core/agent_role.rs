use sqlx::PgPool;

use crate::core::secret_store::{MOVED_SECRET_COLUMNS, SECRET_COLUMNS};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const READ_ONLY_TABLES: &[&str] = &[
    "_sqlx_migrations",
    "backup_recipient",
    "diagnostic_bundles",
    "diagnostic_drop_cursor",
    "email_accounts",
    "event_history_generation",
    "guided_origin_credentials",
    "raw_credential_grants",
    "snapshot_restore_boundary",
];

fn ident(name: &str) -> Result<String, BoxError> {
    if name.is_empty() || name.len() > lucidos_pg_url::PG_MAX_IDENTIFIER_BYTES {
        return Err(format!("{name:?} cannot name a database object").into());
    }
    Ok(format!("\"{}\"", name.replace('"', "\"\"")))
}

fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

pub async fn provision(
    pool: &PgPool,
    database_url: &str,
    origin: Option<&str>,
) -> Result<String, BoxError> {
    provision_with_pref_specs(pool, database_url, origin, &[]).await
}

pub async fn provision_with_pref_specs(
    pool: &PgPool,
    database_url: &str,
    origin: Option<&str>,
    extra_pref_specs: &[&'static crate::core::preference_catalog::PrefSpec],
) -> Result<String, BoxError> {
    let mut url = lucidos_pg_url::PgUrl::parse(database_url)?;
    let role = lucidos_pg_url::agent_role(&url.database);
    let password = lucidos_local_token::mint_hex(32)?;
    let machine_made = crate::core::workspace_origin::is_machine_made(origin);
    let sequence_rights = if machine_made {
        "USAGE, SELECT"
    } else {
        "SELECT"
    };
    let (role_ident, group, database) = (
        ident(&role)?,
        ident(lucidos_pg_url::AGENT_ROLE_GROUP)?,
        ident(&url.database)?,
    );

    // INVARIANT: Two engines booting at once may both create the group or a role; the
    // loser's duplicate is the state it wanted.
    for statement in [
        format!(
            "DO $$ BEGIN CREATE ROLE {group} NOLOGIN; \
             EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$"
        ),
        format!(
            "DO $$ BEGIN CREATE ROLE {role_ident} LOGIN; \
             EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$"
        ),
        format!(
            "ALTER ROLE {role_ident} WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE PASSWORD '{}'",
            scram_verifier(&password)
        ),
        format!("GRANT {group} TO {role_ident}"),
        format!("REVOKE ALL ON DATABASE {database} FROM PUBLIC"),
        format!("GRANT CONNECT, TEMPORARY ON DATABASE {database} TO {role_ident}"),
        // INVARIANT: A role that creates a relation owns it and can grant on it.
        "REVOKE CREATE ON SCHEMA public FROM PUBLIC".to_string(),
        format!("REVOKE CREATE ON SCHEMA public FROM {role_ident}"),
        format!("GRANT USAGE ON SCHEMA public TO {role_ident}"),
        format!("REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM {role_ident}"),
        // INVARIANT: `nextval` is a write, so only a role that inserts gets USAGE.
        format!("GRANT {sequence_rights} ON ALL SEQUENCES IN SCHEMA public TO {role_ident}"),
    ] {
        sqlx::query(&statement).execute(pool).await?;
    }
    let creates: bool =
        sqlx::query_scalar("SELECT has_schema_privilege($1::name, 'public', 'CREATE')")
            .bind(&role)
            .fetch_one(pool)
            .await?;
    if creates {
        return Err(format!(
            "the agent role {role_ident} can still create in schema public, and a role that \
             creates a table owns it and can write it. As the schema's owner or a superuser, \
             run: REVOKE CREATE ON SCHEMA public FROM PUBLIC; \
             REVOKE CREATE ON SCHEMA public FROM {role_ident}, {group}; \
             GRANT CREATE ON SCHEMA public TO CURRENT_USER; with the engine's own role in \
             place of CURRENT_USER"
        )
        .into());
    }
    grant_tables(pool, &role, machine_made).await?;
    guard_human_only_preferences(pool, &role, extra_pref_specs).await?;
    if !machine_made {
        let held = write_privileges(pool, &role).await?;
        if !held.is_empty() {
            return Err(format!(
                "the agent role still holds a write privilege on: {}",
                held.join(", ")
            )
            .into());
        }
    }

    url.user = Some(role);
    url.password = Some(password);
    Ok(url.read_only_url())
}

const SCRAM_ITERATIONS: u32 = 4096;

/// INVARIANT: The SCRAM-SHA-256 verifier Postgres stores for `password` (RFC 5802). A
/// failed `ALTER ROLE` lands in the server log whole, so the statement carries
/// this verifier, which signs nobody in, never the password itself.
fn scram_verifier(password: &str) -> String {
    use base64::Engine as _;
    use hmac::{Hmac, Mac};
    use rand::RngCore as _;
    use sha2::{Digest, Sha256};

    let hmac = |key: &[u8], parts: &[&[u8]]| -> [u8; 32] {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key length");
        for part in parts {
            mac.update(part);
        }
        mac.finalize().into_bytes().into()
    };
    let mut salt = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt);

    let mut block = hmac(password.as_bytes(), &[&salt, &1u32.to_be_bytes()]);
    let mut salted = block;
    for _ in 1..SCRAM_ITERATIONS {
        block = hmac(password.as_bytes(), &[&block]);
        salted.iter_mut().zip(block).for_each(|(s, b)| *s ^= b);
    }

    let stored_key = Sha256::digest(hmac(&salted, &[b"Client Key"]));
    let server_key = hmac(&salted, &[b"Server Key"]);
    let b64 = base64::engine::general_purpose::STANDARD;
    format!(
        "SCRAM-SHA-256${SCRAM_ITERATIONS}:{}${}:{}",
        b64.encode(salt),
        b64.encode(stored_key),
        b64.encode(server_key)
    )
}

/// INVARIANT: The relations in `public` that `role` can still write, and the sequences it
/// can advance. A grant to PUBLIC or to a group counts, which a revoke naming
/// the role cannot remove. A relation the role owns is left out: it holds no
/// Lucidos state, and its owner can always grant on it again. A materialized
/// view takes no DML.
async fn write_privileges(pool: &PgPool, role: &str) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' \
           AND c.relowner IS DISTINCT FROM (SELECT oid FROM pg_roles WHERE rolname = $1) \
           AND ( \
           (c.relkind IN ('r', 'p', 'v', 'f') AND ( \
              has_table_privilege($1::name, c.oid, 'INSERT, UPDATE, DELETE, TRUNCATE') \
              OR has_any_column_privilege($1::name, c.oid, 'INSERT, UPDATE'))) \
           OR (c.relkind = 'S' AND has_sequence_privilege($1::name, c.oid, 'USAGE, UPDATE'))) \
         ORDER BY 1",
    )
    .bind(role)
    .fetch_all(pool)
    .await
}

/// INVARIANT: Read every table, leaving secrets and bounded-query-only payloads out. Only
/// a machine-made workspace writes, and never a read-only table. Tables holding
/// hidden columns get only column-level reads.
async fn grant_tables(pool: &PgPool, role: &str, machine_made: bool) -> Result<(), BoxError> {
    let role_ident = ident(role)?;
    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name::text, table_type::text FROM information_schema.tables \
         WHERE table_schema = 'public'",
    )
    .fetch_all(pool)
    .await?;
    let mut tx = pool.begin().await?;
    for (table, kind) in tables {
        let table_ident = ident(&table)?;
        sqlx::query(&format!("REVOKE ALL ON {table_ident} FROM {role_ident}"))
            .execute(&mut *tx)
            .await?;
        // INVARIANT: A moved column still holds sealed values until the boot step drops
        // it, so it stays hidden for as long as it exists.
        let secret: Vec<&str> = SECRET_COLUMNS
            .iter()
            .chain(MOVED_SECRET_COLUMNS)
            .filter(|spec| spec.table == table)
            .map(|spec| spec.column)
            .chain((table == "diagnostic_bundles").then_some("payload"))
            .collect();
        let columns: Vec<String> = if secret.is_empty() {
            Vec::new()
        } else {
            sqlx::query_scalar(
                "SELECT column_name::text FROM information_schema.columns \
                 WHERE table_schema = 'public' AND table_name = $1",
            )
            .bind(&table)
            .fetch_all(&mut *tx)
            .await?
        };
        let (hidden, readable): (Vec<String>, Vec<String>) = columns
            .into_iter()
            .partition(|column| secret.contains(&column.as_str()));
        let grant = if !hidden.is_empty() {
            sqlx::query(&format!(
                "REVOKE ALL ({}) ON {table_ident} FROM {role_ident}",
                idents(&hidden)?
            ))
            .execute(&mut *tx)
            .await?;
            format!(
                "GRANT SELECT ({}) ON {table_ident} TO {role_ident}",
                idents(&readable)?
            )
        } else if kind != "BASE TABLE"
            || !machine_made
            || READ_ONLY_TABLES.contains(&table.as_str())
        {
            format!("GRANT SELECT ON {table_ident} TO {role_ident}")
        } else {
            format!("GRANT SELECT, INSERT, UPDATE, DELETE ON {table_ident} TO {role_ident}")
        };
        sqlx::query(&grant).execute(&mut *tx).await?;
    }
    if machine_made {
        // Direct inserts lack the EventBus append lock and can backfill a closed prefix.
        let role = literal(role);
        sqlx::query(&format!(
            "CREATE OR REPLACE TRIGGER agent_event_history_generation \
             AFTER INSERT ON public.events FOR EACH STATEMENT \
             WHEN (current_user = {role}) \
             EXECUTE FUNCTION public.advance_event_history_generation()"
        ))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// INVARIANT: Refuse an agent-role write to a preference the catalog keeps from agents.
///
/// `set_preference` and the HTTP route refuse these keys already, but the
/// handed database credential reached them directly. One of them,
/// `snapshot_restore_by_agents`, lets agents restore without a card.
/// The trigger is rebuilt on every boot, so the key list follows the catalog.
/// It names the agent role exactly: a superuser counts as a member of every
/// group, so a membership test would refuse the engine itself.
async fn guard_human_only_preferences(
    pool: &PgPool,
    role: &str,
    extra_pref_specs: &[&'static crate::core::preference_catalog::PrefSpec],
) -> Result<(), BoxError> {
    let migrated: bool = sqlx::query_scalar("SELECT to_regclass('public.preferences') IS NOT NULL")
        .fetch_one(pool)
        .await?;
    if !migrated {
        return Ok(());
    }
    let merged = crate::core::prefs::merge_catalog(extra_pref_specs)?;
    let keys = crate::core::prefs::internal_specs_in(&merged)
        .map(|spec| literal(spec.key))
        .collect::<Vec<_>>()
        .join(", ");
    let role = literal(role);
    let mut tx = pool.begin().await?;
    sqlx::raw_sql(&format!(
        "CREATE OR REPLACE FUNCTION public.lucidos_refuse_agent_preference_write() \
         RETURNS trigger LANGUAGE plpgsql AS $guard$ BEGIN \
           IF current_user = {role} \
              AND (OLD.key = ANY (ARRAY[{keys}]) OR NEW.key = ANY (ARRAY[{keys}])) THEN \
             RAISE EXCEPTION 'permission denied: only the owner can change this preference' \
               USING ERRCODE = 'insufficient_privilege'; \
           END IF; \
           IF TG_OP = 'DELETE' THEN RETURN OLD; END IF; \
           RETURN NEW; \
         END $guard$; \
         DROP TRIGGER IF EXISTS lucidos_refuse_agent_preference_write ON public.preferences; \
         CREATE TRIGGER lucidos_refuse_agent_preference_write \
           BEFORE INSERT OR UPDATE OR DELETE ON public.preferences \
           FOR EACH ROW EXECUTE FUNCTION public.lucidos_refuse_agent_preference_write();"
    ))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

fn idents(names: &[String]) -> Result<String, BoxError> {
    Ok(names
        .iter()
        .map(|name| ident(name))
        .collect::<Result<Vec<_>, _>>()?
        .join(", "))
}

#[cfg(test)]
#[path = "agent_role_tests.rs"]
pub(crate) mod tests;

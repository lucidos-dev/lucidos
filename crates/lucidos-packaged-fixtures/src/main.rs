//! Seal an encrypted backup fixture of one workspace in a disposable scope (ADR 0702).
//!
//! The packaged browser journeys restore this archive through the picker. It uses the
//! capture and seal of a scheduled backup, with a fresh backup key. It refuses to run
//! outside a disposable scope, so it never reads the Keychain or a live workspace.
//!
//! Usage: `seal_fixture --scope <root> --workspace-id <id> --workspace <dir> --output <file>`
//! with `LUCIDOS_SECRET_KEY_STORE=file`, `LUCIDOS_PRIVATE_DIR=<root>/private` and
//! `LUCIDOS_PG_BIN_DIR` naming the package's bundled PostgreSQL clients.

use std::path::PathBuf;

use lucidos_home::disposable::Scope;
use lucidos_secret_store::key_store::{secrets_key_name, store_of, KeyStoreKind, KEY_STORE_ENV};
use lucidos_snapshot::core::backup::{capture, crypto};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

struct Args {
    scope: PathBuf,
    workspace_id: String,
    workspace: PathBuf,
    output: PathBuf,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, BoxError> {
    let (mut scope, mut workspace_id, mut workspace, mut output) = (None, None, None, None);
    while let Some(flag) = args.next() {
        let value = args.next().ok_or_else(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--scope" => scope = Some(PathBuf::from(value)),
            "--workspace-id" => workspace_id = Some(value),
            "--workspace" => workspace = Some(PathBuf::from(value)),
            "--output" => output = Some(PathBuf::from(value)),
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    Ok(Args {
        scope: scope.ok_or("--scope is required")?,
        workspace_id: workspace_id.ok_or("--workspace-id is required")?,
        workspace: workspace.ok_or("--workspace is required")?,
        output: output.ok_or("--output is required")?,
    })
}

fn require_scope_environment(scope: &Scope) -> Result<(), BoxError> {
    if std::env::var(KEY_STORE_ENV).as_deref() != Ok("file") {
        return Err(format!("{KEY_STORE_ENV} must be file").into());
    }
    let private = std::env::var_os(lucidos_home::private::DIR_ENV)
        .map(PathBuf::from)
        .ok_or("LUCIDOS_PRIVATE_DIR must name the scope's private directory")?;
    if private.canonicalize()? != scope.private_dir() {
        return Err("LUCIDOS_PRIVATE_DIR names a directory outside the scope".into());
    }
    if std::env::var_os("LUCIDOS_PG_BIN_DIR").is_none() {
        return Err("LUCIDOS_PG_BIN_DIR must name the bundled PostgreSQL clients".into());
    }
    Ok(())
}

fn install_workspace_key(scope: &Scope, database: &str) -> Result<(), BoxError> {
    let key_dir = lucidos_secret_store::key_store::default_key_dir()?.canonicalize()?;
    if !key_dir.starts_with(scope.private_dir()) {
        return Err(format!(
            "the file key store {} is outside the scope",
            key_dir.display()
        )
        .into());
    }
    let store = store_of(KeyStoreKind::File)?;
    let name = secrets_key_name(database);
    let key = store
        .get(&name)?
        .ok_or_else(|| format!("{} holds no key", store.describe(&name)))?;
    lucidos_store::core::secret_store::install(key)
}

async fn seal(args: Args) -> Result<serde_json::Value, BoxError> {
    let scope = Scope::open(&args.scope)
        .map_err(|e| format!("{} is not a disposable scope: {e}", args.scope.display()))?;
    require_scope_environment(&scope)?;
    let workspace = args.workspace.canonicalize()?;
    scope.validate_workspace(&workspace)?;
    let database = lucidos_gateway_constants::workspace_database_name(&args.workspace_id)?;
    let database_url = lucidos_gateway_storage::postgres::running_embedded_database_url(
        &scope.app_data(),
        &database,
    )?;
    install_workspace_key(&scope, &database)?;
    let (identity, recipient) = crypto::generate_key_pair();
    capture::seal_workspace_archive(
        &workspace,
        &database_url,
        crypto::SealingKey::Recipient(recipient),
        &args.output,
    )
    .await?;
    Ok(serde_json::json!({
        "archive": args.output.canonicalize()?,
        "backup_key": crypto::backup_key_text(&identity),
    }))
}

#[tokio::main]
async fn main() {
    let result = match parse_args(std::env::args().skip(1)) {
        Ok(args) => seal(args).await,
        Err(e) => Err(e),
    };
    match result {
        // INVARIANT: The harness parses this JSON line from stdout. The key is fresh
        // and opens only this synthetic fixture.
        Ok(report) => println!("{report}"),
        Err(e) => {
            eprintln!("seal_fixture: {e}");
            std::process::exit(1);
        }
    }
}

use std::io::BufRead;
use std::path::PathBuf;

const KEY_ENV: &str = "LUCIDOS_RESTORE_KEY";

/// INVARIANT: The key arrives on standard input. A program that git starts can
/// read this process's launch environment on macOS, even after a removal.
fn read_key(in_environment: bool, input: impl BufRead) -> Result<String, String> {
    if in_environment {
        return Err(format!(
            "restore-archive: {KEY_ENV} is no longer accepted. Restart Lucidos, then restore again"
        ));
    }
    let mut line = String::new();
    std::io::Read::take(input, 4096)
        .read_line(&mut line)
        .map_err(|e| format!("restore-archive: could not read the backup key: {e}"))?;
    match line.trim() {
        "" => Err("restore-archive: no backup key arrived on standard input".to_string()),
        key => Ok(key.to_string()),
    }
}

pub async fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use std::io::Write;

    let mut file: Option<PathBuf> = None;
    let mut workspace_dir: Option<PathBuf> = None;
    let mut it = std::env::args().skip(2);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--file" => file = it.next().map(PathBuf::from),
            "--workspace-dir" => workspace_dir = it.next().map(PathBuf::from),
            other => {
                return Err(format!("restore-archive: unexpected argument '{other}'").into());
            }
        }
    }
    let file = file.ok_or("restore-archive: --file is required")?;
    let workspace_dir = workspace_dir.ok_or("restore-archive: --workspace-dir is required")?;

    let key_text = read_key(std::env::var_os(KEY_ENV).is_some(), std::io::stdin().lock())?;
    lucidos_engine::core::scrub_database_url_from_process_env();
    let key: lucidos_engine::core::backup::crypto::OpeningKey = key_text
        .parse()
        .map_err(|e| format!("restore-archive: {e}"))?;
    let database_url = lucidos_core::core::database_url();

    // Lazy, because nothing can read this database before the restore fills it.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy(&database_url)?;
    lucidos_core::core::git::install_git_sandbox(
        lucidos_core::core::agent_sandbox::GitSandbox::new(
            pool,
            workspace_dir.clone(),
            database_url.clone(),
            lucidos_core::core::database_is_gateway_managed(),
        ),
    );

    let warnings = lucidos_engine::core::backup::restore_archive_into(
        &workspace_dir,
        &database_url,
        key,
        &file,
        |phase, cur, _total| {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "LUCIDOS_RESTORE_PHASE={phase}:{cur}");
            let _ = out.flush();
        },
    )
    .await?;
    let mut out = std::io::stdout().lock();
    for warning in warnings {
        writeln!(
            out,
            "LUCIDOS_RESTORE_WARNING={}",
            warning.replace('\n', " ")
        )?;
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::read_key;

    #[test]
    fn the_key_is_the_first_line_of_standard_input() {
        assert_eq!(read_key(false, &b"a-key\nmore\n"[..]).unwrap(), "a-key");
        let none = read_key(false, &b""[..]).unwrap_err();
        assert!(none.contains("no backup key"), "{none}");
    }

    #[test]
    fn a_key_in_the_environment_is_refused() {
        let refused = read_key(true, &b"a-key\n"[..]).unwrap_err();
        assert!(refused.contains("Restart Lucidos"), "{refused}");
    }
}

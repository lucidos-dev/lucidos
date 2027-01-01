use lucidos_diagnostic_log::query::{self, Query, QueryResult, Source, SourceStatus};
use lucidos_diagnostic_log::{self as shared, Destination, Line};
use std::path::{Path, PathBuf};

pub fn dir_for(app_data: &Path) -> PathBuf {
    app_data.join("diagnostic-log")
}

pub fn owns_client_data(app_data: &Path, desktop_data: Option<&Path>) -> bool {
    desktop_data == Some(app_data)
}

pub fn query_client(query: &Query, gateway_data: &Path, has_desktop_client: bool) -> QueryResult {
    if has_desktop_client {
        query::run_source(
            &gateway_data.join(shared::CLIENT_LIFECYCLE_DIR),
            query,
            Source::Client,
        )
    } else {
        QueryResult::unavailable(
            Source::Client,
            if cfg!(target_os = "macos") {
                SourceStatus::NotPresent
            } else {
                SourceStatus::Unsupported
            },
        )
    }
}

pub fn start(app_data: &Path) -> std::io::Result<()> {
    if shared::started() {
        return Ok(());
    }
    shared::sanitize::register_secret_values(std::env::vars_os().filter_map(|(name, value)| {
        let name = name.into_string().ok()?;
        let value = value.into_string().ok()?;
        secret_env_name(&name).then_some(value)
    }));
    shared::start(&dir_for(app_data))?;
    shared::install_panic_hook();
    shared::stderr::install()?;
    Ok(())
}

fn secret_env_name(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    if matches!(
        name.as_str(),
        "GOOGLE_APPLICATION_CREDENTIALS"
            | "LUCIDOS_TLS_KEY"
            | "LUCIDOS_PREVIEW_TLS_KEY"
            | "LUCIDOS_PREVIEW_USER_TLS_KEY"
    ) {
        return false;
    }
    name == "PGPASSWORD"
        || name == "DATABASE_URL"
        || name == "LUCIDOS_DATABASE_URL"
        || name.starts_with("CRED_")
        || name.starts_with("OAUTH_")
        || [
            "_TOKEN",
            "_SECRET",
            "_PASSWORD",
            "_PASSWD",
            "_KEY",
            "_PAT",
            "_CREDENTIALS",
        ]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

pub fn secret(value: String) -> String {
    shared::sanitize::register_secret_values([value.clone()]);
    value
}

pub fn typed(line: Line) {
    output::host(&line.render(Destination::Owner));
    shared::record("Gateway", line);
}

pub fn client(line: Line) {
    output::host(&line.render(Destination::Owner));
    shared::record("Client", line);
}

pub fn legacy(message: String) {
    output::host(&message);
    shared::record_legacy("Gateway", message);
}

pub fn boot_failure(message: &str) {
    shared::record(
        "Gateway",
        shared::line!("boot failed: {}", shared::private(message)),
    );
    shared::flush(std::time::Duration::from_secs(1));
    shared::stderr::host_error(message);
}

pub fn probe(value: std::fmt::Arguments<'_>) {
    output::probe(value);
}

#[cfg(any(test, feature = "test-support"))]
pub fn test_notice(value: std::fmt::Arguments<'_>) {
    shared::stderr::host_error(&value.to_string());
}

#[allow(clippy::print_stdout)]
mod output {
    pub fn host(message: &str) {
        println!(
            "{} [pid:{}] {message}",
            chrono::Local::now().format(lucidos_gateway_constants::LOG_STAMP_FORMAT),
            std::process::id()
        );
    }

    pub fn probe(value: std::fmt::Arguments<'_>) {
        println!("{value}");
    }
}

#[cfg(test)]
mod tests {
    use super::test_fixtures::{write, write_client};
    use super::*;

    #[test]
    fn environment_credentials_are_distinct_from_paths() {
        for name in [
            "PGPASSWORD",
            "DATABASE_URL",
            "GH_TOKEN",
            "GATEWAY_TEST_SECRET",
            "CRED_EXAMPLE",
            "OAUTH_EXAMPLE",
            "LUCIDOS_DATABASE_URL",
        ] {
            assert!(secret_env_name(name), "{name}");
        }
        for name in [
            "HOME",
            "PATH",
            "LUCIDOS_TLS_KEY",
            "LUCIDOS_PREVIEW_TLS_KEY",
            "LUCIDOS_PREVIEW_USER_TLS_KEY",
            "GOOGLE_APPLICATION_CREDENTIALS",
        ] {
            assert!(!secret_env_name(name), "{name}");
        }
    }

    #[test]
    fn log_is_scoped_to_the_resolved_gateway_data_dir() {
        assert_eq!(
            dir_for(Path::new("/srv/gateway")),
            Path::new("/srv/gateway/diagnostic-log")
        );
    }

    #[test]
    fn diagnostic_log_reads_lifecycle_only_in_its_own_desktop_data_dir() {
        let desktop = tempfile::tempdir().unwrap();
        let headless = tempfile::tempdir().unwrap();
        for name in [shared::CLIENT_LOG_DIR, shared::CLIENT_RELAUNCH_LOG_DIR] {
            write(&desktop.path().join(name), "raw process evidence");
        }
        let query = query::parse(Some("source=client"), chrono::Utc::now()).unwrap();
        let owns_desktop = |dir| owns_client_data(dir, Some(desktop.path()));
        assert!(owns_desktop(desktop.path()));
        assert!(!owns_client_data(desktop.path(), None));
        assert_eq!(
            query_client(&query, desktop.path(), owns_desktop(desktop.path())).sources
                [&Source::Client],
            SourceStatus::NotPresent
        );
        write_client(desktop.path());
        write_client(headless.path());
        let query = query::parse(Some("source=client"), chrono::Utc::now()).unwrap();
        let answer = query_client(&query, desktop.path(), owns_desktop(desktop.path()));
        assert_eq!(answer.returned, 1);
        assert_eq!(answer.sources[&Source::Client], SourceStatus::Ok);
        assert_eq!(answer.lines[0].source, Some(Source::Client));
        assert_eq!(answer.lines[0].msg, "relaunch marker");
        assert!(
            query_client(&query, headless.path(), owns_desktop(headless.path()))
                .lines
                .is_empty()
        );
    }

    #[test]
    fn diagnostic_log_refuses_a_symlinked_client_directory() {
        let root = tempfile::tempdir().unwrap();
        let outside = root.path().join("outside");
        write(&outside, "outside evidence");
        let client = root.path().join(shared::CLIENT_LIFECYCLE_DIR);
        std::os::unix::fs::symlink(&outside, client).unwrap();
        let query = query::parse(Some("source=client"), chrono::Utc::now()).unwrap();
        let answer = query_client(&query, root.path(), true);
        assert!(answer.lines.is_empty());
        assert_eq!(answer.sources[&Source::Client], SourceStatus::Unreadable);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_fixtures {
    use super::*;

    pub fn write(dir: &Path, msg: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let record = serde_json::json!({
            "ts": (chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339(),
            "pid": 123, "label": "Test", "msg": msg,
        });
        std::fs::write(dir.join(shared::writer::FILE_NAME), format!("{record}\n")).unwrap();
    }

    pub fn write_client(dir: &Path) {
        shared::writer::Segments::open(&dir.join(shared::CLIENT_LIFECYCLE_DIR))
            .unwrap()
            .append_line("Relaunch", shared::line!("relaunch marker"))
            .unwrap();
    }
}

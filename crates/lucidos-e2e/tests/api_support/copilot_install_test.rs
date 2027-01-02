use crate::support::{
    base_url, http_client, remove_data_fixtures, unique_marker, user_client, workspace_path,
    workspace_tree_lock, write_data_fixture,
};
use axum::{http::StatusCode, routing::get, Router};
use lucidos_engine::engine::managed_binary::{ArtifactFormat, BinaryLayout};
use serde_json::{json, Value};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{fs, io, path::PathBuf, process::Command, time::Duration};
use tokio::{net::TcpListener, sync::Mutex, task::JoinHandle};

static COPILOT_SETTINGS: Mutex<()> = Mutex::const_new(());

fn endpoint(action: &str) -> String {
    format!("{}/api/v1/coding-agents/copilot/{action}", base_url())
}

async fn fetch_status() -> reqwest::Result<Value> {
    let rows: Vec<Value> = http_client()
        .get(format!("{}/api/v1/coding-agents/updates", base_url()))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(rows
        .into_iter()
        .find(|row| row["agent"] == "copilot")
        .unwrap())
}

async fn status() -> Value {
    fetch_status().await.unwrap()
}

struct Fixture {
    root: PathBuf,
    server: Option<JoinHandle<()>>,
}

impl Fixture {
    fn new(provider_ready: bool) -> Self {
        let root = workspace_path().join(".lucidos/e2e-copilot-install");
        match fs::remove_dir_all(&root) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => panic!("clear stale Copilot fixture at {}: {error}", root.display()),
        }
        fs::create_dir(&root).unwrap();
        let fixture = Self { root, server: None };
        if provider_ready {
            fs::write(fixture.root.join("fixture-provider-ready"), "").unwrap();
        }
        fixture
    }

    async fn stub(&mut self, status: StatusCode, body: &'static [u8], size_bytes: usize) {
        if let Some(previous) = self.server.take() {
            previous.abort();
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().route("/fixture", get(move || async move { (status, body) }));
        self.server = Some(tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        }));
        fs::write(
            self.root.join("fixture-source"),
            json!({
                "url": format!("http://{address}/fixture"),
                "version": "1.2.3",
                "sha256": "0".repeat(64),
                "size_bytes": size_bytes,
            })
            .to_string(),
        )
        .unwrap();
    }

    fn assert_no_install(&self) {
        assert!((BinaryLayout {
            format: ArtifactFormat::FlatBinary,
            archive_root: "copilot",
            executable: "copilot",
        })
        .installed(&self.root)
        .unwrap()
        .is_none());
        let releases = self.root.join("releases");
        assert!(!releases.exists() || fs::read_dir(releases).unwrap().next().is_none());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn copilot_settings_reports_disk_status_when_not_installed() {
    let _lock = COPILOT_SETTINGS.lock().await;
    let _fixture = Fixture::new(true);
    let status = status().await;
    assert_eq!(status["state"], "not-installed", "{status}");
    assert_eq!(status["source"], "not-found");
    assert_eq!(status["provider_missing"], false);
    assert_eq!(status["source_host"], "github.com");
}

#[tokio::test]
async fn copilot_settings_reports_missing_provider() {
    let _lock = COPILOT_SETTINGS.lock().await;
    let _fixture = Fixture::new(false);
    let status = status().await;
    assert_eq!(status["state"], "not-installed", "{status}");
    assert_eq!(status["provider_missing"], true);
}

async fn require_fixture_ready() {
    let status = status().await;
    assert_eq!(
        status["state"], "not-installed",
        "Copilot fixture is inactive: {status}"
    );
}

async fn rejected_install(client: &reqwest::Client, expected: &str) {
    require_fixture_ready().await;
    let response = client.post(endpoint("install")).send().await.unwrap();
    let code = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains(expected), "{body}");
    let status = status().await;
    assert_eq!(status["state"], "not-installed", "{status}");
    assert!(
        status["last_error"].as_str().unwrap().contains(expected),
        "{status}"
    );
}

#[tokio::test]
async fn copilot_settings_reports_download_failure_and_allows_retry() {
    let _lock = COPILOT_SETTINGS.lock().await;
    let mut fixture = Fixture::new(true);
    fixture.stub(StatusCode::SERVICE_UNAVAILABLE, b"", 1).await;
    let client = user_client().await;
    rejected_install(&client, "503").await;
    rejected_install(&client, "503").await;
    fixture.assert_no_install();
}

#[tokio::test]
async fn copilot_settings_refuses_wrong_hash_and_truncated_download_before_unpacking() {
    let _lock = COPILOT_SETTINGS.lock().await;
    let mut fixture = Fixture::new(true);
    let client = user_client().await;

    fixture
        .stub(StatusCode::OK, b"wrong archive", b"wrong archive".len())
        .await;
    rejected_install(&client, "SHA-256 mismatch").await;
    fixture.assert_no_install();

    // Truncated gzip header / partial archive bytes must also fail verification cleanly.
    fixture
        .stub(StatusCode::OK, &[0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00], 12)
        .await;
    rejected_install(&client, "size mismatch").await;
    fixture.assert_no_install();
}

#[tokio::test]
async fn copilot_settings_validates_override_path_for_valid_missing_and_non_executable() {
    let _lock = COPILOT_SETTINGS.lock().await;
    let fixture = Fixture::new(true);
    let client = user_client().await;
    let url = format!(
        "{}/api/v1/preferences?key=coding_agent_copilot_path",
        base_url()
    );

    // 1. Valid executable override marks as unmanaged and probes --version.
    let fake = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../lucidos-app/e2e/fake-copilot/copilot.mjs")
        .canonicalize()
        .unwrap();
    let version = Command::new(&fake).arg("--version").output().unwrap();
    assert!(version.status.success());
    let version = std::str::from_utf8(&version.stdout).unwrap().trim();

    client
        .put(&url)
        .json(&json!({ "value": fake }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let valid_status = fetch_status().await;

    // 2. Missing override path surfaces an error naming coding_agent_copilot_path.
    let missing = fixture.root.join("missing-copilot");
    client
        .put(&url)
        .json(&json!({ "value": missing }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let missing_status = fetch_status().await;

    // 3. Non-executable file override surfaces an error naming coding_agent_copilot_path.
    let non_exec = fixture.root.join("not-executable-copilot");
    fs::write(&non_exec, "#!/bin/sh\necho 1.0.0\n").unwrap();
    #[cfg(unix)]
    fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).unwrap();
    client
        .put(&url)
        .json(&json!({ "value": non_exec }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let non_exec_status = fetch_status().await;

    client
        .delete(&url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let valid_status = valid_status.unwrap();
    assert_eq!(valid_status["state"], "installed", "{valid_status}");
    assert_eq!(valid_status["source"], "override");
    assert_eq!(valid_status["path"], json!(fake));
    assert_eq!(valid_status["installed_version"], version);

    let missing_status = missing_status.unwrap();
    assert_eq!(missing_status["state"], "not-installed", "{missing_status}");
    assert_eq!(missing_status["source"], "override");
    assert!(
        missing_status["last_error"]
            .as_str()
            .unwrap_or("")
            .contains("coding_agent_copilot_path"),
        "{missing_status}"
    );

    let non_exec_status = non_exec_status.unwrap();
    assert_eq!(
        non_exec_status["state"], "not-installed",
        "{non_exec_status}"
    );
    assert_eq!(non_exec_status["source"], "override");
    assert!(
        non_exec_status["last_error"]
            .as_str()
            .unwrap_or("")
            .contains("coding_agent_copilot_path"),
        "{non_exec_status}"
    );
}

#[tokio::test]
async fn copilot_settings_recovers_interrupted_install_and_remove_deletes_and_emits_event() {
    let _lock = COPILOT_SETTINGS.lock().await;
    let fixture = Fixture::new(true);
    let client = user_client().await;

    // Seed what an interrupted first install leaves: a staged release that
    // `current` never pointed at, a profiles directory and the attempt journal.
    // Once a copy works, Settings hides the interruption (`error_matters`).
    let release_dir = fixture.root.join("releases/0.0.1");
    let archive_dir = release_dir.join("copilot");
    fs::create_dir_all(&archive_dir).unwrap();
    let binary = archive_dir.join("copilot");
    fs::write(&binary, "#!/bin/sh\necho 0.0.1\n").unwrap();
    #[cfg(unix)]
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        release_dir.join("receipt.json"),
        json!({ "version": "0.0.1", "sha256": "0".repeat(64) }).to_string(),
    )
    .unwrap();
    fs::create_dir(fixture.root.join("profiles")).unwrap();
    fs::write(
        fixture.root.join("attempt.json"),
        r#"{"in_progress":true,"error":null}"#,
    )
    .unwrap();

    let interrupted = status().await;
    assert_eq!(interrupted["state"], "not-installed", "{interrupted}");
    assert!(
        interrupted["last_error"]
            .as_str()
            .unwrap_or("")
            .contains("interrupted"),
        "{interrupted}"
    );

    // Subscribe to SSE before removing so we observe CodingAgentRemoved.
    let mut sse = client
        .get(format!("{}/api/v1/events", base_url()))
        .header("Accept", "text/event-stream")
        .send()
        .await
        .unwrap();
    assert_eq!(sse.status(), StatusCode::OK);

    let response = client
        .post(endpoint("remove"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let removed = status().await;
    assert_eq!(removed["state"], "not-installed", "{removed}");
    assert!(removed["last_error"].is_null(), "{removed}");
    assert!(!fixture.root.join("profiles").exists());
    fixture.assert_no_install();

    let saw_removed = tokio::time::timeout(Duration::from_secs(5), async {
        let mut buffer = String::new();
        while let Some(chunk) = sse.chunk().await.unwrap() {
            buffer.push_str(&String::from_utf8_lossy(&chunk));
            if buffer.contains("CodingAgentRemoved") && buffer.contains(r#""agent":"copilot""#) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(
        saw_removed,
        "expected CodingAgentRemoved SSE event after remove"
    );
}

#[tokio::test]
async fn managed_copilot_settings_refuse_mutations_from_a_subprocess() {
    let _lock = COPILOT_SETTINGS.lock().await;
    let fixture = Fixture::new(true);
    let client = user_client().await;
    let slug = unique_marker("copilot-settings-origin");
    let dir = format!("triggers/{slug}");
    let script = format!("{dir}/probe.py");
    let result_path = format!("{dir}/origin-probe.json");
    let output = workspace_path().join("data").join(&result_path);
    let event_type = format!("E2eCopilotSettings{}", slug.replace('-', ""));
    let probe = format!(
        r#"import json, os, pathlib, urllib.error, urllib.request

token = os.environ["LUCIDOS_AGENT_ORIGIN_TOKEN"]
results = []
for url in [{install:?}, {remove:?}]:
    request = urllib.request.Request(
        url, method="POST",
        headers={{"x-lucidos-agent-origin-token": token}},
    )
    try:
        with urllib.request.urlopen(request, timeout=5) as response:
            results.append([response.status, response.read().decode()])
    except urllib.error.HTTPError as error:
        results.append([error.code, error.read().decode()])
path = pathlib.Path(__file__).with_name("origin-probe.json")
staged = path.with_suffix(".tmp")
staged.write_text(json.dumps(results))
staged.replace(path)
"#,
        install = endpoint("install"),
        remove = endpoint("remove"),
    );
    fs::write(fixture.root.join("fixture-source"), "invalid fixture URL").unwrap();
    {
        let _tree = workspace_tree_lock().read().await;
        write_data_fixture(&client, &script, &probe).await.unwrap();
    }
    let created: Value = client
        .post(format!("{}/api/v1/triggers", base_url()))
        .json(&json!({
            "name": slug, "slug": slug, "on": [{ "event_type": event_type }],
            "run": { "type": "script", "path": script },
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let event = client
        .post(format!("{}/api/v1/events/emit", base_url()))
        .json(&json!({ "event_type": event_type, "payload": { "summary": "probe" } }))
        .send()
        .await
        .unwrap();
    let verdict = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(data) = fs::read_to_string(&output) {
                break serde_json::from_str::<Value>(&data).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    let triggers: Value = client
        .get(format!("{}/api/v1/triggers", base_url()))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    if let Some(trigger) = triggers["triggers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|trigger| trigger["slug"] == slug)
    {
        client
            .delete(format!("{}/api/v1/triggers", base_url()))
            .query(&[("id", trigger["id"].as_str().unwrap())])
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
    remove_data_fixtures(&client, &dir, &[script, result_path]).await;
    assert_eq!(created["success"], true, "{created}");
    assert!(event.status().is_success());
    let results = verdict.expect("the script did not report its origin probe");
    for result in results.as_array().unwrap() {
        assert_eq!(result[0], 403, "{result}");
        assert!(
            result[1].as_str().unwrap().contains("Only the owner can"),
            "{result}"
        );
    }
    assert_eq!(results.as_array().unwrap().len(), 2);
    assert!(!fixture.root.join("attempt.json").exists());
}

#[tokio::test]
async fn the_commands_route_offers_the_copilot_menu() {
    let commands: Value = http_client()
        .get(format!(
            "{}/api/v1/coding-agents/commands?coding_agent=copilot",
            base_url()
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let models = commands["control_commands"][0]["params"][0]["options"]
        .as_array()
        .unwrap_or_else(|| panic!("no model options in {commands}"));
    let fusion = models
        .iter()
        .find(|row| row["value"] == "fusion")
        .unwrap_or_else(|| panic!("Copilot model menu is missing fusion: {commands}"));
    let tiers: Vec<&str> = fusion["reasoning_efforts"]
        .as_array()
        .unwrap_or_else(|| panic!("fusion missing reasoning_efforts: {fusion}"))
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(tiers, vec!["medium", "high", "max"]);
    for id in ["claude-opus-5-5", "gpt-6.2-sol", "gemini-4-neon"] {
        assert!(
            models.iter().any(|row| row["value"] == id),
            "Copilot model menu is missing {id}: {commands}"
        );
    }
}

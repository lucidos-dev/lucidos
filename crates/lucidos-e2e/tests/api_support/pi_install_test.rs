use crate::support::{
    base_url, http_client, remove_data_fixtures, unique_marker, user_client, workspace_path,
    workspace_tree_lock, write_data_fixture,
};
use axum::{http::StatusCode, routing::get, Router};
use lucidos_engine::engine::managed_binary::{ArtifactFormat, BinaryLayout};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::os::unix::fs::PermissionsExt;
use std::{fs, io, path::PathBuf, process::Command, time::Duration};
use tokio::{net::TcpListener, sync::Mutex, task::JoinHandle};

static PI_SETTINGS: Mutex<()> = Mutex::const_new(());

fn endpoint(action: &str) -> String {
    format!("{}/api/v1/coding-agents/pi/{action}", base_url())
}

async fn fetch_status() -> reqwest::Result<Value> {
    let rows: Vec<Value> = http_client()
        .get(format!("{}/api/v1/coding-agents/updates", base_url()))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(rows.into_iter().find(|row| row["agent"] == "pi").unwrap())
}

async fn status() -> Value {
    fetch_status().await.unwrap()
}

struct Fixture {
    root: PathBuf,
    server: Option<JoinHandle<()>>,
}

impl Fixture {
    fn new(vertex_ready: bool) -> Self {
        let root = workspace_path().join(".lucidos/e2e-pi-install");
        match fs::remove_dir_all(&root) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => panic!("clear stale Pi fixture at {}: {error}", root.display()),
        }
        fs::create_dir(&root).unwrap();
        let fixture = Self { root, server: None };
        if vertex_ready {
            fs::write(fixture.root.join("fixture-provider-ready"), "").unwrap();
        }
        fixture
    }

    async fn stub(&mut self, status: StatusCode, body: &'static str, size_bytes: usize) {
        self.serve(status, body.as_bytes().to_vec(), "0".repeat(64), size_bytes)
            .await;
    }

    async fn serve(
        &mut self,
        status: StatusCode,
        body: Vec<u8>,
        sha256: String,
        size_bytes: usize,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let body = bytes::Bytes::from(body);
        let app = Router::new().route("/fixture", get(move || async move { (status, body) }));
        self.server = Some(tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        }));
        fs::write(
            self.root.join("fixture-source"),
            json!({
                "url": format!("http://{address}/fixture"),
                "version": "1.2.3",
                "sha256": sha256,
                "size_bytes": size_bytes,
            })
            .to_string(),
        )
        .unwrap();
    }

    fn assert_no_install(&self) {
        assert!((BinaryLayout {
            format: ArtifactFormat::PackageTree,
            archive_root: "pi",
            executable: "pi"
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
async fn pi_settings_reports_disk_status_when_not_installed() {
    let _lock = PI_SETTINGS.lock().await;
    let _fixture = Fixture::new(true);
    let status = status().await;
    assert_eq!(status["state"], "not-installed", "{status}");
    assert_eq!(status["source"], "not-found");
    assert_eq!(status["provider_missing"], false);
    assert_eq!(status["source_host"], "api.github.com");
}

#[tokio::test]
async fn pi_settings_reports_missing_provider() {
    let _lock = PI_SETTINGS.lock().await;
    let _fixture = Fixture::new(false);
    let status = status().await;
    assert_eq!(status["state"], "not-installed", "{status}");
    assert_eq!(status["provider_missing"], true);
}

async fn require_fixture_ready() {
    let status = status().await;
    assert_eq!(
        status["state"], "not-installed",
        "Pi fixture is inactive: {status}"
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
async fn pi_settings_reports_download_failure_and_allows_retry() {
    let _lock = PI_SETTINGS.lock().await;
    let mut fixture = Fixture::new(true);
    fixture.stub(StatusCode::SERVICE_UNAVAILABLE, "", 1).await;
    let client = user_client().await;
    rejected_install(&client, "503").await;
    rejected_install(&client, "503").await;
    fixture.assert_no_install();
}

#[tokio::test]
async fn pi_settings_refuses_a_wrong_hash_before_unpacking() {
    let _lock = PI_SETTINGS.lock().await;
    let mut fixture = Fixture::new(true);
    fixture
        .stub(StatusCode::OK, "wrong archive", "wrong archive".len())
        .await;
    rejected_install(&user_client().await, "SHA-256 mismatch").await;
    fixture.assert_no_install();
}

#[tokio::test]
async fn pi_settings_installs_a_verified_release_without_a_provider() {
    let _lock = PI_SETTINGS.lock().await;
    let mut fixture = Fixture::new(false);
    let payload = tempfile::tempdir_in(&fixture.root).unwrap();
    fs::create_dir(payload.path().join("pi")).unwrap();
    let executable = payload.path().join("pi/pi");
    fs::write(&executable, "#!/bin/sh\n").unwrap();
    fs::set_permissions(executable, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        payload.path().join("pi/package.json"),
        r#"{"version":"1.2.3"}"#,
    )
    .unwrap();
    let archive = Command::new("tar")
        .env("COPYFILE_DISABLE", "1")
        .args(["-czf", "-", "-C"])
        .arg(payload.path())
        .arg("pi")
        .output()
        .unwrap();
    assert!(archive.status.success());
    drop(payload);
    let digest = format!("{:x}", Sha256::digest(&archive.stdout));
    let size = archive.stdout.len();
    fixture
        .serve(StatusCode::OK, archive.stdout, digest, size)
        .await;

    let client = user_client().await;
    let stale = client
        .post(endpoint("install"))
        .json(&json!({ "version": "1.2.2" }))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::BAD_REQUEST);
    fixture.assert_no_install();

    let response = client
        .post(endpoint("install"))
        .json(&json!({ "version": "1.2.3" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::NO_CONTENT,
        "{}",
        response.text().await.unwrap()
    );
    let installed = status().await;
    assert_eq!(installed["state"], "installed", "{installed}");
    assert_eq!(installed["source"], "managed", "{installed}");
    assert_eq!(installed["installed_version"], "1.2.3", "{installed}");
    assert_eq!(installed["provider_missing"], true, "{installed}");
}

#[tokio::test]
async fn pi_settings_marks_an_override_as_unmanaged() {
    let _lock = PI_SETTINGS.lock().await;
    let _fixture = Fixture::new(true);
    let client = user_client().await;
    let fake = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../lucidos-app/e2e/fake-pi/pi.mjs")
        .canonicalize()
        .unwrap();
    let version = Command::new(&fake).arg("--version").output().unwrap();
    assert!(version.status.success());
    let version = std::str::from_utf8(&version.stdout).unwrap().trim();
    let url = format!("{}/api/v1/preferences?key=coding_agent_pi_path", base_url());
    client
        .put(&url)
        .json(&json!({ "value": fake }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let status = fetch_status().await;
    client
        .delete(&url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let status = status.unwrap();
    assert_eq!(status["state"], "installed", "{status}");
    assert_eq!(status["source"], "override");
    assert_eq!(status["path"], json!(fake));
    assert_eq!(status["installed_version"], version);
}

#[tokio::test]
async fn pi_settings_recovers_an_interrupted_install_and_remove_clears_it() {
    let _lock = PI_SETTINGS.lock().await;
    let fixture = Fixture::new(true);
    fs::create_dir(fixture.root.join("profiles")).unwrap();
    fs::write(
        fixture.root.join("attempt.json"),
        r#"{"in_progress":true,"error":null}"#,
    )
    .unwrap();
    let interrupted = status().await;
    assert_eq!(interrupted["state"], "not-installed", "{interrupted}");
    assert!(interrupted["last_error"]
        .as_str()
        .unwrap()
        .contains("interrupted"));
    let response = user_client()
        .await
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
}

#[tokio::test]
async fn managed_agent_settings_refuse_mutations_from_a_subprocess() {
    let _lock = PI_SETTINGS.lock().await;
    let fixture = Fixture::new(true);
    let client = user_client().await;
    let slug = unique_marker("pi-settings-origin");
    let dir = format!("triggers/{slug}");
    let script = format!("{dir}/probe.py");
    let result_path = format!("{dir}/origin-probe.json");
    let output = workspace_path().join("data").join(&result_path);
    let event_type = format!("E2ePiSettings{}", slug.replace('-', ""));
    let probe = format!(
        r#"import json, os, pathlib, urllib.error, urllib.request

token = os.environ["LUCIDOS_AGENT_ORIGIN_TOKEN"]
results = []
requests = [
    ({install:?}, None), ({remove:?}, None),
    ({base:?} + "/claude-code/install", None),
    ({base:?} + "/codex/remove", None),
    ({base:?} + "/updates/check", None),
    ({base:?} + "/updates/skip", [{{"agent": "codex", "version": "1.0.0"}}]),
    ({base:?} + "/updates/install-all", [{{"agent": "codex", "version": "1.0.0"}}]),
]
for url, body in requests:
    request = urllib.request.Request(
        url, method="POST", data=json.dumps(body).encode() if body is not None else None,
        headers={{"x-lucidos-agent-origin-token": token, **({{"Content-Type": "application/json"}} if body is not None else {{}})}},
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
        base = format!("{}/api/v1/coding-agents", base_url()),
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
    assert_eq!(results.as_array().unwrap().len(), 7);
    assert!(!fixture.root.join("attempt.json").exists());
}

#[tokio::test]
async fn the_commands_route_offers_the_pi_menu() {
    let commands: Value = http_client()
        .get(format!(
            "{}/api/v1/claude-code/commands?coding_agent=pi",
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
    for id in [
        "gemini-4-neon",
        "claude-opus-5-5",
        "gpt-6.2-sol",
        "z-ai/glm-5.2",
    ] {
        assert!(
            models.iter().any(|row| row["value"] == id),
            "Pi model menu is missing {id}: {commands}"
        );
    }
}

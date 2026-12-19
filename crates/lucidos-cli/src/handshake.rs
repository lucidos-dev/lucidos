use crate::http::{client, send_expect_json};
use crate::workspace::{BoxError, Workspace};

pub(crate) fn cmd_list(ws: &Workspace) -> Result<(), BoxError> {
    let url = format!("{}/api/v1/handshake-scripts", ws.base_url());
    let parsed = send_expect_json("GET", &url, client()?.get(&url))?;
    let scripts = parsed["scripts"].as_array().cloned().unwrap_or_default();
    if scripts.is_empty() {
        println!("No handshake scripts are configured in data/config/apis.json.");
        return Ok(());
    }
    for script in scripts {
        let path = script["path"].as_str().unwrap_or("?");
        let state = match (
            script["exists"].as_bool().unwrap_or(false),
            script["approved"].as_bool().unwrap_or(false),
        ) {
            (false, _) => "missing",
            (true, true) => "approved",
            (true, false) => "NOT APPROVED",
        };
        println!("{:<12} {}", state, path);
    }
    Ok(())
}

pub(crate) fn cmd_approve(ws: &Workspace, path: &str) -> Result<(), BoxError> {
    let local = script_path(ws, path);
    let bytes =
        std::fs::read(&local).map_err(|e| format!("Could not read {}: {}", local.display(), e))?;
    let url = format!("{}/api/v1/handshake-scripts/approve", ws.base_url());
    let req = client()?
        .post(&url)
        .json(&serde_json::json!({ "path": path, "sha256": sha256_hex(&bytes) }));
    let parsed = send_expect_json("POST", &url, req)?;
    let approved = parsed["path"].as_str().unwrap_or(path);
    match parsed["changed"].as_bool().unwrap_or(true) {
        true => println!("Approved {}", approved),
        false => println!("{} was already approved, unchanged", approved),
    }
    Ok(())
}

fn script_path(ws: &Workspace, path: &str) -> std::path::PathBuf {
    let trimmed = path.trim();
    if std::path::Path::new(trimmed).is_absolute() {
        return trimmed.into();
    }
    ws.data_dir()
        .join(trimmed.strip_prefix("data/").unwrap_or(trimmed))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> Workspace {
        Workspace {
            root: "/ws".into(),
            api_port: 1,
            proto: "http".to_string(),
            api_base_override: None,
        }
    }

    #[test]
    fn every_spelling_of_a_script_reads_the_same_file() {
        for spelling in [
            "scripts/auth/x.py",
            "data/scripts/auth/x.py",
            "/ws/data/scripts/auth/x.py",
            "  scripts/auth/x.py ",
        ] {
            assert_eq!(
                script_path(&ws(), spelling),
                std::path::PathBuf::from("/ws/data/scripts/auth/x.py"),
                "{spelling}"
            );
        }
    }

    #[test]
    fn the_hash_is_lowercase_hex_sha256() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}

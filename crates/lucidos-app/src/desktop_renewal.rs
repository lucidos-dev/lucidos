use std::io::Write;
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_session_still_mints_without_a_renewal_record() {
        let id = gateway_id(r#"{"paired":false}"#).unwrap();
        assert!(id.is_none());
        let reply = mint(None, |held| {
            assert!(held.is_none());
            Some((200, r#"{"secret":"test-code"}"#.into()))
        })
        .unwrap();
        assert_eq!(reply.code, "test-code");
        assert!(gateway_id(r#"{"paired":false,"gateway_id":"../invalid"}"#).is_err());
    }

    #[test]
    fn only_an_explicit_unknown_device_forgets_the_record_and_retries_once() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("gateway");
        let record = Record {
            device_id: "desktop".into(),
            renewal_token: "proof".into(),
        };
        store(&path, &record).unwrap();
        for failure in [
            None,
            Some((500, r#"{"reason":"replaced_device_unknown"}"#.to_owned())),
            Some((400, "{}".into())),
        ] {
            assert!(mint(Some(&path), |_| failure.clone()).is_err());
            assert!(path.exists());
        }
        let mut calls = 0;
        let minted = mint(Some(&path), |held| {
            calls += 1;
            if calls == 1 {
                let held = held.unwrap();
                assert_eq!(held.device_id, record.device_id);
                assert_eq!(held.renewal_token, record.renewal_token);
                Some((400, r#"{"reason":"replaced_device_unknown"}"#.into()))
            } else {
                assert!(held.is_none());
                Some((200, r#"{"secret":"test-code"}"#.into()))
            }
        })
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(minted.code, "test-code");
        assert!(!path.exists());
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Record {
    pub device_id: String,
    pub renewal_token: String,
}

pub(super) fn path(port: u16) -> Result<Option<PathBuf>, String> {
    let session = crate::desktop::gateway_body(port, "GET", "/~/api/v1/auth/session", None)
        .ok_or("could not identify the gateway for desktop pairing")?;
    let Some(id) = gateway_id(&session)? else {
        return Ok(None);
    };
    Ok(Some(
        crate::desktop::app_data_dir_from_env()
            .map_err(|e| e.to_string())?
            .join(format!("desktop-pairing-{id}.json")),
    ))
}

fn gateway_id(session: &str) -> Result<Option<String>, String> {
    let body: serde_json::Value = serde_json::from_str(session).map_err(|e| e.to_string())?;
    if body.get("gateway_id").is_none() && body["paired"].is_boolean() {
        return Ok(None);
    }
    body["gateway_id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|id| Some(id.to_owned()))
        .ok_or_else(|| "the local gateway did not supply a valid identity".into())
}

pub(super) fn store(path: &Path, record: &Record) -> std::io::Result<()> {
    let tmp = path.with_extension(uuid::Uuid::new_v4().to_string());
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.create_new(true).write(true).open(&tmp)?;
    let result = (|| {
        file.write_all(&serde_json::to_vec(record)?)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

pub(super) fn mint(
    path: Option<&Path>,
    mut send: impl FnMut(Option<&Record>) -> Option<(u16, String)>,
) -> Result<super::MintedCode, String> {
    let record = match path.map(std::fs::read) {
        Some(Ok(bytes)) => Some(
            serde_json::from_slice(&bytes).map_err(|e| format!("invalid desktop pairing: {e}"))?,
        ),
        Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(format!("could not read desktop pairing: {e}"));
        }
        _ => None,
    };
    let failed = "the local gateway did not mint a pairing code";
    let mut reply = send(record.as_ref()).ok_or(failed)?;
    if let Some(path) = path.filter(|_| {
        record.is_some()
            && reply.0 == 400
            && serde_json::from_str::<serde_json::Value>(&reply.1)
                .is_ok_and(|v| v["reason"] == "replaced_device_unknown")
    }) {
        std::fs::remove_file(path)
            .map_err(|e| format!("could not forget the old desktop pairing: {e}"))?;
        reply = send(None).ok_or(failed)?;
    }
    if reply.0 != 200 {
        return Err(failed.into());
    }
    super::parse_minted_code(&reply.1).ok_or_else(|| "the gateway returned no pairing code".into())
}

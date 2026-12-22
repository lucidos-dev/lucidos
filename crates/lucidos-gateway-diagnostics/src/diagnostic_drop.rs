use lucidos_diagnostic_log::{
    bundle::{DIAGNOSTIC_DROP_URL, MAX_COMPRESSED_BYTES},
    diagnostic_drop::{DropReceipt, ReportCode, MAX_DROP_RESPONSE_BYTES},
};
use std::{io::Write, time::Duration};

pub const MAINTAINER_PAYLOAD_CAP: usize = MAX_COMPRESSED_BYTES - 64 * 1024;

enum DropRecipient {
    Pq(age::pq::Recipient),
    #[allow(deprecated)]
    X25519(age::x25519::Recipient),
}

impl DropRecipient {
    fn parse(key: &str) -> Result<Self, &'static str> {
        if let Ok(recipient) = key.parse::<age::pq::Recipient>() {
            return Ok(Self::Pq(recipient));
        }
        #[allow(deprecated)]
        if let Ok(recipient) = key.parse::<age::x25519::Recipient>() {
            return Ok(Self::X25519(recipient));
        }
        Err("Invalid pinned diagnostic recipient")
    }

    fn as_recipient(&self) -> &dyn age::Recipient {
        match self {
            Self::Pq(recipient) => recipient,
            Self::X25519(recipient) => recipient,
        }
    }
}

pub struct Ciphertext(Vec<u8>);

impl Ciphertext {
    pub fn encrypt(bytes: &[u8], keys: &[&str]) -> Result<Self, lucidos_gateway_base::BoxError> {
        if keys.is_empty() {
            return Err("The maintainer destination is not available in this build".into());
        }
        let recipients = keys
            .iter()
            .map(|key| DropRecipient::parse(key))
            .collect::<Result<Vec<_>, _>>()?;
        let encryptor =
            age::Encryptor::with_recipients(recipients.iter().map(DropRecipient::as_recipient))?;
        let mut encrypted = encryptor.wrap_output(Vec::new())?;
        encrypted.write_all(bytes)?;
        let encrypted = encrypted.finish()?;
        if encrypted.len() > MAX_COMPRESSED_BYTES {
            return Err("The encrypted diagnostic bundle exceeds the drop limit".into());
        }
        Ok(Self(encrypted))
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    pub fn size_bytes(&self) -> usize {
        self.0.len()
    }
}

pub async fn upload(
    ciphertext: Ciphertext,
) -> Result<ReportCode, lucidos_gateway_base::error::ApiError> {
    use lucidos_gateway_base::error::ApiError;
    let unavailable = || ApiError::bad_gateway("The diagnostic drop is unavailable");
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|_| unavailable().unchanged())?;
    let mut response = client
        .post(DIAGNOSTIC_DROP_URL)
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .body(ciphertext.into_bytes())
        .send()
        .await
        .map_err(|_| unavailable())?;
    if !response.status().is_success() {
        let error = ApiError::bad_gateway(format!(
            "The diagnostic drop refused the upload (HTTP {})",
            response.status().as_u16()
        ));
        return Err(if response.status().is_client_error() {
            error.unchanged()
        } else {
            error
        });
    }
    let mut json = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if json.len().saturating_add(chunk.len()) > MAX_DROP_RESPONSE_BYTES {
            return Err(unavailable());
        }
        json.extend_from_slice(&chunk);
    }
    let receipt: DropReceipt = serde_json::from_slice(&json).map_err(|_| unavailable())?;
    Ok(receipt.report_code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_diagnostic_log::{
        bundle::{Note, MAINTAINER_KEYS},
        snapshot::{Snapshot, SnapshotRequest},
        Destination,
    };

    #[test]
    fn an_empty_release_key_list_refuses_encryption() {
        assert!(Ciphertext::encrypt(b"bundle", &[]).is_err());
    }

    #[test]
    fn pinned_maintainer_keys_encrypt_cleanly() {
        assert!(!MAINTAINER_KEYS.is_empty());
        let ciphertext = Ciphertext::encrypt(b"bundle", MAINTAINER_KEYS).unwrap();
        assert!(ciphertext.size_bytes() > 0);
    }

    #[test]
    fn maintainer_ciphertext_decrypts_to_the_rendered_bundle_only() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(".lucidos/diagnostic-log");
        std::fs::create_dir_all(&dir).unwrap();
        let private = lucidos_diagnostic_log::private("PRIVATE_LOG_MARKER");
        let record = lucidos_diagnostic_log::writer::Record {
            ts: chrono::Utc::now().to_rfc3339(),
            pid: 1,
            label: "unused".into(),
            msg: "RAW_LOG_MARKER".into(),
            line: Some(lucidos_diagnostic_log::line!("failure {}", private)),
        };
        std::fs::write(
            dir.join(lucidos_diagnostic_log::writer::FILE_NAME),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        let sources =
            crate::diagnostic_bundle::Sources::new(root.path(), root.path(), None, "test-build");
        let secret = "registered-drop-note-secret";
        lucidos_diagnostic_log::sanitize::register_secret_values([secret.into()]);
        let note = Note::new(&format!("OWNER_NOTE_MARKER {secret}")).unwrap();
        let snapshot = Snapshot {
            note: Some(note.clone()),
            ..Default::default()
        };
        let report = crate::diagnostic_bundle::build_report(
            &sources,
            Some(snapshot),
            Destination::Maintainer,
            SnapshotRequest {
                context: None,
                note: Some(note),
            },
            MAINTAINER_PAYLOAD_CAP,
        )
        .unwrap();
        let identity = age::pq::Identity::generate();
        let ciphertext = Ciphertext::encrypt(&report.bytes, &[&identity.to_public().to_string()])
            .unwrap()
            .into_bytes();
        assert!(ciphertext.starts_with(b"age-encryption.org/v1\n"));
        assert!(!ciphertext.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]));
        let compressed = age::decrypt(&identity, &ciphertext).unwrap();
        let json = zstd::stream::decode_all(compressed.as_slice()).unwrap();
        let json = String::from_utf8(json).unwrap();
        assert!(json.contains("OWNER_NOTE_MARKER [REDACTED]"));
        for marker in ["PRIVATE_LOG_MARKER", "RAW_LOG_MARKER", secret] {
            assert!(!json.contains(marker));
        }
    }

    #[allow(deprecated)]
    fn classic_identity() -> age::x25519::Identity {
        age::x25519::Identity::generate()
    }

    #[test]
    fn classic_x25519_recipients_round_trip() {
        let first = classic_identity();
        let second = classic_identity();
        let keys = [
            first.to_public().to_string(),
            second.to_public().to_string(),
        ];
        let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        let ciphertext = Ciphertext::encrypt(b"classic-bundle", &key_refs)
            .unwrap()
            .into_bytes();
        assert_eq!(
            age::decrypt(&first, &ciphertext).unwrap(),
            b"classic-bundle"
        );
        assert_eq!(
            age::decrypt(&second, &ciphertext).unwrap(),
            b"classic-bundle"
        );
    }

    #[test]
    fn multiple_post_quantum_recipients_round_trip() {
        let first = age::pq::Identity::generate();
        let second = age::pq::Identity::generate();
        let keys = [
            first.to_public().to_string(),
            second.to_public().to_string(),
        ];
        let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        let ciphertext = Ciphertext::encrypt(b"pq-bundle", &key_refs)
            .unwrap()
            .into_bytes();
        assert_eq!(age::decrypt(&first, &ciphertext).unwrap(), b"pq-bundle");
        assert_eq!(age::decrypt(&second, &ciphertext).unwrap(), b"pq-bundle");
    }

    #[test]
    fn mixed_post_quantum_and_classic_recipients_are_refused() {
        let pq = age::pq::Identity::generate().to_public().to_string();
        let classic = classic_identity().to_public().to_string();
        assert!(Ciphertext::encrypt(b"bundle", &[&pq, &classic]).is_err());
        assert!(Ciphertext::encrypt(b"bundle", &[&classic, &pq]).is_err());
    }
}

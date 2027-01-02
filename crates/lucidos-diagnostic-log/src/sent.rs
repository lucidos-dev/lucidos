use crate::{bundle::Source, writer};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const MAX_RECEIPT_BYTES: u64 = 8 * 1024;

#[derive(Debug, Serialize, Deserialize)]
pub struct SentReport {
    pub id: Uuid,
    pub destination: String,
    pub report_code: Option<String>,
    pub size_bytes: u64,
    pub sources: Vec<Source>,
    pub device_id: Option<String>,
}

impl SentReport {
    pub fn new_id() -> Uuid {
        Uuid::new_v4()
    }
}

pub struct SentReports(PathBuf);

impl SentReports {
    pub fn new(workspace: &Path) -> Self {
        Self(workspace.join(".lucidos/sent-diagnostic-reports"))
    }

    pub fn record(&self, report: &SentReport) -> io::Result<()> {
        let json = serde_json::to_vec(report).map_err(io::Error::other)?;
        if json.len() as u64 > MAX_RECEIPT_BYTES {
            return Err(io::Error::other("Diagnostic receipt is too large"));
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.0)?;
        writer::ensure_real_dir(&self.0)?;
        let temp = self.0.join(format!(".{}", Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temp)?;
        let result = (|| {
            file.write_all(&json)?;
            file.sync_all()?;
            fs::rename(&temp, self.path(report.id))?;
            File::open(&self.0)?.sync_all()
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    pub fn pending(&self, mut on_quarantine: impl FnMut(Uuid)) -> io::Result<Vec<SentReport>> {
        let entries = match self.0.read_dir() {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        writer::ensure_real_dir(&self.0)?;
        let mut reports = Vec::new();
        for entry in entries {
            let entry = entry?;
            let Ok(id) = Uuid::parse_str(&entry.file_name().to_string_lossy()) else {
                continue;
            };
            let path = entry.path();
            match read_receipt(&path, id) {
                Ok(report) => reports.push(report),
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => {
                    // INVARIANT: Keep undecodable receipts for recovery without blocking later sends.
                    fs::rename(
                        &path,
                        self.0.join(format!(".rejected-{id}-{}", Uuid::new_v4())),
                    )?;
                    on_quarantine(id);
                }
            }
        }
        Ok(reports)
    }

    pub fn acknowledge(&self, id: Uuid) -> io::Result<()> {
        fs::remove_file(self.path(id))
    }

    fn path(&self, id: Uuid) -> PathBuf {
        self.0.join(id.to_string())
    }
}

fn read_receipt(path: &Path, id: Uuid) -> io::Result<SentReport> {
    let mut bytes = Vec::new();
    let mut options = OpenOptions::new();
    options.read(true).custom_flags(libc::O_NONBLOCK);
    let file = writer::open_no_follow(path, &mut options)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Invalid diagnostic receipt"));
    }
    file.take(MAX_RECEIPT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECEIPT_BYTES {
        return Err(io::Error::other("Invalid diagnostic receipt size"));
    }
    let report: SentReport = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if report.id != id {
        return Err(io::Error::other("Invalid diagnostic receipt identity"));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_success_receipt_survives_reopen_without_a_bundle_copy() {
        let dir = tempfile::tempdir().unwrap();
        let reports = SentReports::new(dir.path());
        let id = Uuid::new_v4();
        reports
            .record(&SentReport {
                id,
                destination: "maintainer".into(),
                report_code: Some("ABCD-1234".into()),
                size_bytes: 5,
                sources: vec![Source::Engine],
                device_id: None,
            })
            .unwrap();
        let reopened = SentReports::new(dir.path());
        let quarantine = |id| panic!("Unexpected quarantine: {id}");
        assert_eq!(reopened.pending(quarantine).unwrap()[0].id, id);
        reopened.acknowledge(id).unwrap();
        assert!(reports.pending(quarantine).unwrap().is_empty());
    }
}

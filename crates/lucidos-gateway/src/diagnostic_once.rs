use std::path::Path;
#[cfg(any(test, target_os = "macos"))]
use std::path::PathBuf;

use lucidos_diagnostic_log::bundle::{MAINTAINER_KEYS, MAINTAINER_UNAVAILABLE};

pub(crate) fn run(app_data: &Path) -> Result<(), lucidos_gateway_base::BoxError> {
    if MAINTAINER_KEYS.is_empty() {
        return Err(MAINTAINER_UNAVAILABLE.into());
    }
    platform::run(app_data)
}

#[cfg(not(target_os = "macos"))]
mod platform {
    pub(super) fn run(_: &std::path::Path) -> Result<(), lucidos_gateway_base::BoxError> {
        Err("The native diagnostic dialog is available only in the macOS app".into())
    }
}

#[cfg(any(test, target_os = "macos"))]
fn collect(
    app_data: &Path,
    workspace: Option<&Path>,
    client_data: Option<PathBuf>,
) -> Result<
    lucidos_gateway_diagnostics::diagnostic_bundle::BuiltReport,
    lucidos_gateway_base::BoxError,
> {
    use lucidos_diagnostic_log::{snapshot::SnapshotRequest, Destination};
    use lucidos_gateway_diagnostics::diagnostic_bundle::{self, Sources};
    let sources = Sources::for_scope(
        workspace,
        app_data,
        client_data,
        crate::server::GATEWAY_BUILD_ID,
    );
    diagnostic_bundle::build_report(
        &sources,
        None,
        Destination::Maintainer,
        SnapshotRequest::default(),
        lucidos_gateway_diagnostics::diagnostic_drop::MAINTAINER_PAYLOAD_CAP,
    )
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use lucidos_diagnostic_log::{
        bundle::ReportDestination,
        sent::{SentReport, SentReports},
    };
    use lucidos_gateway_base::registry;
    use lucidos_gateway_diagnostics::diagnostic_drop::{self, Ciphertext};
    use std::process::Command;

    // INVARIANT: This invocation takes no action argument or authorization token. Even when
    // invoked outside the app, the process asks macOS for the owner's choice before collecting.
    const DIALOG: &str = r#"
on run argv
  try
    set pressed to button returned of (display dialog (item 1 of argv) with title "Send diagnostics" buttons {"Cancel", "Save to file", "Send"} default button "Cancel" cancel button "Cancel")
    if pressed is "Send" then return "send"
    set target to choose file name with prompt "Save encrypted diagnostics" default name "diagnostics.age"
    return "save" & linefeed & POSIX path of target
  on error number -128
    return "cancel"
  end try
end run
"#;

    enum Choice {
        Cancel,
        Send,
        Save(PathBuf),
    }

    fn confirm() -> Result<Choice, lucidos_gateway_base::BoxError> {
        let consent = ReportDestination::Maintainer.consent(false);
        let output = Command::new("/usr/bin/osascript")
            .args(["-e", DIALOG, &consent])
            .output()?;
        if !output.status.success() {
            return Err("Could not open the native diagnostic confirmation".into());
        }
        let answer = std::str::from_utf8(&output.stdout)?;
        let answer = answer.strip_suffix('\n').unwrap_or(answer);
        match answer {
            "cancel" => Ok(Choice::Cancel),
            "send" => Ok(Choice::Send),
            other => other
                .strip_prefix("save\n")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(Choice::Save)
                .ok_or_else(|| {
                    "The native diagnostic confirmation returned no valid choice".into()
                }),
        }
    }

    pub(super) fn run(app_data: &Path) -> Result<(), lucidos_gateway_base::BoxError> {
        let choice = confirm()?;
        if matches!(choice, Choice::Cancel) {
            return Ok(());
        }
        // With no running workspace picker, only a sole registered workspace is unambiguous.
        // An unreadable registry may itself be the boot failure; the host-only report still works.
        let workspace = match registry::Registry::load(&registry::registry_path(app_data)) {
            Ok(registry) => match registry.workspaces.as_slice() {
                [only] => Some(only.resolve_dir(app_data)),
                _ => None,
            },
            Err(_) => None,
        };
        let report = collect(
            app_data,
            workspace.as_deref(),
            lucidos_gateway_diagnostics::diagnostic_bundle::client_data_dir(),
        )?;
        let ciphertext = Ciphertext::encrypt(&report.bytes, MAINTAINER_KEYS)?;
        if let Choice::Save(path) = choice {
            if lucidos_gateway_base::atomic_file::write_owner_only(&path, &ciphertext.into_bytes())
                .is_err()
            {
                return Err("Could not write the encrypted diagnostic file".into());
            }
            lucidos_gateway_base::diagnostic_log::probe(format_args!(
                "Diagnostic file saved. Nothing was sent."
            ));
            return Ok(());
        }
        let size_bytes = ciphertext.size_bytes() as u64;
        // No server, listener, or engine hop is brought up in this invocation.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let code = runtime
            .block_on(diagnostic_drop::upload(ciphertext))
            .map_err(|err| err.message().to_owned())?;
        let report_code = String::from(code);
        let mut recording = "";
        if let Some(dir) = workspace {
            let receipt = SentReport {
                id: SentReport::new_id(),
                destination: ReportDestination::Maintainer.label(),
                report_code: Some(report_code.clone()),
                size_bytes,
                sources: report.sources,
                device_id: None,
            };
            recording = if SentReports::new(&dir).record(&receipt).is_ok() {
                " The workspace will record the send when it can."
            } else {
                " The workspace could not record the send."
            };
        }
        lucidos_gateway_base::diagnostic_log::probe(format_args!(
            "Sent. Report code {report_code}.{recording}"
        ));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_diagnostic_log::bundle::{Bundle, Missing, Source};

    #[test]
    fn diagnostic_once_collects_when_neither_gateway_nor_workspace_is_running() {
        let root = tempfile::tempdir().unwrap();
        let report = collect(root.path(), None, None).unwrap();
        let json = zstd::stream::decode_all(report.bytes.as_slice()).unwrap();
        let bundle: Bundle = serde_json::from_slice(&json).unwrap();
        assert_eq!(
            bundle.manifest.sources[&Source::Events].missing,
            Some(Missing::EngineUnavailable)
        );
        assert!(bundle.manifest.sources[&Source::Engine].missing.is_some());
        assert!(bundle.manifest.sources[&Source::LastDeath]
            .missing
            .is_some());
        assert!(bundle.manifest.context.is_none());
        assert!(bundle.manifest.note.is_none());
    }
}

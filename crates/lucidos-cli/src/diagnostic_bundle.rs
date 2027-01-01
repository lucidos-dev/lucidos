use crate::{
    diagnostic_log::{build_query_params, QueryFilters},
    http::{client_with_timeout, send_expect_json},
    workspace::{BoxError, Workspace},
};
use clap::Subcommand;
use lucidos_gateway_stamp::is_plain_target;
use reqwest::blocking::Body;
use serde_json::{json, Value};
use std::{fs::File, path::PathBuf, time::Duration};
use uuid::Uuid;

#[derive(Subcommand)]
pub(crate) enum Action {
    /// Ask the owner to approve one diagnostic send, then run the returned retry command.
    Send {
        /// maintainer, workspace:<id>, <id>, or <id>@<pairing>.
        #[arg(long)]
        to: String,
        /// The pairing ID returned with the approval request for a paired recipient.
        #[arg(long)]
        pairing_id: Option<String>,
    },
    /// Fetch the next page of maintainer reports into this workspace's inbox.
    Fetch,
    /// Import a diagnostic file saved by Lucidos. The engine decrypts it if needed.
    Import { file: PathBuf },
    /// List inbox receipts without reading their payloads.
    List {
        #[arg(long)]
        limit: Option<u16>,
        #[arg(long)]
        offset: Option<u32>,
    },
    /// Read a bundle's bounded timeline, owner note, and context.
    Query {
        id: Uuid,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        until: Option<String>,
        #[arg(long)]
        contains: Vec<String>,
        #[arg(long)]
        regex: Option<String>,
        /// Source label in the stored timeline, e.g. thread-timeline.
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        limit: Option<u32>,
        #[arg(long)]
        byte_limit: Option<u32>,
    },
    /// Remove an inbox payload while keeping its deduplication receipt.
    Delete { id: Uuid },
}

fn destination(to: &str, pairing_id: Option<&str>) -> Result<Value, BoxError> {
    if pairing_id.is_some() && !to.contains('@') {
        return Err("--pairing-id applies only to a paired destination".into());
    }
    match to {
        "maintainer" => Ok(json!({"kind":"maintainer"})),
        local if local.starts_with("workspace:") && is_plain_target(&local[10..]) => {
            Ok(json!({"kind":"workspace","workspace":&local[10..]}))
        }
        local if is_plain_target(local) => Ok(json!({"kind":"workspace","workspace":local})),
        paired => match paired.split_once('@') {
            Some((workspace, pairing))
                if is_plain_target(workspace) && is_plain_target(pairing) =>
            {
                Ok(
                    json!({"kind":"paired-workspace","workspace":workspace,"pairing":pairing,"pairing_id":pairing_id}),
                )
            }
            _ => Err("Use maintainer, workspace:<id>, <id>, or <id>@<pairing>".into()),
        },
    }
}

pub(crate) fn run(ws: &Workspace, action: Action) -> Result<(), BoxError> {
    // INVARIANT: Fetch can process a full page of bounded downloads before returning.
    let timeout = if matches!(action, Action::Fetch) {
        720
    } else {
        135
    };
    let client = client_with_timeout(Duration::from_secs(timeout))?;
    let base = format!("{}/api/v1/diagnostic-bundles", ws.base_url());
    let url = |path: &str| format!("{base}/{path}");
    let (method, url, req) = match action {
        Action::Send { to, pairing_id } => {
            let url = url("send");
            let req = client
                .post(&url)
                .json(&json!({"destination":destination(&to, pairing_id.as_deref())?}));
            ("POST", url, req)
        }
        Action::Fetch => {
            let url = url("fetch");
            let req = client.post(&url);
            ("POST", url, req)
        }
        Action::Import { file } => {
            if !file.metadata()?.is_file() {
                return Err("Diagnostic import requires a regular file".into());
            }
            let url = url("import");
            let req = client.post(&url).body(Body::new(File::open(file)?));
            ("POST", url, req)
        }
        Action::List { limit, offset } => {
            let url = url("inbox");
            let req = client.get(&url).query(
                &[("limit", limit.map(u32::from)), ("offset", offset)]
                    .into_iter()
                    .filter_map(|(key, val)| val.map(|val| (key, val)))
                    .collect::<Vec<_>>(),
            );
            ("GET", url, req)
        }
        Action::Query {
            id,
            since,
            until,
            contains,
            regex,
            label,
            limit,
            byte_limit,
        } => {
            let url = url(&format!("{id}/query"));
            let req = client.get(&url).query(&build_query_params(&QueryFilters {
                source: None,
                pid: None,
                since: since.as_deref(),
                until: until.as_deref(),
                contains: &contains,
                regex: regex.as_deref(),
                label: label.as_deref(),
                limit,
                byte_limit,
            }));
            ("GET", url, req)
        }
        Action::Delete { id } => {
            let url = url(&id.to_string());
            let req = client.delete(&url);
            ("DELETE", url, req)
        }
    };
    println!("{}", send_expect_json(method, &url, req)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipients_have_unambiguous_wire_names() {
        assert_eq!(
            destination("maintainer", None).unwrap(),
            json!({"kind":"maintainer"})
        );
        assert_eq!(
            destination("workspace:maintainer", None).unwrap(),
            json!({"kind":"workspace","workspace":"maintainer"})
        );
        assert_eq!(
            destination("receiver@paired", None).unwrap(),
            json!({"kind":"paired-workspace","workspace":"receiver","pairing":"paired","pairing_id":null})
        );
        assert_eq!(
            destination("receiver@paired", Some("original")).unwrap()["pairing_id"],
            "original"
        );
        assert!(destination("maintainer", Some("original")).is_err());
        for invalid in [
            "",
            "..",
            "@paired",
            "receiver@",
            "receiver@paired@extra",
            "../private",
        ] {
            assert!(destination(invalid, None).is_err(), "{invalid}");
        }
    }
}

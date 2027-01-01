use clap::ValueEnum;

use crate::http::{client as http_client, send_and_print};
use crate::workspace::{BoxError, Workspace};

/// The answer: the parent must act on this report now, or it need not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum WakeAnswer {
    Yes,
    No,
}

impl WakeAnswer {
    fn body(self, decision: bool) -> Result<serde_json::Value, BoxError> {
        match (self, decision) {
            (Self::Yes, true) => Ok(serde_json::json!({ "wake": true, "decision": true })),
            (Self::No, true) => Err("`--decision` requires `wake-parent yes`.".into()),
            (_, false) => Ok(serde_json::json!({ "wake": self == Self::Yes })),
        }
    }
}

pub(crate) fn cmd_wake_parent(
    ws: &Workspace,
    answer: WakeAnswer,
    decision: bool,
) -> Result<(), BoxError> {
    let body = answer.body(decision)?;
    let thread_id = std::env::var("LUCIDOS_THREAD_ID").map_err(|_| -> BoxError {
        "LUCIDOS_THREAD_ID is not set, so there is no thread whose report to decide on. \
         This subcommand only works from inside a Lucidos coding-agent session."
            .into()
    })?;
    let url = format!(
        "{}/api/v1/threads/{}/wake-decision",
        ws.base_url(),
        thread_id
    );
    send_and_print("POST", &url, http_client()?.post(&url).json(&body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        answer: WakeAnswer,
    }

    #[test]
    fn each_answer_posts_its_boolean() {
        assert_eq!(
            WakeAnswer::Yes.body(false).unwrap(),
            serde_json::json!({ "wake": true })
        );
        assert_eq!(
            WakeAnswer::No.body(false).unwrap(),
            serde_json::json!({ "wake": false })
        );
        assert_eq!(
            WakeAnswer::Yes.body(true).unwrap(),
            serde_json::json!({ "wake": true, "decision": true })
        );
        assert!(WakeAnswer::No.body(true).is_err());
    }

    #[test]
    fn the_bare_form_is_refused() {
        assert!(Cli::try_parse_from(["wake-parent"]).is_err());
        assert!(Cli::try_parse_from(["wake-parent", "maybe"]).is_err());
        assert_eq!(
            Cli::try_parse_from(["wake-parent", "no"]).unwrap().answer,
            WakeAnswer::No
        );
    }
}

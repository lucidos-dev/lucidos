use uuid::Uuid;

use super::{
    one_line, Action, Holder, Lifetime, PermissionCardText, PermissionChoice, RequestCard,
    RequestOption,
};

pub const CANCEL_METERED_BILLING_LABEL: &str = "Cancel";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MeteredBillingTarget {
    pub model: String,
    pub prior_provider: String,
    pub target_provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort_override: Option<String>,
}

impl MeteredBillingTarget {
    pub fn to_breadth(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub fn from_breadth(breadth: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(breadth)
    }
}

pub fn continue_on_metered_label(target_provider_label: &str) -> String {
    format!("Continue on {} (metered)", one_line(target_provider_label))
}

pub fn metered_billing_card(
    thread_id: Uuid,
    model_label: &str,
    prior_provider_label: &str,
    target_provider_label: &str,
    target: &MeteredBillingTarget,
) -> Result<RequestCard, serde_json::Error> {
    let model = one_line(model_label);
    let prior = one_line(prior_provider_label);
    let target_label = one_line(target_provider_label);
    let breadth = target.to_breadth()?;
    Ok(RequestCard {
        question: PermissionCardText::new(&format!(
            "This thread is pinned to {model}, which previously ran on {prior} (included in plan). \
             {prior} no longer serves this route, so resuming now will bill {target_label} (metered). \
             Continue on {target_label}, or cancel and pick another model?"
        ))
        .finish(None),
        header: "Metered billing",
        action: Action::ContinueOnMeteredBilling,
        breadth: Some(breadth),
        options: vec![
            RequestOption {
                label: continue_on_metered_label(&target_label),
                description: format!(
                    "Resume this thread on {model} billed through {target_label} (metered)."
                ),
                choice: PermissionChoice::grant(Lifetime::Once, Holder::Thread { thread_id }),
            },
            RequestOption {
                label: CANCEL_METERED_BILLING_LABEL.into(),
                description: "Cancel this turn without making a metered call. You can pick another \
                              model in the composer."
                    .into(),
                choice: PermissionChoice::Refuse,
            },
        ],
        batch: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metered_billing_card_matches_expected_copy_and_target_round_trip() {
        let thread_id = Uuid::new_v4();
        let target = MeteredBillingTarget {
            model: "gemini-3.8-flash".into(),
            prior_provider: "github-copilot".into(),
            target_provider: "vertex".into(),
            reasoning_effort_override: Some("high".into()),
        };
        let card = metered_billing_card(
            thread_id,
            "Gemini 3.8 Flash",
            "GitHub Copilot",
            "Vertex AI",
            &target,
        )
        .expect("card builds");
        assert_eq!(card.action, Action::ContinueOnMeteredBilling);
        assert_eq!(
            card.question,
            "**This thread is pinned to Gemini 3\\.8 Flash, which previously ran on GitHub Copilot (included in plan). GitHub Copilot no longer serves this route, so resuming now will bill Vertex AI (metered). Continue on Vertex AI, or cancel and pick another model?**\n"
        );
        assert_eq!(card.options.len(), 2);
        assert_eq!(card.options[0].label, "Continue on Vertex AI (metered)");
        assert_eq!(card.options[1].label, "Cancel");
        let parsed =
            MeteredBillingTarget::from_breadth(card.breadth.as_deref().expect("breadth")).unwrap();
        assert_eq!(parsed, target);
    }
}

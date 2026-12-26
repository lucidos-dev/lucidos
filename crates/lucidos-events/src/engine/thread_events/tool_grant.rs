#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AllowScope {
    Narrow,
    Broad,
    Session,
}

impl AllowScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Narrow => "narrow",
            Self::Broad => "broad",
            Self::Session => "session",
        }
    }

    /// A standing grant outlives its thread, so it can cover other threads' cards.
    pub const fn is_standing(self) -> bool {
        matches!(self, Self::Narrow | Self::Broad)
    }
}

/// The card whose standing grant resolved another waiting card.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CoveringGrant {
    pub thread_id: uuid::Uuid,
    /// The request id of a chat or coding-agent card, or the tool use id of a
    /// trigger card.
    pub card_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GrantOffer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broad: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narrow: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withheld: Option<OfferWithheld>,
    /// What the workspace floor matched, when `withheld` is
    /// [`OfferWithheld::UnprovenWorkspaceDestruction`]. Absent on older cards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor_concern: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OfferWithheld {
    SecretRead,
    StandingDenyUnavailable,
    StandingDenyUnavailableSecretRead,
    UnprovenWorkspaceDestruction,
}

pub const UNPROVEN_WORKSPACE_DESTRUCTION_NOTE: &str = "The command guard can’t rule out that this deletes a Lucidos workspace or its database. Review it before allowing it once.";

/// [`UNPROVEN_WORKSPACE_DESTRUCTION_NOTE`] naming what the floor matched. `{concern}`
/// is its one placeholder.
pub const UNPROVEN_WORKSPACE_DESTRUCTION_CONCERN_NOTE: &str = "The command guard can’t rule out that this deletes a Lucidos workspace or its database, because {concern}. Review it before allowing it once.";

impl OfferWithheld {
    pub fn standing_deny_unavailable(self) -> bool {
        matches!(
            self,
            Self::StandingDenyUnavailable | Self::StandingDenyUnavailableSecretRead
        )
    }
}

impl GrantOffer {
    pub fn withheld(reason: OfferWithheld) -> Self {
        Self {
            withheld: Some(reason),
            ..Self::default()
        }
    }

    /// The note an unproven workspace-floor card shows, or `None` for any other card.
    pub fn unproven_workspace_destruction_note(&self) -> Option<String> {
        (self.withheld == Some(OfferWithheld::UnprovenWorkspaceDestruction)).then(|| {
            match &self.floor_concern {
                Some(concern) => {
                    UNPROVEN_WORKSPACE_DESTRUCTION_CONCERN_NOTE.replace("{concern}", concern)
                }
                None => UNPROVEN_WORKSPACE_DESTRUCTION_NOTE.to_string(),
            }
        })
    }

    pub fn pattern(&self, scope: AllowScope) -> Option<&str> {
        match scope {
            AllowScope::Broad => self.broad.as_deref(),
            AllowScope::Narrow => self.narrow.as_deref(),
            AllowScope::Session => self.session.as_deref(),
        }
    }
}

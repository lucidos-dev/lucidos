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

/// What became of the lasting permission an answered card asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CardGrant {
    #[default]
    NotAsked,
    Saved(AllowScope),
    Unsaved(AllowScope),
}

impl CardGrant {
    pub const fn saved(self) -> Option<AllowScope> {
        match self {
            Self::Saved(scope) => Some(scope),
            Self::NotAsked | Self::Unsaved(_) => None,
        }
    }

    pub const fn unsaved(self) -> Option<AllowScope> {
        match self {
            Self::Unsaved(scope) => Some(scope),
            Self::NotAsked | Self::Saved(_) => None,
        }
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
    /// What the command may delete, in the words of [`MAY_DELETE_NOTE`], when
    /// `withheld` is [`OfferWithheld::UnprovenDestruction`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub may_delete: Option<String>,
    /// What an older engine matched, for
    /// [`OfferWithheld::UnprovenWorkspaceDestruction`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor_concern: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OfferWithheld {
    SecretRead,
    StandingDenyUnavailable,
    StandingDenyUnavailableSecretRead,
    UnprovenDestruction,
    /// Only stored cards have it.
    UnprovenWorkspaceDestruction,
}

/// The heading over a card raised because the command judge failed.
pub const JUDGE_FAILURE_NOTICE_TITLE: &str = "Command judge failed — asking you instead";

/// A card answered with a lasting permission that could not be saved.
pub const UNSAVED_GRANT_NOTE: &str =
    "Allowed once. The longer permission could not be saved, so Lucidos will ask again.";

pub const SECRET_READ_NOTE: &str =
    "This reads Lucidos's private files. No grant can cover that, so it can only be allowed once.";

pub const STANDING_DENY_UNAVAILABLE_NOTE: &str =
    "Couldn’t check Always deny rules. Review this command before allowing it once.";

pub const STANDING_DENY_UNAVAILABLE_SECRET_READ_NOTE: &str = "Couldn’t check Always deny rules. Review this command before allowing it once. This reads Lucidos’s private files.";

pub const UNPROVEN_WORKSPACE_DESTRUCTION_NOTE: &str = "The command guard can’t rule out that this deletes a Lucidos workspace or its database. Review it before allowing it once.";

/// [`UNPROVEN_WORKSPACE_DESTRUCTION_NOTE`] naming what the floor matched. `{concern}`
/// is its one placeholder.
pub const UNPROVEN_WORKSPACE_DESTRUCTION_CONCERN_NOTE: &str = "The command guard can’t rule out that this deletes a Lucidos workspace or its database, because {concern}. Review it before allowing it once.";

/// The note on a card for a command that may delete a workspace, the home folder
/// or the whole disk. `{target}` is its one placeholder.
pub const MAY_DELETE_NOTE: &str = "It may delete {target}.";

pub fn may_delete_note(target: &str) -> String {
    MAY_DELETE_NOTE.replace("{target}", target)
}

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

    /// The offer of a command that may delete `target`.
    pub fn may_delete(target: Option<String>) -> Self {
        Self {
            may_delete: target,
            ..Self::withheld(OfferWithheld::UnprovenDestruction)
        }
    }

    /// Why the card offers no lasting grant, or `None` when it withholds nothing.
    pub fn withheld_note(&self) -> Option<String> {
        if let Some(target) = &self.may_delete {
            return Some(may_delete_note(target));
        }
        Some(match (self.withheld?, &self.floor_concern) {
            (OfferWithheld::SecretRead, _) => SECRET_READ_NOTE.to_string(),
            (OfferWithheld::StandingDenyUnavailable, _) => {
                STANDING_DENY_UNAVAILABLE_NOTE.to_string()
            }
            (OfferWithheld::StandingDenyUnavailableSecretRead, _) => {
                STANDING_DENY_UNAVAILABLE_SECRET_READ_NOTE.to_string()
            }
            (OfferWithheld::UnprovenWorkspaceDestruction, Some(concern)) => {
                UNPROVEN_WORKSPACE_DESTRUCTION_CONCERN_NOTE.replace("{concern}", concern)
            }
            (OfferWithheld::UnprovenWorkspaceDestruction, None)
            | (OfferWithheld::UnprovenDestruction, _) => {
                UNPROVEN_WORKSPACE_DESTRUCTION_NOTE.to_string()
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

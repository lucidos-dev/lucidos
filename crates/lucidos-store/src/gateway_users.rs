use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub emails: Vec<String>,
    #[serde(default)]
    pub device_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayedUser {
    pub device_id: String,
    #[serde(alias = "operator_id")]
    pub user_id: String,
    pub name: String,
    pub via: String,
    #[serde(default)]
    pub emails: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserRef {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserListing {
    pub id: String,
    pub name: String,
    pub has_device: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSnapshot {
    #[serde(default, alias = "operators")]
    pub users: Vec<User>,
    #[serde(default)]
    pub relayed: Vec<RelayedUser>,
}

impl UserSnapshot {
    pub fn user_of_device(&self, device_id: &str) -> Option<UserRef> {
        if let Some(user) = self
            .users
            .iter()
            .find(|o| o.device_ids.iter().any(|d| d == device_id))
        {
            return Some(UserRef {
                id: user.id.clone(),
                name: user.name.clone(),
            });
        }
        let relayed = self.relayed.iter().find(|r| r.device_id == device_id)?;
        Some(UserRef {
            id: self.relayed_user_id(relayed).to_string(),
            name: self.relayed_display_name(relayed),
        })
    }

    /// INVARIANT: How a relayed user reads: the local name once merged by email, else
    /// their own name. The gateway label joins it, "Sam (A)", only when
    /// another distinct user holds the same name (trimmed, any case).
    /// `gateway_user_names.json` pins this rule for the frontend copy.
    fn relayed_display_name(&self, relayed: &RelayedUser) -> String {
        if let Some(local) = self.local_of_relayed(relayed) {
            return local.name.clone();
        }
        let key = |name: &str| name.trim().to_lowercase();
        let own = key(&relayed.name);
        let name = relayed.name.trim();
        let shared = self.users.iter().any(|o| key(&o.name) == own)
            || self.relayed.iter().any(|r| {
                r.user_id != relayed.user_id
                    && self.local_of_relayed(r).is_none()
                    && key(&r.name) == own
            });
        if shared {
            format!("{name} ({})", relayed.via)
        } else {
            name.to_string()
        }
    }

    fn local_of_relayed(&self, relayed: &RelayedUser) -> Option<&User> {
        let emails: std::collections::BTreeSet<String> = self
            .relayed
            .iter()
            .filter(|r| r.user_id == relayed.user_id)
            .flat_map(|r| r.emails.iter().map(|e| e.trim().to_lowercase()))
            .collect();
        self.users
            .iter()
            .find(|o| o.emails.iter().any(|e| emails.contains(&e.to_lowercase())))
    }

    fn relayed_user_id<'a>(&'a self, relayed: &'a RelayedUser) -> &'a str {
        self.local_of_relayed(relayed)
            .map_or(relayed.user_id.as_str(), |o| o.id.as_str())
    }

    pub fn canonical_user_id<'a>(&'a self, id: &'a str) -> &'a str {
        self.relayed
            .iter()
            .find(|r| r.user_id == id)
            .map_or(id, |r| self.relayed_user_id(r))
    }

    pub fn user_ids(&self) -> std::collections::BTreeSet<&str> {
        self.users
            .iter()
            .map(|o| o.id.as_str())
            .chain(self.relayed.iter().map(|r| self.relayed_user_id(r)))
            .collect()
    }

    pub fn user_of_email(&self, email: &str) -> Option<UserRef> {
        let email = email.trim().to_lowercase();
        self.users
            .iter()
            .find(|o| o.emails.iter().any(|e| e.to_lowercase() == email))
            .map(|o| UserRef {
                id: o.id.clone(),
                name: o.name.clone(),
            })
    }

    pub fn user_of_id(&self, user_id: &str) -> Option<UserRef> {
        if let Some(user) = self.users.iter().find(|o| o.id == user_id) {
            return Some(UserRef {
                id: user.id.clone(),
                name: user.name.clone(),
            });
        }
        let relayed = self
            .relayed
            .iter()
            .find(|r| self.relayed_user_id(r) == user_id)?;
        self.user_of_device(&relayed.device_id)
    }

    pub fn user_of_origin(
        &self,
        origin: &crate::engine::thread_events::MessageOrigin,
    ) -> Option<UserRef> {
        use crate::engine::thread_events::{EngineReason, MessageOrigin};
        match origin {
            MessageOrigin::Device { device_id } => self.user_of_device(device_id),
            MessageOrigin::Engine {
                reason:
                    EngineReason::Scheduler {
                        actor_email: Some(email),
                        ..
                    },
            } => self.user_of_email(email),
            _ => None,
        }
    }

    pub fn user_count(&self) -> usize {
        self.user_ids().len()
    }

    pub fn speaker_of_device(&self, device_id: Option<&str>) -> String {
        device_id
            .filter(|_| self.user_count() >= 2)
            .and_then(|id| self.user_of_device(id))
            .map_or_else(|| "User".to_string(), |o| o.name)
    }

    pub fn listings(&self) -> Vec<UserListing> {
        self.user_ids()
            .into_iter()
            .filter_map(|id| {
                let who = self.user_of_id(id)?;
                Some(UserListing {
                    has_device: !self.devices_of(id).is_empty(),
                    id: who.id,
                    name: who.name,
                })
            })
            .collect()
    }

    pub fn devices_of(&self, user_id: &str) -> Vec<&str> {
        let local = self
            .users
            .iter()
            .filter(|o| o.id == user_id)
            .flat_map(|o| o.device_ids.iter().map(String::as_str));
        let relayed = self
            .relayed
            .iter()
            .filter(|r| self.relayed_user_id(r) == user_id)
            .map(|r| r.device_id.as_str());
        local.chain(relayed).collect()
    }
}

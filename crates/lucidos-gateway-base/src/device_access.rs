use super::{auth, Directory};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Approval {
    Passkey,
    DesktopKey,
    None,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayFacts {
    pub approval: Option<Approval>,
    pub home_gateway_id: Option<String>,
    pub paired_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Tombstone {
    PairedHere { id: String },
    Relayed { id: String },
    PairingForgotten { pairing_id: String },
}

impl Tombstone {
    pub fn covers(&self, device_id: &str) -> bool {
        match self {
            Self::PairedHere { id } | Self::Relayed { id } => id == device_id,
            Self::PairingForgotten { pairing_id } => device_id
                .strip_prefix(pairing_id)
                .is_some_and(|suffix| suffix.starts_with(':')),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Access {
    PairedHere {
        paired_at: String,
        last_seen_at: String,
        stale: bool,
    },
    Relayed {
        pairing_id: String,
        pairing_label: String,
        native_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        paired_at: Option<String>,
        last_seen_at: String,
        stale: bool,
    },
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceAccess {
    pub id: String,
    pub name: Option<String>,
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access: Option<Access>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<Approval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_gateway_id: Option<String>,
}

impl Directory {
    pub(super) fn device_access(
        &self,
        id: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> DeviceAccess {
        let mut row = DeviceAccess {
            id: id.to_string(),
            name: self.device_names.get(id).cloned(),
            label: self.label_of(id).map(str::to_owned),
            ..Default::default()
        };
        if let Some(d) = self.devices.devices.iter().find(|d| d.id == id) {
            let stamp = d.last_seen_at.as_ref().unwrap_or(&d.paired_at);
            row.access = Some(Access::PairedHere {
                paired_at: d.paired_at.clone(),
                last_seen_at: stamp.clone(),
                stale: auth::is_stale(stamp, now),
            });
            row.approval = Some(if self.desktop_keys.contains(id) {
                Approval::DesktopKey
            } else {
                Approval::None
            });
        } else if let (Some(d), Some((stamp, facts)), Some((pairing, native))) = (
            self.relayed.iter().find(|r| r.device_id == id),
            self.relay_stamps.get(id),
            id.split_once(':'),
        ) {
            row.access = Some(Access::Relayed {
                pairing_id: pairing.into(),
                pairing_label: d.via.clone(),
                native_id: native.into(),
                paired_at: facts.paired_at.clone(),
                last_seen_at: stamp.clone(),
                stale: auth::is_stale(stamp, now),
            });
            row.approval = facts.approval;
            row.home_gateway_id.clone_from(&facts.home_gateway_id);
        }
        row
    }
}

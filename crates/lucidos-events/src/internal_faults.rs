use serde::{Deserialize, Serialize};

/// Wire-identical twin of `lucidos_diagnostic_log::fault::FaultKind`,
/// allowing `SystemEvent::InternalFaultRecorded` to stay at tier 0 without
/// depending on tier `-2` `lucidos-diagnostic-log`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FaultKind {
    Panic,
    TaskPanic,
    EngineCrash,
    BootFailure,
    #[serde(rename = "own-5xx")]
    Own5xx,
}

impl FaultKind {
    pub const ALL: [Self; 5] = [
        Self::Panic,
        Self::TaskPanic,
        Self::EngineCrash,
        Self::BootFailure,
        Self::Own5xx,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Panic => "panic",
            Self::TaskPanic => "task-panic",
            Self::EngineCrash => "engine-crash",
            Self::BootFailure => "boot-failure",
            Self::Own5xx => "own-5xx",
        }
    }
}

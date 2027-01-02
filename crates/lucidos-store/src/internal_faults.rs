pub use lucidos_diagnostic_log::fault::{FaultKind, Inbox};
use std::path::Path;
use std::sync::OnceLock;

pub fn to_wire_fault_kind(kind: FaultKind) -> lucidos_events::internal_faults::FaultKind {
    match kind {
        FaultKind::Panic => lucidos_events::internal_faults::FaultKind::Panic,
        FaultKind::TaskPanic => lucidos_events::internal_faults::FaultKind::TaskPanic,
        FaultKind::EngineCrash => lucidos_events::internal_faults::FaultKind::EngineCrash,
        FaultKind::BootFailure => lucidos_events::internal_faults::FaultKind::BootFailure,
        FaultKind::Own5xx => lucidos_events::internal_faults::FaultKind::Own5xx,
    }
}

static INBOX: OnceLock<Inbox> = OnceLock::new();

/// INVARIANT: Install before constructing the engine, so pre-DB panics survive too.
pub fn install(workspace: &Path) {
    if INBOX.set(Inbox::new(workspace)).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        record_pending(FaultKind::Panic);
        previous(info);
    }));
}

pub fn record_pending(kind: FaultKind) {
    if let Some(inbox) = INBOX.get() {
        if let Err(e) = inbox.record(kind) {
            crate::log_legacy!("[InternalFault] could not persist {}: {}", kind.as_str(), e);
        }
    }
}

#[cfg(test)]
mod wire_parity_tests {
    use super::{to_wire_fault_kind, FaultKind};

    #[test]
    fn wire_fault_kind_matches_diagnostic_log_fault_kind_one_to_one() {
        assert_eq!(
            FaultKind::ALL.len(),
            lucidos_events::internal_faults::FaultKind::ALL.len()
        );
        for (diag, wire) in FaultKind::ALL
            .into_iter()
            .zip(lucidos_events::internal_faults::FaultKind::ALL)
        {
            assert_eq!(to_wire_fault_kind(diag), wire);
            assert_eq!(diag.as_str(), wire.as_str());
            assert_eq!(
                serde_json::to_string(&diag).unwrap(),
                serde_json::to_string(&wire).unwrap()
            );
        }
    }
}

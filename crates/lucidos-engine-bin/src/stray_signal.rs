//! The engine ignores SIGTERM and records who sent it, as a persisted
//! `StraySignalReceived` event and a local diagnostic log line.

use lucidos_diagnostic_log::{private, Line, LogValue};
use lucidos_engine::engine::event_bus::{BusEvent, SystemEvent};
use lucidos_engine::engine::SharedEngine;
use lucidos_events::stray_signal as wire;
use lucidos_stray_signal::{Attributed, ChainOutcome, StraySignal, Watch};

/// Install the recording handler. From here on SIGTERM no longer stops the
/// engine. Records wait in the ring until `record_into` starts the consumer.
pub fn install() -> Option<&'static Watch> {
    match lucidos_stray_signal::install_sigterm() {
        Ok(watch) => Some(watch),
        Err(err) => {
            lucidos_engine::log!(
                "[Shutdown] Could not install the SIGTERM recorder: {}",
                err.kind()
            );
            None
        }
    }
}

pub fn record_into(engine: SharedEngine, watch: &'static Watch) {
    let runtime = tokio::runtime::Handle::current();
    let consumer = lucidos_stray_signal::spawn_consumer(watch, move |attributed| {
        lucidos_engine::typed_log_line("Shutdown", log_line(&attributed));
        let engine = engine.clone();
        runtime.spawn(async move {
            engine
                .event_bus
                .emit_or_log(
                    BusEvent::System(event(attributed.record)),
                    "[Shutdown] StraySignalReceived",
                )
                .await;
        });
    });
    if let Err(err) = consumer {
        lucidos_engine::log!(
            "[Shutdown] Could not start the SIGTERM recorder: {}",
            err.kind()
        );
    }
}

fn event(record: StraySignal) -> SystemEvent {
    SystemEvent::StraySignalReceived {
        signal: record.signal,
        sender_pid: record.sender_pid,
        sender_uid: record.sender_uid,
        chain: wire::SenderChain {
            outcome: match record.chain.outcome {
                ChainOutcome::Resolved => wire::ChainOutcome::Resolved,
                ChainOutcome::SenderGone => wire::ChainOutcome::SenderGone,
                ChainOutcome::LookupFailed => wire::ChainOutcome::LookupFailed,
            },
            hops: record
                .chain
                .hops
                .into_iter()
                .map(|hop| wire::ProcessHop {
                    pid: hop.pid,
                    parent_pid: hop.parent_pid,
                    uid: hop.uid,
                    exe: hop.exe,
                    name: hop.name,
                })
                .collect(),
        },
        overflow: record.overflow,
        wake_failures: record.wake_failures,
        merged_deliveries_possible: record.merged_deliveries_possible,
    }
}

struct Outcome(ChainOutcome);

impl LogValue for Outcome {}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Argv is a private value, so a maintainer bundle shows only its length.
fn log_line(attributed: &Attributed) -> Line {
    let record = &attributed.record;
    let hops = serde_json::to_string(&record.chain.hops).unwrap_or_default();
    let argv = attributed
        .argv
        .iter()
        .map(|hop| format!("{}: {}", hop.pid, hop.argv))
        .collect::<Vec<_>>()
        .join(" | ");
    lucidos_diagnostic_log::line!(
        "[Shutdown] Received SIGTERM: ignored. Use SIGUSR1 to stop, or SIGKILL to force. Sender pid {} uid {}, chain {}, overflow {}, wake failures {}, hops {}, argv {}",
        record.sender_pid,
        record.sender_uid,
        Outcome(record.chain.outcome),
        record.overflow,
        record.wake_failures,
        private(hops),
        private(argv),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_diagnostic_log::Destination;
    use lucidos_stray_signal::{HopArgv, ProcessHop, SenderChain};

    const OPAQUE: &str = "opaque-positional-4c1e";

    fn attributed() -> Attributed {
        Attributed {
            record: StraySignal {
                signal: "SIGTERM".into(),
                sender_pid: 4242,
                sender_uid: 501,
                chain: SenderChain {
                    outcome: ChainOutcome::Resolved,
                    hops: vec![
                        ProcessHop {
                            pid: 4242,
                            parent_pid: Some(17),
                            uid: Some(501),
                            exe: None,
                            name: Some("kill".into()),
                        },
                        ProcessHop {
                            pid: 17,
                            parent_pid: Some(1),
                            uid: Some(501),
                            exe: Some("/usr/bin/sweeper".into()),
                            name: Some("sweeper".into()),
                        },
                    ],
                },
                overflow: 0,
                wake_failures: 0,
                merged_deliveries_possible: false,
            },
            argv: vec![HopArgv {
                pid: 17,
                argv: format!("sweeper {OPAQUE}"),
            }],
        }
    }

    #[test]
    fn argv_stays_in_the_owner_log_and_out_of_the_event_and_bundle() {
        let attributed = attributed();
        let line = log_line(&attributed);
        assert!(line.render(Destination::Owner).contains(OPAQUE));
        let maintainer = line.render(Destination::Maintainer);
        assert!(!maintainer.contains(OPAQUE));
        assert!(maintainer.contains("4242"));
        assert!(maintainer.contains("resolved"));
        let payload = event(attributed.record).to_payload().to_string();
        assert!(!payload.contains(OPAQUE));
        assert!(payload.contains("sweeper"));
    }

    #[test]
    fn the_event_chain_matches_the_recorder_wire() {
        let record = attributed().record;
        let recorder = serde_json::to_value(&record.chain).unwrap();
        let SystemEvent::StraySignalReceived { chain, .. } = event(record) else {
            unreachable!("event() builds StraySignalReceived");
        };
        assert_eq!(serde_json::to_value(&chain).unwrap(), recorder);
        for outcome in [
            ChainOutcome::Resolved,
            ChainOutcome::SenderGone,
            ChainOutcome::LookupFailed,
        ] {
            let mut record = attributed().record;
            record.chain.outcome = outcome;
            let expected = serde_json::to_value(outcome).unwrap();
            let SystemEvent::StraySignalReceived { chain, .. } = event(record) else {
                unreachable!("event() builds StraySignalReceived");
            };
            assert_eq!(serde_json::to_value(chain.outcome).unwrap(), expected);
            assert_eq!(expected.as_str(), Some(outcome.to_string().as_str()));
        }
    }

    #[test]
    fn the_event_is_persisted_under_the_engine_aggregate() {
        let event = event(attributed().record);
        assert!(event.is_persisted());
        assert_eq!(event.event_type(), "StraySignalReceived");
        assert_eq!(event.aggregate(), "engine");
    }
}

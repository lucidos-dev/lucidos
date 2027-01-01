//! The gateway ignores SIGTERM and logs who sent it.
//!
//! INVARIANT: The gateway's log is readable across team workspaces
//! (ADR 0806), so its record holds the per-hop allowlist and never argv.

use lucidos_diagnostic_log::{private, Line, LogValue};
use lucidos_stray_signal::{ChainOutcome, StraySignal};

pub fn install() {
    let watch = match lucidos_stray_signal::install_sigterm() {
        Ok(watch) => watch,
        Err(err) => {
            lucidos_gateway_base::log!(
                "[Gateway] Could not install the SIGTERM recorder: {}",
                err.kind()
            );
            return;
        }
    };
    let consumer = lucidos_stray_signal::spawn_consumer(watch, |attributed| {
        lucidos_gateway_base::diagnostic_log::typed(log_line(&attributed.record));
    });
    if let Err(err) = consumer {
        lucidos_gateway_base::log!(
            "[Gateway] Could not start the SIGTERM recorder: {}",
            err.kind()
        );
    }
}

struct Outcome(ChainOutcome);

impl LogValue for Outcome {}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

fn log_line(record: &StraySignal) -> Line {
    let hops = serde_json::to_string(&record.chain.hops).unwrap_or_default();
    lucidos_diagnostic_log::line!(
        "[Gateway] SIGTERM ignored, use SIGUSR1 to stop. Sender pid {} uid {}, chain {}, overflow {}, wake failures {}, hops {}",
        record.sender_pid,
        record.sender_uid,
        Outcome(record.chain.outcome),
        record.overflow,
        record.wake_failures,
        private(hops),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucidos_diagnostic_log::Destination;
    use lucidos_stray_signal::{Attributed, HopArgv, ProcessHop, SenderChain};

    const OPAQUE: &str = "opaque-positional-9b27";

    #[test]
    fn the_gateway_record_holds_the_allowlist_and_no_argv() {
        let attributed = Attributed {
            record: StraySignal {
                signal: "SIGTERM".into(),
                sender_pid: 4242,
                sender_uid: 501,
                chain: SenderChain {
                    outcome: ChainOutcome::SenderGone,
                    hops: vec![ProcessHop {
                        pid: 4242,
                        parent_pid: None,
                        uid: Some(501),
                        exe: None,
                        name: Some("pkill".into()),
                    }],
                },
                overflow: 2,
                wake_failures: 0,
                merged_deliveries_possible: true,
            },
            argv: vec![HopArgv {
                pid: 4242,
                argv: format!("pkill {OPAQUE}"),
            }],
        };
        let owner = log_line(&attributed.record).render(Destination::Owner);
        assert!(!owner.contains(OPAQUE));
        assert!(owner.contains("pkill"));
        assert!(owner.contains("sender_gone"));
        assert!(owner.contains("overflow 2"));
    }
}

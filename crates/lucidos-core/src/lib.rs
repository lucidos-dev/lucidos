#![deny(clippy::print_stdout, clippy::print_stderr)]

pub use lucidos_events::{providers_settings, restore_floor_sql};

#[macro_export]
macro_rules! log {
    (@$label:ident, $($arg:tt)*) => {
        $crate::typed_log_line(stringify!($label), ::lucidos_diagnostic_log::line!($($arg)*))
    };
    ($($arg:tt)*) => {
        $crate::typed_log_line($crate::module_label(module_path!()), ::lucidos_diagnostic_log::line!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_legacy {
    (@$label:ident, $($arg:tt)*) => {
        $crate::log_line(stringify!($label), format!($($arg)*))
    };
    ($($arg:tt)*) => {
        $crate::log_line($crate::module_label(module_path!()), format!($($arg)*))
    };
}

pub use lucidos_store::{
    boot_failure, boot_report, diagnostic_log, gateway_auth, gateway_devices, log_line, log_stamp,
    module_label, net_config, paths, runtime, typed_log_line,
};

pub use lucidos_events::capability_manifest;
pub mod core;
pub mod diagnostic_bundles;
pub mod engine;
pub use lucidos_events::engine_runtime;
pub mod gateway_users;
pub mod internal_faults;
pub mod ports;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support;

#[cfg(any(test, feature = "test-support"))]
pub use axum;
pub use libc;
pub use lucidos_gateway_constants;
pub use lucidos_home::programs;
pub use lucidos_local_token;
pub use lucidos_tailscale;

#[cfg(test)]
mod boot_report_wire_parity_tests {
    #[test]
    fn gateway_restart_span_matches_gateway_stamp_wire() {
        assert_eq!(
            lucidos_events::boot_report::ENGINE_RESTART_SPAN_ENV,
            lucidos_gateway_stamp::restart_span::ENGINE_RESTART_SPAN_ENV,
        );
        let stamp = lucidos_gateway_stamp::restart_span::GatewayRestartSpan {
            requested_at_ms: 100,
            reload_scheduled_at_ms: Some(101),
            exec_attempted_at_ms: Some(102),
            sigusr1_at_ms: Some(103),
            accepted_at_ms: Some(104),
            spawn_requested_at_ms: Some(105),
        };
        let wire = serde_json::to_value(&stamp).unwrap();
        let events: lucidos_events::boot_report::GatewayRestartSpan =
            serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&events).unwrap(), wire);

        let minimal = lucidos_gateway_stamp::restart_span::GatewayRestartSpan {
            requested_at_ms: 200,
            ..Default::default()
        };
        let minimal_wire = serde_json::to_value(&minimal).unwrap();
        let minimal_events: lucidos_events::boot_report::GatewayRestartSpan =
            serde_json::from_value(minimal_wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&minimal_events).unwrap(), minimal_wire);
    }
}

#[cfg(test)]
mod boot_failure_gateway_tests {
    type Seen = std::sync::Arc<std::sync::Mutex<Option<String>>>;

    fn stub_gateway(status: axum::http::StatusCode) -> (String, Seen) {
        let seen: Seen = Default::default();
        let record = seen.clone();
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let record = record.clone();
            async move {
                *record.lock().unwrap() = Some(format!("POST {} {body}", uri.path()));
                status
            }
        });
        let port = lucidos_local_token::test_support::serve_https(app).port();
        (port.to_string(), seen)
    }

    #[tokio::test]
    async fn post_reaches_the_gateway_before_returning() {
        let (port, seen) = stub_gateway(axum::http::StatusCode::NO_CONTENT);
        crate::boot_failure::post_failure(&port, "ws-id", "database is newer").await;
        let request = seen.lock().unwrap().clone().unwrap_or_default();
        assert!(
            request.contains("POST /~/api/v1/control/workspaces/ws-id/boot-failure"),
            "{request}"
        );
        assert!(request.contains("database is newer"), "{request}");
    }

    #[tokio::test]
    async fn older_gateway_404_is_tolerated() {
        let (port, seen) = stub_gateway(axum::http::StatusCode::NOT_FOUND);
        crate::boot_failure::post_failure(&port, "ws-id", "database is newer").await;
        let request = seen.lock().unwrap().clone().unwrap_or_default();
        assert!(request.contains("boot-failure"), "{request}");
    }
}

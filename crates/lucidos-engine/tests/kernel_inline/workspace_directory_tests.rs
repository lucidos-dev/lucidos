pub use super::*;

mod tests {
    use super::*;
    use crate::engine::gateway_control::test_support::stand_in_gateway;

    #[test]
    fn a_row_carries_only_the_projected_fields() {
        let listing = r#"{"workspaces":[{
            "id":"dev","name":"development","path":"/home/user/workspaces/dev",
            "port":5173,"health":"healthy","autostart":true,
            "origin":"demo","machine_made":true,
            "last_error":"boom","unread_count":4,
            "last_successful_backup":{"at":null,"stale":true,"configured":false}
        }]}"#;
        let rows = project(listing).unwrap();
        let wire = serde_json::to_value(&rows).unwrap();
        assert_eq!(
            wire,
            serde_json::json!([{
                "id": "dev",
                "name": "development",
                "path": "/home/user/workspaces/dev",
                "port": 5173,
                "health": "healthy",
                "autostart": true,
                "origin": "demo",
                "machine_made": true,
            }])
        );
    }

    #[test]
    fn a_listing_we_cannot_read_is_an_error() {
        for body in ["", "not json", "{}", r#"{"workspaces":[{"name":"dev"}]}"#] {
            assert!(project(body).is_err(), "body: {body:?}");
        }
    }

    #[tokio::test]
    async fn reaches_the_gateway_over_loopback() {
        let port = stand_in_gateway(
            r#"{"workspaces":[{"id":"dev","name":"dev","path":"/home/user/workspaces/dev",
                "port":5173,"health":"booting","autostart":false}]}"#,
            StatusCode::OK,
        )
        .await;
        let rows = list_from_gateway(&port.to_string(), GATEWAY_DEADLINE)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].health, "booting");
        assert_eq!(rows[0].origin, "unknown");
        assert!(!rows[0].machine_made);
    }

    #[tokio::test]
    async fn a_refusing_or_absent_gateway_is_an_error_not_an_empty_list() {
        let refusing = stand_in_gateway("nope", StatusCode::FORBIDDEN).await;
        let err = list_from_gateway(&refusing.to_string(), GATEWAY_DEADLINE)
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_GATEWAY);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let absent = listener.local_addr().expect("local addr").port();
        drop(listener);
        let err = list_from_gateway(&absent.to_string(), GATEWAY_DEADLINE)
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_GATEWAY);
    }
}

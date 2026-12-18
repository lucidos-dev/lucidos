pub use super::*;

mod tests {
    use super::*;

    #[test]
    fn parse_sidecar_happy_path() {
        let json = r#"{"old_pid":8562,"exit_code":9,"died_at":"2026-05-21T02:34:37Z","supervisor_pid":1234}"#;
        let info = parse_sidecar(json).expect("must parse");
        assert_eq!(info.old_pid, 8562);
        assert_eq!(info.exit_code, 9);
        assert_eq!(info.supervisor_pid, 1234);
        assert_eq!(info.died_at.to_rfc3339(), "2026-05-21T02:34:37+00:00");
    }

    #[test]
    fn parse_sidecar_rejects_malformed_json() {
        assert!(parse_sidecar("not json").is_err());
    }

    #[test]
    fn parse_sidecar_rejects_missing_field() {
        let json = r#"{"old_pid":1,"died_at":"2026-05-21T02:34:37Z","supervisor_pid":2}"#;
        assert!(parse_sidecar(json).is_err());
    }

    #[test]
    fn take_sidecar_absent_returns_none() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        assert!(take_sidecar(dir.path()).is_none());
    }

    #[test]
    fn take_sidecar_reads_and_deletes() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let lucidos_dir = dir.path().join(".lucidos");
        std::fs::create_dir_all(&lucidos_dir).expect("mkdir");
        let path = lucidos_dir.join(SIDECAR_FILENAME);
        std::fs::write(
            &path,
            r#"{"old_pid":42,"exit_code":137,"died_at":"2026-05-21T02:34:37Z","supervisor_pid":99}"#,
        )
        .expect("write");

        let info = take_sidecar(dir.path()).expect("must parse");
        assert_eq!(info.old_pid, 42);
        assert_eq!(info.exit_code, 137);
        assert!(!path.exists(), "sidecar must be deleted after read");
    }

    #[test]
    fn take_sidecar_malformed_logs_and_returns_none() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let lucidos_dir = dir.path().join(".lucidos");
        std::fs::create_dir_all(&lucidos_dir).expect("mkdir");
        let path = lucidos_dir.join(SIDECAR_FILENAME);
        std::fs::write(&path, "{not json").expect("write");

        assert!(take_sidecar(dir.path()).is_none());
        assert!(!path.exists(), "malformed sidecar must still be deleted");
    }
}

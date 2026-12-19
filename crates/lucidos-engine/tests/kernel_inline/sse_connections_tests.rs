pub use super::*;

mod tests {
    use super::*;

    #[test]
    fn connect_increments_and_drop_decrements() {
        let counter = SseConnectionCounter::new();
        assert_eq!(counter.count(), 0);
        let g1 = counter.connect();
        assert_eq!(counter.count(), 1);
        let g2 = counter.connect();
        assert_eq!(counter.count(), 2);
        drop(g1);
        assert_eq!(
            counter.count(),
            1,
            "dropping one connection decrements by one"
        );
        drop(g2);
        assert_eq!(
            counter.count(),
            0,
            "dropping the last connection returns to zero"
        );
    }

    #[test]
    fn clones_share_the_same_count() {
        let counter = SseConnectionCounter::new();
        let fanout_view = counter.clone();
        let _g = counter.connect();
        assert_eq!(fanout_view.count(), 1);
    }
}

pub use super::*;

mod tests {
    use super::*;

    const PHONE: &str = "owners-phone";

    fn call(thread_id: Uuid) -> SocketTarget {
        SocketTarget::Call { thread_id }
    }

    #[test]
    fn an_expired_ticket_is_refused() {
        let tickets = SocketTickets::new();
        let home = Uuid::new_v4();
        let ticket = tickets.mint(PHONE, call(home), None).expect("a ticket");
        tickets
            .inner
            .lock()
            .expect("the store")
            .get_mut(&ticket)
            .expect("the entry")
            .expires_at = Instant::now() - Duration::from_secs(1);
        assert_eq!(tickets.peek_device(&ticket, None), None);
        assert_eq!(tickets.redeem(&ticket, call(home), None), None);
    }
}

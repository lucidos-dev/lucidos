pub use super::*;

mod tests {
    use super::*;

    #[test]
    fn batches_reject_empty_items_and_enforce_the_limit() {
        for raw in ["", " ", ",x", "x,,y", "x,"] {
            assert_eq!(
                parse_list("items", raw).unwrap_err().0,
                StatusCode::BAD_REQUEST
            );
        }
        let max = ["x"; MAX_BATCH_ITEMS].join(",");
        assert_eq!(parse_list("items", &max).unwrap().len(), MAX_BATCH_ITEMS);
        assert_eq!(
            parse_list("items", &(max + ",x")).unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn ids_reject_a_malformed_member() {
        let id = Uuid::nil();
        assert_eq!(
            parse_ids("ids", &format!(" {id}, {id} ")).unwrap(),
            [id, id]
        );
        assert_eq!(
            parse_ids("ids", &format!("{id},bad")).unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn single_and_batch_are_mutually_exclusive() {
        assert!(exclusive("single", true, "batch", false).is_ok());
        assert!(exclusive("single", false, "batch", true).is_ok());
        assert_eq!(
            exclusive("single", true, "batch", true).unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
    }
}

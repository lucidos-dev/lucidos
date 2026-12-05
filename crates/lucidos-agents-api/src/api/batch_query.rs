use axum::http::StatusCode;
use uuid::Uuid;

type QueryError = (StatusCode, String);

const MAX_BATCH_ITEMS: usize = 100;

fn bad_request(message: String) -> QueryError {
    (StatusCode::BAD_REQUEST, message)
}

pub(super) fn parse_list<'a>(name: &str, raw: &'a str) -> Result<Vec<&'a str>, QueryError> {
    let values: Vec<_> = raw
        .split(',')
        .take(MAX_BATCH_ITEMS + 1)
        .map(str::trim)
        .collect();
    if values.len() > MAX_BATCH_ITEMS || values.contains(&"") {
        return Err(bad_request(format!(
            "{name} requires 1 to {MAX_BATCH_ITEMS} non-empty comma-separated items"
        )));
    }
    Ok(values)
}

pub(super) fn parse_ids(name: &str, raw: &str) -> Result<Vec<Uuid>, QueryError> {
    parse_list(name, raw)?
        .into_iter()
        .map(|value| {
            value
                .parse()
                .map_err(|_| bad_request(format!("Invalid UUID in {name}: {value}")))
        })
        .collect()
}

pub(super) fn exclusive(
    single: &str,
    single_present: bool,
    batch: &str,
    batch_present: bool,
) -> Result<(), QueryError> {
    if single_present && batch_present {
        return Err(bad_request(format!(
            "{single} and {batch} are mutually exclusive"
        )));
    }
    Ok(())
}

#[cfg(test)]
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

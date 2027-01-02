use axum::http::StatusCode;
use uuid::Uuid;

type QueryError = (StatusCode, String);

#[doc(hidden)]
pub const MAX_BATCH_ITEMS: usize = 100;

fn bad_request(message: String) -> QueryError {
    (StatusCode::BAD_REQUEST, message)
}

pub fn parse_list<'a>(name: &str, raw: &'a str) -> Result<Vec<&'a str>, QueryError> {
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

pub fn parse_ids(name: &str, raw: &str) -> Result<Vec<Uuid>, QueryError> {
    parse_list(name, raw)?
        .into_iter()
        .map(|value| {
            value
                .parse()
                .map_err(|_| bad_request(format!("Invalid UUID in {name}: {value}")))
        })
        .collect()
}

pub fn exclusive(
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

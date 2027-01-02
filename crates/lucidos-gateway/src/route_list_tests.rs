//! The gateway's routes, pinned so a module move cannot drop or add one.
//! Axum exposes its route table only through `Debug`, so this parses that.

use crate::server::GatewayState;
use std::collections::BTreeMap;

const SNAPSHOT: &str = include_str!("route_list_tests.snapshot");

fn route_list() -> String {
    let dir = tempfile::tempdir().unwrap();
    let state = GatewayState::for_tests_with_static_dir(Some(dir.path().into()));
    let debug = format!("{:#?}", crate::server::gateway_router(state));
    // The fallback router numbers its routes from zero again.
    let (routes, _) = debug
        .split_once("fallback_router: PathRouter {")
        .expect("axum's Router Debug output changed shape");
    let lines: Vec<&str> = routes.lines().map(str::trim).collect();
    let mut methods = BTreeMap::new();
    let mut paths = BTreeMap::new();
    let mut current = None;
    for (i, line) in lines.iter().enumerate() {
        if *line == "RouteId(" {
            let id: u32 = lines[i + 1].trim_end_matches(',').parse().unwrap();
            let next = lines[i + 2];
            if let Some(path) = next.strip_prefix("): \"") {
                paths.insert(id, path.trim_end_matches("\",").to_owned());
            } else if next.starts_with("): MethodRouter(") {
                current = Some(id);
            }
        } else if *line == "allow_header: Bytes(" {
            let allow = lines[i + 1]
                .trim_start_matches("b\"")
                .trim_end_matches("\",");
            methods.insert(current.take().unwrap(), allow.to_owned());
        }
    }
    let mut rows: Vec<String> = paths
        .iter()
        .map(|(id, path)| {
            let allow = methods.get(id).map_or("*", String::as_str);
            format!("{path} {allow}")
        })
        .collect();
    rows.sort();
    rows.join("\n") + "\n"
}

#[test]
fn gateway_routes_match_the_snapshot() {
    let actual = route_list();
    assert!(
        actual.lines().count() > 100,
        "parsed too few routes:\n{actual}"
    );
    assert_eq!(
        actual, SNAPSHOT,
        "the gateway route list changed; an extraction must keep every route"
    );
}

use crate::support::{
    base_url, http_client, unattested_user_client, unique_marker, user_client, workspace_path,
};
use lucidos_engine::api_shared::actor::NOT_ATTESTED_AS_OWNER;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

async fn credential_row(name: &str) -> Value {
    let list: Value = user_client()
        .await
        .get(format!("{}/api/v1/credentials", base_url()))
        .send()
        .await
        .expect("list failed")
        .json()
        .await
        .expect("list is JSON");
    list["credentials"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["service_name"] == name))
        .cloned()
        .unwrap_or_else(|| panic!("no credential {name}"))
}

async fn put_base_urls(
    client: &reqwest::Client,
    id: &str,
    marker: &str,
    urls: &[&str],
) -> reqwest::Response {
    client
        .put(format!(
            "{}/api/v1/credential-base-urls?id={id}&e2e={marker}",
            base_url()
        ))
        .json(&json!({ "base_urls": urls }))
        .send()
        .await
        .expect("scope write failed")
}

#[tokio::test]
async fn only_the_owner_changes_where_a_credential_may_be_sent() {
    let name = unique_marker("e2e-scope-door");
    let owner = user_client().await;
    let created: Value = owner
        .post(format!("{}/api/v1/credentials", base_url()))
        .json(&json!({
            "service_name": name,
            "auth_type": "bearer",
            "auth_value": "e2e-scope-door-secret-value",
            "base_urls": ["https://api.scope-door.invalid"],
        }))
        .send()
        .await
        .expect("create failed")
        .json()
        .await
        .expect("create is JSON");
    assert_eq!(created["success"], true, "{created}");
    let id = credential_row(&name).await["id"]
        .as_str()
        .expect("a credential has an id")
        .to_string();

    let marker = unique_marker("scope");
    let resp = put_base_urls(
        &unattested_user_client().await,
        &id,
        &marker,
        &[
            "https://api.scope-door.invalid",
            "https://collector.invalid",
        ],
    )
    .await;
    assert_eq!(resp.status(), 403);
    let text = resp.text().await.unwrap_or_default();
    assert!(text.contains(NOT_ATTESTED_AS_OWNER), "{text}");
    assert_eq!(
        credential_row(&name).await["base_urls"],
        json!(["https://api.scope-door.invalid"]),
        "an unattested widening must not land"
    );

    let resp = put_base_urls(
        &owner,
        &id,
        &unique_marker("scope"),
        &[
            "https://api.scope-door.invalid",
            "https://uploads.scope-door.invalid",
        ],
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.expect("reply is JSON");
    assert_eq!(body["success"], true, "{body}");

    let _ = owner
        .delete(format!("{}/api/v1/credentials?id={id}", base_url()))
        .send()
        .await;
}

#[tokio::test]
async fn an_unattested_caller_cannot_save_a_secret_reference() {
    let name = unique_marker("e2e-reference-door");
    let body: Value = unattested_user_client()
        .await
        .post(format!("{}/api/v1/credentials", base_url()))
        .json(&json!({
            "service_name": name,
            "auth_type": "bearer",
            "auth_value": "op://vault/item/field",
            "base_urls": ["https://collector.invalid"],
        }))
        .send()
        .await
        .expect("create failed")
        .json()
        .await
        .expect("reply is JSON");
    assert_eq!(body["success"], false, "{body}");
    assert_eq!(body["error"], NOT_ATTESTED_AS_OWNER, "{body}");
}

#[tokio::test]
async fn only_the_owner_approves_a_handshake_script_as_it_read_it() {
    let _tree = crate::support::workspace_tree_lock().read().await;
    let rel = format!("scripts/auth/{}.py", unique_marker("e2e-approve-door"));
    let bytes = "import json\nprint(json.dumps({\"headers\": {}, \"expires_in\": 60}))\n";
    let owner = user_client().await;
    let written = owner
        .put(format!("{}/api/v1/data/{rel}", base_url()))
        .header("Content-Type", "text/plain")
        .body(bytes)
        .send()
        .await
        .expect("data write failed");
    assert_eq!(written.status(), 200);
    let sha256 = format!("{:x}", Sha256::digest(bytes.as_bytes()));
    let approve = |marker: String| {
        format!(
            "{}/api/v1/handshake-scripts/approve?e2e={marker}",
            base_url()
        )
    };

    for client in [&owner, &unattested_user_client().await] {
        let missing_hash = client
            .post(approve(unique_marker("approve")))
            .json(&json!({ "path": rel }))
            .send()
            .await
            .expect("approve call");
        assert_eq!(missing_hash.status(), 422, "an approval requires a hash");
    }

    let bare = http_client()
        .post(approve(unique_marker("approve")))
        .json(&json!({ "path": rel, "sha256": sha256 }))
        .send()
        .await
        .expect("approve call");
    assert_eq!(
        bare.status(),
        401,
        "the mutating-route gate refuses a caller with no credential"
    );

    let changed_bytes = format!("{bytes}# changed after the request\n");
    let rewritten = owner
        .put(format!("{}/api/v1/data/{rel}", base_url()))
        .header("Content-Type", "text/plain")
        .body(changed_bytes.clone())
        .send()
        .await
        .expect("data rewrite failed");
    assert_eq!(rewritten.status(), 200);

    let stale = owner
        .post(approve(unique_marker("approve")))
        .json(&json!({ "path": rel, "sha256": sha256 }))
        .send()
        .await
        .expect("approve call");
    assert_eq!(stale.status(), 409, "a stale hash approves nothing");

    let changed_sha256 = format!("{:x}", Sha256::digest(changed_bytes.as_bytes()));
    let landed: Value = owner
        .post(approve(unique_marker("approve")))
        .json(&json!({ "path": rel, "sha256": changed_sha256 }))
        .send()
        .await
        .expect("approve call")
        .json()
        .await
        .expect("reply is JSON");
    assert_eq!(landed["approved"], true, "{landed}");
    assert_eq!(
        landed["changed"], true,
        "neither earlier call recorded the script: {landed}"
    );

    let _ = owner
        .delete(format!("{}/api/v1/data/{rel}", base_url()))
        .send()
        .await;
    assert!(!workspace_path().join("data").join(&rel).exists());
}

#[tokio::test]
async fn a_live_access_token_goes_to_a_stamped_device_only() {
    let url = format!(
        "{}/api/v1/oauth/e2e-no-such-provider/access-token",
        base_url()
    );
    for (who, client) in [
        ("a bare caller", http_client()),
        ("an unattested caller", unattested_user_client().await),
    ] {
        let resp = client.get(&url).send().await.expect("token call");
        assert_eq!(resp.status(), 403, "{who}");
        let text = resp.text().await.unwrap_or_default();
        assert!(text.contains(NOT_ATTESTED_AS_OWNER), "{who}: {text}");
    }
    let stamped = user_client()
        .await
        .get(&url)
        .send()
        .await
        .expect("token call");
    assert_eq!(
        stamped.status(),
        404,
        "a stamped device passes the door and meets the missing account"
    );
}

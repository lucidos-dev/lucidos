use crate::http::{client, send_expect_json};
use crate::workspace::{BoxError, Workspace};

fn fetch_credentials(
    ws: &Workspace,
    name: Option<&str>,
) -> Result<Vec<serde_json::Value>, BoxError> {
    let url = format!("{}/api/v1/credentials", ws.base_url());
    let parsed = send_expect_json("GET", &url, client()?.get(&url))?;
    Ok(parsed["credentials"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|c| name.is_none_or(|n| c["service_name"] == n))
        .collect())
}

fn field<'a>(row: &'a serde_json::Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or("?")
}

fn base_urls_of(row: &serde_json::Value) -> Vec<&str> {
    row["base_urls"]
        .as_array()
        .map(|urls| urls.iter().filter_map(|u| u.as_str()).collect())
        .unwrap_or_default()
}

pub(crate) fn cmd_list(ws: &Workspace, name: Option<&str>, json: bool) -> Result<(), BoxError> {
    let rows = fetch_credentials(ws, name)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    if rows.is_empty() {
        match name {
            Some(n) => println!("No credential is named {}.", n),
            None => println!("No credentials are stored."),
        }
        return Ok(());
    }
    let grants = fetch_raw_grants(ws)?;
    for row in &rows {
        let urls = base_urls_of(row);
        let scope = match urls.is_empty() {
            true => "(no base URL, so it is sent nowhere)".to_string(),
            false => urls.join("  "),
        };
        println!(
            "{:<24} {:<16} {}",
            field(row, "service_name"),
            field(row, "auth_type"),
            scope
        );
        if let Some(hint) = transport_hint(row, &urls) {
            println!("    {hint}");
        }
        let names = env_var_names_of(row);
        if !names.is_empty() {
            println!("    names: {}", names.join(" "));
        }
        print_raw_grants(&grants, |target| target["credential_id"] == row["id"]);
    }
    if name.is_none() {
        print_oauth_accounts(ws, &grants)?;
    }
    Ok(())
}

fn fetch_raw_grants(ws: &Workspace) -> Result<Vec<serde_json::Value>, BoxError> {
    let url = format!("{}/api/v1/raw-credential-grants", ws.base_url());
    let parsed = send_expect_json("GET", &url, client()?.get(&url))?;
    Ok(parsed["grants"].as_array().cloned().unwrap_or_default())
}

fn print_raw_grants(grants: &[serde_json::Value], is_target: impl Fn(&serde_json::Value) -> bool) {
    for grant in grants.iter().filter(|grant| is_target(&grant["target"])) {
        let subject = match grant["subject"]["kind"].as_str() {
            Some("app") => format!(
                "app {}",
                grant["app_name"]
                    .as_str()
                    .unwrap_or_else(|| field(&grant["subject"], "app_id"))
            ),
            _ => continue,
        };
        println!("    raw: {subject} (granted)");
    }
}

pub(crate) fn cmd_raw_uses(ws: &Workspace, json: bool) -> Result<(), BoxError> {
    let url = format!("{}/api/v1/raw-credential-uses", ws.base_url());
    let parsed = send_expect_json("GET", &url, client()?.get(&url))?;
    let uses = parsed["uses"].as_array().cloned().unwrap_or_default();
    if json {
        println!("{}", serde_json::to_string_pretty(&uses)?);
        return Ok(());
    }
    if uses.is_empty() {
        println!("No workspace script reads a credential's plain value.");
        return Ok(());
    }
    for raw_use in &uses {
        let names: Vec<&str> = raw_use["names"]
            .as_array()
            .map(|names| names.iter().filter_map(|n| n.as_str()).collect())
            .unwrap_or_default();
        let state = "unsupported";
        println!(
            "{:<48} {:<20} {:<12} {}",
            field(raw_use, "path"),
            field(raw_use, "label"),
            state,
            names.join(" ")
        );
    }
    Ok(())
}

fn print_oauth_accounts(ws: &Workspace, grants: &[serde_json::Value]) -> Result<(), BoxError> {
    let accounts_url = format!("{}/api/v1/oauth/accounts", ws.base_url());
    let accounts = send_expect_json("GET", &accounts_url, client()?.get(&accounts_url))?;
    let accounts = accounts["accounts"].as_array().cloned().unwrap_or_default();
    if accounts.is_empty() {
        return Ok(());
    }
    let providers_url = format!("{}/api/v1/oauth/known-providers", ws.base_url());
    let providers = send_expect_json("GET", &providers_url, client()?.get(&providers_url))?;
    let api_base = |provider: &str| {
        providers["providers"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["id"] == provider))
            .and_then(|row| row["base_url"].as_str())
            .map(|base| base.trim_end_matches('/').to_string())
    };
    println!();
    println!("OAuth accounts:");
    for account in &accounts {
        let provider = field(account, "provider");
        println!(
            "{:<24} {}",
            provider,
            account["email"].as_str().unwrap_or("")
        );
        if let Some(base) = api_base(provider) {
            println!("    proxy: lucidos proxy --url {}/...", base);
        }
        print_raw_grants(grants, |target| target["provider"] == provider);
    }
    Ok(())
}

fn is_http_url_hint(url: &str) -> bool {
    reqwest::Url::parse(url.trim())
        .ok()
        .is_some_and(|parsed| matches!(parsed.scheme(), "http" | "https") && parsed.has_host())
}

fn transport_hint(row: &serde_json::Value, urls: &[&str]) -> Option<String> {
    if row["auth_type"].as_str() == Some("email_password") {
        return Some("mail: lucidos mail".to_string());
    }
    if row["proxied"] == serde_json::Value::Bool(true) {
        let base = urls.iter().copied().find(|u| is_http_url_hint(u))?.trim();
        return Some(format!(
            "proxy: lucidos proxy --url {}/...",
            base.trim_end_matches('/')
        ));
    }
    None
}

fn env_var_names_of(row: &serde_json::Value) -> Vec<&str> {
    row["env_var_names"]
        .as_array()
        .map(|names| names.iter().filter_map(|n| n.as_str()).collect())
        .unwrap_or_default()
}

pub(crate) fn cmd_set_base_urls(
    ws: &Workspace,
    name: &str,
    auth_type: Option<&str>,
    urls: &[String],
) -> Result<(), BoxError> {
    let id = resolve_id(ws, name, auth_type)?;
    let url = format!("{}/api/v1/credential-base-urls", ws.base_url());
    let req = client()?
        .put(&url)
        .query(&[("id", &id)])
        .json(&serde_json::json!({ "base_urls": urls }));
    let parsed = send_expect_json("PUT", &url, req)?;
    if parsed["success"] != serde_json::Value::Bool(true) {
        let reason = parsed["error"].as_str().unwrap_or("the engine refused it");
        return Err(format!("Could not set the base URLs for {}: {}", name, reason).into());
    }
    match urls.is_empty() {
        true => println!("{} now has no base URL, so it is sent nowhere.", name),
        false => println!("{} now covers {}", name, urls.join(", ")),
    }
    Ok(())
}

fn resolve_id(ws: &Workspace, name: &str, auth_type: Option<&str>) -> Result<String, BoxError> {
    let matches: Vec<serde_json::Value> = fetch_credentials(ws, Some(name))?
        .into_iter()
        .filter(|row| auth_type.is_none_or(|t| field(row, "auth_type") == t))
        .collect();
    match matches.as_slice() {
        [] => Err(match auth_type {
            Some(t) => format!("No credential named {} has auth type {}.", name, t).into(),
            None => format!("No credential is named {}.", name).into(),
        }),
        [only] => Ok(field(only, "id").to_string()),
        rows => {
            let types = rows
                .iter()
                .map(|row| field(row, "auth_type"))
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!(
                "Two credentials are named {}, of types {}. \
                 Add --auth-type to say which one.",
                name, types
            )
            .into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn transport_hint_routes_email_password_to_mail_and_picks_http_url_for_proxy() {
        let email_row = json!({ "auth_type": "email_password", "proxied": false });
        assert_eq!(
            transport_hint(&email_row, &["smtp://mail.example.com:587"]).as_deref(),
            Some("mail: lucidos mail")
        );

        let mixed_row = json!({ "auth_type": "api_key", "proxied": true });
        assert_eq!(
            transport_hint(
                &mixed_row,
                &["smtp://mail.example.com:587", " HTTPS://api.example.com/ "]
            )
            .as_deref(),
            Some("proxy: lucidos proxy --url HTTPS://api.example.com/...")
        );

        let smtp_only_row = json!({ "auth_type": "api_key", "proxied": true });
        assert_eq!(
            transport_hint(&smtp_only_row, &["smtp://mail.example.com:587"]),
            None
        );
    }
}

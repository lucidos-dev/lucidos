use crate::http::{client, send_expect_json};
use crate::workspace::{BoxError, Workspace};

fn base_url(ws: &Workspace) -> String {
    format!("{}/api/v1/providers/github-copilot", ws.base_url())
}

fn fetch_status(ws: &Workspace) -> Result<serde_json::Value, BoxError> {
    let url = format!("{}/status", base_url(ws));
    send_expect_json("GET", &url, client()?.get(&url))
}

fn text<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    value[key].as_str()
}

pub(crate) fn cmd_status(ws: &Workspace, json: bool) -> Result<(), BoxError> {
    let status = fetch_status(ws)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
        return Ok(());
    }
    let account = &status["account"];
    if account.is_object() {
        let login = text(account, "github_login").unwrap_or("a GitHub account");
        match text(account, "enterprise_domain") {
            Some(domain) => println!("Signed in to GitHub Copilot ({domain}) as {login}."),
            None => println!("Signed in to GitHub Copilot as {login}."),
        }
    } else {
        println!("Not signed in to GitHub Copilot.");
        if let Some(reason) = text(&status, "unusable_account") {
            println!("{reason}");
        }
    }
    let sign_in = &status["sign_in"];
    match text(sign_in, "state") {
        Some("pending") => print_code(sign_in),
        Some("failed") => println!(
            "The last sign-in failed: {}",
            text(sign_in, "error").unwrap_or("no reason given")
        ),
        _ => {}
    }
    Ok(())
}

fn print_code(pending: &serde_json::Value) {
    let page = text(pending, "verification_uri").unwrap_or("https://github.com/login/device");
    println!(
        "Open {page} and enter the code {}.",
        text(pending, "user_code").unwrap_or("?")
    );
}

pub(crate) fn cmd_sign_in() -> Result<(), BoxError> {
    Err("Only the owner can sign in to GitHub Copilot, in Lucidos. Open Settings → Providers → GitHub Copilot.".into())
}

pub(crate) fn cmd_sign_out(ws: &Workspace) -> Result<(), BoxError> {
    let url = format!("{}/sign-out", base_url(ws));
    let parsed = send_expect_json("POST", &url, client()?.post(&url))?;
    match parsed["signed_out"].as_bool() {
        Some(true) => println!("Signed out of GitHub Copilot."),
        _ => println!("Lucidos was not signed in to GitHub Copilot."),
    }
    Ok(())
}

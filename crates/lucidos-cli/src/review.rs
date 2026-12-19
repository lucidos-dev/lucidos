use std::num::NonZeroUsize;
use std::path::Path;

use serde_json::json;

use crate::http::{client as http_client, send_and_print};
use crate::workspace::{BoxError, Workspace};

pub(crate) struct SpawnOptions<'a> {
    pub base: &'a str,
    pub head: &'a str,
    pub repo: Option<&'a str>,
    pub prompt: Option<&'a str>,
    pub prompt_file: Option<&'a Path>,
    pub families: &'a [String],
    pub slots: &'a [String],
    pub scope: &'a str,
    pub tier: Option<&'a str>,
    pub max_rounds: Option<u32>,
    pub cycle: Option<&'a str>,
    pub reviewers: Option<NonZeroUsize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReviewSlotSpec {
    pub coding_agent: &'static str,
    pub model: String,
    pub effort: String,
}

fn calling_thread() -> Result<String, BoxError> {
    std::env::var("LUCIDOS_THREAD_ID").map_err(|_| {
        "LUCIDOS_THREAD_ID is not set. Run `lucidos review spawn` from inside a Lucidos \
         coding-agent session."
            .into()
    })
}

fn resolve_local_commit_sha(rev: &str) -> Result<String, BoxError> {
    let trimmed = rev.trim();
    if trimmed.is_empty() {
        return Err("Commit ref must not be empty.".into());
    }
    if trimmed.starts_with('-') {
        return Err(format!("Invalid commit ref '{trimmed}': must not start with '-'.").into());
    }
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--verify", &format!("{trimmed}^{{commit}}")])
        .output()
        .map_err(|e| format!("Failed to run git rev-parse: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "Could not resolve git commit '{trimmed}': {}",
            stderr.trim()
        )
        .into());
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if sha.is_empty() {
        return Err(format!("git rev-parse returned empty SHA for '{trimmed}'").into());
    }
    Ok(sha)
}

pub(crate) fn parse_family_wire(raw: &str) -> Result<&'static str, BoxError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude_code" | "claude-code" | "claude" => Ok("claude-code"),
        "codex" => Ok("codex"),
        "pi" => Ok("pi"),
        "copilot" => Ok("copilot"),
        other => Err(format!(
            "Unknown coding-agent family '{other}'. Expected one of: claude-code, pi, copilot."
        )
        .into()),
    }
}

pub(crate) fn parse_slot(raw: &str) -> Result<ReviewSlotSpec, BoxError> {
    let trimmed = raw.trim();
    let Some((raw_agent, rest)) = trimmed.split_once(':') else {
        return Err(format!("Invalid --slot '{raw}'. Expected `<agent>:<model>:<effort>`.").into());
    };
    let Some((raw_model, raw_effort)) = rest.rsplit_once(':') else {
        return Err(format!("Invalid --slot '{raw}'. Expected `<agent>:<model>:<effort>`.").into());
    };
    let coding_agent = parse_family_wire(raw_agent)?;
    let model = raw_model.trim();
    let effort = raw_effort.trim();
    if model.is_empty() || model.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!(
            "Invalid --slot '{raw}': model must be a non-empty identifier without whitespace or control characters."
        )
        .into());
    }
    if effort.is_empty() || effort.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!(
            "Invalid --slot '{raw}': effort must be a non-empty identifier without whitespace or control characters."
        )
        .into());
    }
    Ok(ReviewSlotSpec {
        coding_agent,
        model: model.to_string(),
        effort: effort.to_string(),
    })
}

fn parse_slots(raw: &[String]) -> Result<Option<Vec<ReviewSlotSpec>>, BoxError> {
    if raw.is_empty() {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        out.push(parse_slot(item)?);
    }
    Ok(Some(out))
}

fn parse_families(raw: &[String]) -> Result<Option<Vec<&'static str>>, BoxError> {
    if raw.is_empty() {
        return Ok(None);
    }
    let mut out = Vec::new();
    for item in raw {
        for token in item.split(',') {
            let trimmed = token.trim();
            if trimmed.is_empty() {
                continue;
            }
            let wire = parse_family_wire(trimmed)?;
            if !out.contains(&wire) {
                out.push(wire);
            }
        }
    }
    if out.is_empty() {
        Ok(None)
    } else {
        Ok(Some(out))
    }
}

pub(crate) fn parse_scope(raw: &str) -> Result<&'static str, BoxError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "full" => Ok("full"),
        "delta" => Ok("delta"),
        other => {
            Err(format!("Unknown review scope '{other}'. Expected one of: full, delta.").into())
        }
    }
}

pub(crate) fn parse_tier(raw: &str) -> Result<&'static str, BoxError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "light" => Ok("light"),
        "standard" => Ok("standard"),
        "deep" => Ok("deep"),
        other => Err(format!(
            "Unknown review tier '{other}'. Expected one of: light, standard, deep."
        )
        .into()),
    }
}

struct SpawnBodyParams<'a> {
    parent_thread_id: &'a str,
    base_sha: &'a str,
    head_sha: &'a str,
    repo: Option<&'a str>,
    prompt: Option<&'a str>,
    families: Option<&'a [&'a str]>,
    slots: Option<&'a [ReviewSlotSpec]>,
    scope: &'a str,
    tier: Option<&'a str>,
    max_rounds: Option<u32>,
    cycle: Option<&'a str>,
    reviewers: Option<NonZeroUsize>,
}

fn build_spawn_body(params: SpawnBodyParams<'_>) -> serde_json::Value {
    let mut body = json!({
        "parent_thread_id": params.parent_thread_id,
        "base": params.base_sha,
        "head": params.head_sha,
        "scope": params.scope,
    });
    if let Some(repo) = params.repo.map(str::trim).filter(|s| !s.is_empty()) {
        body["repo_id"] = json!(repo);
    }
    if let Some(prompt) = params.prompt.map(str::trim).filter(|s| !s.is_empty()) {
        body["prompt"] = json!(prompt);
    }
    if let Some(families) = params.families {
        body["families"] = json!(families);
    }
    if let Some(slots) = params.slots {
        let wire: Vec<_> = slots
            .iter()
            .map(|slot| {
                json!({
                    "coding_agent": slot.coding_agent,
                    "model": slot.model,
                    "effort": slot.effort,
                })
            })
            .collect();
        body["slots"] = json!(wire);
    }
    if let Some(tier) = params.tier {
        body["tier"] = json!(tier);
    }
    if let Some(max_rounds) = params.max_rounds {
        body["max_rounds"] = json!(max_rounds);
    }
    if let Some(cycle) = params.cycle {
        body["cycle"] = json!(cycle);
    }
    if let Some(reviewers) = params.reviewers {
        body["reviewers"] = json!(reviewers);
    }
    body
}

pub(crate) fn cmd_capabilities(ws: &Workspace, thread_id: Option<&str>) -> Result<(), BoxError> {
    let resolved_thread = thread_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("LUCIDOS_THREAD_ID")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    let url = format!("{}/api/v1/review/capabilities", ws.base_url());
    let mut req = http_client()?.get(&url);
    if let Some(tid) = resolved_thread.as_deref() {
        req = req.query(&[("parent_thread_id", tid)]);
    }
    send_and_print("GET", &url, req)
}

pub(crate) fn cmd_spawn(ws: &Workspace, options: SpawnOptions<'_>) -> Result<(), BoxError> {
    let parent_thread_id = calling_thread()?;
    let scope = parse_scope(options.scope)?;
    let tier = options.tier.map(parse_tier).transpose()?;
    if options.max_rounds == Some(0) {
        return Err("--max-rounds must be at least 1.".into());
    }
    let families = parse_families(options.families)?;
    let slots = parse_slots(options.slots)?;
    if slots.is_some() && (families.is_some() || options.reviewers.is_some()) {
        return Err("--slot cannot be combined with --families or --reviewers.".into());
    }
    let base_sha = resolve_local_commit_sha(options.base)?;
    let head_sha = resolve_local_commit_sha(options.head)?;
    let prompt_from_file = match options.prompt_file {
        Some(path) => Some(
            std::fs::read_to_string(path)
                .map_err(|e| format!("Failed to read prompt file {}: {e}", path.display()))?,
        ),
        None => None,
    };
    let prompt = options.prompt.or(prompt_from_file.as_deref());
    let body = build_spawn_body(SpawnBodyParams {
        parent_thread_id: &parent_thread_id,
        base_sha: &base_sha,
        head_sha: &head_sha,
        repo: options.repo,
        prompt,
        families: families.as_deref(),
        slots: slots.as_deref(),
        scope,
        tier,
        max_rounds: options.max_rounds,
        cycle: options.cycle,
        reviewers: options.reviewers,
    });
    let url = format!("{}/api/v1/review/spawn", ws.base_url());
    send_and_print("POST", &url, http_client()?.post(&url).json(&body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_local_commit_sha_rejects_flag_like_refs() {
        let err = resolve_local_commit_sha("--all").unwrap_err().to_string();
        assert!(err.contains("must not start with '-'"), "{err}");
    }

    #[test]
    fn parse_families_accepts_kebab_snake_and_comma_lists() {
        let parsed = parse_families(&[
            "claude-code,pi".to_string(),
            "copilot".to_string(),
            "codex".to_string(),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(parsed, vec!["claude-code", "pi", "copilot", "codex"]);
        assert!(parse_families(&["unknown".to_string()]).is_err());
    }

    #[test]
    fn parse_slot_parses_valid_specs_including_colon_in_model_and_rejects_bad_syntax() {
        assert_eq!(
            parse_slot("pi:gpt-6.3-astra:high").unwrap(),
            ReviewSlotSpec {
                coding_agent: "pi",
                model: "gpt-6.3-astra".to_string(),
                effort: "high".to_string(),
            }
        );
        assert_eq!(
            parse_slot("claude-code:claude-opus-5-5:medium").unwrap(),
            ReviewSlotSpec {
                coding_agent: "claude-code",
                model: "claude-opus-5-5".to_string(),
                effort: "medium".to_string(),
            }
        );
        assert_eq!(
            parse_slot("pi:llama3:8b:medium").unwrap(),
            ReviewSlotSpec {
                coding_agent: "pi",
                model: "llama3:8b".to_string(),
                effort: "medium".to_string(),
            }
        );
        for bad in [
            "pi:gpt-6.3-astra",
            "pi::high",
            ":gpt-6.3-astra:high",
            "pi:gpt-6.3-astra:",
            "unknown:gpt-6.3-astra:high",
            "pi:gpt 6:high",
            "pi:gpt-6.3-astra:high medium",
        ] {
            assert!(parse_slot(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn parse_scope_accepts_full_and_delta() {
        assert_eq!(parse_scope("full").unwrap(), "full");
        assert_eq!(parse_scope("delta").unwrap(), "delta");
        assert!(parse_scope("partial").is_err());
    }

    #[test]
    fn parse_tier_accepts_light_standard_and_deep() {
        assert_eq!(parse_tier("light").unwrap(), "light");
        assert_eq!(parse_tier("STANDARD").unwrap(), "standard");
        assert_eq!(parse_tier("deep").unwrap(), "deep");
        assert!(parse_tier("ultra").is_err());
    }

    #[test]
    fn build_spawn_body_omits_unset_optional_fields() {
        let body = build_spawn_body(SpawnBodyParams {
            parent_thread_id: "tid",
            base_sha: "base123",
            head_sha: "head456",
            repo: None,
            prompt: None,
            families: None,
            slots: None,
            scope: "full",
            tier: None,
            max_rounds: None,
            cycle: None,
            reviewers: None,
        });
        assert_eq!(body["parent_thread_id"], "tid");
        assert_eq!(body["base"], "base123");
        assert_eq!(body["head"], "head456");
        assert_eq!(body["scope"], "full");
        assert!(body.get("repo_id").is_none());
        assert!(body.get("prompt").is_none());
        assert!(body.get("families").is_none());
        assert!(body.get("slots").is_none());
        assert!(body.get("tier").is_none());
        assert!(body.get("max_rounds").is_none());
        assert!(body.get("cycle").is_none());
        assert!(body.get("reviewers").is_none());
    }

    #[test]
    fn build_spawn_body_includes_optional_fields_when_present() {
        let slot = ReviewSlotSpec {
            coding_agent: "pi",
            model: "gpt-6.3-astra".to_string(),
            effort: "high".to_string(),
        };
        let body = build_spawn_body(SpawnBodyParams {
            parent_thread_id: "tid",
            base_sha: "base123",
            head_sha: "head456",
            repo: Some("my-repo"),
            prompt: Some("Review carefully"),
            families: Some(&["claude-code", "pi"]),
            slots: Some(std::slice::from_ref(&slot)),
            scope: "delta",
            tier: Some("deep"),
            max_rounds: Some(3),
            cycle: Some("anything"),
            reviewers: NonZeroUsize::new(2),
        });
        assert_eq!(body["repo_id"], "my-repo");
        assert_eq!(body["prompt"], "Review carefully");
        assert_eq!(body["families"], json!(["claude-code", "pi"]));
        assert_eq!(
            body["slots"],
            json!([{ "coding_agent": "pi", "model": "gpt-6.3-astra", "effort": "high" }])
        );
        assert_eq!(body["scope"], "delta");
        assert_eq!(body["tier"], "deep");
        assert_eq!(body["max_rounds"], 3);
        assert_eq!(body["cycle"], "anything");
        assert_eq!(body["reviewers"], 2);
    }
}

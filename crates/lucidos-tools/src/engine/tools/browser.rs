use super::super::LucidosEngine;
use crate::runtime::BrowserLogins;
use uuid::Uuid;

pub(crate) use crate::engine::ports::tools::screenshot_artifact_path;

#[easy_ext::ext(BrowserExt)]
pub(crate) impl LucidosEngine {
    async fn execute_browser_tool(
        &self,
        name: &str,
        args: &serde_json::Value,
        request_id: Uuid,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        match name {
            "browser_open" => {
                let url = args["url"].as_str().unwrap_or("");
                if url.is_empty() {
                    return Err("url is required".into());
                }
                let wait_for = args.get("wait_for").and_then(|v| v.as_str());
                let visible = args
                    .get("visible")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let skey = request_id.to_string();
                Ok(self
                    .browser_runtime
                    .open(&skey, url, wait_for, visible)
                    .await?)
            }
            "browser_extract" => {
                let selector = args["selector"].as_str().unwrap_or("");
                let format = args["format"].as_str().unwrap_or("text");
                if selector.is_empty() {
                    return Err("selector is required".into());
                }
                let skey = request_id.to_string();
                Ok(self
                    .browser_runtime
                    .extract(&skey, selector, format)
                    .await?)
            }
            "browser_click" => {
                let selector = args["selector"].as_str().unwrap_or("");
                if selector.is_empty() {
                    return Err("selector is required".into());
                }
                let wait_navigation = args
                    .get("wait_navigation")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let skey = request_id.to_string();
                Ok(self
                    .browser_runtime
                    .click(&skey, selector, wait_navigation)
                    .await?)
            }
            "browser_type" => {
                let selector = args["selector"].as_str().unwrap_or("");
                let text = args["text"].as_str().unwrap_or("");
                if selector.is_empty() || text.is_empty() {
                    return Err("selector and text are required".into());
                }
                let clear = args.get("clear").and_then(|v| v.as_bool()).unwrap_or(false);
                let press_enter = args.get("enter").and_then(|v| v.as_bool()).unwrap_or(false);
                let skey = request_id.to_string();
                Ok(self
                    .browser_runtime
                    .type_text(&skey, selector, text, clear, press_enter)
                    .await?)
            }
            "browser_eval" => {
                let script = args["script"].as_str().unwrap_or("");
                if script.is_empty() {
                    return Err("script is required".into());
                }
                let skey = request_id.to_string();
                Ok(self.browser_runtime.evaluate(&skey, script).await?)
            }
            "browser_screenshot" => {
                let raw_path = args["path"].as_str().unwrap_or("");
                if raw_path.is_empty() {
                    return Err("path is required".into());
                }
                let (data_path, _) = self.resolve_data_path(raw_path)?;
                let path = data_path.strip_prefix("artifacts/").ok_or_else(|| {
                    format!("screenshot path must be under artifacts/, got: {data_path}")
                })?;
                let selector = args.get("selector").and_then(|v| v.as_str());
                let full_page = args
                    .get("full_page")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let url = args.get("url").and_then(|v| v.as_str());
                let skey = request_id.to_string();
                let result = self
                    .browser_runtime
                    .screenshot(&skey, path, selector, full_page, url)
                    .await?;
                let actual_path = screenshot_artifact_path(&result).unwrap_or(path);
                let held = self.lock_workspace_repo().await;
                self.artifact_manager
                    .commit(&held, actual_path, &format!("Screenshot: {actual_path}"))
                    .await
                    .map_err(|e| format!("Screenshot saved at artifacts/{actual_path}, but could not commit it: {e}"))?;
                Ok(result)
            }
            "browser_close" => {
                let skey = request_id.to_string();
                Ok(self.browser_runtime.close(&skey).await?)
            }
            "browser_forget_login" => {
                let domain = args["domain"].as_str().unwrap_or("");
                if domain.is_empty() {
                    return Err("domain is required".into());
                }
                BrowserLogins::remove(&self.pool, domain).await?;
                Ok(format!("Forgot login for {domain}"))
            }
            "browser_clear_data" => Ok(self.browser_runtime.clear_data().await?),
            _ => Err(format!("Unknown browser tool: {}", name).into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::screenshot_artifact_path;

    #[test]
    fn reads_the_timestamped_path_the_runtime_reports() {
        assert_eq!(
            screenshot_artifact_path(
                "Screenshot saved to artifacts/shots/page-20260829.png (5120 bytes)"
            ),
            Some("shots/page-20260829.png")
        );
    }

    #[test]
    fn a_parenthesis_in_the_name_does_not_truncate_the_path() {
        assert_eq!(
            screenshot_artifact_path("Screenshot saved to artifacts/report (final).png (99 bytes)"),
            Some("report (final).png")
        );
    }

    #[test]
    fn a_line_carrying_no_path_answers_none() {
        assert_eq!(screenshot_artifact_path("Error: page did not load"), None);
        assert_eq!(screenshot_artifact_path("saved to artifacts/x.png"), None);
    }
}

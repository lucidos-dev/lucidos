use super::*;
use crate::core::is_path_traversal;
use crate::core::pinned_path::PinnedPath;
use chrono::Local;
use std::path::Path;
use std::time::Duration;

impl BrowserRuntime {
    pub async fn open(
        &self,
        session_key: &str,
        url: &str,
        wait_for: Option<&str>,
        visible: bool,
    ) -> Result<String, String> {
        let url = navigable_url(url)?;
        let domain = url.host_str().map(str::to_string);

        if !visible {
            if let Some(ref domain) = domain {
                match HeadlessBlocklist::is_blocked(&self.pool, domain).await {
                    Ok(Some(reason)) => {
                        return Err(format!(
                            "{} blocks headless browsers ({}). Retry with visible=true to browse this site.",
                            domain, reason
                        ));
                    }
                    Ok(None) => {}
                    Err(e) => {
                        log_legacy!("[Browser] Headless blocklist lookup failed for {domain}: {e}");
                    }
                }
            }
        }

        self.ensure_browser(session_key, visible).await?;
        let result = self
            .with_timeout(session_key, "open", || {
                self.open_inner(session_key, &url, wait_for)
            })
            .await;

        if !visible {
            if let Ok(ref content) = result {
                if let Some(reason) = detect_bot_block(content) {
                    if let Some(ref domain) = domain {
                        if let Err(e) = HeadlessBlocklist::block(&self.pool, domain, &reason).await
                        {
                            log_legacy!(
                                "[Browser] Failed to record headless block for {}: {}",
                                domain,
                                e
                            );
                        } else {
                            log_legacy!(
                                "[Browser] Recorded headless block for {}: {}",
                                domain,
                                reason
                            );
                        }
                    }
                    return Err(format!(
                        "{} blocks headless browsers ({}). Retry with visible=true to browse this site.",
                        domain.as_deref().unwrap_or(url.as_str()),
                        reason
                    ));
                }
            }
        }

        result
    }

    async fn open_inner(
        &self,
        session_key: &str,
        url: &reqwest::Url,
        wait_for: Option<&str>,
    ) -> Result<String, String> {
        let mut instances = self.instances.lock().await;
        let browser_state = instances
            .get_mut(session_key)
            .ok_or("Browser not initialized")?;

        if let Some(old_page) = browser_state.current_page.take() {
            let _ = old_page.close().await;
        }

        let page = browser_state
            .browser
            .new_page(url.as_str())
            .await
            .map_err(|e| format!("Failed to open page: {}", e))?;

        // INVARIANT: Stealth: clear navigator.webdriver before page scripts run
        let _ = page
            .evaluate("Object.defineProperty(navigator, 'webdriver', {get: () => undefined})")
            .await;

        if let Some(selector) = wait_for {
            page.wait_for_navigation()
                .await
                .map_err(|e| format!("Navigation timeout: {}", e))?;
            page.find_element(selector)
                .await
                .map_err(|e| format!("Element '{}' not found: {}", selector, e))?;
        } else {
            if let Err(e) = page.wait_for_navigation().await {
                log_legacy!("[Browser] Navigation timeout (continuing): {}", e);
            }
        }

        super::super::browser_consent::dismiss_cookie_consent(&page).await;

        let content = page
            .evaluate("document.body.innerText")
            .await
            .map_err(|e| format!("Failed to get page content: {}", e))?
            .into_value::<String>()
            .unwrap_or_default();

        browser_state.current_page = Some(page);

        let content = if content.len() > 50000 {
            format!(
                "{}...\n\n[Content truncated, {} total characters]",
                &content[..content.floor_char_boundary(45000)],
                content.chars().count()
            )
        } else {
            content
        };

        Ok(content)
    }

    pub async fn extract(
        &self,
        session_key: &str,
        selector: &str,
        format: &str,
    ) -> Result<String, String> {
        let selector = selector.to_string();
        let format = format.to_string();
        let session_key2 = session_key.to_string();
        self.with_timeout(session_key, "extract", || {
            self.extract_inner(&session_key2, &selector, &format)
        })
        .await
    }

    async fn extract_inner(
        &self,
        session_key: &str,
        selector: &str,
        format: &str,
    ) -> Result<String, String> {
        let mut instances = self.instances.lock().await;
        let browser_state = instances
            .get_mut(session_key)
            .ok_or("Browser not initialized")?;

        let page = browser_state
            .current_page
            .as_ref()
            .ok_or("No page open. Use browser_open first.")?;

        match format {
            "text" => {
                let js = format!(
                    r#"
                    Array.from(document.querySelectorAll({}))
                        .map(el => el.innerText)
                        .join('\n---\n')
                    "#,
                    js_string_literal(selector)
                );
                let result = page
                    .evaluate(js)
                    .await
                    .map_err(|e| format!("Failed to extract text: {}", e))?
                    .into_value::<String>()
                    .unwrap_or_default();
                Ok(result)
            }
            "html" => {
                let js = format!(
                    r#"
                    Array.from(document.querySelectorAll({}))
                        .map(el => el.outerHTML)
                        .join('\n')
                    "#,
                    js_string_literal(selector)
                );
                let result = page
                    .evaluate(js)
                    .await
                    .map_err(|e| format!("Failed to extract HTML: {}", e))?
                    .into_value::<String>()
                    .unwrap_or_default();
                Ok(result)
            }
            "links" => {
                let js = format!(
                    r#"
                    Array.from(document.querySelectorAll({}))
                        .map(el => {{
                            if (el.tagName === 'A') {{
                                return el.href + ' | ' + (el.innerText || el.title || '').trim();
                            }}
                            return Array.from(el.querySelectorAll('a'))
                                .map(a => a.href + ' | ' + (a.innerText || a.title || '').trim())
                                .join('\n');
                        }})
                        .join('\n')
                    "#,
                    js_string_literal(selector)
                );
                let result = page
                    .evaluate(js)
                    .await
                    .map_err(|e| format!("Failed to extract links: {}", e))?
                    .into_value::<String>()
                    .unwrap_or_default();
                Ok(result)
            }
            "table" => {
                let js = format!(
                    r#"
                    (function() {{
                        const table = document.querySelector({});
                        if (!table) return 'No table found';
                        const rows = Array.from(table.querySelectorAll('tr'));
                        return rows.map(row => {{
                            const cells = Array.from(row.querySelectorAll('th, td'));
                            return cells.map(cell => cell.innerText.trim()).join(' | ');
                        }}).join('\n');
                    }})()
                    "#,
                    js_string_literal(selector)
                );
                let result = page
                    .evaluate(js)
                    .await
                    .map_err(|e| format!("Failed to extract table: {}", e))?
                    .into_value::<String>()
                    .unwrap_or_default();
                Ok(result)
            }
            _ => Err(format!(
                "Unknown format '{}'. Use: text, html, links, or table",
                format
            )),
        }
    }

    pub async fn click(
        &self,
        session_key: &str,
        selector: &str,
        wait_navigation: bool,
    ) -> Result<String, String> {
        let selector = selector.to_string();
        let session_key2 = session_key.to_string();
        self.with_timeout(session_key, "click", || {
            self.click_inner(&session_key2, &selector, wait_navigation)
        })
        .await
    }

    async fn click_inner(
        &self,
        session_key: &str,
        selector: &str,
        wait_navigation: bool,
    ) -> Result<String, String> {
        let mut instances = self.instances.lock().await;
        let browser_state = instances
            .get_mut(session_key)
            .ok_or("Browser not initialized")?;

        let page = browser_state
            .current_page
            .as_ref()
            .ok_or("No page open. Use browser_open first.")?;

        let element = page
            .find_element(selector)
            .await
            .map_err(|e| format!("Element '{}' not found: {}", selector, e))?;

        element
            .click()
            .await
            .map_err(|e| format!("Failed to click: {}", e))?;

        if wait_navigation {
            page.wait_for_navigation().await.ok();
        } else {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }

        Ok(format!("Clicked element: {}", selector))
    }

    pub async fn type_text(
        &self,
        session_key: &str,
        selector: &str,
        text: &str,
        clear: bool,
        press_enter: bool,
    ) -> Result<String, String> {
        let selector = selector.to_string();
        let text = text.to_string();
        let session_key2 = session_key.to_string();
        self.with_timeout(session_key, "type_text", || {
            self.type_text_inner(&session_key2, &selector, &text, clear, press_enter)
        })
        .await
    }

    async fn type_text_inner(
        &self,
        session_key: &str,
        selector: &str,
        text: &str,
        clear: bool,
        press_enter: bool,
    ) -> Result<String, String> {
        let mut instances = self.instances.lock().await;
        let browser_state = instances
            .get_mut(session_key)
            .ok_or("Browser not initialized")?;

        let page = browser_state
            .current_page
            .as_ref()
            .ok_or("No page open. Use browser_open first.")?;

        let element = page
            .find_element(selector)
            .await
            .map_err(|e| format!("Element '{}' not found: {}", selector, e))?;

        if clear {
            element
                .click()
                .await
                .map_err(|e| format!("Failed to focus: {}", e))?;
            page.evaluate(format!(
                "document.querySelector({}).value = ''",
                js_string_literal(selector)
            ))
            .await
            .map_err(|e| format!("Failed to clear: {}", e))?;
        }

        element
            .type_str(text)
            .await
            .map_err(|e| format!("Failed to type: {}", e))?;

        if press_enter {
            page.evaluate(format!(
                "document.querySelector({}).dispatchEvent(new KeyboardEvent('keydown', {{key: 'Enter', code: 'Enter', keyCode: 13, which: 13}}))",
                js_string_literal(selector)
            ))
            .await
            .ok();
            page.evaluate(format!(
                "document.querySelector({}).form?.submit()",
                js_string_literal(selector)
            ))
            .await
            .ok();

            page.wait_for_navigation().await.ok();
        }

        Ok(format!(
            "Typed {} characters into {}",
            text.chars().count(),
            selector
        ))
    }

    pub async fn evaluate(&self, session_key: &str, script: &str) -> Result<String, String> {
        let script = script.to_string();
        let session_key2 = session_key.to_string();
        self.with_timeout(session_key, "evaluate", || {
            self.evaluate_inner(&session_key2, &script)
        })
        .await
    }

    async fn evaluate_inner(&self, session_key: &str, script: &str) -> Result<String, String> {
        let mut instances = self.instances.lock().await;
        let browser_state = instances
            .get_mut(session_key)
            .ok_or("Browser not initialized")?;

        let page = browser_state
            .current_page
            .as_ref()
            .ok_or("No page open. Use browser_open first.")?;

        let result = page
            .evaluate(script)
            .await
            .map_err(|e| format!("JavaScript error: {}", e))?;

        if let Ok(s) = result.clone().into_value::<String>() {
            Ok(s)
        } else if let Ok(n) = result.clone().into_value::<f64>() {
            Ok(n.to_string())
        } else if let Ok(b) = result.clone().into_value::<bool>() {
            Ok(b.to_string())
        } else if let Ok(v) = result.clone().into_value::<serde_json::Value>() {
            Ok(serde_json::to_string_pretty(&v).unwrap_or_else(|_| "null".to_string()))
        } else {
            Ok("undefined".to_string())
        }
    }

    pub async fn screenshot(
        &self,
        session_key: &str,
        path: &str,
        selector: Option<&str>,
        full_page: bool,
        url: Option<&str>,
    ) -> Result<String, String> {
        if let Some(url) = url {
            let visible = {
                let instances = self.instances.lock().await;
                instances
                    .get(session_key)
                    .map(|s| s.visible)
                    .unwrap_or(false)
            };
            self.open(session_key, url, None, visible).await?;
        }

        let path = path.to_string();
        let selector = selector.map(ToString::to_string);
        let session_key2 = session_key.to_string();
        self.with_timeout(session_key, "screenshot", || {
            self.screenshot_inner(&session_key2, &path, selector.as_deref(), full_page)
        })
        .await
    }

    async fn screenshot_inner(
        &self,
        session_key: &str,
        path: &str,
        selector: Option<&str>,
        full_page: bool,
    ) -> Result<String, String> {
        // INVARIANT: The screenshot `path` is LLM-provided and joined under ARTIFACTS_DIR
        // below. Reject traversal (`..`, leading `/` or `\`) so a crafted path
        // can't escape the artifacts directory and overwrite arbitrary files.
        if is_path_traversal(path) {
            return Err(format!(
                "Invalid screenshot path '{}': must be relative to artifacts/ (no '..', leading '/' or '\\')",
                path
            ));
        }

        let mut instances = self.instances.lock().await;
        let browser_state = instances
            .get_mut(session_key)
            .ok_or("Browser not initialized")?;

        let page = browser_state
            .current_page
            .as_ref()
            .ok_or("No page open. Use browser_open first.")?;

        super::super::browser_consent::dismiss_cookie_consent(page).await;

        let screenshot_data: Vec<u8> = if let Some(sel) = selector {
            let element = page
                .find_element(sel)
                .await
                .map_err(|e| format!("Element '{}' not found: {}", sel, e))?;
            element
                .screenshot(
                    chromiumoxide::cdp::browser_protocol::page::CaptureScreenshotFormat::Png,
                )
                .await
                .map_err(|e| format!("Failed to take screenshot: {}", e))?
        } else if full_page {
            let _ = page.evaluate("window.scrollTo(0, 0)").await;

            let params =
                chromiumoxide::cdp::browser_protocol::page::CaptureScreenshotParams::builder()
                    .format(
                        chromiumoxide::cdp::browser_protocol::page::CaptureScreenshotFormat::Png,
                    )
                    .capture_beyond_viewport(true)
                    .build();
            page.screenshot(params)
                .await
                .map_err(|e| format!("Failed to take screenshot: {}", e))?
        } else {
            let params =
                chromiumoxide::cdp::browser_protocol::page::CaptureScreenshotParams::builder()
                    .format(
                        chromiumoxide::cdp::browser_protocol::page::CaptureScreenshotFormat::Png,
                    )
                    .build();
            page.screenshot(params)
                .await
                .map_err(|e| format!("Failed to take screenshot: {}", e))?
        };

        let path_obj = Path::new(path);
        let stem = path_obj
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("screenshot");
        let ext = path_obj
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("png");
        let parent = path_obj.parent().and_then(|p| p.to_str()).unwrap_or("");
        let timestamp = Local::now().format("%Y-%m-%d_%H-%M-%S");
        let timestamped_filename = format!("{}_{}.{}", stem, timestamp, ext);
        let timestamped_path = if parent.is_empty() {
            timestamped_filename.clone()
        } else {
            format!("{}/{}", parent, timestamped_filename)
        };

        let artifact_path = screenshot_target(&self.workspace_path, &timestamped_path)?;

        artifact_path
            .write(&screenshot_data)
            .map_err(|e| format!("Failed to save screenshot: {}", e))?;

        Ok(format!(
            "Screenshot saved to artifacts/{} ({} bytes)",
            timestamped_path,
            screenshot_data.len()
        ))
    }
}

fn screenshot_target(workspace: &Path, rel: &str) -> Result<PinnedPath, String> {
    crate::core::data_access::pin_data_write(workspace, &format!("artifacts/{rel}"))
        .map_err(|e| format!("Invalid screenshot path '{rel}': {e}"))
}

fn js_string_literal(s: &str) -> String {
    serde_json::Value::String(s.to_string()).to_string()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::core::ARTIFACTS_DIR;

    #[test]
    fn a_screenshot_lands_under_artifacts() {
        let ws = tempfile::tempdir().unwrap();
        let target = screenshot_target(ws.path(), "shots/page_1.png").unwrap();
        assert_eq!(
            target.named(),
            ws.path().join(ARTIFACTS_DIR).join("shots/page_1.png")
        );
    }

    #[test]
    fn a_symlinked_directory_never_carries_a_screenshot_out_of_artifacts() {
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let artifacts = ws.path().join(ARTIFACTS_DIR);
        std::fs::create_dir_all(&artifacts).unwrap();
        std::os::unix::fs::symlink(outside.path(), artifacts.join("shots")).unwrap();

        assert!(screenshot_target(ws.path(), "shots/page_1.png").is_err());
        assert!(screenshot_target(ws.path(), "shots/deeper/page_1.png").is_err());
    }

    #[test]
    fn a_screenshot_never_lands_inside_git() {
        let ws = tempfile::tempdir().unwrap();
        let repo = ws.path().join(ARTIFACTS_DIR).join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::os::unix::fs::symlink(".git", repo.join("linked")).unwrap();

        for bad in ["repo/.git/page_1.png", "repo/linked/page_1.png"] {
            assert!(screenshot_target(ws.path(), bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_folder_swapped_after_the_check_never_receives_the_screenshot() {
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let shots = ws.path().join(ARTIFACTS_DIR).join("shots");
        std::fs::create_dir_all(&shots).unwrap();
        let target = screenshot_target(ws.path(), "shots/page_1.png").unwrap();
        std::fs::remove_dir(&shots).unwrap();
        std::os::unix::fs::symlink(outside.path(), &shots).unwrap();

        assert!(target.write(b"png").is_err());
        assert!(!outside.path().join("page_1.png").exists());
    }
}

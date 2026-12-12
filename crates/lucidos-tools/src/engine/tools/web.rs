use super::super::LucidosEngine;
use super::ToolExecutionOutcome;
use crate::engine::thread_events::http_tool_failure;
use crate::llm::web_search::{
    SearchAnswer, SearchBackendsFailed, WebSearchResult, NO_SEARCH_BACKEND,
};
use std::time::Duration;

async fn fetch_news(topic: &str, max_articles: usize) -> Result<Vec<String>, String> {
    if topic.is_empty() {
        return Err("Topic is required".into());
    }
    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| "Could not create news search client")?;
    let url = format!(
        "https://api.gdeltproject.org/api/v2/doc/doc?query={}&mode=artlist&maxrecords={}&format=json&sort=datedesc",
        urlencoding::encode(topic), max_articles.saturating_add(5)
    );
    let response = client.get(url).send().await.map_err(|e| {
        if e.is_timeout() {
            "News search timed out"
        } else {
            "News search request failed"
        }
    })?;
    if !response.status().is_success() {
        return Err(http_tool_failure(response.status().as_u16()));
    }
    let body = response
        .text()
        .await
        .map_err(|_| "Could not read the news search response")?;
    parse_gdelt_articles(&body, max_articles)
}

fn news_outcome(topic: &str, results: Result<Vec<String>, String>) -> ToolExecutionOutcome {
    match results {
        Ok(articles) if articles.is_empty() => ToolExecutionOutcome::empty(
            "No news articles found. Try a broader topic or different keywords.",
        ),
        Ok(articles) => ToolExecutionOutcome::success(format!(
            "Found {} articles about '{}':\n\n{}",
            articles.len(),
            topic,
            articles.join("\n\n")
        )),
        Err(reason) => ToolExecutionOutcome::error(reason),
    }
}

fn search_outcome(result: WebSearchResult) -> ToolExecutionOutcome {
    match (result.answer, result.recovery) {
        (answer, Some(recovery)) => ToolExecutionOutcome::partial(
            answer.as_str(),
            recovery.summary(answer == SearchAnswer::Empty),
        ),
        (SearchAnswer::Empty, None) => ToolExecutionOutcome::empty(SearchAnswer::EMPTY_TEXT),
        (SearchAnswer::Data(text), None) => ToolExecutionOutcome::success_data(text),
    }
}

#[easy_ext::ext(WebExt)]
pub(crate) impl LucidosEngine {
    async fn execute_web_tool(
        &self,
        name: &str,
        args: &serde_json::Value,
        thread_id: uuid::Uuid,
    ) -> ToolExecutionOutcome {
        match name {
            "fetch_news" => {
                let topic = args["topic"].as_str().unwrap_or("");
                let max_articles = args["max_articles"].as_u64().unwrap_or(5) as usize;
                news_outcome(topic, fetch_news(topic, max_articles).await)
            }
            "web_search" => {
                let query = args["query"].as_str().unwrap_or("");
                let max_results = args
                    .get("max_results")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(5) as usize;

                if query.is_empty() {
                    return ToolExecutionOutcome::error("Query is required");
                }

                // INVARIANT: Resolved over the configured provider set — NOT over the chat
                // model's provider, so a user whose chat provider has no search
                // tool still searches via another configured one. The chain
                // itself owns backend selection, fallthrough, and the
                // nothing-configured message; see `llm::web_search`.
                let capture = crate::engine::AuxCapture::new(
                    &self.event_bus,
                    thread_id,
                    crate::engine::ContextPurpose::WebSearch,
                );
                let chain = self.current_web_search();
                if chain.backend_ids().is_empty() {
                    return ToolExecutionOutcome::error_with_summary(
                        NO_SEARCH_BACKEND,
                        "No search backend configured",
                    );
                }
                match capture.search(&chain, query, max_results).await {
                    Ok(result) => search_outcome(result),
                    Err(e) if e.is::<SearchBackendsFailed>() => {
                        let reason = e.to_string();
                        ToolExecutionOutcome::error_with_summary(&reason, &reason)
                    }
                    Err(_) => ToolExecutionOutcome::error("Search failed"),
                }
            }
            _ => ToolExecutionOutcome::error(format!("Unknown web tool: {name}")),
        }
    }
}

fn parse_gdelt_articles(body: &str, max_articles: usize) -> Result<Vec<String>, String> {
    if body.trim().is_empty() {
        return Ok(Vec::new());
    }
    let json: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| format!("news search failed parsing the GDELT response: {}", e))?;
    let Some(articles) = json.get("articles").and_then(|v| v.as_array()) else {
        return Err("news search failed: the GDELT response has no 'articles' list".to_string());
    };
    Ok(articles
        .iter()
        .take(max_articles)
        .map(render_article)
        .collect())
}

fn render_article(article: &serde_json::Value) -> String {
    let title = article["title"].as_str().unwrap_or("Untitled");
    let url = article["url"].as_str().unwrap_or("");
    let source = article["domain"].as_str().unwrap_or("Unknown");
    let date = article["seendate"].as_str().unwrap_or("");
    format!(
        "**[{}]** {} ({})\n  {}",
        source,
        title,
        gdelt_date(date),
        url
    )
}

fn gdelt_date(seendate: &str) -> String {
    let head: Vec<char> = seendate.chars().take(8).collect();
    if head.len() < 8 {
        return seendate.to_string();
    }
    format!(
        "{}-{}-{}",
        head[..4].iter().collect::<String>(),
        head[4..6].iter().collect::<String>(),
        head[6..8].iter().collect::<String>()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_with_no_articles_list_is_an_error_not_an_empty_result() {
        for body in [
            r#"{"status":"rate limited"}"#,
            r#"{"articles":"oops"}"#,
            r#"[]"#,
        ] {
            let err = parse_gdelt_articles(body, 5)
                .expect_err("a body carrying no articles list must not read as no news");
            assert!(err.contains("'articles' list"), "got: {err}");
        }
    }

    #[test]
    fn an_empty_body_is_a_genuine_no_results_answer() {
        assert_eq!(parse_gdelt_articles("", 5), Ok(Vec::new()));
        assert_eq!(parse_gdelt_articles("   \n", 5), Ok(Vec::new()));
        assert!(matches!(
            news_outcome("sample", parse_gdelt_articles(r#"{"articles":[]}"#, 5)),
            ToolExecutionOutcome::Empty { .. }
        ));
    }

    #[test]
    fn an_unparseable_body_names_the_parse_failure() {
        let err = parse_gdelt_articles("Your query was too short", 5).unwrap_err();
        assert!(err.contains("parsing the GDELT response"), "got: {err}");
    }

    #[test]
    fn articles_render_with_source_title_date_and_url() {
        let body = r#"{"articles":[
            {"title":"A","url":"https://example.com/a","domain":"example.com",
             "seendate":"20260907T101500Z"},
            {"title":"B","url":"https://example.org/b","domain":"example.org",
             "seendate":"20260906T090000Z"}
        ]}"#;
        let rendered = parse_gdelt_articles(body, 5).expect("a well-formed body renders");
        assert_eq!(rendered.len(), 2);
        assert_eq!(
            rendered[0],
            "**[example.com]** A (2026-09-07)\n  https://example.com/a"
        );
        assert!(rendered[1].contains("2026-09-06"), "got: {}", rendered[1]);
    }

    #[test]
    fn the_article_cap_is_applied_to_the_parsed_list() {
        let body = r#"{"articles":[{"title":"A"},{"title":"B"},{"title":"C"}]}"#;
        assert_eq!(parse_gdelt_articles(body, 2).unwrap().len(), 2);
        assert_eq!(parse_gdelt_articles(body, 0).unwrap().len(), 0);
    }

    #[test]
    fn a_sparse_article_falls_back_to_named_placeholders() {
        let rendered = render_article(&serde_json::json!({}));
        assert!(rendered.contains("Untitled"), "got: {rendered}");
        assert!(rendered.contains("Unknown"), "got: {rendered}");
    }

    #[test]
    fn a_seendate_too_short_to_hold_a_day_is_passed_through() {
        assert_eq!(gdelt_date(""), "");
        assert_eq!(gdelt_date("2026"), "2026");
        assert_eq!(gdelt_date("20260907"), "2026-09-07");
    }
}

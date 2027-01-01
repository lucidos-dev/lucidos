use lucidos_engine::core::prefs::MODEL_MEMORY;
use lucidos_engine::engine::aux_purpose::AuxCall;
use lucidos_engine::engine::{AuxCapture, ContextPurpose};
use lucidos_engine::log_legacy;
use lucidos_llm_providers::llm::VertexProvider;
use lucidos_memory::memory::extractor::extract_facts;

const CODING_BRIEF: &str =
    "Run the two demo rig smokes SANDBOXED. Start with step 1, the sandbox check.";

#[tokio::test]
async fn test_extraction_does_not_leak_system_context() {
    let project_id = match std::env::var("VERTEX_PROJECT_ID") {
        Ok(id) => id,
        Err(_) => {
            log_legacy!("[Memory] Skipping: VERTEX_PROJECT_ID not set");
            return;
        }
    };
    let location = std::env::var("VERTEX_REGION").unwrap_or_else(|_| "europe-west1".to_string());

    let vertex = VertexProvider::new(
        project_id,
        location,
        MODEL_MEMORY.default_text().to_string(),
    )
    .expect("vertex provider builds");
    let call = AuxCall::over(std::sync::Arc::new(vertex), ContextPurpose::Memory);

    let context = "Background:\n- The user is Jane Smith, born 01.01.1990, works at FakeCorp as a data scientist";
    let content = "Temperature control loop completed. Adjusted 3 heat pumps down by 1°C each. Outside temp 2°C.";

    let capture = AuxCapture::discarding(ContextPurpose::Memory);
    let facts = extract_facts(content, Some(context), None, &call, &capture)
        .await
        .expect("extraction should succeed");

    extract_facts(CODING_BRIEF, Some(context), None, &call, &capture)
        .await
        .expect("an imperative brief must parse on the live memory model");

    let all_text: String = facts
        .iter()
        .map(|f| format!("{} {}", f.fact, f.entities.join(" ")))
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();

    assert!(
        !all_text.contains("jane smith"),
        "Leaked user name from system context: {}",
        all_text
    );
    assert!(
        !all_text.contains("1990"),
        "Leaked birth date from system context: {}",
        all_text
    );
    assert!(
        !all_text.contains("fakecorp"),
        "Leaked employer from system context: {}",
        all_text
    );
    assert!(
        !all_text.contains("data scientist"),
        "Leaked job title from system context: {}",
        all_text
    );
}

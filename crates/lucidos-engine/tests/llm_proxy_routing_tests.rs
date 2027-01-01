use lucidos_engine::llm::tool_names as tn;
use lucidos_engine::llm::tools::proxy_tools;

#[test]
fn the_plan_route_has_no_app_proxy() {
    assert!(
        lucidos_engine::engine::ports::proxy::model_proxy_info("chatgpt-plan", "gpt-6.1-sol")
            .is_none()
    );
}

#[test]
fn proxy_request_names_every_builtin_provider_proxy() {
    let tools = proxy_tools();
    let proxy_request = tools
        .iter()
        .find(|t| t.name == tn::PROXY_REQUEST)
        .expect("proxy_request is defined");
    for (proxy_name, _) in lucidos_engine::engine::ports::proxy::BUILTIN_PROXY_SPECS {
        assert!(
            proxy_request.description.contains(proxy_name),
            "proxy_request must name the builtin '{}'",
            proxy_name
        );
    }
}

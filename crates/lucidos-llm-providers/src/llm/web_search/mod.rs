mod anthropic;
mod chatgpt_plan;
pub(crate) mod openai;
mod vertex;

pub use anthropic::AnthropicServerToolSearch;
pub use chatgpt_plan::ChatGptPlanSearch;
pub use openai::OpenAiResponsesSearch;
pub use vertex::VertexGroundingSearch;

pub use lucidos_engine::llm::web_search::{
    format_search_result, SearchAnswer, WebSearchChain, WebSearchProvider, WebSearchResult,
    SEARCH_SYSTEM_PROMPT,
};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

#[derive(Debug, Serialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: &'static str,
    pub id: u64,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
}

impl JsonRpcRequest {
    pub fn new(id: u64, method: &str, params: Option<serde_json::Value>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            method: method.to_string(),
            params,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct JsonRpcNotification {
    pub jsonrpc: &'static str,
    pub method: String,
}

impl JsonRpcNotification {
    pub fn new(method: &str) -> Self {
        Self {
            jsonrpc: "2.0",
            method: method.to_string(),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct JsonRpcResponse {
    pub id: Option<u64>,
    pub result: Option<serde_json::Value>,
    pub error: Option<JsonRpcError>,
}

/// One line from a server.
///
/// INVARIANT: A line with a `method` is never a [`Incoming::Response`], whatever its id.
/// The server numbers its own requests, so one can carry the id of our call.
#[derive(Debug)]
pub enum Incoming<'a> {
    Response(JsonRpcResponse),
    Request(ServerRequest<'a>),
    Notification,
}

#[derive(Debug)]
pub struct ServerRequest<'a> {
    pub id: &'a RawValue,
    pub method: String,
}

impl<'a> Incoming<'a> {
    pub fn parse(line: &'a [u8]) -> Option<Self> {
        #[derive(Deserialize)]
        struct Head<'a> {
            #[serde(borrow)]
            id: Option<&'a RawValue>,
            method: Option<String>,
        }
        let head: Head = serde_json::from_slice(line).ok()?;
        match (head.method, head.id) {
            (Some(method), Some(id)) => Some(Self::Request(ServerRequest { id, method })),
            (Some(_), None) => Some(Self::Notification),
            (None, _) => serde_json::from_slice(line).ok().map(Self::Response),
        }
    }
}

const METHOD_NOT_FOUND: i64 = -32601;

#[derive(Debug, Serialize)]
pub struct JsonRpcReply<'a> {
    pub jsonrpc: &'static str,
    pub id: &'a RawValue,
    #[serde(flatten)]
    pub outcome: ReplyOutcome,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReplyOutcome {
    Result(serde_json::Value),
    Error(JsonRpcError),
}

impl<'a> JsonRpcReply<'a> {
    pub fn to(request: &ServerRequest<'a>) -> Self {
        let outcome = match request.method.as_str() {
            "ping" => ReplyOutcome::Result(serde_json::json!({})),
            method => ReplyOutcome::Error(JsonRpcError {
                code: METHOD_NOT_FOUND,
                message: format!("Method not found: {method}"),
            }),
        };
        Self {
            jsonrpc: "2.0",
            id: request.id,
            outcome,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct InitializeParams {
    #[serde(rename = "protocolVersion")]
    pub protocol_version: String,
    pub capabilities: ClientCapabilities,
    #[serde(rename = "clientInfo")]
    pub client_info: ClientInfo,
}

#[derive(Debug, Serialize)]
pub struct ClientCapabilities {}

#[derive(Debug, Serialize)]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Deserialize)]
pub struct InitializeResult {
    #[serde(rename = "protocolVersion")]
    pub protocol_version: String,
    #[serde(rename = "serverInfo")]
    pub server_info: Option<ServerInfo>,
}

#[derive(Debug, Deserialize)]
pub struct ServerInfo {
    pub name: Option<String>,
    pub version: Option<String>,
}

pub use crate::engine::thread_events::McpTool;

#[derive(Debug, Deserialize)]
pub struct ToolsListResult {
    pub tools: Vec<McpTool>,
    #[serde(rename = "nextCursor")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ToolCallParams {
    pub name: String,
    pub arguments: serde_json::Value,
}

#[derive(Debug, Deserialize)]
pub struct ToolCallResult {
    pub content: Vec<ToolCallContent>,
    #[serde(rename = "isError", default)]
    pub is_error: bool,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
pub enum ToolCallContent {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image")]
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
    #[serde(rename = "resource")]
    Resource { resource: serde_json::Value },
    /// INVARIANT: Any block type this build does not know, such as `audio` or
    /// `resource_link` from a later MCP revision. We advertise one revision but
    /// never refuse a newer server, so these arrive. Without this arm, a single
    /// unknown block fails the result and discards the usable text beside it.
    #[serde(other)]
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialize_jsonrpc_request() {
        let req = JsonRpcRequest::new(1, "initialize", Some(serde_json::json!({"test": true})));
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains("\"jsonrpc\":\"2.0\""));
        assert!(json.contains("\"id\":1"));
        assert!(json.contains("\"method\":\"initialize\""));
    }

    #[test]
    fn deserialize_jsonrpc_response_success() {
        let json = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05"}}"#;
        let resp: JsonRpcResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.id, Some(1));
        assert!(resp.result.is_some());
        assert!(resp.error.is_none());
    }

    #[test]
    fn deserialize_jsonrpc_response_error() {
        let json =
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"Method not found"}}"#;
        let resp: JsonRpcResponse = serde_json::from_str(json).unwrap();
        assert!(resp.error.is_some());
        assert_eq!(resp.error.unwrap().code, -32601);
    }

    #[test]
    fn a_line_is_a_response_only_without_a_method() {
        let kind = |line: &str| match Incoming::parse(line.as_bytes()) {
            Some(Incoming::Response(response)) => format!("response {:?}", response.id),
            Some(Incoming::Request(asked)) => format!("request {} {}", asked.id, asked.method),
            Some(Incoming::Notification) => "notification".to_string(),
            None => "nothing".to_string(),
        };
        assert_eq!(kind(r#"{"id":7,"result":{}}"#), "response Some(7)");
        assert_eq!(kind(r#"{"id":7,"method":"ping"}"#), "request 7 ping");
        assert_eq!(kind(r#"{"id":"a","method":"ping"}"#), "request \"a\" ping");
        assert_eq!(kind(r#"{"method":"notifications/x"}"#), "notification");
        assert_eq!(kind(r#"{"id":7,"method":5}"#), "nothing");
        assert_eq!(kind(""), "nothing");
        assert_eq!(kind("starting up"), "nothing");
    }

    #[test]
    fn deserialize_mcp_tool() {
        let json = r#"{"name":"create_object","description":"Create a 3D object","inputSchema":{"type":"object","properties":{"name":{"type":"string"}}}}"#;
        let tool: McpTool = serde_json::from_str(json).unwrap();
        assert_eq!(tool.name, "create_object");
        assert_eq!(tool.description.as_deref(), Some("Create a 3D object"));
        assert!(tool.input_schema.is_some());
    }

    #[test]
    fn deserialize_tool_call_result() {
        let json = r#"{"content":[{"type":"text","text":"Object created"}],"isError":false}"#;
        let result: ToolCallResult = serde_json::from_str(json).unwrap();
        assert!(!result.is_error);
        assert_eq!(result.content.len(), 1);
        match &result.content[0] {
            ToolCallContent::Text { text } => assert_eq!(text, "Object created"),
            _ => panic!("Expected text content"),
        }
    }

    #[test]
    fn an_unknown_content_block_keeps_the_text_beside_it() {
        let json = r#"{"content":[
            {"type":"audio","data":"AAAA","mimeType":"audio/wav"},
            {"type":"text","text":"still useful"}
        ]}"#;
        let result: ToolCallResult = serde_json::from_str(json).unwrap();

        assert_eq!(result.content.len(), 2);
        assert!(matches!(result.content[0], ToolCallContent::Unknown));
        match &result.content[1] {
            ToolCallContent::Text { text } => assert_eq!(text, "still useful"),
            other => panic!("expected the text block, got {other:?}"),
        }
    }
}

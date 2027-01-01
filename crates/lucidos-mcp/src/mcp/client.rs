use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::time::Instant;

use super::types::*;
use super::{McpContentPart, McpToolOutput};
use crate::core::user_path::augmented_user_path;
use crate::core::{
    apply_to_subprocess_env, argv_secret_values, inherited_secret_env, known_secret_forms,
    redact_argv, redact_subprocess_output, subprocess_secret_values, InheritedSecrets, McpEnvValue,
    McpServer,
};
use crate::engine::thread_events::ActorMode;

/// INVARIANT: The most one JSON-RPC frame may carry, its newline excluded.
///
/// A frame past this is a framing fault, not a big result, so the call errors
/// instead of truncating. A cut frame parses as nothing. Its tail is then read
/// as further garbage frames. The caller sees "failed to parse" where the real
/// cause is a missing newline. The figure is generous next to any real tool
/// result, a base64 image included. It is also the ceiling on what one call in
/// flight can hold in memory.
pub(super) const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// The most pages one `tools/list` may take.
pub(super) const MAX_TOOL_PAGES: usize = 100;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

const MAX_STDERR_CHUNK_BYTES: usize = 8 * 1024;

fn error_text(parts: &[McpContentPart]) -> String {
    parts
        .iter()
        .map(|part| match part {
            McpContentPart::Text(text) | McpContentPart::Other(text) => text.clone(),
            McpContentPart::Image { mime_type, data } => {
                format!("[Image: {} ({} bytes)]", mime_type, data.len())
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn mcp_client_name(mode: ActorMode) -> &'static str {
    match mode {
        ActorMode::Agent => "Lucidos Agent",
        ActorMode::Engine => "Lucidos Engine",
        ActorMode::Human => "Lucidos",
    }
}

fn spawn_log_line(server_label: &str, command: &str, args: &[String]) -> String {
    format!(
        "[MCP] Spawning '{server_label}': {command} {}",
        redact_argv(args)
    )
}

/// Every secret `server`'s process can print to its error output.
fn launch_secret_values(
    server: &McpServer,
    stored_env: &[(String, String)],
    env: &HashMap<String, String>,
) -> Vec<String> {
    let env_pairs: Vec<(String, String)> = env
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .chain(stored_env.iter().cloned())
        .collect();
    let mut secrets = subprocess_secret_values(&env_pairs, inherited_secret_env());
    secrets.extend(argv_secret_values(&server.args));
    let credentials = server
        .env
        .iter()
        .filter(|(_, stored)| matches!(stored, McpEnvValue::Credential { .. }))
        .filter_map(|(name, _)| env.get(name));
    secrets.extend(credentials.flat_map(|value| known_secret_forms(value)));
    secrets
}

#[derive(Debug, PartialEq, Eq)]
enum CappedRead {
    Line,
    Eof,
    OverCap,
}

/// INVARIANT: Read one newline-terminated line into `buf`, refusing to grow past `cap`.
///
/// `read_line` has no cap. A server holding its newline back could therefore
/// grow the buffer for a whole 30s deadline and take the engine down with it.
/// Reading through `fill_buf` puts the check on every chunk instead.
async fn read_capped_line<R: AsyncBufRead + Unpin + ?Sized>(
    reader: &mut R,
    cap: usize,
    buf: &mut Vec<u8>,
) -> std::io::Result<CappedRead> {
    loop {
        // INVARIANT: Checked at the top, so `room` below can never underflow, whatever
        // buffer a caller hands in.
        if buf.len() > cap {
            return Ok(CappedRead::OverCap);
        }
        let room = cap + 1 - buf.len();
        let (found, used) = {
            let available = reader.fill_buf().await?;
            if available.is_empty() {
                let ended = if buf.is_empty() {
                    CappedRead::Eof
                } else {
                    CappedRead::Line
                };
                return Ok(ended);
            }
            let window = &available[..room.min(available.len())];
            match window.iter().position(|b| *b == b'\n') {
                Some(i) => {
                    buf.extend_from_slice(&window[..=i]);
                    (true, i + 1)
                }
                None => {
                    buf.extend_from_slice(window);
                    (false, window.len())
                }
            }
        };
        reader.consume(used);
        if found {
            return Ok(CappedRead::Line);
        }
    }
}

async fn next_stderr_chunk<R: AsyncBufRead + Unpin>(reader: &mut R) -> Option<Vec<u8>> {
    let mut chunk = Vec::new();
    match read_capped_line(reader, MAX_STDERR_CHUNK_BYTES, &mut chunk).await {
        Ok(CappedRead::Line) | Ok(CappedRead::OverCap) => Some(chunk),
        Ok(CappedRead::Eof) | Err(_) => None,
    }
}

/// INVARIANT: Closes the connection when dropped before the whole frame is out.
///
/// That covers a write error, the time limit and a cancelled call. Half a
/// message stays in the pipe in each case, and the server would read the next
/// request as the rest of it.
struct FrameInFlight<'a> {
    client: &'a mut McpClient,
    sent: bool,
}

impl Drop for FrameInFlight<'_> {
    fn drop(&mut self) {
        if !self.sent {
            self.client.close_broken();
        }
    }
}

/// How long a failed start waits for the rest of the server's standard error.
const LAST_WORDS_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

const LAST_WORDS_MAX_CHARS: usize = 300;

/// A server that cannot start says why on its standard error, and no error of
/// the protocol does.
fn with_last_words(error: &str, said: &str) -> String {
    if said.is_empty() {
        return error.to_string();
    }
    let said: String = said.chars().take(LAST_WORDS_MAX_CHARS).collect();
    format!("{error}. It said: {said}")
}

pub struct McpClient {
    child: Child,
    stdin: ChildStdin,
    /// INVARIANT: Set once the stream can no longer carry a request. It never clears.
    broken: bool,
    reader: BufReader<ChildStdout>,
    next_id: AtomicU64,
    server_label: String,
    pub(super) request_timeout: Duration,
    pub tools: Arc<[McpTool]>,
    pub server_name: Option<String>,
}

impl McpClient {
    pub async fn connect(
        sandbox: &crate::runtime::agent_sandbox::Sandbox,
        server: &McpServer,
        stored_env: &[(String, String)],
        env: &HashMap<String, String>,
        mode: ActorMode,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let (server_label, command) = (server.id.as_str(), server.command.as_str());
        log_legacy!("{}", spawn_log_line(server_label, command, &server.args));

        let mut cmd = sandbox.command(command)?;
        cmd.args(&server.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::runtime::spawn_env::isolate_in_process_group(&mut cmd);
        apply_to_subprocess_env(&mut cmd, stored_env, InheritedSecrets::Keep);

        if !env.contains_key("PATH") {
            cmd.env(
                "PATH",
                augmented_user_path(
                    std::env::var_os("PATH"),
                    std::env::var_os("HOME").map(PathBuf::from).as_deref(),
                ),
            );
        }

        for (k, v) in env {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound && !command.contains('/') {
                format!(
                    "Failed to spawn MCP server '{command}': {e}. '{command}' was not found on \
                     PATH — a packaged build only searches /usr/bin:/bin:/usr/sbin:/sbin plus \
                     common install dirs (Homebrew, npm, ~/.local/bin). Use an absolute path to \
                     the command, or install its interpreter (node/npx/uvx/python) in a standard \
                     location."
                )
            } else {
                format!("Failed to spawn MCP server '{command}': {e}")
            }
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or("Failed to capture MCP server stdin")?;
        let stdout = child
            .stdout
            .take()
            .ok_or("Failed to capture MCP server stdout")?;

        let last_words = Arc::new(Mutex::new(String::new()));
        let said = last_words.clone();
        let stderr_read = child.stderr.take().map(|stderr| {
            let label = server_label.to_string();
            let secrets = launch_secret_values(server, stored_env, env);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                while let Some(chunk) = next_stderr_chunk(&mut reader).await {
                    let text = String::from_utf8_lossy(&chunk);
                    let trimmed = text.trim_end();
                    if !trimmed.is_empty() {
                        let masked = redact_subprocess_output(trimmed, &secrets);
                        log_legacy!("[MCP:stderr] [{}] {}", label, masked);
                        *said.lock().unwrap() = masked;
                    }
                }
            })
        });

        let mut client = Self {
            child,
            stdin,
            broken: false,
            reader: BufReader::new(stdout),
            next_id: AtomicU64::new(1),
            server_label: server_label.to_string(),
            request_timeout: REQUEST_TIMEOUT,
            tools: Vec::new().into(),
            server_name: None,
        };

        let started = match client.handshake(mode).await {
            Ok(()) => client.discover_tools().await,
            failed => failed,
        };
        if let Err(error) = started {
            client.kill_now();
            if let Some(read) = stderr_read {
                let _ = tokio::time::timeout(LAST_WORDS_WAIT, read).await;
            }
            let said = last_words.lock().unwrap();
            return Err(with_last_words(&error.to_string(), &said).into());
        }

        Ok(client)
    }

    async fn handshake(
        &mut self,
        mode: ActorMode,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let params = InitializeParams {
            protocol_version: "2024-11-05".to_string(),
            capabilities: ClientCapabilities {},
            client_info: ClientInfo {
                name: mcp_client_name(mode).to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
            },
        };

        let deadline = self.deadline();
        let response = self
            .request_by(deadline, "initialize", Some(serde_json::to_value(&params)?))
            .await?;

        if let Some(err) = &response.error {
            return Err(format!(
                "MCP server '{}' failed initialize: {} (code {})",
                self.server_label, err.message, err.code
            )
            .into());
        }
        let Some(result) = response.result else {
            return Err(format!(
                "MCP server '{}' answered initialize with neither a result nor an error",
                self.server_label
            )
            .into());
        };
        if let Ok(init) = serde_json::from_value::<InitializeResult>(result) {
            log_legacy!(
                "[MCP] '{}' speaks protocol {}",
                self.server_label,
                init.protocol_version
            );
            if let Some(info) = &init.server_info {
                self.server_name = info.name.clone();
                log_legacy!(
                    "[MCP] '{}' is {} v{}",
                    self.server_label,
                    info.name.as_deref().unwrap_or("unknown"),
                    info.version.as_deref().unwrap_or("?")
                );
            }
        }

        let initialized = "notifications/initialized";
        let sent = tokio::time::timeout_at(
            deadline,
            self.write_frame(&JsonRpcNotification::new(initialized)),
        )
        .await;
        sent.unwrap_or_else(|_| Err(self.timed_out(initialized).into()))
    }

    /// INVARIANT: Call tools/list and cache the whole list, page by page.
    ///
    /// A `tools/list` that FAILED is a failure, never a server with no tools.
    /// A list cut short is one too: the page would show a healthy server with
    /// tools missing. An empty `tools` array is the other thing, and it still
    /// succeeds.
    async fn discover_tools(&mut self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let deadline = self.deadline();
        let mut tools = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_TOOL_PAGES {
            let page = self.list_tools_page(deadline, cursor.take()).await?;
            tools.extend(page.tools);
            let Some(next) = page.next_cursor.filter(|next| !next.is_empty()) else {
                log_legacy!(
                    "[MCP] '{}' advertised {} tools",
                    self.server_label,
                    tools.len()
                );
                self.tools = tools.into();
                return Ok(());
            };
            if !seen.insert(next.clone()) {
                return Err(format!(
                    "MCP server '{}' repeated a page of its tools/list, so the list never \
                     ends. The server was not started.",
                    self.server_label
                )
                .into());
            }
            cursor = Some(next);
        }
        Err(format!(
            "MCP server '{}' sent more than {} pages of tools/list. The server was not started.",
            self.server_label, MAX_TOOL_PAGES
        )
        .into())
    }

    async fn list_tools_page(
        &mut self,
        deadline: Instant,
        cursor: Option<String>,
    ) -> Result<ToolsListResult, Box<dyn std::error::Error + Send + Sync>> {
        let params = cursor.map(|cursor| serde_json::json!({ "cursor": cursor }));
        let response = self.request_by(deadline, "tools/list", params).await?;

        if let Some(err) = &response.error {
            return Err(format!(
                "MCP server '{}' failed tools/list: {} (code {}). It offers no callable \
                 tools until that answers, so it was not started.",
                self.server_label, err.message, err.code
            )
            .into());
        }
        let Some(result) = response.result else {
            return Err(format!(
                "MCP server '{}' answered tools/list with neither a result nor an error",
                self.server_label
            )
            .into());
        };
        serde_json::from_value(result).map_err(|e| {
            format!(
                "MCP server '{}' sent a tools/list Lucidos could not parse: {}",
                self.server_label, e
            )
            .into()
        })
    }

    pub async fn call_tool(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<McpToolOutput, Box<dyn std::error::Error + Send + Sync>> {
        let params = ToolCallParams {
            name: name.to_string(),
            arguments,
        };

        let response = self
            .request_by(
                self.deadline(),
                "tools/call",
                Some(serde_json::to_value(&params)?),
            )
            .await?;

        if let Some(err) = &response.error {
            return Err(format!(
                "MCP tool call '{}' failed: {} (code {})",
                name, err.message, err.code
            )
            .into());
        }

        if let Some(result) = response.result {
            let call_result: ToolCallResult = serde_json::from_value(result)
                .map_err(|e| format!("Failed to parse tool call result: {}", e))?;

            let parts: Vec<McpContentPart> = call_result
                .content
                .into_iter()
                .map(|content| match content {
                    ToolCallContent::Text { text } => McpContentPart::Text(text),
                    ToolCallContent::Image { data, mime_type } => {
                        McpContentPart::Image { mime_type, data }
                    }
                    ToolCallContent::Resource { .. } => {
                        McpContentPart::Other("[Resource content]".to_string())
                    }
                    ToolCallContent::Unknown => {
                        crate::log_legacy!(
                            "[MCP] Server '{}' tool '{}' returned an unsupported content block",
                            self.server_label,
                            name
                        );
                        McpContentPart::Other("[Unsupported content]".to_string())
                    }
                })
                .collect();

            if call_result.is_error {
                return Err(
                    format!("MCP tool '{}' returned error: {}", name, error_text(&parts)).into(),
                );
            }

            Ok(McpToolOutput { parts })
        } else {
            Err(format!("MCP tool '{}': no result in response", name).into())
        }
    }

    async fn write_frame<T: serde::Serialize>(
        &mut self,
        frame: &T,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let mut line = serde_json::to_string(frame)?;
        line.push('\n');
        let mut in_flight = FrameInFlight {
            client: self,
            sent: false,
        };
        let stdin = &mut in_flight.client.stdin;
        let written = match stdin.write_all(line.as_bytes()).await {
            Ok(()) => stdin.flush().await,
            Err(e) => Err(e),
        };
        in_flight.sent = written.is_ok();
        drop(in_flight);
        written.map_err(|e| {
            format!(
                "Failed to write to MCP server '{}': {}",
                self.server_label, e
            )
            .into()
        })
    }

    fn deadline(&self) -> Instant {
        Instant::now() + self.request_timeout
    }

    fn timed_out(&self, method: &str) -> String {
        let closed = if self.broken {
            ". The server had stopped reading, so its process was closed"
        } else {
            ""
        };
        format!(
            "MCP request '{}' to server '{}' timed out after {}s{}",
            method,
            self.server_label,
            self.request_timeout.as_secs(),
            closed
        )
    }

    /// INVARIANT: One limit covers the whole exchange: sending the request, answering
    /// what the server asks meanwhile, and waiting for the answer.
    async fn request_by(
        &mut self,
        deadline: Instant,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<JsonRpcResponse, Box<dyn std::error::Error + Send + Sync>> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let request = JsonRpcRequest::new(id, method, params);
        match tokio::time::timeout_at(deadline, self.exchange(id, &request)).await {
            Ok(answered) => answered,
            Err(_) => Err(self.timed_out(method).into()),
        }
    }

    async fn exchange(
        &mut self,
        id: u64,
        request: &JsonRpcRequest,
    ) -> Result<JsonRpcResponse, Box<dyn std::error::Error + Send + Sync>> {
        self.write_frame(request).await?;
        loop {
            let mut buf: Vec<u8> = Vec::new();
            match read_capped_line(&mut self.reader, MAX_FRAME_BYTES, &mut buf).await {
                Ok(CappedRead::Eof) => {
                    self.close_broken();
                    return Err(format!(
                        "MCP server '{}' closed its output, so its connection was closed",
                        self.server_label
                    )
                    .into());
                }
                Ok(CappedRead::OverCap) => {
                    // INVARIANT: Finding where this frame ends means reading the rest of
                    // it, which is the unbounded read the cap exists to stop.
                    // So the stream cannot be resynchronised. The process is
                    // killed rather than left to answer the next call with the
                    // tail of the one that broke it.
                    self.close_broken();
                    return Err(format!(
                        "MCP server '{}' sent more than {} bytes with no newline. That breaks \
                         JSON-RPC framing, so the frame was refused and the connection closed. \
                         It is a fault in the server, not a large tool result.",
                        self.server_label, MAX_FRAME_BYTES
                    )
                    .into());
                }
                Ok(CappedRead::Line) => match Incoming::parse(buf.trim_ascii()) {
                    Some(Incoming::Request(asked)) => {
                        self.write_frame(&JsonRpcReply::to(&asked)).await?;
                    }
                    Some(Incoming::Response(response)) if response.id == Some(id) => {
                        return Ok(response);
                    }
                    Some(Incoming::Response(_) | Incoming::Notification) | None => {}
                },
                Err(e) => {
                    self.close_broken();
                    return Err(format!(
                        "Failed to read from MCP server '{}': {}",
                        self.server_label, e
                    )
                    .into());
                }
            }
        }
    }

    /// INVARIANT: Whether the server process has exited, or was closed as broken.
    ///
    /// A probe that could not run is unknown, never a "no", so an `Err` from
    /// `try_wait` answers `false`. Reading unknown as "exited" would drop a
    /// server that is still serving calls, and the caller cannot get it back
    /// mid-turn. The other way costs one stale entry until the next probe.
    pub fn has_exited(&mut self) -> bool {
        self.broken || matches!(self.child.try_wait(), Ok(Some(_)))
    }

    pub(super) fn is_broken(&self) -> bool {
        self.broken
    }

    fn close_broken(&mut self) {
        self.broken = true;
        self.kill_now();
    }

    /// INVARIANT: Kill the server and every process it started, giving them a grace to
    /// clean up first.
    ///
    /// The server leads its own process group, so signalling the group reaches
    /// its descendants. `Child::id` answers `None` once the child is reaped,
    /// which is exactly when its pid may be recycled and must not be signalled.
    pub async fn shutdown(&mut self) {
        if let Some(pid) = self.child.id() {
            crate::runtime::spawn_env::graceful_kill_child_process_group(
                pid,
                crate::runtime::GROUP_TEARDOWN_GRACE,
            )
            .await;
        }
        let _ = self.child.start_kill();
        match tokio::time::timeout(std::time::Duration::from_secs(3), self.child.wait()).await {
            Ok(_) => {}
            Err(_) => {
                let _ = self.child.kill().await;
            }
        }
    }

    fn kill_now(&mut self) {
        if let Some(pid) = self.child.id() {
            crate::runtime::spawn_env::kill_child_process_group_now(pid);
        }
        let _ = self.child.start_kill();
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        self.kill_now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::tests::server_row;

    #[test]
    fn the_spawn_log_line_never_carries_an_argument_secret() {
        let args: Vec<String> = ["-y", "search-server", "--api-key", "opaque-secret-value"]
            .map(String::from)
            .to_vec();
        let line = spawn_log_line("search", "npx", &args);
        assert_eq!(
            line,
            "[MCP] Spawning 'search': npx -y search-server --api-key [REDACTED]"
        );
    }

    #[test]
    fn a_stderr_line_echoing_a_launch_secret_is_masked() {
        let server = McpServer {
            args: ["--api-key", "opaque-argv-secret"]
                .map(String::from)
                .to_vec(),
            ..server_row("search", &[])
        };
        let env = HashMap::from([(
            "SEARCH_API_KEY".to_string(),
            "opaque-env-secret".to_string(),
        )]);
        let stored_env = [(
            "OTHER_API_KEY".to_string(),
            "opaque-stored-secret".to_string(),
        )];
        let secrets = launch_secret_values(&server, &stored_env, &env);
        assert_eq!(
            redact_subprocess_output(
                "key opaque-argv-secret, env opaque-env-secret, stored opaque-stored-secret",
                &secrets
            ),
            "key [REDACTED], env [REDACTED], stored [REDACTED]"
        );
    }

    #[tokio::test]
    async fn a_server_that_fails_to_start_is_quoted_without_its_secrets() {
        let script = "echo 'Docker is blocked for agents. key opaque-argv-secret' >&2; exit 1";
        let args = ["-c", script, "--api-key", "opaque-argv-secret"].map(String::from);
        let sandbox = crate::runtime::agent_sandbox::Sandbox::unsandboxed();
        let env = HashMap::new();
        let server = McpServer {
            command: "/bin/sh".to_string(),
            args: args.to_vec(),
            ..server_row("db", &[])
        };
        let started = McpClient::connect(&sandbox, &server, &[], &env, ActorMode::Agent);
        let Err(error) = started.await else {
            panic!("a server that exits has not started");
        };
        let error = error.to_string();
        assert!(
            error.contains("It said: Docker is blocked for agents."),
            "{error}"
        );
        assert!(!error.contains("opaque-argv-secret"), "{error}");
    }

    #[test]
    fn a_credential_is_masked_whatever_its_variable_is_called() {
        let pem = "-----BEGIN KEY-----\nopaque-first-line\r\nopaque-second-line\nend";
        let env: HashMap<String, String> = [
            ("SITE_COOKIE", "opaque-cookie"),
            ("TOKEN", "opaque-token"),
            ("IDENTITY", pem),
            ("LOG_LEVEL", "info"),
            ("REGION", "north-region"),
        ]
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .into();
        let stored = |name: &String| match name.as_str() {
            "REGION" => McpEnvValue::Plain("north-region".to_string()),
            _ => McpEnvValue::Credential {
                credential: format!("mcp-stub-{name}"),
            },
        };
        let server = McpServer {
            env: env.keys().map(|k| (k.clone(), stored(k))).collect(),
            ..server_row("stub", &[])
        };
        let secrets = launch_secret_values(&server, &[], &env);
        let logged = |line: &str| redact_subprocess_output(line, &secrets);

        assert_eq!(
            logged("cookie=opaque-cookie token=opaque-token"),
            "cookie=[REDACTED] token=[REDACTED]"
        );
        assert_eq!(logged("opaque-first-line"), "[REDACTED]");
        assert_eq!(logged("> opaque-second-line"), "> [REDACTED]");
        assert_eq!(
            logged("info: the end of north-region"),
            "info: the end of north-region",
            "short and plain settings stay readable"
        );
    }

    #[test]
    fn mcp_client_name_returns_lucidos_agent_for_agent_mode() {
        assert_eq!(mcp_client_name(ActorMode::Agent), "Lucidos Agent");
    }

    #[test]
    fn mcp_client_name_returns_lucidos_engine_for_engine_mode() {
        assert_eq!(mcp_client_name(ActorMode::Engine), "Lucidos Engine");
    }

    #[test]
    fn mcp_client_name_returns_lucidos_for_human_mode() {
        assert_eq!(mcp_client_name(ActorMode::Human), "Lucidos");
    }

    #[tokio::test]
    async fn read_capped_line_refuses_a_frame_over_the_cap() {
        let cap = 16;

        let at_cap = format!("{}\n", "x".repeat(cap));
        let mut reader = BufReader::new(at_cap.as_bytes());
        let mut buf = Vec::new();
        assert_eq!(
            read_capped_line(&mut reader, cap, &mut buf).await.unwrap(),
            CappedRead::Line
        );
        assert_eq!(buf.len(), cap + 1, "the newline is not part of the frame");

        let over_cap = format!("{}\n", "x".repeat(cap + 1));
        let mut reader = BufReader::new(over_cap.as_bytes());
        let mut buf = Vec::new();
        assert_eq!(
            read_capped_line(&mut reader, cap, &mut buf).await.unwrap(),
            CappedRead::OverCap
        );
        assert!(
            buf.len() <= cap + 1,
            "the buffer must stop at the cap, not follow the server: {}",
            buf.len()
        );
    }

    #[tokio::test]
    async fn read_capped_line_ends_a_newline_free_flood() {
        let cap = 64;
        let flood = "y".repeat(cap * 50);
        let mut reader = BufReader::new(flood.as_bytes());
        let mut buf = Vec::new();
        assert_eq!(
            read_capped_line(&mut reader, cap, &mut buf).await.unwrap(),
            CappedRead::OverCap
        );
        assert!(buf.len() <= cap + 1);
    }

    #[tokio::test]
    async fn read_capped_line_reports_a_partial_tail_then_end_of_stream() {
        let mut reader = BufReader::new("first\nsecond".as_bytes());

        let mut buf = Vec::new();
        assert_eq!(
            read_capped_line(&mut reader, 64, &mut buf).await.unwrap(),
            CappedRead::Line
        );
        assert_eq!(buf, b"first\n");

        let mut buf = Vec::new();
        assert_eq!(
            read_capped_line(&mut reader, 64, &mut buf).await.unwrap(),
            CappedRead::Line
        );
        assert_eq!(buf, b"second");

        let mut buf = Vec::new();
        assert_eq!(
            read_capped_line(&mut reader, 64, &mut buf).await.unwrap(),
            CappedRead::Eof
        );
        assert!(buf.is_empty());
    }

    #[tokio::test]
    async fn stderr_chunks_are_bounded() {
        let flood = "y".repeat(MAX_STDERR_CHUNK_BYTES * 2 + 5);
        let input = format!("{}\nshort\n", flood);
        let mut reader = BufReader::new(input.as_bytes());

        let mut chunks: Vec<Vec<u8>> = Vec::new();
        while let Some(chunk) = next_stderr_chunk(&mut reader).await {
            assert!(
                chunk.len() <= MAX_STDERR_CHUNK_BYTES + 1,
                "a chunk grew past the cap: {}",
                chunk.len()
            );
            chunks.push(chunk);
        }

        assert!(chunks.len() >= 3, "the flood is logged in pieces");
        assert_eq!(
            chunks.concat(),
            input.as_bytes(),
            "chunking must lose nothing"
        );
    }
}

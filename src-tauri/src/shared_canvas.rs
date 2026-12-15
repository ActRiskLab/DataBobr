//! Per-user / per-RDP-session Named Pipe Shared Canvas IPC.
//!
//! Enables zero-port bidirectional sync between the active GUI window and
//! external `--mcp` processes (`ZCode`, `OpenCode`, etc.):
//! - On Windows, binds `\\.\pipe\databobr-<user-sid>-<session-id>-canvas` with
//!   `reject_remote_clients(true)` so distinct RDP sessions are isolated.
//! - On non-Windows hosts, binds a Unix domain socket under `<data_dir>`.

use crate::ai_approval::{self, PendingApproval};
use crate::runtime::events::RuntimeEvents;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::RwLock;

pub const SHARED_CANVAS_UPDATED_EVENT: &str = "databobr://shared-canvas-updated";
pub const CANVAS_PIPE_OVERRIDE_ENV: &str = "DATABOBR_CANVAS_PIPE";
const PIPE_CALL_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CanvasResultSummary {
    pub columns: Vec<String>,
    pub row_count: usize,
    pub duration_ms: u64,
    pub truncated: bool,
    pub preview_rows: Vec<Vec<Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct SharedCanvasState {
    pub connection_id: Option<String>,
    pub connection_name: Option<String>,
    pub database: Option<String>,
    pub title: Option<String>,
    pub sql: String,
    pub last_result: Option<CanvasResultSummary>,
    pub source: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SharedCanvasInfo {
    pub pipe_name: String,
    pub session_id: u32,
    pub user_identity: String,
    pub transport: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSharedCanvasRequest {
    #[serde(default)]
    pub connection_id: Option<String>,
    #[serde(default)]
    pub connection_name: Option<String>,
    #[serde(default)]
    pub database: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub sql: Option<String>,
    #[serde(default)]
    pub last_result: Option<CanvasResultSummary>,
    #[serde(default)]
    pub source: Option<String>,
}

/// Restricts a SID or username segment so it is safe inside a Windows pipe path.
pub(crate) fn sanitize_pipe_segment(raw: &str) -> String {
    let sanitized: String = raw
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches('_');
    if trimmed.is_empty() {
        "user".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Formats the per-user, per-RDP-session Windows Named Pipe path.
pub fn format_windows_pipe_name(user_sid: &str, session_id: u32) -> String {
    format!(
        r"\\.\pipe\databobr-{}-{}-canvas",
        sanitize_pipe_segment(user_sid),
        session_id
    )
}

/// Converts a binary Windows `SID` buffer into `S-<revision>-<authority>-<subauth...>`.
pub(crate) fn format_sid_bytes(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 8 {
        return None;
    }
    let revision = bytes[0];
    let sub_count = bytes[1] as usize;
    if bytes.len() < 8 + sub_count * 4 {
        return None;
    }
    let mut authority: u64 = 0;
    for &b in &bytes[2..8] {
        authority = (authority << 8) | u64::from(b);
    }
    let mut out = format!("S-{revision}-{authority}");
    for i in 0..sub_count {
        let offset = 8 + i * 4;
        let sub = u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]);
        out.push('-');
        out.push_str(&sub.to_string());
    }
    Some(out)
}

#[cfg(windows)]
pub fn current_rdp_session_id() -> u32 {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;

    let mut session_id: u32 = 0;
    // SAFETY: `GetCurrentProcessId` takes no parameters and `session_id` is a valid stack pointer.
    let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id) };
    if ok != 0 {
        session_id
    } else {
        0
    }
}

#[cfg(not(windows))]
pub fn current_rdp_session_id() -> u32 {
    0
}

#[cfg(windows)]
pub fn current_user_identity() -> String {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) != 0
            && !token.is_null()
        {
            let mut needed: u32 = 0;
            let _ = GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
            if needed > 0 && needed <= 4096 {
                let mut buf = vec![0u8; needed as usize];
                if GetTokenInformation(
                    token,
                    TokenUser,
                    buf.as_mut_ptr().cast(),
                    needed,
                    &mut needed,
                ) != 0
                {
                    let token_user = &*(buf.as_ptr() as *const TOKEN_USER);
                    let sid_ptr = token_user.User.Sid as *const u8;
                    if !sid_ptr.is_null() {
                        let header = std::slice::from_raw_parts(sid_ptr, 8);
                        let sub_count = header[1] as usize;
                        let total_len = 8 + sub_count * 4;
                        if total_len <= buf.len() {
                            let sid_bytes = std::slice::from_raw_parts(sid_ptr, total_len);
                            if let Some(sid_str) = format_sid_bytes(sid_bytes) {
                                let _ = CloseHandle(token);
                                return sid_str;
                            }
                        }
                    }
                }
            }
            let _ = CloseHandle(token);
        }
    }

    std::env::var("USERNAME")
        .ok()
        .map(|s| sanitize_pipe_segment(&s))
        .unwrap_or_else(|| "user".to_string())
}

#[cfg(not(windows))]
pub fn current_user_identity() -> String {
    std::env::var("USER")
        .ok()
        .map(|s| sanitize_pipe_segment(&s))
        .unwrap_or_else(|| "user".to_string())
}

pub fn resolve_pipe_endpoint(data_dir: &Path) -> String {
    if let Ok(custom) = std::env::var(CANVAS_PIPE_OVERRIDE_ENV) {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    #[cfg(windows)]
    {
        let _ = data_dir;
        format_windows_pipe_name(&current_user_identity(), current_rdp_session_id())
    }
    #[cfg(not(windows))]
    {
        data_dir
            .join("databobr-canvas.sock")
            .to_string_lossy()
            .into_owned()
    }
}

pub fn current_info(data_dir: &Path) -> SharedCanvasInfo {
    SharedCanvasInfo {
        pipe_name: resolve_pipe_endpoint(data_dir),
        session_id: current_rdp_session_id(),
        user_identity: current_user_identity(),
        transport: if cfg!(windows) {
            "named_pipe".to_string()
        } else {
            "unix_socket".to_string()
        },
    }
}

pub async fn apply_update(
    state: &Arc<RwLock<SharedCanvasState>>,
    events: Option<&Arc<dyn RuntimeEvents>>,
    req: UpdateSharedCanvasRequest,
) -> SharedCanvasState {
    let snapshot = {
        let mut guard = state.write().await;
        if let Some(connection_id) = req.connection_id {
            guard.connection_id = Some(connection_id);
        }
        if let Some(connection_name) = req.connection_name {
            guard.connection_name = Some(connection_name);
        }
        if let Some(database) = req.database {
            guard.database = Some(database);
        }
        if let Some(title) = req.title {
            guard.title = Some(title);
        }
        if let Some(sql) = req.sql {
            guard.sql = sql;
        }
        if let Some(last_result) = req.last_result {
            guard.last_result = Some(last_result);
        }
        guard.source = req.source.unwrap_or_else(|| "gui".to_string());
        guard.updated_at = crate::ai_activity::now_iso8601();
        guard.clone()
    };

    if let Some(events) = events {
        if let Ok(payload) = serde_json::to_value(&snapshot) {
            let _ = events.emit(SHARED_CANVAS_UPDATED_EVENT, payload);
        }
    }
    snapshot
}

async fn handle_rpc_line(
    line: &str,
    pipe_name: &str,
    state: &Arc<RwLock<SharedCanvasState>>,
    events: &Arc<dyn RuntimeEvents>,
) -> Value {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": format!("Invalid JSON: {e}") }
            });
        }
    };
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(Value::Null);

    let outcome = dispatch_rpc_method(method, params, pipe_name, state, events).await;

    match outcome {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(message) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32000, "message": message }
        }),
    }
}

async fn dispatch_rpc_method(
    method: &str,
    params: Value,
    pipe_name: &str,
    state: &Arc<RwLock<SharedCanvasState>>,
    events: &Arc<dyn RuntimeEvents>,
) -> Result<Value, String> {
    match method {
        "ping" => Ok(json!({
            "alive": true,
            "pipeName": pipe_name,
            "sessionId": current_rdp_session_id(),
        })),
        "get_state" => {
            let guard = state.read().await;
            serde_json::to_value(&*guard).map_err(|e| e.to_string())
        }
        "set_sql" => {
            let mut update: UpdateSharedCanvasRequest =
                serde_json::from_value(params).map_err(|e| format!("Invalid set_sql params: {e}"))?;
            if update.source.is_none() {
                update.source = Some("mcp".to_string());
            }
            let updated = apply_update(state, Some(events), update).await;
            serde_json::to_value(updated).map_err(|e| e.to_string())
        }
        "publish_result" => {
            let mut update: UpdateSharedCanvasRequest = serde_json::from_value(params)
                .map_err(|e| format!("Invalid publish_result params: {e}"))?;
            if update.source.is_none() {
                update.source = Some("mcp".to_string());
            }
            let updated = apply_update(state, Some(events), update).await;
            serde_json::to_value(updated).map_err(|e| e.to_string())
        }
        "request_approval" => {
            let pending: PendingApproval = serde_json::from_value(params)
                .map_err(|e| format!("Invalid pending approval: {e}"))?;
            ai_approval::write_pending(&pending)?;
            let payload = serde_json::to_value(&pending).map_err(|e| e.to_string())?;
            let _ = events.emit(crate::ai_approval_watcher::PENDING_APPROVAL_EVENT, payload);
            Ok(json!({ "accepted": true, "approvalId": pending.id }))
        }
        other => Err(format!("Unknown shared canvas method: {other}")),
    }
}

async fn serve_stream<S>(
    stream: S,
    pipe_name: String,
    state: Arc<RwLock<SharedCanvasState>>,
    events: Arc<dyn RuntimeEvents>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let resp = handle_rpc_line(&line, &pipe_name, &state, &events).await;
        let mut encoded = serde_json::to_string(&resp).unwrap_or_else(|_| {
            r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"serialize error"}}"#
                .to_string()
        });
        encoded.push('\n');
        if writer.write_all(encoded.as_bytes()).await.is_err() {
            break;
        }
        let _ = writer.flush().await;
    }
}

/// Spawns the per-session Shared Canvas server loop (Named Pipe on Windows,
/// Unix domain socket elsewhere). Zero TCP ports are opened.
pub fn spawn_server(
    pipe_name: String,
    state: Arc<RwLock<SharedCanvasState>>,
    events: Arc<dyn RuntimeEvents>,
) -> crate::async_rt::JoinHandle<()> {
    crate::async_rt::spawn(async move {
        if let Err(err) = run_server(pipe_name.clone(), state, events).await {
            log::warn!("Shared Canvas IPC server ({pipe_name}) stopped: {err}");
        }
    })
}

#[cfg(windows)]
pub(crate) async fn run_server(
    pipe_name: String,
    state: Arc<RwLock<SharedCanvasState>>,
    events: Arc<dyn RuntimeEvents>,
) -> Result<(), String> {
    use tokio::net::windows::named_pipe::ServerOptions;

    let mut first = true;
    loop {
        let mut opts = ServerOptions::new();
        opts.reject_remote_clients(true);
        if first {
            opts.first_pipe_instance(true);
        }
        let server = opts
            .create(&pipe_name)
            .map_err(|e| format!("Failed to create Named Pipe '{pipe_name}': {e}"))?;
        first = false;

        if let Err(e) = server.connect().await {
            log::warn!("Named Pipe accept error on '{pipe_name}': {e}");
            continue;
        }

        let pipe_clone = pipe_name.clone();
        let state_clone = state.clone();
        let events_clone = events.clone();
        crate::async_rt::spawn(async move {
            serve_stream(server, pipe_clone, state_clone, events_clone).await;
        });
    }
}

#[cfg(not(windows))]
pub(crate) async fn run_server(
    pipe_name: String,
    state: Arc<RwLock<SharedCanvasState>>,
    events: Arc<dyn RuntimeEvents>,
) -> Result<(), String> {
    use tokio::net::UnixListener;

    let path = Path::new(&pipe_name);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    let listener = UnixListener::bind(path)
        .map_err(|e| format!("Failed to bind Unix socket '{pipe_name}': {e}"))?;

    loop {
        let (stream, _) = listener
            .accept()
            .await
            .map_err(|e| format!("Unix socket accept error: {e}"))?;
        let pipe_clone = pipe_name.clone();
        let state_clone = state.clone();
        let events_clone = events.clone();
        crate::async_rt::spawn(async move {
            serve_stream(stream, pipe_clone, state_clone, events_clone).await;
        });
    }
}

async fn exchange_line<S>(stream: S, method: &str, params: Value) -> Result<Value, String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    });
    let mut encoded = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    encoded.push('\n');

    let (reader, mut writer) = tokio::io::split(stream);
    writer
        .write_all(encoded.as_bytes())
        .await
        .map_err(|e| format!("Pipe write failed: {e}"))?;
    writer
        .flush()
        .await
        .map_err(|e| format!("Pipe flush failed: {e}"))?;

    let mut lines = BufReader::new(reader).lines();
    let line = lines
        .next_line()
        .await
        .map_err(|e| format!("Pipe read failed: {e}"))?
        .ok_or_else(|| "Pipe closed without response".to_string())?;
    let resp: Value =
        serde_json::from_str(&line).map_err(|e| format!("Invalid pipe response JSON: {e}"))?;
    if let Some(err) = resp.get("error").filter(|v| !v.is_null()) {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Pipe RPC error");
        return Err(msg.to_string());
    }
    Ok(resp.get("result").cloned().unwrap_or(Value::Null))
}

#[cfg(windows)]
pub async fn call_pipe(pipe_name: &str, method: &str, params: Value) -> Result<Value, String> {
    use tokio::net::windows::named_pipe::ClientOptions;

    let fut = async {
        const ERROR_PIPE_BUSY: i32 = 231;
        let client = loop {
            match ClientOptions::new().open(pipe_name) {
                Ok(c) => break c,
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(e) => return Err(format!("Failed to connect to pipe '{pipe_name}': {e}")),
            }
        };
        exchange_line(client, method, params).await
    };

    tokio::time::timeout(PIPE_CALL_TIMEOUT, fut)
        .await
        .map_err(|_| format!("Shared Canvas pipe '{pipe_name}' timed out"))?
}

#[cfg(not(windows))]
pub async fn call_pipe(pipe_name: &str, method: &str, params: Value) -> Result<Value, String> {
    use tokio::net::UnixStream;

    let fut = async {
        let stream = UnixStream::connect(pipe_name)
            .await
            .map_err(|e| format!("Failed to connect to socket '{pipe_name}': {e}"))?;
        exchange_line(stream, method, params).await
    };

    tokio::time::timeout(PIPE_CALL_TIMEOUT, fut)
        .await
        .map_err(|_| format!("Shared Canvas socket '{pipe_name}' timed out"))?
}

pub async fn get_canvas_state_over_pipe(data_dir: &Path) -> Result<SharedCanvasState, String> {
    let pipe = resolve_pipe_endpoint(data_dir);
    let val = call_pipe(&pipe, "get_state", json!({})).await?;
    serde_json::from_value(val).map_err(|e| format!("Invalid canvas state payload: {e}"))
}

pub async fn push_sql_to_canvas_over_pipe(
    data_dir: &Path,
    req: &UpdateSharedCanvasRequest,
) -> Result<SharedCanvasState, String> {
    let pipe = resolve_pipe_endpoint(data_dir);
    let val = call_pipe(
        &pipe,
        "set_sql",
        serde_json::to_value(req).map_err(|e| e.to_string())?,
    )
    .await?;
    serde_json::from_value(val).map_err(|e| format!("Invalid canvas state payload: {e}"))
}

pub async fn publish_result_over_pipe(
    data_dir: &Path,
    req: &UpdateSharedCanvasRequest,
) -> Result<(), String> {
    let pipe = resolve_pipe_endpoint(data_dir);
    call_pipe(
        &pipe,
        "publish_result",
        serde_json::to_value(req).map_err(|e| e.to_string())?,
    )
    .await?;
    Ok(())
}

pub async fn notify_approval_over_pipe(
    data_dir: &Path,
    pending: &PendingApproval,
) -> Result<(), String> {
    let pipe = resolve_pipe_endpoint(data_dir);
    call_pipe(
        &pipe,
        "request_approval",
        serde_json::to_value(pending).map_err(|e| e.to_string())?,
    )
    .await?;
    Ok(())
}

#[cfg(test)]
#[path = "shared_canvas_tests.rs"]
mod tests;

use crate::service::Service;
use relay_core::error::Result;
use relay_core::{Paths, RitlayError};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Notify;

const MAX_FRAME: usize = 16 * 1024 * 1024;

pub async fn serve(service: Arc<Service>, paths: Paths, shutdown: Arc<Notify>) -> Result<()> {
    std::fs::create_dir_all(&paths.runtime_dir)?;
    let _ = std::fs::set_permissions(&paths.runtime_dir, std::fs::Permissions::from_mode(0o700));
    let socket_path = paths.socket_path();
    if socket_path.exists() {
        let _ = std::fs::remove_file(&socket_path);
    }
    let listener = UnixListener::bind(&socket_path)?;
    std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;

    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = shutdown.notified() => break,
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _addr)) => {
                        let service = service.clone();
                        let shutdown = shutdown.clone();
                        let _ = connections.spawn(async move {
                            if let Err(err) = handle_connection(stream, service, shutdown).await {
                                tracing::debug!("ipc connection closed with error: {err}");
                            }
                        });
                    }
                    Err(err) => {
                        tracing::warn!("ipc accept error: {err}");
                    }
                }
            }
        }
    }
    let _ = std::fs::remove_file(&socket_path);
    Ok(())
}

async fn handle_connection(
    mut stream: UnixStream,
    service: Arc<Service>,
    shutdown: Arc<Notify>,
) -> Result<()> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(RitlayError::Invalid("invalid ipc frame length".to_string()));
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    let request: Value = serde_json::from_slice(&body)
        .map_err(|err| RitlayError::Invalid(format!("invalid ipc json: {err}")))?;
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let method = request
        .get("method")
        .and_then(|value| value.as_str())
        .unwrap_or("");

    let (response, trigger_shutdown) = match dispatch(&service, method) {
        Ok((result, trigger)) => (
            json!({"jsonrpc": "2.0", "id": id, "result": result}),
            trigger,
        ),
        Err((code, message)) => (
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": code, "message": message}
            }),
            false,
        ),
    };
    let bytes = serde_json::to_vec(&response)
        .map_err(|err| RitlayError::Invalid(format!("cannot serialize ipc response: {err}")))?;
    let len = (bytes.len() as u32).to_be_bytes();
    stream.write_all(&len).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await?;
    if trigger_shutdown {
        shutdown.notify_waiters();
    }
    Ok(())
}

fn dispatch(service: &Service, method: &str) -> std::result::Result<(Value, bool), (i64, String)> {
    match method {
        "daemon.status" => Ok((
            json!({
                "pid": std::process::id(),
                "running": true,
                "paused": service.paused(),
                "cache_dir": service.paths.cache_dir().display().to_string(),
                "db_path": service.paths.db_path().display().to_string(),
            }),
            false,
        )),
        "daemon.pause" => {
            service.set_paused(true);
            Ok((json!({"ok": true}), false))
        }
        "daemon.resume" => {
            service.set_paused(false);
            Ok((json!({"ok": true}), false))
        }
        "daemon.shutdown" => Ok((json!({"ok": true}), true)),
        other => Err((-32601, format!("method not found: {other}"))),
    }
}

pub async fn call(socket: &Path, method: &str, params: Value) -> Result<Value> {
    let mut stream = UnixStream::connect(socket).await?;
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    });
    let bytes = serde_json::to_vec(&request)
        .map_err(|err| RitlayError::Invalid(format!("cannot serialize ipc request: {err}")))?;
    let len = (bytes.len() as u32).to_be_bytes();
    stream.write_all(&len).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await?;

    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(RitlayError::Invalid(
            "invalid ipc response frame length".to_string(),
        ));
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    let response: Value = serde_json::from_slice(&body)
        .map_err(|err| RitlayError::Invalid(format!("invalid ipc response: {err}")))?;
    if let Some(error) = response.get("error") {
        let message = error
            .get("message")
            .and_then(|value| value.as_str())
            .unwrap_or("ipc error");
        return Err(RitlayError::Invalid(format!("ipc error: {message}")));
    }
    Ok(response.get("result").cloned().unwrap_or(Value::Null))
}

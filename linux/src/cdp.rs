//! Minimal Chrome DevTools Protocol (CDP) client over `--remote-debugging-pipe`.

use serde_json::{json, Value};
use std::fs::File;
use std::io::{self, Read, Write};
use std::thread;

#[derive(Debug)]
pub enum CdpMessage {
    Response {
        id: u64,
        result: Option<Value>,
        error: Option<Value>,
    },
    Event {
        method: String,
        params: Value,
        session_id: Option<String>,
    },
    Disconnected,
}

pub struct CdpClient {
    writer: File,
    next_id: u64,
}

impl CdpClient {
    pub fn new(writer: File) -> Self {
        Self { writer, next_id: 1 }
    }

    pub fn send(&mut self, method: &str, params: Value) -> io::Result<u64> {
        self.send_inner(None, method, params)
    }

    pub fn send_session(
        &mut self,
        session_id: &str,
        method: &str,
        params: Value,
    ) -> io::Result<u64> {
        self.send_inner(Some(session_id), method, params)
    }

    fn send_inner(
        &mut self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
    ) -> io::Result<u64> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);

        let mut payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            payload["sessionId"] = Value::String(sid.to_string());
        }

        let mut bytes = serde_json::to_vec(&payload)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        bytes.push(0);
        self.writer.write_all(&bytes)?;
        self.writer.flush()?;
        Ok(id)
    }
}

/// Spawns a background reader thread that decodes NUL-delimited CDP frames
/// from `reader` and delivers each parsed [`CdpMessage`] to `on_message`.
pub fn spawn_reader<F>(mut reader: File, on_message: F)
where
    F: Fn(CdpMessage) + Send + 'static,
{
    thread::spawn(move || {
        let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
        let mut chunk = [0u8; 16 * 1024];

        loop {
            match reader.read(&mut chunk) {
                Ok(0) => {
                    on_message(CdpMessage::Disconnected);
                    break;
                }
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    let mut start = 0;
                    while let Some(rel) = buf[start..].iter().position(|&b| b == 0) {
                        let end = start + rel;
                        if end > start {
                            if let Ok(value) = serde_json::from_slice::<Value>(&buf[start..end]) {
                                if let Some(msg) = parse_cdp_value(value) {
                                    on_message(msg);
                                }
                            }
                        }
                        start = end + 1;
                    }
                    if start > 0 {
                        buf.drain(..start);
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    on_message(CdpMessage::Disconnected);
                    break;
                }
            }
        }
    });
}

fn parse_cdp_value(mut value: Value) -> Option<CdpMessage> {
    if let Some(id) = value.get("id").and_then(Value::as_u64) {
        let result = value.get_mut("result").map(Value::take);
        let error = value.get_mut("error").map(Value::take);
        return Some(CdpMessage::Response { id, result, error });
    }

    let method = value.get("method")?.as_str()?.to_string();
    let session_id = value
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let params = value
        .get_mut("params")
        .map(Value::take)
        .unwrap_or(Value::Null);
    Some(CdpMessage::Event {
        method,
        params,
        session_id,
    })
}

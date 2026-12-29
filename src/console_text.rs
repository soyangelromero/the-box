//! Writes a text in the keyboard that is open on the player's own console.
//!
//! In Remote Play the console never asks the app for a text, as the cloud does,
//! so this goes through the service that manages the consoles, like the
//! keyboard of the Xbox app for phones. Microsoft does not document it.

use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use uuid::Uuid;

use crate::auth::{build_http_agent, DESKTOP_USER_AGENT};
use crate::xbox_api::is_safe_error_code;

const SERVICE: &str = "https://xccs.xboxlive.com";
/// How long to wait before each time it asks whether the console did it.
const CONFIRM_WAITS_MS: [u64; 6] = [250, 400, 600, 900, 1300, 1800];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The console said it wrote it.
    Written,
    /// Xbox took it, but the console has not said anything.
    Unconfirmed,
    Refused,
    /// The service could not be reached.
    Offline,
}

/// What happened, and the details for the log, which never carry the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub outcome: Outcome,
    pub trace: String,
}

struct Service<'a> {
    agent: ureq::Agent,
    address: &'a str,
    authorization: &'a str,
    console: &'a str,
}

fn command(console: &str, text: &str) -> Value {
    json!({
        "destination": "Xbox",
        "type": "Shell",
        "command": "InjectString",
        "sessionId": Uuid::new_v4().to_string(),
        "sourceId": "com.microsoft.smartglass",
        "parameters": [{ "replacementString": text }],
        "linkedXboxId": console,
    })
}

/// A code of the answer, only if it looks like one.
fn code(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) if is_safe_error_code(text) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Null) | None => "none".to_string(),
        Some(_) => "other".to_string(),
    }
}

/// What the console did with the command `id`, or `None` if it is still at it.
fn verdict(answer: &Value, id: &str) -> (Option<Outcome>, String) {
    let list = answer.get("opStatusList").and_then(Value::as_array);
    let operation = list.and_then(|list| {
        let mine = |found: &&Value| found.get("opId").and_then(Value::as_str) == Some(id);
        list.iter().find(mine)
    });
    let Some(operation) = operation else {
        return (None, "not listed".to_string());
    };
    let state = code(operation.get("operationStatus"));
    let failure = code(operation.get("xccsErrorCode"));
    let trace = format!(
        "state={state} succeeded={} error={failure} console={} hresult={}",
        code(operation.get("succeeded")),
        code(operation.get("consoleStatusCode")),
        code(operation.get("hResult")),
    );
    let lower = state.to_ascii_lowercase();
    let failed = ["fail", "error", "timeout", "timedout", "cancel"]
        .iter()
        .any(|word| lower.contains(word));
    let outcome = if operation.get("succeeded").and_then(Value::as_bool) == Some(true) {
        Some(Outcome::Written)
    } else if failed || !matches!(failure.as_str(), "none" | "OK") {
        Some(Outcome::Refused)
    } else {
        None
    };
    (outcome, trace)
}

impl Service<'_> {
    fn headers<B>(
        &self,
        request: ureq::RequestBuilder<B>,
        contract: &str,
    ) -> ureq::RequestBuilder<B> {
        request
            .header("Authorization", self.authorization)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("x-xbl-contract-version", contract)
            .header("skillplatform", "RemoteManagement")
            .header("User-Agent", DESKTOP_USER_AGENT)
    }

    fn read(mut response: ureq::http::Response<ureq::Body>) -> (u16, Value) {
        let status = response.status().as_u16();
        let raw = response.body_mut().read_to_string().unwrap_or_default();
        (status, serde_json::from_str(&raw).unwrap_or(Value::Null))
    }

    /// Whether Xbox knows this console and may manage it, for the log.
    fn describe_console(&self) -> String {
        let url = format!(
            "{}/lists/devices?queryCurrentDevice=false&includeStorageDevices=false",
            self.address
        );
        let Ok(response) = self.headers(self.agent.get(&url), "4").call() else {
            return "consoles: no answer".to_string();
        };
        let (status, answer) = Self::read(response);
        let consoles = answer.get("result").and_then(Value::as_array);
        let consoles = consoles.map_or(&[][..], Vec::as_slice);
        let mine = consoles
            .iter()
            .find(|found| found.get("id").and_then(Value::as_str) == Some(self.console));
        let field = |name: &str| code(mine.and_then(|found| found.get(name)));
        format!(
            "consoles: http={status} count={} known={} power={} management={}",
            consoles.len(),
            mine.is_some(),
            field("powerState"),
            field("remoteManagementEnabled"),
        )
    }

    fn write(&self, text: &str, waits_ms: &[u64]) -> Delivery {
        let started = Instant::now();
        let body = command(self.console, text).to_string();
        let url = format!("{}/commands", self.address);
        let response = match self.headers(self.agent.post(&url), "4").send(body.as_str()) {
            Ok(response) => response,
            Err(_) => {
                return Delivery {
                    outcome: Outcome::Offline,
                    trace: "command: no answer".to_string(),
                }
            }
        };
        let (status, answer) = Self::read(response);
        let result = code(answer.pointer("/status/errorCode"));
        let mut trace = format!(
            "command: http={status} code={result} took={}ms",
            started.elapsed().as_millis()
        );
        let taken = (200..300).contains(&status) && matches!(result.as_str(), "OK" | "none");
        if !taken {
            trace.push_str(&format!("; {}", self.describe_console()));
            return Delivery {
                outcome: Outcome::Refused,
                trace,
            };
        }
        let Some(id) = answer.get("opId").and_then(Value::as_str) else {
            trace.push_str("; no operation to follow");
            return Delivery {
                outcome: Outcome::Unconfirmed,
                trace,
            };
        };
        let mut last = String::new();
        for wait in waits_ms {
            thread::sleep(Duration::from_millis(*wait));
            let request = self
                .headers(self.agent.get(format!("{}/opStatus", self.address)), "3")
                .header("x-xbl-opId", id)
                .header("x-xbl-deviceId", self.console);
            let Ok(response) = request.call() else {
                last = "no answer".to_string();
                continue;
            };
            let (status, answer) = Self::read(response);
            let (outcome, details) = verdict(&answer, id);
            last = format!(
                "http={status} {details} after={}ms",
                started.elapsed().as_millis()
            );
            if let Some(outcome) = outcome {
                trace.push_str(&format!("; operation: {last}"));
                if outcome == Outcome::Refused {
                    trace.push_str(&format!("; {}", self.describe_console()));
                }
                return Delivery { outcome, trace };
            }
        }
        trace.push_str(&format!("; operation: {last}; {}", self.describe_console()));
        Delivery {
            outcome: Outcome::Unconfirmed,
            trace,
        }
    }
}

/// Sends `text` to the console, and waits a little to know how it went.
pub fn write(authorization: &str, console: &str, text: &str) -> Delivery {
    let service = Service {
        agent: build_http_agent(),
        address: SERVICE,
        authorization,
        console,
    };
    service.write(text, &CONFIRM_WAITS_MS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    /// Answers each request in turn, and returns what was asked.
    fn deliver(answers: Vec<(u16, &'static str)>, waits: &[u64]) -> (Delivery, Vec<String>) {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", server.local_addr().unwrap());
        let serve = thread::spawn(move || {
            answers
                .into_iter()
                .map(|(status, body)| {
                    let (mut peer, _) = server.accept().unwrap();
                    let mut reader = BufReader::new(peer.try_clone().unwrap());
                    let mut asked = String::new();
                    let mut length = 0;
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        if line.trim().is_empty() {
                            break;
                        }
                        let lower = line.to_ascii_lowercase();
                        if let Some(value) = lower.strip_prefix("content-length:") {
                            length = value.trim().parse().unwrap();
                        }
                        asked.push_str(&line);
                    }
                    let mut content = vec![0; length];
                    reader.read_exact(&mut content).unwrap();
                    asked.push_str(&String::from_utf8(content).unwrap());
                    write!(
                        peer,
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                    asked
                })
                .collect()
        });
        let service = Service {
            agent: build_http_agent(),
            address: &address,
            authorization: "XBL3.0 x=1;t",
            console: "F400",
        };
        let delivery = service.write("¡Hola, equipo!", waits);
        (delivery, serve.join().unwrap())
    }

    const TAKEN: &str = r#"{"status":{"errorCode":"OK","errorMessage":null},"opId":"op-1"}"#;
    const PENDING: &str = r#"{"opStatusList":[{"operationStatus":"Pending","opId":"op-1","succeeded":false,"xccsErrorCode":"OK"}]}"#;

    #[test]
    fn a_text_is_written_once_the_console_says_so() {
        const DONE: &str = r#"{"opStatusList":[{"opId":"other","succeeded":false,"operationStatus":"Failed"},{"operationStatus":"Succeeded","opId":"op-1","succeeded":true,"xccsErrorCode":"OK","consoleStatusCode":0,"hResult":0}]}"#;
        let (delivery, asked) =
            deliver(vec![(200, TAKEN), (200, PENDING), (200, DONE)], &[0, 0, 0]);
        assert_eq!(delivery.outcome, Outcome::Written);
        assert!(!delivery.trace.contains("Hola"), "{}", delivery.trace);
        assert!(asked[0].starts_with("POST /commands "));
        assert!(asked[0].contains("XBL3.0 x=1;t"));
        let body: Value = serde_json::from_str(asked[0].lines().last().unwrap()).unwrap();
        assert_eq!(body["command"], "InjectString");
        assert_eq!(body["linkedXboxId"], "F400");
        assert_eq!(body["parameters"][0]["replacementString"], "¡Hola, equipo!");
        assert!(asked[1].starts_with("GET /opStatus "));
        assert!(asked[1].to_ascii_lowercase().contains("x-xbl-opid: op-1"));
    }

    #[test]
    fn a_refusal_explains_whether_xbox_knows_the_console() {
        const CONSOLES: &str =
            r#"{"result":[{"id":"F400","powerState":"On","remoteManagementEnabled":false}]}"#;
        let (delivery, _) = deliver(vec![(403, ""), (200, CONSOLES)], &[0]);
        assert_eq!(delivery.outcome, Outcome::Refused);
        assert!(delivery.trace.contains("http=403"));
        assert!(delivery
            .trace
            .contains("known=true power=On management=false"));

        const FAILED: &str = r#"{"opStatusList":[{"operationStatus":"Failed","opId":"op-1","succeeded":false,"xccsErrorCode":"NoTextInput"}]}"#;
        let (delivery, _) = deliver(vec![(200, TAKEN), (200, FAILED), (200, CONSOLES)], &[0]);
        assert_eq!(delivery.outcome, Outcome::Refused);
        assert!(delivery.trace.contains("error=NoTextInput"));
    }

    #[test]
    fn silence_from_the_console_is_not_taken_for_success() {
        let (delivery, _) = deliver(vec![(200, TAKEN), (200, PENDING), (200, "{}")], &[0]);
        assert_eq!(delivery.outcome, Outcome::Unconfirmed);
        assert!(delivery.trace.contains("state=Pending"));
        assert!(delivery.trace.contains("known=false"));
    }
}

//! MCP stdio host: JSON-RPC 2.0 over one JSON object a line, independent of any managed runtime.
//! The tool set and its validation come from the `Handler`; this module only frames messages,
//! classifies envelopes with the legacy C# server's semantics, and writes one reply a line.

use serde_json::{json, value::RawValue, Value};
use std::{collections::BTreeMap, io};

use crate::input::{read_line, Line};

/// A tool failure reported as a JSON-RPC error (unsupported tool or invalid arguments).
#[derive(Debug)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

/// The native tool backend: `tools` returns the JSON array for tools/list, `call` the full
/// result object for one tools/call. Errors become JSON-RPC errors with the given code.
pub trait Handler {
    fn tools(&self) -> Value;
    fn call(&mut self, name: &str, arguments: Option<&RawValue>) -> Result<Value, RpcError>;
}

// JSON-RPC 2.0 error codes.
const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;

const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;
const MAX_JSON_DEPTH: usize = 64;
const LATEST_PROTOCOL_VERSION: &str = "2025-06-18";

const INSTRUCTIONS: &str =
    "Use tools/list for the available document operations and their input schemas.";

/// Serves requests from `input` to `output` until the input ends, answering each request that
/// carries an id in order and flushing one UTF-8 line per reply. Notifications and response
/// objects are never answered; malformed lines receive an error with a null id and
/// the stream lives on to the next request.
pub fn serve<R: io::BufRead, W: io::Write, H: Handler>(
    mut input: R,
    mut output: W,
    version: &str,
    handler: &mut H,
) -> io::Result<()> {
    let mut line = Vec::new();
    let mut skip_lf = false;
    let mut initial = true;
    loop {
        let reply = match read_line(&mut input, &mut line, &mut skip_lf, MAX_REQUEST_BYTES)? {
            Line::End => return Ok(()),
            Line::Blank => {
                initial = false;
                continue;
            }
            Line::TooLarge => Some(error(
                None,
                PARSE_ERROR,
                &format!("Parse error: request exceeds the {MAX_REQUEST_BYTES} byte limit."),
            )),
            Line::Data => {
                let bytes: &[u8] = &line;
                // The BOM belongs to the stream, not the message: only the first line may start with one.
                let bytes = match (initial, bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..])) {
                    (true, Some(rest)) => rest,
                    _ => bytes,
                };
                match std::str::from_utf8(bytes) {
                    Ok(text) if text.trim().is_empty() => None,
                    Ok(text) => match parse_message(text) {
                        Ok(message) => handle_message(message, version, handler),
                        Err(problem) => Some(error(None, PARSE_ERROR, &problem)),
                    },
                    Err(_) => Some(error(None, PARSE_ERROR, "Parse error: invalid UTF-8.")),
                }
            }
        };
        initial = false;
        if let Some(reply) = reply {
            let mut encoded = serde_json::to_string(&reply).map_err(io::Error::other)?;
            encoded.push('\n');
            output.write_all(encoded.as_bytes())?;
            output.flush()?;
        }
    }
}

// One JSON value, rejected before serde_json's own deeper limit when it nests too far.
type Fields<'a> = BTreeMap<String, &'a RawValue>;

fn parse_message(text: &str) -> Result<Option<Fields<'_>>, String> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for byte in text.as_bytes() {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > MAX_JSON_DEPTH {
                    return Err(format!(
                        "Parse error: json nests deeper than {MAX_JSON_DEPTH}."
                    ));
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    let fields = if text.trim_start().starts_with('{') {
        serde_json::from_str(text).map(Some)
    } else {
        serde_json::from_str::<&RawValue>(text).map(|_| None)
    };
    fields.map_err(|error| format!("Parse error: {error}"))
}

// The reply to one parsed message: null when it needs none (a notification or a response object).
fn handle_message<H: Handler>(
    message: Option<Fields<'_>>,
    version: &str,
    handler: &mut H,
) -> Option<Value> {
    let Some(object) = message else {
        return Some(error(
            None,
            INVALID_REQUEST,
            "Invalid Request: send one JSON object a line (batches are not supported).",
        ));
    };
    // Check the wire type before converting an id. Values decoded via
    // serde_json's arbitrary precision mode may otherwise treat an object
    // with a reserved serde key as a number.
    let id = object
        .get("id")
        .and_then(|raw| match raw.get().as_bytes().first() {
            Some(b'"' | b'-' | b'0'..=b'9') => serde_json::from_str::<Value>(raw.get()).ok(),
            _ => None,
        });
    if text_field(&object, "jsonrpc").as_deref() != Some("2.0") {
        return Some(error(
            id.as_ref(),
            INVALID_REQUEST,
            "Invalid Request: \"jsonrpc\" must be \"2.0\".",
        ));
    }
    if object.contains_key("id") && id.is_none() {
        return Some(error(
            None,
            INVALID_REQUEST,
            "Invalid Request: \"id\" must be a string or a number.",
        ));
    }
    let Some(method) = text_field(&object, "method") else {
        if object.contains_key("result") || object.contains_key("error") {
            return None;
        }
        return Some(error(
            id.as_ref(),
            INVALID_REQUEST,
            "Invalid Request: \"method\" must be a string.",
        ));
    };
    if id.is_none() {
        return None;
    }
    let parameters = object.get("params").copied();
    Some(match method.as_str() {
        "initialize" => result(id.as_ref(), initialize(parameters, version)),
        "ping" => result(id.as_ref(), json!({})),
        "tools/list" => result(id.as_ref(), json!({"tools": handler.tools()})),
        "tools/call" => call_tool(id.as_ref(), parameters, handler),
        other => error(
            id.as_ref(),
            METHOD_NOT_FOUND,
            &format!("Method not found: {other}"),
        ),
    })
}

// The client's version when this server speaks it, otherwise the latest one, which the client may refuse.
fn initialize(parameters: Option<&RawValue>, version: &str) -> Value {
    let requested = parameters
        .and_then(|value| serde_json::from_str::<Fields<'_>>(value.get()).ok())
        .and_then(|fields| text_field(&fields, "protocolVersion"));
    let negotiated = match requested.as_deref() {
        Some(r @ ("2025-06-18" | "2025-03-26" | "2024-11-05")) => r,
        _ => LATEST_PROTOCOL_VERSION,
    };
    json!({
        "protocolVersion": negotiated,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {"name": "docredock", "version": version},
        "instructions": INSTRUCTIONS,
    })
}

// An unsupported tool or invalid arguments are the handler's RPC errors; its result is returned whole.
fn call_tool<H: Handler>(
    id: Option<&Value>,
    parameters: Option<&RawValue>,
    handler: &mut H,
) -> Value {
    let fields = parameters.and_then(|value| serde_json::from_str::<Fields<'_>>(value.get()).ok());
    let name = fields
        .as_ref()
        .and_then(|fields| text_field(fields, "name"));
    let Some(name) = name else {
        return error(
            id,
            INVALID_PARAMS,
            "Invalid params: tools/call needs the name of a tool.",
        );
    };
    let arguments = fields
        .as_ref()
        .and_then(|fields| fields.get("arguments"))
        .copied()
        .filter(|value| value.get() != "null");
    match handler.call(&name, arguments) {
        Ok(body) => result(id, body),
        Err(problem) => error(id, problem.code, &problem.message),
    }
}

fn text_field(fields: &Fields<'_>, name: &str) -> Option<String> {
    serde_json::from_str(fields.get(name)?.get()).ok()
}

fn result(id: Option<&Value>, body: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": body})
}

fn error(id: Option<&Value>, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Mock {
        calls: Arc<Mutex<Vec<(String, Option<Value>)>>>,
        fail: bool,
    }

    impl Handler for Mock {
        fn tools(&self) -> Value {
            serde_json::json!([{"name": "echo", "description": "Echoes", "inputSchema": {"type": "object"}}])
        }
        fn call(&mut self, name: &str, arguments: Option<&RawValue>) -> Result<Value, RpcError> {
            let arguments =
                arguments.map(|argument| serde_json::from_str::<Value>(argument.get()).unwrap());
            self.calls
                .lock()
                .unwrap()
                .push((name.to_string(), arguments.clone()));
            if self.fail || name != "echo" {
                let message = if name.is_empty() {
                    "Invalid params: tools/call needs the name of a tool.".to_string()
                } else {
                    format!("Unknown tool: {name}")
                };
                return Err(RpcError {
                    code: INVALID_PARAMS,
                    message,
                });
            }
            let text = arguments
                .as_ref()
                .and_then(|a| a.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("");
            Ok(serde_json::json!({"content": [{"type": "text", "text": text}], "isError": false}))
        }
    }

    fn run(input: &str) -> String {
        let mut handler = Mock::default();
        let mut output: Vec<u8> = Vec::new();
        serve(
            BufReader::new(input.as_bytes()),
            &mut output,
            "9.9.9",
            &mut handler,
        )
        .unwrap();
        String::from_utf8(output).unwrap()
    }

    fn replies(input: &str) -> Vec<Value> {
        run(input)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn one(input: &str) -> Value {
        let mut answers = replies(input);
        assert_eq!(answers.len(), 1, "want one reply for {input:?}");
        answers.remove(0)
    }

    #[test]
    fn initialize_negotiates_the_protocol_version() {
        for requested in ["2025-06-18", "2025-03-26", "2024-11-05"] {
            let reply = one(&format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"protocolVersion\":\"{requested}\"}}}}\n"
            ));
            assert_eq!(reply["result"]["protocolVersion"], requested);
            assert_eq!(
                reply["result"]["capabilities"]["tools"]["listChanged"],
                false
            );
            assert_eq!(reply["result"]["serverInfo"]["name"], "docredock");
            assert_eq!(reply["result"]["serverInfo"]["version"], "9.9.9");
            assert!(reply["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("tools/list"));
        }
        for params in [
            "{}",
            "{\"protocolVersion\":\"1999-01-01\"}",
            "{\"protocolVersion\":20250618}",
        ] {
            let reply = one(&format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"initialize\",\"params\":{params}}}\n"
            ));
            assert_eq!(reply["result"]["protocolVersion"], LATEST_PROTOCOL_VERSION);
        }
        assert_eq!(
            one("{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"initialize\"}\n")["result"]
                ["protocolVersion"],
            LATEST_PROTOCOL_VERSION
        );
    }

    #[test]
    fn ping_returns_an_empty_object() {
        let reply = one("{\"jsonrpc\":\"2.0\",\"id\":\"p\",\"method\":\"ping\"}\n");
        assert_eq!(reply["result"], serde_json::json!({}));
        assert_eq!(reply["id"], "p");
    }

    #[test]
    fn tools_list_wraps_the_handler_array() {
        let reply = one("{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\"}\n");
        assert_eq!(reply["result"]["tools"].as_array().unwrap().len(), 1);
        assert_eq!(reply["result"]["tools"][0]["name"], "echo");
    }

    #[test]
    fn tools_call_returns_the_handler_result_whole_and_its_errors_as_rpc_errors() {
        let reply = one(
            "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"echo\",\"arguments\":{\"text\":\"hi\"}}}\n",
        );
        assert_eq!(reply["result"]["content"][0]["text"], "hi");
        assert_eq!(reply["result"]["isError"], false);
        let reply = one(
            "{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"tools/call\",\"params\":{\"name\":\"nope\"}}\n",
        );
        assert_eq!(reply["error"]["code"], INVALID_PARAMS);
        assert_eq!(reply["error"]["message"], "Unknown tool: nope");
        for params in ["{}", "[]", "null", "{\"name\":5}", "{\"name\":null}"] {
            let reply = one(&format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"tools/call\",\"params\":{params}}}\n"
            ));
            assert_eq!(reply["error"]["code"], INVALID_PARAMS);
            assert_eq!(
                reply["error"]["message"],
                "Invalid params: tools/call needs the name of a tool."
            );
        }
        let reply = one("{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"tools/call\"}\n");
        assert_eq!(reply["error"]["code"], INVALID_PARAMS);
        // arguments:null means no arguments; a non-object reaches the handler.
        let mut handler = Mock::default();
        let mut output: Vec<u8> = Vec::new();
        serve(
            BufReader::new(
                "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"echo\",\"arguments\":null}}\n\
                 {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"echo\",\"arguments\":[1]}}\n"
                    .as_bytes(),
            ),
            &mut output,
            "v",
            &mut handler,
        )
        .unwrap();
        let calls = handler.calls.lock().unwrap().clone();
        assert_eq!(calls[0].1, None);
        assert_eq!(calls[1].1, Some(serde_json::json!([1])));
    }

    #[test]
    fn envelope_errors_use_the_legacy_codes_and_check_order() {
        let reply = one("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"shutdown\"}\n");
        assert_eq!(reply["error"]["code"], METHOD_NOT_FOUND);
        assert_eq!(reply["error"]["message"], "Method not found: shutdown");
        assert_eq!(reply["id"], 1);
        let reply = one("{\"jsonrpc\":\"1.0\",\"id\":1,\"result\":{}}\n");
        assert_eq!(
            reply["error"]["message"],
            "Invalid Request: \"jsonrpc\" must be \"2.0\"."
        );
        let reply = one("{\"jsonrpc\":\"2.0\",\"id\":false,\"result\":{}}\n");
        assert_eq!(
            reply["error"]["message"],
            "Invalid Request: \"id\" must be a string or a number."
        );
        assert_eq!(reply["id"], Value::Null);
        // jsonrpc is checked before id and method.
        let reply = one("{\"jsonrpc\":\"1.0\",\"id\":{},\"method\":5}\n");
        assert_eq!(
            reply["error"]["message"],
            "Invalid Request: \"jsonrpc\" must be \"2.0\"."
        );
        assert_eq!(reply["id"], serde_json::Value::Null);
        // An invalid id is answered with id null, before the method check.
        let reply = one("{\"jsonrpc\":\"2.0\",\"id\":true,\"method\":5}\n");
        assert_eq!(
            reply["error"]["message"],
            "Invalid Request: \"id\" must be a string or a number."
        );
        assert_eq!(reply["id"], serde_json::Value::Null);
        let reply = one("{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"ping\"}\n");
        assert_eq!(reply["error"]["code"], INVALID_REQUEST);
        let reply = one("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":5}\n");
        assert_eq!(
            reply["error"]["message"],
            "Invalid Request: \"method\" must be a string."
        );
        assert_eq!(reply["id"], 1);
        let reply = one("{\"jsonrpc\":[],\"id\":\"a\",\"method\":\"ping\"}\n");
        assert_eq!(
            reply["error"]["message"],
            "Invalid Request: \"jsonrpc\" must be \"2.0\"."
        );
        assert_eq!(reply["id"], "a");
        let reply = one("[1,2]\n");
        assert_eq!(
            reply["error"]["message"],
            "Invalid Request: send one JSON object a line (batches are not supported)."
        );
        assert_eq!(reply["id"], serde_json::Value::Null);
        let reply = one("\"text\"\n");
        assert_eq!(reply["error"]["code"], INVALID_REQUEST);
        let reply = one("{oops\n");
        assert_eq!(reply["error"]["code"], PARSE_ERROR);
        assert!(reply["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Parse error: "));
        assert_eq!(reply["id"], serde_json::Value::Null);
    }

    #[test]
    fn invalid_utf8_is_never_dispatched_to_the_tool_backend() {
        let mut frame = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"echo\",\"arguments\":{\"text\":\"".to_vec();
        frame.push(0xff);
        frame.extend_from_slice(b"\"}}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n");
        let mut mock = Mock::default();
        let mut output = Vec::new();
        serve(
            BufReader::new(frame.as_slice()),
            &mut output,
            "test",
            &mut mock,
        )
        .unwrap();
        assert!(mock.calls.lock().unwrap().is_empty());
        let text = String::from_utf8(output).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["error"]["code"], PARSE_ERROR);
        assert_eq!(lines[1]["id"], 2);
    }

    #[test]
    fn ids_are_echoed_exactly_including_numbers_beyond_u64() {
        let big = "123456789012345678901234567890123456789012345678901234567890";
        let reply = one(&format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{big},\"method\":\"ping\"}}\n"
        ));
        assert_eq!(reply["id"].to_string(), big);
        let reply = one("{\"jsonrpc\":\"2.0\",\"id\":-0.5,\"method\":\"ping\"}\n");
        assert_eq!(reply["id"].to_string(), "-0.5");
        let reply = one("{\"jsonrpc\":\"2.0\",\"id\":\"\",\"method\":\"ping\"}\n");
        assert_eq!(reply["id"], "");
        let reply = one("{\"jsonrpc\":\"2.0\",\"id\":\"a\\u0001b\",\"method\":\"ping\"}\n");
        assert_eq!(reply["id"].as_str().unwrap().chars().count(), 3);
        let reply = one("{\"jsonrpc\":\"2.0\",\"id\":{\"$serde_json::private::Number\":\"1\"},\"method\":\"ping\"}\n");
        assert_eq!(reply["error"]["code"], INVALID_REQUEST);
        assert_eq!(reply["id"], Value::Null);
    }

    #[test]
    fn notifications_and_response_objects_are_never_answered() {
        let mut handler = Mock::default();
        let mut output: Vec<u8> = Vec::new();
        serve(
            BufReader::new(
                "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n\
                 {\"jsonrpc\":\"2.0\",\"method\":\"tools/call\",\"params\":{\"name\":\"echo\"}}\n\
                 {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\
                 {\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-1,\"message\":\"x\"}}\n\
                 {\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":2}\n"
                    .as_bytes(),
            ),
            &mut output,
            "v",
            &mut handler,
        )
        .unwrap();
        assert_eq!(
            std::str::from_utf8(&output).unwrap(),
            "{\"id\":2,\"jsonrpc\":\"2.0\",\"result\":{}}\n"
        );
        assert_eq!(handler.calls.lock().unwrap().len(), 0);
    }

    #[test]
    fn transports_split_cr_crlf_bom_and_a_final_unterminated_line() {
        let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}";
        let joined = format!("\u{feff}{request}\r\n{request}\r{request}\n\n   \n{request}");
        let mut handler = Mock::default();
        let mut output: Vec<u8> = Vec::new();
        // A 7-byte buffer splits every line across reads, exercising the chunked reader.
        serve(
            BufReader::with_capacity(7, joined.as_bytes()),
            &mut output,
            "v",
            &mut handler,
        )
        .unwrap();
        let answers: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(answers.len(), 4);
        for answer in &answers {
            assert_eq!(answer["result"], serde_json::json!({}));
        }
        // A BOM mid-stream is not stripped: it breaks the jsonrpc check, answered with id null.
        let answers = replies(&format!("\u{feff}{request}\n\u{feff}{request}\n"));
        assert_eq!(answers[0]["result"], serde_json::json!({}));
        assert_eq!(answers[1]["error"]["code"], PARSE_ERROR);
        assert_eq!(answers[1]["id"], serde_json::Value::Null);
    }

    #[test]
    fn depth_and_size_limits_recover_to_the_next_request() {
        // Depth counts the whole message: 61 nested arrays inside params.arguments reach 64.
        let ok = format!("{}1{}", "[".repeat(62), "]".repeat(62));
        let reply = one(&format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"name\":\"echo\",\"arguments\":{ok}}}}}\n"
        ));
        // A non-object arguments value at the depth limit reaches the handler, which answers with a result.
        assert_eq!(reply["result"]["isError"], false);
        let deep = format!("{}1{}", "[".repeat(63), "]".repeat(63));
        let reply = one(&format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"name\":\"echo\",\"arguments\":{deep}}}}}\n"
        ));
        assert_eq!(reply["error"]["code"], PARSE_ERROR);
        assert!(reply["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Parse error: json nests deeper"));
        // 16 MiB of padding inside a string: exactly at the limit parses, one byte more is drained.
        let pad = "x".repeat(16 * 1024 * 1024);
        let mut handler = Mock::default();
        let mut output: Vec<u8> = Vec::new();
        let stream = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}}\n\"{pad}\"\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}}\n"
        );
        serve(
            BufReader::new(stream.as_bytes()),
            &mut output,
            "v",
            &mut handler,
        )
        .unwrap();
        let answers: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(answers.len(), 3);
        assert_eq!(answers[1]["error"]["code"], PARSE_ERROR);
        assert_eq!(answers[2]["id"], 2);
    }

    #[test]
    fn malformed_lines_live_on_and_replies_keep_one_message_per_line() {
        let mut handler = Mock {
            calls: Arc::new(Mutex::new(Vec::new())),
            fail: true,
        };
        let mut output: Vec<u8> = Vec::new();
        let stream = "{oops\n{\"jsonrpc\":\"2.0\",\"id\":1}x\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"echo\"}}\n";
        serve(
            BufReader::new(stream.as_bytes()),
            &mut output,
            "v",
            &mut handler,
        )
        .unwrap();
        let text = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        for line in &lines {
            assert_eq!(line.matches('\n').count(), 0);
        }
        assert_eq!(
            lines[0].parse::<Value>().unwrap()["error"]["code"],
            PARSE_ERROR
        );
        assert_eq!(
            lines[1].parse::<Value>().unwrap()["error"]["code"],
            PARSE_ERROR
        );
        assert_eq!(
            lines[2].parse::<Value>().unwrap()["error"]["message"],
            "Unknown tool: echo"
        );
    }

    #[test]
    fn a_write_failure_stops_the_server_and_sessions_are_independent() {
        struct Half;
        impl io::Write for Half {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                if data.len() > 8 {
                    Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
                } else {
                    Ok(data.len())
                }
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut handler = Mock::default();
        let mut output = Half;
        let stream = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n";
        let failure = serve(
            BufReader::new(stream.as_bytes()),
            &mut output,
            "v",
            &mut handler,
        );
        assert_eq!(failure.unwrap_err().kind(), io::ErrorKind::BrokenPipe);

        // Two sessions in parallel threads keep their own state and output.
        let mut threads = Vec::new();
        for n in 0..2u8 {
            threads.push(std::thread::spawn(move || {
                let mut handler = Mock::default();
                let mut output: Vec<u8> = Vec::new();
                let stream = format!("{{\"jsonrpc\":\"2.0\",\"id\":{n},\"method\":\"ping\"}}\n");
                serve(
                    BufReader::new(stream.as_bytes()),
                    &mut output,
                    "v",
                    &mut handler,
                )
                .unwrap();
                String::from_utf8(output).unwrap()
            }));
        }
        for (n, thread) in threads.into_iter().enumerate() {
            let answer: Value = thread.join().unwrap().trim().parse().unwrap();
            assert_eq!(answer["id"], n as u64);
        }
    }
}

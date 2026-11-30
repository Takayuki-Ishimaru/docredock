use serde::de::{self, Deserialize, Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::value::RawValue;
use std::fmt;

const MAX_JSON_DEPTH: usize = 64;

#[derive(Default)]
pub struct Request {
    pub id: Option<String>,
    pub command: Option<String>,
    pub path: Option<String>,
    pub tsv: Option<String>,
    pub timeout_ms: Option<i32>,
}

impl Request {
    pub fn parse(line: &str) -> Result<Self, ()> {
        // Check the depth before skipping opaque values, which serde_json can
        // otherwise skip past its recursion limit.
        if !within_depth_limit(line.as_bytes()) {
            return Err(());
        }
        serde_json::from_str::<Option<Self>>(line)
            .map(Option::unwrap_or_default)
            .map_err(|_| ())
    }
}

impl<'de> Deserialize<'de> for Request {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(RequestVisitor)
    }
}

struct RequestVisitor;

impl<'de> Visitor<'de> for RequestVisitor {
    type Value = Request;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a worker request object")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Request, M::Error> {
        let mut request = Request::default();
        while let Some(field) = map.next_key::<String>()? {
            match field.as_str() {
                "id" => request.id = map.next_value()?,
                "command" => request.command = map.next_value()?,
                "path" => request.path = map.next_value()?,
                "tsv" => request.tsv = map.next_value()?,
                "timeoutMs" => {
                    let raw: &RawValue = map.next_value()?;
                    request.timeout_ms = if raw.get() == "null" {
                        None
                    } else {
                        Some(raw.get().parse().map_err(de::Error::custom)?)
                    };
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(request)
    }
}

fn within_depth_limit(line: &[u8]) -> bool {
    let mut quoted = false;
    let mut escaped = false;
    let mut depth = 0usize;
    for &byte in line {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
            continue;
        }
        match byte {
            b'"' => quoted = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > MAX_JSON_DEPTH {
                    return false;
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => (),
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_every_known_field_and_takes_the_last_valid_value() {
        let request =
            Request::parse(r#"{"id":"first","id":"last","timeoutMs":7,"timeoutMs":-0}"#).unwrap();
        assert_eq!(request.id.as_deref(), Some("last"));
        assert_eq!(request.timeout_ms, Some(0));
        assert!(Request::parse(r#"{"id":4,"id":"good","command":"ping"}"#).is_err());
        assert!(Request::parse(r#"{"timeoutMs":4.0,"timeoutMs":1}"#).is_err());
    }

    #[test]
    fn skips_opaque_numbers_and_ignores_delimiters_inside_quoted_strings() {
        let line = r#"{"arguments":{"number":1e400,"text":"\\\"[[[{{{"},"id":"ping"}"#;
        assert_eq!(Request::parse(line).unwrap().id.as_deref(), Some("ping"));
    }

    #[test]
    fn counts_opaque_structures_against_the_depth_limit() {
        let around = |depth| {
            format!(
                r#"{{"arguments":{}0{}}}"#,
                "[".repeat(depth),
                "]".repeat(depth)
            )
        };
        assert!(Request::parse(&around(63)).is_ok());
        assert!(Request::parse(&around(64)).is_err());
        assert!(Request::parse(&around(70)).is_err());
    }
}

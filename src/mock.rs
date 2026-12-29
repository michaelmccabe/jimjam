use crate::error::{Error, Result};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode, header};
use regex::Regex;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Root container for a mock definition file.
#[derive(Debug, Deserialize, Clone)]
pub struct MockFile {
    pub mocks: Vec<MockEndpoint>,
}

/// A single endpoint definition parsed from YAML.
#[derive(Debug, Deserialize, Clone)]
pub struct MockEndpoint {
    /// URL path pattern, can include path parameters like `{id}`.
    pub path: String,
    /// HTTP method (`GET`, `POST`, `PUT`, `DELETE`, etc.).
    pub method: String,
    /// List of possible responses, evaluated in order.
    pub responses: Vec<MockResponse>,
}

/// A mock response configuration parsed from YAML.
#[derive(Debug, Deserialize, Clone)]
pub struct MockResponse {
    /// Optional conditions that must match for this response.
    #[serde(default)]
    pub when: Option<ResponseCondition>,
    /// HTTP status code.
    #[serde(default = "default_status")]
    pub status: u16,
    /// Response headers.
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Response body as inline string (or `@path/to/file`).
    #[serde(default)]
    pub body: Option<String>,
    /// Path to file containing response body.
    #[serde(default)]
    pub body_file: Option<PathBuf>,
    /// Artificial delay in milliseconds.
    #[serde(default)]
    pub delay_ms: Option<u64>,
}

const fn default_status() -> u16 {
    200
}

/// Conditions for matching a request to a response (raw YAML representation).
#[derive(Debug, Deserialize, Clone, Default)]
pub struct ResponseCondition {
    /// Exact match on URL path parameters (e.g., `{id}`).
    #[serde(default)]
    pub path_params: HashMap<String, String>,
    /// Exact match on query string parameters.
    #[serde(default)]
    pub query_params: HashMap<String, String>,
    /// Query string contains this substring.
    #[serde(default)]
    pub query_contains: Option<String>,
    /// Exact match on request headers.
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Header value contains substring (`header_name` -> substring).
    #[serde(default)]
    pub header_contains: HashMap<String, String>,
    /// Request body contains this substring.
    #[serde(default)]
    pub body_contains: Option<String>,
    /// Request body JSON has these key/value pairs.
    #[serde(default)]
    pub body_json: HashMap<String, serde_json::Value>,
    /// Request body matches this regex pattern.
    #[serde(default)]
    pub body_regex: Option<String>,
}

/// Pre-parsed segment of a URL path pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSegment {
    Literal(String),
    Param(String),
}

/// Compiled response body source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseBody {
    Empty,
    Inline(String),
    File(PathBuf),
}

/// Pre-validated, pre-compiled endpoint ready for hot-path request matching.
#[derive(Debug, Clone)]
pub struct CompiledEndpoint {
    pub path: String,
    pub segments: Vec<PathSegment>,
    pub method: Method,
    pub responses: Vec<CompiledResponse>,
}

/// Pre-validated, pre-compiled mock response.
#[derive(Debug, Clone)]
pub struct CompiledResponse {
    pub when: Option<CompiledCondition>,
    pub status: StatusCode,
    pub headers: Vec<(HeaderName, HeaderValue)>,
    pub has_content_type: bool,
    pub body: ResponseBody,
    pub delay: Option<Duration>,
}

/// Pre-compiled request matching conditions (validated header names, compiled regex).
#[derive(Debug, Clone, Default)]
pub struct CompiledCondition {
    pub path_params: HashMap<String, String>,
    pub query_params: HashMap<String, String>,
    pub query_contains: Option<String>,
    pub headers: Vec<(HeaderName, String)>,
    pub header_contains: Vec<(HeaderName, String)>,
    pub body_contains: Option<String>,
    pub body_json: HashMap<String, serde_json::Value>,
    pub body_regex: Option<Regex>,
}

impl MockFile {
    /// Load a mock definition file from the specified path.
    pub fn load<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref();
        let content = fs::read_to_string(path).map_err(|source| Error::ReadFile {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_yaml(&content)
    }

    /// Parse mock definitions from a YAML string.
    pub fn from_yaml(yaml: &str) -> Result<Self> {
        let mock_file: Self = serde_saphyr::from_str(yaml)?;
        Ok(mock_file)
    }

    /// Compile and validate all mock endpoints in this file.
    pub fn compile(self) -> Result<Vec<CompiledEndpoint>> {
        self.mocks
            .into_iter()
            .map(CompiledEndpoint::try_from)
            .collect()
    }
}

impl ResponseCondition {
    /// Check if this condition has any actual conditions defined.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.path_params.is_empty()
            && self.query_params.is_empty()
            && self.query_contains.is_none()
            && self.headers.is_empty()
            && self.header_contains.is_empty()
            && self.body_contains.is_none()
            && self.body_json.is_empty()
            && self.body_regex.is_none()
    }
}

/// Parse a path pattern (such as `/users/{id}/posts/{post_id}`) into typed segments.
#[must_use]
pub fn parse_path_segments(pattern: &str) -> Vec<PathSegment> {
    pattern
        .trim_matches('/')
        .split('/')
        .map(|seg| {
            if let Some(param_name) = seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                PathSegment::Param(param_name.to_owned())
            } else {
                PathSegment::Literal(seg.to_owned())
            }
        })
        .collect()
}

impl TryFrom<MockEndpoint> for CompiledEndpoint {
    type Error = Error;

    fn try_from(endpoint: MockEndpoint) -> Result<Self> {
        let method_upper = endpoint.method.trim().to_ascii_uppercase();
        let method = Method::from_bytes(method_upper.as_bytes())
            .map_err(|_| Error::InvalidMethod(endpoint.method.clone()))?;

        let segments = parse_path_segments(&endpoint.path);
        let responses = endpoint
            .responses
            .into_iter()
            .map(CompiledResponse::try_from)
            .collect::<Result<Vec<_>>>()?;

        Ok(Self {
            path: endpoint.path,
            segments,
            method,
            responses,
        })
    }
}

impl TryFrom<MockResponse> for CompiledResponse {
    type Error = Error;

    fn try_from(response: MockResponse) -> Result<Self> {
        let status = StatusCode::from_u16(response.status)
            .map_err(|_| Error::InvalidStatus(response.status))?;

        let when = match response.when {
            Some(cond) if !cond.is_empty() => Some(CompiledCondition::try_from(cond)?),
            _ => None,
        };

        let mut headers = Vec::with_capacity(response.headers.len());
        let mut has_content_type = false;
        for (name, value) in response.headers {
            let header_name =
                HeaderName::try_from(name.as_str()).map_err(|source| Error::InvalidHeaderName {
                    name: name.clone(),
                    source,
                })?;
            let header_value = HeaderValue::try_from(value.as_str()).map_err(|source| {
                Error::InvalidHeaderValue {
                    name: name.clone(),
                    source,
                }
            })?;
            if header_name == header::CONTENT_TYPE {
                has_content_type = true;
            }
            headers.push((header_name, header_value));
        }

        let body = if let Some(inline_or_ref) = response.body {
            if let Some(file_path) = inline_or_ref.strip_prefix('@') {
                ResponseBody::File(PathBuf::from(file_path))
            } else {
                ResponseBody::Inline(inline_or_ref)
            }
        } else if let Some(body_file) = response.body_file {
            ResponseBody::File(body_file)
        } else {
            ResponseBody::Empty
        };

        Ok(Self {
            when,
            status,
            headers,
            has_content_type,
            body,
            delay: response.delay_ms.map(Duration::from_millis),
        })
    }
}

impl TryFrom<ResponseCondition> for CompiledCondition {
    type Error = Error;

    fn try_from(condition: ResponseCondition) -> Result<Self> {
        let body_regex = match condition.body_regex {
            Some(pattern) => Some(
                Regex::new(&pattern).map_err(|source| Error::InvalidRegex { pattern, source })?,
            ),
            None => None,
        };

        let headers = condition
            .headers
            .into_iter()
            .map(|(k, v)| {
                let name = HeaderName::try_from(k.as_str())
                    .map_err(|source| Error::InvalidHeaderName { name: k, source })?;
                Ok((name, v))
            })
            .collect::<Result<Vec<_>>>()?;

        let header_contains = condition
            .header_contains
            .into_iter()
            .map(|(k, v)| {
                let name = HeaderName::try_from(k.as_str())
                    .map_err(|source| Error::InvalidHeaderName { name: k, source })?;
                Ok((name, v))
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(Self {
            path_params: condition.path_params,
            query_params: condition.query_params,
            query_contains: condition.query_contains,
            headers,
            header_contains,
            body_contains: condition.body_contains,
            body_json: condition.body_json,
            body_regex,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn test_parse_simple_mock() {
        let yaml = r#"
mocks:
  - path: "/api/health"
    method: GET
    responses:
      - status: 200
        body: '{"status": "ok"}'
"#;
        let mock_file = MockFile::from_yaml(yaml).expect("valid mock yaml");
        assert_eq!(mock_file.mocks.len(), 1);
        assert_eq!(mock_file.mocks[0].path, "/api/health");
        assert_eq!(mock_file.mocks[0].method, "GET");
        assert_eq!(mock_file.mocks[0].responses.len(), 1);
        assert_eq!(mock_file.mocks[0].responses[0].status, 200);
    }

    #[test]
    fn test_parse_mock_with_path_params_condition() {
        let yaml = r#"
mocks:
  - path: "/api/users/{id}"
    method: GET
    responses:
      - when:
          path_params:
            id: "123"
        status: 200
        body: '{"id": 123}'
"#;
        let mock_file = MockFile::from_yaml(yaml).expect("valid mock yaml");
        let condition = mock_file.mocks[0].responses[0]
            .when
            .as_ref()
            .expect("condition present");
        assert_eq!(condition.path_params.get("id"), Some(&"123".to_owned()));
    }

    #[test]
    fn test_parse_mock_with_headers() {
        let yaml = r#"
mocks:
  - path: "/api/test"
    method: GET
    responses:
      - status: 200
        headers:
          Content-Type: "application/json"
          X-Custom: "value"
        body: '{}'
"#;
        let mock_file = MockFile::from_yaml(yaml).expect("valid mock yaml");
        let headers = &mock_file.mocks[0].responses[0].headers;
        assert_eq!(
            headers.get("Content-Type"),
            Some(&"application/json".to_owned())
        );
        assert_eq!(headers.get("X-Custom"), Some(&"value".to_owned()));
    }

    #[test]
    fn test_parse_mock_with_delay() {
        let yaml = r#"
mocks:
  - path: "/api/slow"
    method: GET
    responses:
      - status: 200
        delay_ms: 5000
"#;
        let mock_file = MockFile::from_yaml(yaml).expect("valid mock yaml");
        assert_eq!(mock_file.mocks[0].responses[0].delay_ms, Some(5000));
    }

    #[test]
    fn test_parse_mock_with_body_file() {
        let yaml = r#"
mocks:
  - path: "/api/data"
    method: GET
    responses:
      - status: 200
        body_file: "./data/large.json"
"#;
        let mock_file = MockFile::from_yaml(yaml).expect("valid mock yaml");
        assert_eq!(
            mock_file.mocks[0].responses[0].body_file,
            Some(PathBuf::from("./data/large.json"))
        );
    }

    #[test]
    fn test_parse_mock_with_all_conditions() {
        let yaml = r#"
mocks:
  - path: "/api/complex"
    method: POST
    responses:
      - when:
          path_params:
            id: "1"
          query_params:
            sort: "asc"
          query_contains: "filter="
          headers:
            Authorization: "Bearer token"
          header_contains:
            User-Agent: "Mozilla"
          body_contains: '"name":'
          body_json:
            type: "test"
          body_regex: "\\d+"
        status: 200
"#;
        let mock_file = MockFile::from_yaml(yaml).expect("valid mock yaml");
        let condition = mock_file.mocks[0].responses[0]
            .when
            .as_ref()
            .expect("condition present");

        assert!(!condition.is_empty());
        assert_eq!(condition.path_params.get("id"), Some(&"1".to_owned()));
        assert_eq!(condition.query_params.get("sort"), Some(&"asc".to_owned()));
        assert_eq!(condition.query_contains, Some("filter=".to_owned()));
        assert_eq!(
            condition.headers.get("Authorization"),
            Some(&"Bearer token".to_owned())
        );
        assert_eq!(
            condition.header_contains.get("User-Agent"),
            Some(&"Mozilla".to_owned())
        );
        assert_eq!(condition.body_contains, Some("\"name\":".to_owned()));
        assert_eq!(condition.body_regex, Some("\\d+".to_owned()));
        assert_eq!(
            condition.body_json.get("type"),
            Some(&serde_json::json!("test"))
        );
    }

    #[test]
    fn test_compile_invalid_regex_fails_fast() {
        let yaml = r#"
mocks:
  - path: "/api/test"
    method: POST
    responses:
      - when:
          body_regex: "[invalid"
        status: 200
"#;
        let mock_file = MockFile::from_yaml(yaml).expect("valid yaml");
        assert_matches!(mock_file.compile(), Err(Error::InvalidRegex { .. }));
    }

    #[test]
    fn test_compile_invalid_status_fails_fast() {
        let yaml = r#"
mocks:
  - path: "/api/test"
    method: GET
    responses:
      - status: 99
"#;
        let mock_file = MockFile::from_yaml(yaml).expect("valid yaml");
        assert_matches!(mock_file.compile(), Err(Error::InvalidStatus(99)));
    }

    #[test]
    fn test_response_condition_is_empty() {
        let empty = ResponseCondition::default();
        assert!(empty.is_empty());

        let mut with_path_param = ResponseCondition::default();
        with_path_param
            .path_params
            .insert("id".to_owned(), "1".to_owned());
        assert!(!with_path_param.is_empty());
    }

    #[test]
    fn test_default_status() {
        let yaml = r#"
mocks:
  - path: "/api/test"
    method: GET
    responses:
      - body: "ok"
"#;
        let mock_file = MockFile::from_yaml(yaml).expect("valid mock yaml");
        assert_eq!(mock_file.mocks[0].responses[0].status, 200);
    }

    #[test]
    fn test_multiple_endpoints() {
        let yaml = r#"
mocks:
  - path: "/api/users"
    method: GET
    responses:
      - status: 200
  - path: "/api/users"
    method: POST
    responses:
      - status: 201
  - path: "/api/products"
    method: GET
    responses:
      - status: 200
"#;
        let mock_file = MockFile::from_yaml(yaml).expect("valid mock yaml");
        assert_eq!(mock_file.mocks.len(), 3);
    }

    #[test]
    fn test_multiple_responses_same_endpoint() {
        let yaml = r#"
mocks:
  - path: "/api/users/{id}"
    method: GET
    responses:
      - when:
          path_params:
            id: "1"
        status: 200
      - when:
          path_params:
            id: "2"
        status: 200
      - status: 404
"#;
        let mock_file = MockFile::from_yaml(yaml).expect("valid mock yaml");
        assert_eq!(mock_file.mocks[0].responses.len(), 3);
    }
}

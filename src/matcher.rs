use crate::mock::{CompiledCondition, CompiledEndpoint, CompiledResponse, PathSegment};
use axum::http::HeaderMap;
use std::collections::HashMap;

/// Represents an incoming HTTP request for matching without unnecessary allocations.
pub struct RequestInfo<'a> {
    pub query_string: Option<&'a str>,
    pub headers: &'a HeaderMap,
    pub body: &'a str,
}

/// Result of path matching, including extracted path parameters.
#[derive(Debug)]
pub struct PathMatch {
    pub params: HashMap<String, String>,
}

/// Check if pre-parsed path segments match a request path.
/// Supports path parameters like `/users/{id}/posts/{post_id}`.
#[must_use]
pub fn match_path_segments(segments: &[PathSegment], request_path: &str) -> Option<PathMatch> {
    let mut path_iter = request_path.trim_matches('/').split('/');
    let mut params = HashMap::new();

    for pattern_seg in segments {
        let path_seg = path_iter.next()?;
        match pattern_seg {
            PathSegment::Param(param_name) => {
                params.insert(param_name.clone(), path_seg.to_owned());
            }
            PathSegment::Literal(literal) if literal == path_seg => {}
            PathSegment::Literal(_) => return None,
        }
    }

    if path_iter.next().is_some() {
        return None;
    }

    Some(PathMatch { params })
}

/// Find the first matching response for a request from an endpoint.
#[must_use]
pub fn find_matching_response<'a>(
    endpoint: &'a CompiledEndpoint,
    request: &RequestInfo<'_>,
    path_params: &HashMap<String, String>,
) -> Option<&'a CompiledResponse> {
    endpoint
        .responses
        .iter()
        .find(|response| matches_conditions(response, request, path_params))
}

/// Check if all conditions in a response match the request.
fn matches_conditions(
    response: &CompiledResponse,
    request: &RequestInfo<'_>,
    path_params: &HashMap<String, String>,
) -> bool {
    let Some(condition) = &response.when else {
        return true;
    };

    check_path_params(condition, path_params)
        && check_query_params(condition, request)
        && check_query_contains(condition, request)
        && check_headers(condition, request)
        && check_header_contains(condition, request)
        && check_body_contains(condition, request)
        && check_body_json(condition, request)
        && check_body_regex(condition, request)
}

fn check_path_params(condition: &CompiledCondition, path_params: &HashMap<String, String>) -> bool {
    condition.path_params.iter().all(|(key, expected)| {
        path_params
            .get(key)
            .is_some_and(|actual| actual == expected)
    })
}

fn check_query_params(condition: &CompiledCondition, request: &RequestInfo<'_>) -> bool {
    if condition.query_params.is_empty() {
        return true;
    }

    let query_map = parse_query_string(request.query_string.unwrap_or(""));

    condition
        .query_params
        .iter()
        .all(|(key, expected)| query_map.get(key).is_some_and(|actual| actual == expected))
}

fn check_query_contains(condition: &CompiledCondition, request: &RequestInfo<'_>) -> bool {
    condition.query_contains.as_deref().is_none_or(|substring| {
        request
            .query_string
            .is_some_and(|query| query.contains(substring))
    })
}

fn check_headers(condition: &CompiledCondition, request: &RequestInfo<'_>) -> bool {
    condition.headers.iter().all(|(name, expected)| {
        request
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|actual| actual == expected)
    })
}

fn check_header_contains(condition: &CompiledCondition, request: &RequestInfo<'_>) -> bool {
    condition.header_contains.iter().all(|(name, substring)| {
        request
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|actual| actual.contains(substring.as_str()))
    })
}

fn check_body_contains(condition: &CompiledCondition, request: &RequestInfo<'_>) -> bool {
    condition
        .body_contains
        .as_deref()
        .is_none_or(|substring| request.body.contains(substring))
}

fn check_body_json(condition: &CompiledCondition, request: &RequestInfo<'_>) -> bool {
    if condition.body_json.is_empty() {
        return true;
    }

    let Ok(body_value) = serde_json::from_str::<serde_json::Value>(request.body) else {
        return false;
    };

    let Some(body_obj) = body_value.as_object() else {
        return false;
    };

    condition
        .body_json
        .iter()
        .all(|(key, expected)| body_obj.get(key).is_some_and(|actual| actual == expected))
}

fn check_body_regex(condition: &CompiledCondition, request: &RequestInfo<'_>) -> bool {
    condition
        .body_regex
        .as_ref()
        .is_none_or(|re| re.is_match(request.body))
}

fn parse_query_string(query: &str) -> HashMap<String, String> {
    form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{
        MockEndpoint, MockResponse, ResponseBody, ResponseCondition, parse_path_segments,
    };
    use axum::http::{HeaderName, HeaderValue, Method, StatusCode};
    use regex::Regex;
    use std::assert_matches;

    fn match_path(pattern: &str, request_path: &str) -> Option<PathMatch> {
        let segments = parse_path_segments(pattern);
        match_path_segments(&segments, request_path)
    }

    fn build_headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (k, v) in pairs {
            map.insert(
                HeaderName::try_from(*k).expect("valid header name"),
                HeaderValue::try_from(*v).expect("valid header value"),
            );
        }
        map
    }

    fn create_endpoint(
        path: &str,
        method: &str,
        responses: Vec<CompiledResponse>,
    ) -> CompiledEndpoint {
        CompiledEndpoint {
            path: path.to_owned(),
            segments: parse_path_segments(path),
            method: Method::from_bytes(method.as_bytes()).expect("valid method"),
            responses,
        }
    }

    fn create_response(status: u16, condition: Option<CompiledCondition>) -> CompiledResponse {
        CompiledResponse {
            when: condition,
            status: StatusCode::from_u16(status).expect("valid status"),
            headers: Vec::new(),
            has_content_type: false,
            body: ResponseBody::Empty,
            delay: None,
        }
    }

    // ========== Path Matching Tests ==========

    #[test]
    fn test_match_path_simple() {
        let result = match_path("/api/users", "/api/users");
        assert_matches!(result, Some(m) if m.params.is_empty());
    }

    #[test]
    fn test_match_path_with_param() {
        let result = match_path("/api/users/{id}", "/api/users/123").expect("path matches");
        assert_eq!(result.params.get("id"), Some(&"123".to_owned()));
    }

    #[test]
    fn test_match_path_multiple_params() {
        let result = match_path(
            "/api/users/{user_id}/posts/{post_id}",
            "/api/users/42/posts/99",
        )
        .expect("path matches");
        assert_eq!(result.params.get("user_id"), Some(&"42".to_owned()));
        assert_eq!(result.params.get("post_id"), Some(&"99".to_owned()));
    }

    #[test]
    fn test_match_path_no_match() {
        assert!(match_path("/api/users", "/api/products").is_none());
    }

    #[test]
    fn test_match_path_different_length() {
        assert!(match_path("/api/users/{id}", "/api/users").is_none());
        assert!(match_path("/api/users", "/api/users/123").is_none());
    }

    #[test]
    fn test_match_path_trailing_slash() {
        assert!(match_path("/api/users/", "/api/users").is_some());
    }

    #[test]
    fn test_match_path_root() {
        assert!(match_path("/", "/").is_some());
    }

    // ========== Path Params Condition Tests ==========

    #[test]
    fn test_condition_path_params_match() {
        let mut condition = CompiledCondition::default();
        condition
            .path_params
            .insert("id".to_owned(), "123".to_owned());

        let endpoint = create_endpoint(
            "/users/{id}",
            "GET",
            vec![create_response(200, Some(condition))],
        );
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: "",
        };

        let mut path_params = HashMap::new();
        path_params.insert("id".to_owned(), "123".to_owned());

        let matched = find_matching_response(&endpoint, &request, &path_params);
        assert_matches!(matched, Some(r) if r.status == StatusCode::OK);
    }

    #[test]
    fn test_condition_path_params_no_match() {
        let mut condition = CompiledCondition::default();
        condition
            .path_params
            .insert("id".to_owned(), "123".to_owned());

        let endpoint = create_endpoint(
            "/users/{id}",
            "GET",
            vec![create_response(200, Some(condition))],
        );
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: "",
        };

        let mut path_params = HashMap::new();
        path_params.insert("id".to_owned(), "456".to_owned());

        assert!(find_matching_response(&endpoint, &request, &path_params).is_none());
    }

    // ========== Query Params Condition Tests ==========

    #[test]
    fn test_condition_query_params_match() {
        let mut condition = CompiledCondition::default();
        condition
            .query_params
            .insert("sort".to_owned(), "asc".to_owned());

        let endpoint = create_endpoint(
            "/api/items",
            "GET",
            vec![create_response(200, Some(condition))],
        );
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: Some("sort=asc&limit=10"),
            headers: &headers,
            body: "",
        };

        assert_matches!(
            find_matching_response(&endpoint, &request, &HashMap::new()),
            Some(r) if r.status == StatusCode::OK
        );
    }

    #[test]
    fn test_condition_query_params_percent_decoded() {
        let mut condition = CompiledCondition::default();
        condition
            .query_params
            .insert("q".to_owned(), "hello world".to_owned());

        let endpoint = create_endpoint(
            "/api/search",
            "GET",
            vec![create_response(200, Some(condition))],
        );
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: Some("q=hello%20world"),
            headers: &headers,
            body: "",
        };

        assert_matches!(
            find_matching_response(&endpoint, &request, &HashMap::new()),
            Some(r) if r.status == StatusCode::OK
        );
    }

    #[test]
    fn test_condition_query_params_no_match() {
        let mut condition = CompiledCondition::default();
        condition
            .query_params
            .insert("sort".to_owned(), "asc".to_owned());

        let endpoint = create_endpoint(
            "/api/items",
            "GET",
            vec![create_response(200, Some(condition))],
        );
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: Some("sort=desc"),
            headers: &headers,
            body: "",
        };

        assert!(find_matching_response(&endpoint, &request, &HashMap::new()).is_none());
    }

    #[test]
    fn test_condition_query_contains() {
        let condition = CompiledCondition {
            query_contains: Some("category=".to_owned()),
            ..Default::default()
        };

        let endpoint = create_endpoint(
            "/api/search",
            "GET",
            vec![create_response(200, Some(condition))],
        );
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: Some("q=test&category=books"),
            headers: &headers,
            body: "",
        };

        assert!(find_matching_response(&endpoint, &request, &HashMap::new()).is_some());
    }

    // ========== Headers Condition Tests ==========

    #[test]
    fn test_condition_headers_exact_match() {
        let condition = CompiledCondition {
            headers: vec![(
                HeaderName::from_static("authorization"),
                "Bearer token123".to_owned(),
            )],
            ..Default::default()
        };

        let endpoint = create_endpoint(
            "/api/protected",
            "GET",
            vec![create_response(200, Some(condition))],
        );
        let headers = build_headers(&[("authorization", "Bearer token123")]);
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: "",
        };

        assert!(find_matching_response(&endpoint, &request, &HashMap::new()).is_some());
    }

    #[test]
    fn test_condition_header_contains() {
        let condition = CompiledCondition {
            header_contains: vec![(
                HeaderName::from_static("authorization"),
                "Bearer".to_owned(),
            )],
            ..Default::default()
        };

        let endpoint = create_endpoint(
            "/api/protected",
            "GET",
            vec![create_response(200, Some(condition))],
        );
        let headers = build_headers(&[("authorization", "Bearer any-token-here")]);
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: "",
        };

        assert!(find_matching_response(&endpoint, &request, &HashMap::new()).is_some());
    }

    #[test]
    fn test_condition_header_missing() {
        let condition = CompiledCondition {
            headers: vec![(
                HeaderName::from_static("authorization"),
                "Bearer token".to_owned(),
            )],
            ..Default::default()
        };

        let endpoint = create_endpoint(
            "/api/protected",
            "GET",
            vec![create_response(401, Some(condition))],
        );
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: "",
        };

        assert!(find_matching_response(&endpoint, &request, &HashMap::new()).is_none());
    }

    // ========== Body Contains Condition Tests ==========

    #[test]
    fn test_condition_body_contains() {
        let condition = CompiledCondition {
            body_contains: Some("\"role\": \"admin\"".to_owned()),
            ..Default::default()
        };

        let endpoint = create_endpoint(
            "/api/users",
            "POST",
            vec![create_response(403, Some(condition))],
        );
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: r#"{"name": "test", "role": "admin"}"#,
        };

        let matched = find_matching_response(&endpoint, &request, &HashMap::new());
        assert_matches!(matched, Some(r) if r.status == StatusCode::FORBIDDEN);
    }

    // ========== Body JSON Condition Tests ==========

    #[test]
    fn test_condition_body_json_string_value() {
        let mut condition = CompiledCondition::default();
        condition
            .body_json
            .insert("name".to_owned(), serde_json::json!("test"));

        let endpoint = create_endpoint(
            "/api/users",
            "POST",
            vec![create_response(400, Some(condition))],
        );
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: r#"{"name": "test", "email": "test@example.com"}"#,
        };

        let matched = find_matching_response(&endpoint, &request, &HashMap::new());
        assert_matches!(matched, Some(r) if r.status == StatusCode::BAD_REQUEST);
    }

    #[test]
    fn test_condition_body_json_number_value() {
        let mut condition = CompiledCondition::default();
        condition
            .body_json
            .insert("count".to_owned(), serde_json::json!(42));

        let endpoint = create_endpoint(
            "/api/data",
            "POST",
            vec![create_response(200, Some(condition))],
        );
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: r#"{"count": 42}"#,
        };

        assert!(find_matching_response(&endpoint, &request, &HashMap::new()).is_some());
    }

    #[test]
    fn test_condition_body_json_invalid_json() {
        let mut condition = CompiledCondition::default();
        condition
            .body_json
            .insert("name".to_owned(), serde_json::json!("test"));

        let endpoint = create_endpoint(
            "/api/users",
            "POST",
            vec![create_response(200, Some(condition))],
        );
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: "not valid json",
        };

        assert!(find_matching_response(&endpoint, &request, &HashMap::new()).is_none());
    }

    // ========== Body Regex Condition Tests ==========

    #[test]
    fn test_condition_body_regex_match() {
        let condition = CompiledCondition {
            body_regex: Some(Regex::new(r#""email":\s*"[^"]+@test\.com""#).expect("valid regex")),
            ..Default::default()
        };

        let endpoint = create_endpoint(
            "/api/users",
            "POST",
            vec![create_response(400, Some(condition))],
        );
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: r#"{"email": "user@test.com"}"#,
        };

        assert!(find_matching_response(&endpoint, &request, &HashMap::new()).is_some());
    }

    #[test]
    fn test_condition_body_regex_no_match() {
        let condition = CompiledCondition {
            body_regex: Some(Regex::new(r"@test\.com").expect("valid regex")),
            ..Default::default()
        };

        let endpoint = create_endpoint(
            "/api/users",
            "POST",
            vec![create_response(400, Some(condition))],
        );
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: r#"{"email": "user@example.com"}"#,
        };

        assert!(find_matching_response(&endpoint, &request, &HashMap::new()).is_none());
    }

    // ========== Multiple Conditions Tests ==========

    #[test]
    fn test_multiple_conditions_all_match() {
        let mut condition = CompiledCondition::default();
        condition
            .path_params
            .insert("id".to_owned(), "123".to_owned());
        condition
            .query_params
            .insert("include".to_owned(), "details".to_owned());
        condition.headers.push((
            HeaderName::from_static("accept"),
            "application/json".to_owned(),
        ));

        let endpoint = create_endpoint(
            "/users/{id}",
            "GET",
            vec![create_response(200, Some(condition))],
        );
        let headers = build_headers(&[("accept", "application/json")]);
        let request = RequestInfo {
            query_string: Some("include=details"),
            headers: &headers,
            body: "",
        };

        let mut path_params = HashMap::new();
        path_params.insert("id".to_owned(), "123".to_owned());

        assert!(find_matching_response(&endpoint, &request, &path_params).is_some());
    }

    #[test]
    fn test_multiple_conditions_one_fails() {
        let mut condition = CompiledCondition::default();
        condition
            .path_params
            .insert("id".to_owned(), "123".to_owned());
        condition
            .query_params
            .insert("include".to_owned(), "details".to_owned());

        let endpoint = create_endpoint(
            "/users/{id}",
            "GET",
            vec![create_response(200, Some(condition))],
        );
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: Some("include=summary"),
            headers: &headers,
            body: "",
        };

        let mut path_params = HashMap::new();
        path_params.insert("id".to_owned(), "123".to_owned());

        assert!(find_matching_response(&endpoint, &request, &path_params).is_none());
    }

    // ========== Fallback Response Tests ==========

    #[test]
    fn test_fallback_response_no_condition() {
        let endpoint = create_endpoint("/api/test", "GET", vec![create_response(404, None)]);
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: "",
        };

        let matched = find_matching_response(&endpoint, &request, &HashMap::new());
        assert_matches!(matched, Some(r) if r.status == StatusCode::NOT_FOUND);
    }

    #[test]
    fn test_fallback_response_empty_condition() {
        let raw = MockEndpoint {
            path: "/api/test".to_owned(),
            method: "GET".to_owned(),
            responses: vec![MockResponse {
                when: Some(ResponseCondition::default()),
                status: 404,
                headers: HashMap::new(),
                body: None,
                body_file: None,
                delay_ms: None,
            }],
        };
        let endpoint = CompiledEndpoint::try_from(raw).expect("valid endpoint");
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: "",
        };

        let matched = find_matching_response(&endpoint, &request, &HashMap::new());
        assert_matches!(matched, Some(r) if r.status == StatusCode::NOT_FOUND);
    }

    #[test]
    fn test_first_matching_response_wins() {
        let mut cond1 = CompiledCondition::default();
        cond1.path_params.insert("id".to_owned(), "1".to_owned());

        let responses = vec![
            create_response(200, Some(cond1)),
            create_response(404, None),
        ];

        let endpoint = create_endpoint("/users/{id}", "GET", responses);
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: "",
        };

        let mut path_params = HashMap::new();
        path_params.insert("id".to_owned(), "1".to_owned());

        let matched = find_matching_response(&endpoint, &request, &path_params);
        assert_matches!(matched, Some(r) if r.status == StatusCode::OK);
    }

    #[test]
    fn test_fallback_when_no_specific_match() {
        let mut cond1 = CompiledCondition::default();
        cond1.path_params.insert("id".to_owned(), "1".to_owned());

        let responses = vec![
            create_response(200, Some(cond1)),
            create_response(404, None),
        ];

        let endpoint = create_endpoint("/users/{id}", "GET", responses);
        let headers = HeaderMap::new();
        let request = RequestInfo {
            query_string: None,
            headers: &headers,
            body: "",
        };

        let mut path_params = HashMap::new();
        path_params.insert("id".to_owned(), "999".to_owned());

        let matched = find_matching_response(&endpoint, &request, &path_params);
        assert_matches!(matched, Some(r) if r.status == StatusCode::NOT_FOUND);
    }
}

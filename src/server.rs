use crate::config::AppConfig;
use crate::error::Result;
use crate::matcher::{RequestInfo, find_matching_response, match_path_segments};
use crate::mock::{CompiledEndpoint, CompiledResponse, MockFile, ResponseBody};
use arc_swap::ArcSwap;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::post,
};
use glob::glob;
use std::sync::Arc;
use tokio::time::sleep;
use tracing::{error, info, warn};

/// Maximum accepted incoming request body size (10 MiB).
const MAX_BODY_SIZE: usize = 10 * 1024 * 1024;

/// Shared application state.
#[derive(Clone)]
pub struct AppState {
    pub endpoints: Arc<ArcSwap<Vec<CompiledEndpoint>>>,
    pub config: Arc<AppConfig>,
}

impl AppState {
    /// Construct new shared application state.
    #[must_use]
    pub fn new(endpoints: Vec<CompiledEndpoint>, config: AppConfig) -> Self {
        Self {
            endpoints: Arc::new(ArcSwap::from_pointee(endpoints)),
            config: Arc::new(config),
        }
    }

    /// Reload all mock definitions on a blocking worker thread and atomically swap them in.
    pub async fn reload_mocks(&self) -> Result<usize> {
        let config = Arc::clone(&self.config);
        let new_endpoints = tokio::task::spawn_blocking(move || load_mocks(&config))
            .await
            .map_err(std::io::Error::other)??;
        let count = new_endpoints.len();
        self.endpoints.store(Arc::new(new_endpoints));
        info!(count, "Reloaded mock endpoints");
        Ok(count)
    }
}

/// Load and compile all mock definitions from the configured directory.
pub fn load_mocks(config: &AppConfig) -> Result<Vec<CompiledEndpoint>> {
    let mut all_endpoints = Vec::new();
    let base_dir = &config.mock_files.directory;

    for pattern in &config.mock_files.patterns {
        let full_pattern = base_dir.join(pattern);
        let pattern_str = full_pattern.to_string_lossy();

        info!(pattern = %pattern_str, "Loading mocks from pattern");

        for entry in glob(&pattern_str)? {
            match entry {
                Ok(path) => {
                    info!(path = %path.display(), "Loading mock file");
                    match MockFile::load(&path).and_then(MockFile::compile) {
                        Ok(endpoints) => {
                            all_endpoints.extend(endpoints);
                        }
                        Err(e) => {
                            error!(path = %path.display(), error = %e, "Failed to load mock file");
                        }
                    }
                }
                Err(e) => {
                    warn!(error = %e, "Error reading glob entry");
                }
            }
        }
    }

    info!(count = all_endpoints.len(), "Loaded mock endpoints");
    Ok(all_endpoints)
}

/// Create the Axum router with all routes and middleware.
pub fn create_router(state: AppState) -> Router {
    Router::new()
        .route("/__admin/reload", post(reload_mocks_handler))
        .fallback(handle_request)
        .layer(DefaultBodyLimit::max(MAX_BODY_SIZE))
        .with_state(state)
}

/// Main request handler — matches against all loaded mock endpoints.
async fn handle_request(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path();
    let body_str = String::from_utf8_lossy(&body);

    let request_info = RequestInfo {
        query_string: uri.query(),
        headers: &headers,
        body: &body_str,
    };

    info!(%method, %path, "Incoming request");

    // Lock-free snapshot; clone the matched response so no guard is held across `.await`.
    let matched = {
        let endpoints = state.endpoints.load();
        endpoints.iter().find_map(|endpoint| {
            if endpoint.method != method {
                return None;
            }
            let path_match = match_path_segments(&endpoint.segments, path)?;
            let response = find_matching_response(endpoint, &request_info, &path_match.params)?;
            Some((response.clone(), endpoint.path.clone()))
        })
    };

    if let Some((response, endpoint_path)) = matched {
        return build_mock_response(&response, &endpoint_path).await;
    }

    warn!(%method, %path, "No mock found");
    error_response(
        StatusCode::NOT_FOUND,
        &format!("No mock defined for {method} {path}"),
    )
}

/// Admin handler to trigger manual reload.
async fn reload_mocks_handler(State(state): State<AppState>) -> Response {
    match state.reload_mocks().await {
        Ok(count) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "ok",
                "endpoints_loaded": count
            })),
        )
            .into_response(),
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Reload failed: {e}"),
        ),
    }
}

/// Build the HTTP response from a `CompiledResponse`.
async fn build_mock_response(mock_response: &CompiledResponse, endpoint_path: &str) -> Response {
    if let Some(delay) = mock_response.delay {
        sleep(delay).await;
    }

    let body_content = match &mock_response.body {
        ResponseBody::Empty => String::new(),
        ResponseBody::Inline(content) => content.clone(),
        ResponseBody::File(file_path) => match tokio::fs::read_to_string(file_path).await {
            Ok(content) => content,
            Err(e) => {
                error!(path = %file_path.display(), error = %e, "Failed to read body file");
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("Failed to read body file: {e}"),
                );
            }
        },
    };

    let mut response_headers = HeaderMap::with_capacity(mock_response.headers.len() + 1);
    for (name, value) in &mock_response.headers {
        response_headers.insert(name.clone(), value.clone());
    }

    if !mock_response.has_content_type && !body_content.is_empty() {
        response_headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
    }

    info!(
        status = mock_response.status.as_u16(),
        path = endpoint_path,
        "Serving mock response"
    );

    (mock_response.status, response_headers, body_content).into_response()
}

/// Build a JSON error response.
fn error_response(status: StatusCode, message: &str) -> Response {
    (
        status,
        Json(serde_json::json!({
            "error": message
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    fn test_router_from_yaml(yaml: &str) -> Router {
        let config =
            AppConfig::from_yaml("server: {}\nmock_files: {directory: './mocks'}").expect("config");
        let endpoints = MockFile::from_yaml(yaml)
            .expect("valid yaml")
            .compile()
            .expect("valid mocks");
        create_router(AppState::new(endpoints, config))
    }

    async fn response_json(response: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY_SIZE)
            .await
            .expect("read body");
        serde_json::from_slice(&bytes).expect("valid json body")
    }

    #[tokio::test]
    async fn test_create_router_valid_syntax() {
        let config =
            AppConfig::from_yaml("server: {}\nmock_files: {directory: './mocks'}").expect("config");
        let state = AppState::new(Vec::new(), config);
        let _router = create_router(state);
    }

    #[tokio::test]
    async fn test_health_endpoint_and_default_content_type() {
        let app = test_router_from_yaml(
            r#"
mocks:
  - path: "/api/health"
    method: GET
    responses:
      - status: 200
        body: '{"status": "ok"}'
"#,
        );

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/json"))
        );
        assert_eq!(response_json(response).await["status"], "ok");
    }

    #[tokio::test]
    async fn test_root_path_handled_by_fallback() {
        let app = test_router_from_yaml(
            r#"
mocks:
  - path: "/"
    method: GET
    responses:
      - status: 200
        body: '{"root": true}'
"#,
        );

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("response");

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["root"], true);
    }

    #[tokio::test]
    async fn test_path_params_and_fallback_response() {
        let app = test_router_from_yaml(
            r#"
mocks:
  - path: "/api/users/{id}"
    method: GET
    responses:
      - when:
          path_params:
            id: "1"
        status: 200
        body: '{"name": "Alice"}'
      - status: 404
        body: '{"error": "User not found"}'
"#,
        );

        let ok_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/users/1")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("response");
        assert_eq!(ok_res.status(), StatusCode::OK);
        assert_eq!(response_json(ok_res).await["name"], "Alice");

        let not_found_res = app
            .oneshot(
                Request::builder()
                    .uri("/api/users/999")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("response");
        assert_eq!(not_found_res.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response_json(not_found_res).await["error"],
            "User not found"
        );
    }

    #[tokio::test]
    async fn test_post_body_json_regex_and_custom_headers() {
        let app = test_router_from_yaml(
            r#"
mocks:
  - path: "/api/users"
    method: POST
    responses:
      - when:
          body_json:
            name: "test"
        status: 400
        body: '{"error": "reserved"}'
      - when:
          body_regex: '@test\.com'
        status: 400
        body: '{"error": "test email"}'
      - status: 201
        headers:
          X-Request-Id: "mock-12345"
        body: '{"created": true}'
"#,
        );

        let reserved = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/users")
                    .body(Body::from(r#"{"name": "test"}"#))
                    .expect("req"),
            )
            .await
            .expect("response");
        assert_eq!(reserved.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response_json(reserved).await["error"], "reserved");

        let regex_match = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/users")
                    .body(Body::from(r#"{"email": "a@test.com"}"#))
                    .expect("req"),
            )
            .await
            .expect("response");
        assert_eq!(regex_match.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response_json(regex_match).await["error"], "test email");

        let created = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/users")
                    .body(Body::from(r#"{"name": "Alice", "email": "a@example.com"}"#))
                    .expect("req"),
            )
            .await
            .expect("response");
        assert_eq!(created.status(), StatusCode::CREATED);
        assert_eq!(
            created.headers().get("x-request-id"),
            Some(&HeaderValue::from_static("mock-12345"))
        );
        assert_eq!(response_json(created).await["created"], true);
    }

    #[tokio::test]
    async fn test_headers_and_encoded_query_matching() {
        let app = test_router_from_yaml(
            r#"
mocks:
  - path: "/api/search"
    method: GET
    responses:
      - when:
          headers:
            Authorization: "Bearer secret"
          query_params:
            q: "hello world"
        status: 200
        body: '{"matched": true}'
      - status: 401
        body: '{"matched": false}'
"#,
        );

        let ok = app
            .oneshot(
                Request::builder()
                    .uri("/api/search?q=hello%20world")
                    .header("Authorization", "Bearer secret")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("response");
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(response_json(ok).await["matched"], true);
    }

    #[tokio::test]
    async fn test_file_body_and_admin_reload_and_unmatched_404() {
        let config =
            AppConfig::from_yaml("server: {}\nmock_files: {directory: './mocks'}").expect("config");
        let endpoints = load_mocks(&config).expect("load example mocks");
        let app = create_router(AppState::new(endpoints, config));

        // External @file reference from mocks/example.yaml
        let products = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/products")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("response");
        assert_eq!(products.status(), StatusCode::OK);
        assert_eq!(
            products.headers().get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/json"))
        );

        // Admin reload endpoint
        let reload = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/__admin/reload")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("response");
        assert_eq!(reload.status(), StatusCode::OK);
        let reload_body = response_json(reload).await;
        assert_eq!(reload_body["status"], "ok");
        assert!(reload_body["endpoints_loaded"].as_u64().unwrap_or(0) > 0);

        // Unmatched route returns 404 JSON
        let missing = app
            .oneshot(
                Request::builder()
                    .uri("/api/does-not-exist")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("response");
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert!(
            response_json(missing).await["error"]
                .as_str()
                .is_some_and(|s| s.contains("GET /api/does-not-exist"))
        );
    }
}

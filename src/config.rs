use crate::error::{Error, Result};
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

/// Main application configuration loaded from `config/config.yaml`.
#[derive(Debug, Deserialize, Clone)]
pub struct AppConfig {
    #[serde(default)]
    pub server: ServerConfig,
    pub mock_files: MockFilesConfig,
}

/// HTTP server configuration.
#[derive(Debug, Deserialize, Clone)]
pub struct ServerConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
        }
    }
}

fn default_host() -> String {
    "127.0.0.1".to_owned()
}

const fn default_port() -> u16 {
    8080
}

/// Configuration for locating mock definition files.
#[derive(Debug, Deserialize, Clone)]
pub struct MockFilesConfig {
    /// Directory containing mock YAML files.
    pub directory: PathBuf,
    /// Glob patterns for matching mock files (e.g., `**/*.yaml`).
    #[serde(default = "default_patterns")]
    pub patterns: Vec<String>,
    /// Enable or disable hot reload of mock files.
    #[serde(default = "default_hot_reload")]
    pub hot_reload: bool,
}

fn default_patterns() -> Vec<String> {
    vec!["**/*.yaml".to_owned(), "**/*.yml".to_owned()]
}

const fn default_hot_reload() -> bool {
    true
}

impl AppConfig {
    /// Load configuration from the specified path.
    pub fn load<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref();
        let content = fs::read_to_string(path).map_err(|source| Error::ReadFile {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_yaml(&content)
    }

    /// Parse configuration from a YAML string.
    pub fn from_yaml(yaml: &str) -> Result<Self> {
        let config: Self = serde_saphyr::from_str(yaml)?;
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn test_parse_full_config() {
        let yaml = r#"
server:
  host: "0.0.0.0"
  port: 9000
mock_files:
  directory: "./test-mocks"
  patterns:
    - "*.yaml"
"#;
        let config = AppConfig::from_yaml(yaml).expect("valid config");
        assert_eq!(config.server.host, "0.0.0.0");
        assert_eq!(config.server.port, 9000);
        assert_eq!(config.mock_files.directory, PathBuf::from("./test-mocks"));
        assert_eq!(config.mock_files.patterns, vec!["*.yaml"]);
    }

    #[test]
    fn test_default_host_and_port() {
        let yaml = r#"
server: {}
mock_files:
  directory: "./mocks"
"#;
        let config = AppConfig::from_yaml(yaml).expect("valid config");
        assert_eq!(config.server.host, "127.0.0.1");
        assert_eq!(config.server.port, 8080);
    }

    #[test]
    fn test_default_server_omitted() {
        let yaml = r#"
mock_files:
  directory: "./mocks"
"#;
        let config = AppConfig::from_yaml(yaml).expect("valid config");
        assert_eq!(config.server.host, "127.0.0.1");
        assert_eq!(config.server.port, 8080);
    }

    #[test]
    fn test_default_patterns() {
        let yaml = r#"
server:
  host: "127.0.0.1"
  port: 8080
mock_files:
  directory: "./mocks"
"#;
        let config = AppConfig::from_yaml(yaml).expect("valid config");
        assert_eq!(
            config.mock_files.patterns,
            vec!["**/*.yaml".to_owned(), "**/*.yml".to_owned()]
        );
    }

    #[test]
    fn test_load_missing_file() {
        let result = AppConfig::load("/nonexistent/path/config.yaml");
        assert_matches!(result, Err(Error::ReadFile { .. }));
    }

    #[test]
    fn test_invalid_yaml() {
        let yaml = "this is not valid yaml: [";
        let result = AppConfig::from_yaml(yaml);
        assert_matches!(result, Err(Error::Yaml(_)));
    }

    #[test]
    fn test_partial_server_config() {
        let yaml = r#"
server:
  port: 3000
mock_files:
  directory: "./mocks"
"#;
        let config = AppConfig::from_yaml(yaml).expect("valid config");
        assert_eq!(config.server.host, "127.0.0.1");
        assert_eq!(config.server.port, 3000);
    }
}

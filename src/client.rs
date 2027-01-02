//! dc0 over HTTP: sending rows with a project key, applying a schema file with a login.

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::File;
use std::path::Path;
use std::time::Duration;
use ureq::Agent;

#[derive(Debug, Deserialize)]
pub struct RowError {
    /// Position in the request, from 0
    pub row: usize,
    #[serde(default)]
    pub column: Option<String>,
    pub message: String,
}

#[derive(Debug)]
pub enum Sent {
    Accepted,
    /// Some rows do not match the table; nothing was saved
    Rows(Vec<RowError>),
    TooLarge,
    /// The server answered that it cannot take rows now: worth another try
    Later(String),
    /// No answer at all: a network in trouble, a server being restarted, or a wrong address
    Unreachable(String),
    /// Nothing will be accepted until something is fixed
    Fatal(String),
}

/// What became of the upload of a file
#[derive(Debug)]
pub enum Uploaded {
    /// What the column of the row takes
    Stored(String),
    TooLarge,
    Later(String),
    Unreachable(String),
    Fatal(String),
}

/// The one failure of a sign-in that another password can mend
#[derive(Debug)]
pub struct WrongPassword;

impl std::fmt::Display for WrongPassword {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("wrong name or password")
    }
}

impl std::error::Error for WrongPassword {}

pub struct Client {
    agent: Agent,
    base: String,
}

impl Client {
    pub fn new(server: &str) -> Result<Self> {
        let base = server.trim_end_matches('/').trim_end_matches("/api").to_string();
        if !base.starts_with("http://") && !base.starts_with("https://") {
            bail!("the server address must start with http:// or https://");
        }
        // Fails only when a provider is already installed, which is fine. Deprecated for lacking post-quantum key
        // exchange, but aws-lc needs CMake and NASM to build
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            // A redirect would turn a POST into a GET
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(90)))
            .build()
            .into();
        Ok(Self { agent, base })
    }

    pub fn address(&self) -> &str {
        &self.base
    }

    /// Puts a file of `size` bytes on the disk for files of the project
    pub fn upload(&self, path: &Path, size: u64, content_type: &str, key: &str, actor: &str) -> Uploaded {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) => return Uploaded::Fatal(format!("cannot open {}: {error}", path.display())),
        };
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("file");
        let response = self
            .agent
            .post(format!("{}/api/files", self.base))
            .config()
            // Large files over slow networks: at least 128 KB a second
            .timeout_global(Some(Duration::from_secs(120 + size / (128 * 1024))))
            .build()
            .header("Authorization", format!("Bearer {key}"))
            .header("X-Actor", actor)
            .header("X-File-Name", percent(name))
            .header("Content-Type", content_type)
            .send(file);
        let mut response = match response {
            Ok(response) => response,
            Err(error) => return Uploaded::Unreachable(error.to_string()),
        };
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().unwrap_or_default();
        let parsed: Value = serde_json::from_str(&text).unwrap_or_default();
        let message = parsed["message"]
            .as_str()
            .map_or_else(|| format!("HTTP {status}"), |message| format!("HTTP {status}: {message}"));
        match (status, parsed["file"].as_str()) {
            (201, Some(file)) => Uploaded::Stored(file.to_string()),
            (413, _) => Uploaded::TooLarge,
            // 400: the file did not arrive whole
            (408 | 429 | 500..=599, _) => Uploaded::Later(message),
            (400, _) if message.contains("arrive whole") => Uploaded::Later(message),
            _ => Uploaded::Fatal(message),
        }
    }

    /// `body` is a JSON array of rows
    pub fn ingest(&self, table: &str, key: &str, actor: &str, body: &[u8]) -> Sent {
        let response = self
            .agent
            .post(format!("{}/api/ingest/{table}", self.base))
            .header("Authorization", format!("Bearer {key}"))
            .header("X-Actor", actor)
            .header("Content-Type", "application/json")
            .send(body);
        let mut response = match response {
            Ok(response) => response,
            Err(error) => return Sent::Unreachable(error.to_string()),
        };
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().unwrap_or_default();
        let parsed: Value = serde_json::from_str(&text).unwrap_or_default();
        let message = parsed["message"]
            .as_str()
            .map_or_else(|| format!("HTTP {status}"), |message| format!("HTTP {status}: {message}"));
        match status {
            202 => Sent::Accepted,
            413 => Sent::TooLarge,
            422 => match serde_json::from_value::<Vec<RowError>>(parsed["errors"].clone()) {
                Ok(errors) if !errors.is_empty() => Sent::Rows(errors),
                _ => Sent::Fatal(message),
            },
            404 => Sent::Fatal(format!("{message}. Apply the schema first: the `apply` command or \"Import from JSON\" in the panel")),
            408 | 429 | 500..=599 => Sent::Later(message),
            _ => Sent::Fatal(message),
        }
    }

    /// Whether the server takes this key for rows; none when it does not say. Nothing is written: a request without
    /// rows is refused, and the key is looked at first
    pub fn check_key(&self, table: &str, key: &str, actor: &str) -> Option<bool> {
        match self.ingest(table, key, actor, b"[]") {
            Sent::Fatal(message) if message.starts_with("HTTP 401") => Some(false),
            Sent::Fatal(message) if message.starts_with("HTTP 400") => Some(true),
            _ => None,
        }
    }

    /// Signs in and returns the session cookie
    pub fn sign_in(&self, name: &str, password: &str) -> Result<String> {
        let response = self
            .agent
            .post(format!("{}/api/login", self.base))
            .header("Content-Type", "application/json")
            .send(json!({ "name": name, "password": password }).to_string())
            .context("cannot reach the server")?;
        match response.status().as_u16() {
            200 => {}
            401 => bail!(WrongPassword),
            429 => bail!("too many sign-in attempts, wait a minute"),
            status => bail!("sign-in failed: HTTP {status}"),
        }
        let cookie = response
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|value| value.to_str().ok()?.split(';').next())
            .find(|value| value.starts_with("dc0_session="))
            .ok_or_else(|| anyhow!("the server did not start a session, is this a dc0 server?"))?;
        Ok(cookie.to_string())
    }

    pub fn sign_out(&self, cookie: &str) {
        // The session ends by itself if this does not arrive
        let _ = self.agent.delete(format!("{}/api/session", self.base)).header("Cookie", cookie).call();
    }

    /// `path` is `/api/setup/preview` or `/api/setup`
    pub fn setup(&self, path: &str, cookie: &str, manifest: &Value) -> Result<Value> {
        let mut response = self
            .agent
            .post(format!("{}{path}", self.base))
            .header("Cookie", cookie)
            .header("Content-Type", "application/json")
            .send(json!({ "manifest": manifest }).to_string())
            .context("cannot reach the server")?;
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string()?;
        let parsed: Value = serde_json::from_str(&text).unwrap_or_default();
        if status != 200 && parsed.get("problems").is_none() {
            bail!("the server answered HTTP {status}: {}", text.chars().take(300).collect::<String>());
        }
        Ok(parsed)
    }
}

/// A header takes ASCII only, dc0 reads the name back
fn percent(name: &str) -> String {
    name.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

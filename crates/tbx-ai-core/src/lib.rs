//! Provider-agnostic AI client for text and vision requests.
//!
//! Two wire protocols are supported:
//! - Ollama's `/api/chat`
//! - OpenAI-compatible `/chat/completions`

use anyhow::{anyhow, bail, Context as _, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::env;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

/// Default timeout for a single AI request.
pub const DEFAULT_TIMEOUT_SECONDS: u64 = 120;

/// Supported AI providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Ollama,
    OpenAi,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::OpenAi => "openai",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::Ollama => "llava",
            Self::OpenAi => "gpt-4o-mini",
        }
    }

    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::Ollama => "http://localhost:11434",
            Self::OpenAi => "https://api.openai.com/v1",
        }
    }

    pub fn default_embedding_model(self) -> &'static str {
        match self {
            Self::Ollama => "nomic-embed-text",
            Self::OpenAi => "text-embedding-3-small",
        }
    }

    fn model_env(self) -> &'static str {
        match self {
            Self::Ollama => "OLLAMA_MODEL",
            Self::OpenAi => "OPENAI_MODEL",
        }
    }

    fn base_url_env(self) -> &'static str {
        match self {
            Self::Ollama => "OLLAMA_HOST",
            Self::OpenAi => "OPENAI_BASE_URL",
        }
    }

    fn api_key_env(self) -> &'static str {
        match self {
            Self::Ollama => "OLLAMA_API_KEY",
            Self::OpenAi => "OPENAI_API_KEY",
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Provider {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ollama" => Ok(Self::Ollama),
            "openai" | "openai-compatible" | "openai_compatible" => Ok(Self::OpenAi),
            other => Err(format!(
                "unknown AI provider '{other}' (expected ollama or openai)"
            )),
        }
    }
}

/// Resolved provider configuration.
#[derive(Debug, Clone)]
pub struct AiConfig {
    pub provider: Provider,
    pub model: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub timeout: Duration,
}

impl AiConfig {
    /// Resolve configuration from explicit values, environment variables, and defaults.
    pub fn from_env(
        provider: Provider,
        model: Option<String>,
        base_url: Option<String>,
        timeout: Option<Duration>,
    ) -> Result<Self> {
        let timeout = timeout.unwrap_or_else(|| Duration::from_secs(DEFAULT_TIMEOUT_SECONDS));
        if timeout.is_zero() {
            bail!("AI timeout must be greater than 0");
        }

        let model = model
            .and_then(non_empty)
            .or_else(|| env_non_empty("TBX_AI_MODEL"))
            .or_else(|| env_non_empty(provider.model_env()))
            .unwrap_or_else(|| provider.default_model().to_string());

        let base_url = base_url
            .and_then(non_empty)
            .or_else(|| env_non_empty("TBX_AI_BASE_URL"))
            .or_else(|| env_non_empty(provider.base_url_env()))
            .unwrap_or_else(|| provider.default_base_url().to_string());
        let base_url = normalize_base_url(&base_url)?;

        let api_key =
            env_non_empty("TBX_AI_API_KEY").or_else(|| env_non_empty(provider.api_key_env()));

        Ok(Self {
            provider,
            model,
            base_url,
            api_key,
            timeout,
        })
    }
}

fn non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn env_non_empty(key: &str) -> Option<String> {
    env::var(key).ok().and_then(non_empty)
}

fn normalize_base_url(raw: &str) -> Result<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        bail!("AI base URL must not be empty");
    }
    let with_scheme = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("http://{raw}")
    };
    Ok(with_scheme.trim_end_matches('/').to_string())
}

/// Base64-encoded image attached to a request.
#[derive(Debug, Clone)]
pub struct ImageInput {
    pub data: Vec<u8>,
    pub media_type: String,
}

impl ImageInput {
    pub fn new(data: Vec<u8>, media_type: impl Into<String>) -> Self {
        Self {
            data,
            media_type: media_type.into(),
        }
    }
}

/// A provider-neutral chat request.
#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub prompt: String,
    pub system: Option<String>,
    pub images: Vec<ImageInput>,
    pub json_mode: bool,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
}

impl ChatRequest {
    pub fn text(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            system: None,
            images: Vec::new(),
            json_mode: false,
            temperature: None,
            max_tokens: None,
        }
    }

    pub fn with_system(mut self, system: impl Into<String>) -> Self {
        self.system = Some(system.into());
        self
    }

    pub fn with_image(mut self, image: ImageInput) -> Self {
        self.images.push(image);
        self
    }

    pub fn with_json(mut self) -> Self {
        self.json_mode = true;
        self
    }

    pub fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }
}

/// A concrete AI provider.
pub trait AiProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn complete(&self, request: &ChatRequest) -> Result<String>;
    fn embed(&self, model: &str, inputs: &[String]) -> Result<Vec<Vec<f32>>>;
}

/// Client facade over a provider.
pub struct AiClient {
    provider: Box<dyn AiProvider>,
}

impl AiClient {
    /// Build a client from resolved configuration.
    pub fn new(config: AiConfig) -> Result<Self> {
        if config.timeout.is_zero() {
            bail!("AI timeout must be greater than 0");
        }
        let provider: Box<dyn AiProvider> = match config.provider {
            Provider::Ollama => Box::new(OllamaProvider::new(&config)?),
            Provider::OpenAi => Box::new(OpenAiProvider::new(&config)?),
        };
        Ok(Self { provider })
    }

    /// Resolve configuration from environment and build a client.
    pub fn from_env(
        provider: Provider,
        model: Option<String>,
        base_url: Option<String>,
        timeout: Option<Duration>,
    ) -> Result<Self> {
        Self::new(AiConfig::from_env(provider, model, base_url, timeout)?)
    }

    /// Use a custom provider implementation.
    pub fn from_provider(provider: Box<dyn AiProvider>) -> Self {
        Self { provider }
    }

    pub fn name(&self) -> &'static str {
        self.provider.name()
    }

    /// Borrow the underlying provider.
    pub fn provider(&self) -> &dyn AiProvider {
        self.provider.as_ref()
    }

    pub fn complete(&self, request: &ChatRequest) -> Result<String> {
        self.provider.complete(request)
    }

    pub fn embed(&self, model: &str, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
        self.provider.embed(model, inputs)
    }
}

fn join_url(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

fn post_json(
    agent: &ureq::Agent,
    url: &str,
    api_key: Option<&str>,
    body: &Value,
    provider: &str,
) -> Result<Value> {
    let mut request = agent.post(url);
    if let Some(key) = api_key {
        request = request.set("Authorization", &format!("Bearer {key}"));
    }
    let response = request.send_json(body).map_err(|error| match error {
        ureq::Error::Status(status, response) => {
            let detail = response.into_string().unwrap_or_default();
            anyhow!(
                "{provider} request failed with HTTP {status}: {}",
                detail.trim()
            )
        }
        ureq::Error::Transport(error) => anyhow!("{provider} request failed: {error}"),
    })?;
    response
        .into_json::<Value>()
        .with_context(|| format!("{provider} returned invalid JSON"))
}

/// Provider using Ollama's `/api/chat` endpoint.
pub struct OllamaProvider {
    model: String,
    endpoint: String,
    embed_endpoint: String,
    legacy_embed_endpoint: String,
    api_key: Option<String>,
    agent: ureq::Agent,
}

impl OllamaProvider {
    pub fn new(config: &AiConfig) -> Result<Self> {
        if config.model.trim().is_empty() {
            bail!("AI model must not be empty");
        }
        Ok(Self {
            model: config.model.clone(),
            endpoint: join_url(&config.base_url, "api/chat"),
            embed_endpoint: join_url(&config.base_url, "api/embed"),
            legacy_embed_endpoint: join_url(&config.base_url, "api/embeddings"),
            api_key: config.api_key.clone(),
            agent: ureq::AgentBuilder::new().timeout(config.timeout).build(),
        })
    }

    fn build_request(&self, request: &ChatRequest) -> Value {
        let mut messages = Vec::new();
        if let Some(system) = &request.system {
            messages.push(json!({"role": "system", "content": system}));
        }
        let mut user = json!({"role": "user", "content": request.prompt});
        if !request.images.is_empty() {
            let images: Vec<String> = request
                .images
                .iter()
                .map(|image| base64::engine::general_purpose::STANDARD.encode(&image.data))
                .collect();
            user["images"] = json!(images);
        }
        messages.push(user);

        let mut body = json!({
            "model": self.model,
            "messages": messages,
            "stream": false,
        });
        if let Some(temperature) = request.temperature {
            body["options"] = json!({"temperature": temperature});
        }
        if let Some(max_tokens) = request.max_tokens {
            if body.get("options").is_none() {
                body["options"] = json!({});
            }
            body["options"]["num_predict"] = json!(max_tokens);
        }
        if request.json_mode {
            body["format"] = json!("json");
        }
        body
    }
}

impl AiProvider for OllamaProvider {
    fn name(&self) -> &'static str {
        "ollama"
    }

    fn complete(&self, request: &ChatRequest) -> Result<String> {
        let body = self.build_request(request);
        let value = post_json(
            &self.agent,
            &self.endpoint,
            self.api_key.as_deref(),
            &body,
            "Ollama",
        )?;
        parse_ollama_response(&value)
    }

    fn embed(&self, model: &str, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
        if model.trim().is_empty() {
            bail!("embedding model must not be empty");
        }
        let body = json!({"model": model, "input": inputs});
        match post_json(
            &self.agent,
            &self.embed_endpoint,
            self.api_key.as_deref(),
            &body,
            "Ollama",
        ) {
            Ok(value) => parse_ollama_embeddings(&value),
            Err(error) if error.to_string().contains("HTTP 404") => {
                let mut embeddings = Vec::with_capacity(inputs.len());
                for input in inputs {
                    let body = json!({"model": model, "prompt": input});
                    let value = post_json(
                        &self.agent,
                        &self.legacy_embed_endpoint,
                        self.api_key.as_deref(),
                        &body,
                        "Ollama",
                    )?;
                    let embedding = parse_ollama_legacy_embedding(&value)?;
                    embeddings.push(embedding);
                }
                Ok(embeddings)
            }
            Err(error) => Err(error),
        }
    }
}

fn parse_ollama_response(value: &Value) -> Result<String> {
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        bail!("Ollama error: {error}");
    }
    value
        .pointer("/message/content")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| anyhow!("Ollama response did not contain message.content"))
}

fn parse_embedding(value: &Value) -> Result<Vec<f32>> {
    let numbers = value
        .as_array()
        .ok_or_else(|| anyhow!("embedding is not an array"))?;
    if numbers.is_empty() {
        bail!("embedding is empty");
    }
    numbers
        .iter()
        .map(|number| {
            number
                .as_f64()
                .map(|value| value as f32)
                .ok_or_else(|| anyhow!("embedding contains a non-number"))
        })
        .collect()
}

fn parse_ollama_embeddings(value: &Value) -> Result<Vec<Vec<f32>>> {
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        bail!("Ollama error: {error}");
    }
    let embeddings = value
        .get("embeddings")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Ollama response did not contain embeddings"))?;
    embeddings.iter().map(parse_embedding).collect()
}

fn parse_ollama_legacy_embedding(value: &Value) -> Result<Vec<f32>> {
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        bail!("Ollama error: {error}");
    }
    let embedding = value
        .get("embedding")
        .ok_or_else(|| anyhow!("Ollama response did not contain embedding"))?;
    parse_embedding(embedding)
}

/// Provider for OpenAI-compatible chat completion APIs.
pub struct OpenAiProvider {
    model: String,
    endpoint: String,
    embed_endpoint: String,
    api_key: Option<String>,
    agent: ureq::Agent,
}

impl OpenAiProvider {
    pub fn new(config: &AiConfig) -> Result<Self> {
        if config.model.trim().is_empty() {
            bail!("AI model must not be empty");
        }
        Ok(Self {
            model: config.model.clone(),
            endpoint: join_url(&config.base_url, "chat/completions"),
            embed_endpoint: join_url(&config.base_url, "embeddings"),
            api_key: config.api_key.clone(),
            agent: ureq::AgentBuilder::new().timeout(config.timeout).build(),
        })
    }

    fn build_request(&self, request: &ChatRequest) -> Value {
        let mut messages = Vec::new();
        if let Some(system) = &request.system {
            messages.push(json!({"role": "system", "content": system}));
        }

        let content = if request.images.is_empty() {
            json!(request.prompt)
        } else {
            let mut parts = vec![json!({"type": "text", "text": request.prompt})];
            for image in &request.images {
                let data = base64::engine::general_purpose::STANDARD.encode(&image.data);
                parts.push(json!({
                    "type": "image_url",
                    "image_url": {
                        "url": format!("data:{};base64,{data}", image.media_type)
                    }
                }));
            }
            json!(parts)
        };
        messages.push(json!({"role": "user", "content": content}));

        let mut body = json!({
            "model": self.model,
            "messages": messages,
        });
        if request.json_mode {
            body["response_format"] = json!({"type": "json_object"});
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = json!(temperature);
        }
        if let Some(max_tokens) = request.max_tokens {
            body["max_tokens"] = json!(max_tokens);
        }
        body
    }
}

impl AiProvider for OpenAiProvider {
    fn name(&self) -> &'static str {
        "openai"
    }

    fn complete(&self, request: &ChatRequest) -> Result<String> {
        let body = self.build_request(request);
        let value = post_json(
            &self.agent,
            &self.endpoint,
            self.api_key.as_deref(),
            &body,
            "OpenAI",
        )?;
        parse_openai_response(&value)
    }

    fn embed(&self, model: &str, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
        if model.trim().is_empty() {
            bail!("embedding model must not be empty");
        }
        let body = json!({"model": model, "input": inputs});
        let value = post_json(
            &self.agent,
            &self.embed_endpoint,
            self.api_key.as_deref(),
            &body,
            "OpenAI",
        )?;
        parse_openai_embeddings(&value)
    }
}

fn parse_openai_response(value: &Value) -> Result<String> {
    if let Some(error) = value
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
    {
        bail!("OpenAI error: {error}");
    }
    value
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| anyhow!("OpenAI response did not contain choices[0].message.content"))
}

fn parse_openai_embeddings(value: &Value) -> Result<Vec<Vec<f32>>> {
    if let Some(error) = value
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
    {
        bail!("OpenAI error: {error}");
    }
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("OpenAI response did not contain data"))?;
    let mut indexed: Vec<(usize, Vec<f32>)> = data
        .iter()
        .enumerate()
        .map(|(position, item)| {
            let index = item
                .get("index")
                .and_then(Value::as_u64)
                .map(|index| index as usize)
                .unwrap_or(position);
            let embedding = item
                .get("embedding")
                .ok_or_else(|| anyhow!("OpenAI embedding item did not contain embedding"))?;
            Ok((index, parse_embedding(embedding)?))
        })
        .collect::<Result<_>>()?;
    indexed.sort_by_key(|(index, _)| *index);
    if indexed.len() != data.len() {
        bail!("OpenAI embeddings are missing or have duplicate indices");
    }
    Ok(indexed
        .into_iter()
        .map(|(_, embedding)| embedding)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};

    fn test_config(provider: Provider, base_url: &str) -> AiConfig {
        AiConfig {
            provider,
            model: "test-model".to_string(),
            base_url: base_url.to_string(),
            api_key: None,
            timeout: Duration::from_secs(5),
        }
    }

    fn serve_once(response_body: &str) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let response_body = response_body.to_string();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut headers = String::new();
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = value.trim().parse().unwrap();
                }
                headers.push_str(&line);
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).unwrap();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_body.len(),
                response_body
            )
            .unwrap();
            format!(
                "{request_line}{headers}\r\n{}",
                String::from_utf8_lossy(&body)
            )
        });
        (format!("http://{address}"), handle)
    }

    #[test]
    fn parses_provider_names_and_defaults() {
        assert_eq!("ollama".parse::<Provider>().unwrap(), Provider::Ollama);
        assert_eq!("openai".parse::<Provider>().unwrap(), Provider::OpenAi);
        assert_eq!(
            "openai-compatible".parse::<Provider>().unwrap(),
            Provider::OpenAi
        );
        assert!("unknown".parse::<Provider>().is_err());
        assert_eq!(Provider::Ollama.default_model(), "llava");
        assert_eq!(
            Provider::OpenAi.default_base_url(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            Provider::Ollama.default_embedding_model(),
            "nomic-embed-text"
        );
        assert_eq!(
            Provider::OpenAi.default_embedding_model(),
            "text-embedding-3-small"
        );
    }

    #[test]
    fn builds_ollama_payload_with_image_and_json_mode() {
        let provider =
            OllamaProvider::new(&test_config(Provider::Ollama, "http://localhost:11434")).unwrap();
        let request = ChatRequest::text("describe")
            .with_system("be brief")
            .with_image(ImageInput::new(b"abc".to_vec(), "image/png"))
            .with_json();
        let body = provider.build_request(&request);

        assert_eq!(body["model"], "test-model");
        assert_eq!(body["stream"], false);
        assert_eq!(body["format"], "json");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][0]["content"], "be brief");
        assert_eq!(body["messages"][1]["content"], "describe");
        assert_eq!(body["messages"][1]["images"][0], "YWJj");
    }

    #[test]
    fn builds_openai_payload_with_data_url() {
        let provider =
            OpenAiProvider::new(&test_config(Provider::OpenAi, "https://api.openai.com/v1"))
                .unwrap();
        let request = ChatRequest::text("describe")
            .with_image(ImageInput::new(b"abc".to_vec(), "image/png"))
            .with_json();
        let body = provider.build_request(&request);

        assert_eq!(body["model"], "test-model");
        assert_eq!(body["response_format"]["type"], "json_object");
        assert_eq!(body["messages"][0]["content"][0]["text"], "describe");
        assert_eq!(
            body["messages"][0]["content"][1]["image_url"]["url"],
            "data:image/png;base64,YWJj"
        );
    }

    #[test]
    fn parses_provider_responses() {
        assert_eq!(
            parse_ollama_response(&json!({"message": {"content": "hello"}})).unwrap(),
            "hello"
        );
        assert!(parse_ollama_response(&json!({"error": "boom"})).is_err());
        assert_eq!(
            parse_openai_response(&json!({
                "choices": [{"message": {"content": "world"}}]
            }))
            .unwrap(),
            "world"
        );
        assert!(parse_openai_response(&json!({"error": {"message": "boom"}})).is_err());
    }

    #[test]
    fn round_trips_ollama_over_http() {
        let (base_url, handle) =
            serve_once(r#"{"message":{"role":"assistant","content":"hello"}}"#);
        let client = AiClient::new(test_config(Provider::Ollama, &base_url)).unwrap();
        assert_eq!(client.complete(&ChatRequest::text("hi")).unwrap(), "hello");

        let request = handle.join().unwrap();
        assert!(request.starts_with("POST /api/chat HTTP/1.1"));
        let body: Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["model"], "test-model");
        assert_eq!(body["messages"][0]["content"], "hi");
    }

    #[test]
    fn round_trips_openai_over_http_with_api_key() {
        let (base_url, handle) =
            serve_once(r#"{"choices":[{"message":{"role":"assistant","content":"world"}}]}"#);
        let mut config = test_config(Provider::OpenAi, &format!("{base_url}/v1"));
        config.api_key = Some("secret".to_string());
        let client = AiClient::new(config).unwrap();
        assert_eq!(client.complete(&ChatRequest::text("hi")).unwrap(), "world");

        let request = handle.join().unwrap();
        assert!(request.starts_with("POST /v1/chat/completions HTTP/1.1"));
        assert!(request
            .to_ascii_lowercase()
            .contains("authorization: bearer secret"));
        let body: Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["messages"][0]["content"], "hi");
    }

    #[test]
    fn resolves_configuration_from_explicit_values() {
        let config = AiConfig::from_env(
            Provider::Ollama,
            Some("my-model".to_string()),
            Some("localhost:1234".to_string()),
            Some(Duration::from_secs(3)),
        )
        .unwrap();
        assert_eq!(config.model, "my-model");
        assert_eq!(config.base_url, "http://localhost:1234");
        assert_eq!(config.timeout, Duration::from_secs(3));
    }
    #[test]
    fn round_trips_ollama_embeddings_over_http() {
        let (base_url, handle) = serve_once(r#"{"embeddings":[[0.1,0.2],[0.3,0.4]]}"#);
        let client = AiClient::new(test_config(Provider::Ollama, &base_url)).unwrap();
        let inputs = vec!["alpha".to_string(), "beta".to_string()];
        let embeddings = client.embed("embed-model", &inputs).unwrap();
        assert_eq!(embeddings, vec![vec![0.1, 0.2], vec![0.3, 0.4]]);

        let request = handle.join().unwrap();
        assert!(request.starts_with("POST /api/embed HTTP/1.1"));
        let body: Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["model"], "embed-model");
        assert_eq!(body["input"][0], "alpha");
        assert_eq!(body["input"][1], "beta");
    }

    #[test]
    fn round_trips_openai_embeddings_and_sorts_indices() {
        let (base_url, handle) = serve_once(
            r#"{"data":[{"index":1,"embedding":[0.3,0.4]},{"index":0,"embedding":[0.1,0.2]}]}"#,
        );
        let client =
            AiClient::new(test_config(Provider::OpenAi, &format!("{base_url}/v1"))).unwrap();
        let embeddings = client.embed("embed-model", &["alpha".to_string()]).unwrap();
        assert_eq!(embeddings, vec![vec![0.1, 0.2], vec![0.3, 0.4]]);

        let request = handle.join().unwrap();
        assert!(request.starts_with("POST /v1/embeddings HTTP/1.1"));
        let body: Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["model"], "embed-model");
        assert_eq!(body["input"][0], "alpha");
    }
}

//! Diagnose AI provider connectivity, credentials, model lists, and capabilities.
//!
//! Examples:
//!
//! ```text
//! tbx ai check
//! tbx ai check --provider ollama --model llava --image --json
//! tbx ai check --provider openai --model gpt-4o-mini
//! tbx ai check --provider ollama --model llama3.2 --chat --embed
//! ```

use crate::ai::{AiOptions, ProviderArg};
use anyhow::{anyhow, Context as _, Result};
use clap::Args;
use serde_json::{json, Value};
use tbx_ai_core::{AiClient, AiConfig, ChatRequest, ImageInput, Provider};
use tbx_core::{json_error, json_ok, Context as TbxContext, Tool};
use ureq::Agent;

/// Clap `long_about` text for the `tbx ai check` subcommand.
pub const AI_CHECK_LONG_ABOUT: &str =
    "Diagnose an AI provider: connectivity, API key presence, model list, and capabilities.\n\n\
Examples:\n  \
tbx ai check\n  \
tbx ai check --provider ollama --model llava --image --json\n  \
tbx ai check --provider openai --model gpt-4o-mini\n  \
tbx ai check --provider ollama --model llama3.2 --chat --embed\n  \
tbx ai check --local-only --base-url http://localhost:11434\n\n\
Without capability flags the provider is only probed (tags/models and model \
metadata); no generation request is sent. --chat, --image, and --embed perform \
minimal capability tests. --tools reports tool support from provider and model \
metadata and never sends tool definitions. API keys are never printed. \
--local-only refuses non-local URLs. --json emits one JSONL envelope.";

/// Default timeout for a diagnostic probe, in seconds.
pub const DEFAULT_CHECK_TIMEOUT_SECONDS: u64 = 10;
/// Maximum number of models listed in a report.
pub const MAX_MODELS_REPORTED: usize = 50;

const EMBEDDING_PATTERNS: &[&str] = &[
    "embed",
    "bge-",
    "bge_",
    "bge:",
    "nomic-bert",
    "all-minilm",
    "mxbai",
    "snowflake-arctic",
    "granite-embedding",
    "e5-",
    "gte-",
    "jina-embed",
];

const VISION_PATTERNS: &[&str] = &[
    "llava",
    "bakllava",
    "vision",
    "qwen2.5vl",
    "qwen2.5-vl",
    "qwen2.5_vl",
    "qwen2vl",
    "qwen2-vl",
    "minicpm-v",
    "moondream",
    "gemma3",
    "llama4",
    "llama-4",
    "gpt-4o",
    "gpt-4.1",
    "gpt-4.1-mini",
    "gpt-4.1-nano",
    "gpt-4-turbo",
    "gpt-4-vision",
    "chatgpt-4o",
    "claude-3",
    "claude-4",
    "claude-sonnet-4",
    "claude-opus-4",
    "gemini",
    "pixtral",
    "internvl",
    "cogvlm",
    "idefics",
    "phi-3.5-vision",
    "phi-4-multimodal",
    "glm-4v",
    "deepseek-vl",
];

const CHAT_PATTERNS: &[&str] = &[
    "llama",
    "qwen",
    "mistral",
    "mixtral",
    "gemma",
    "phi",
    "deepseek",
    "command-r",
    "granite",
    "gpt-",
    "chatgpt",
    "o1",
    "o3",
    "o4",
    "claude",
    "gemini",
    "glm",
    "yi-",
    "internlm",
    "vicuna",
    "orca",
    "falcon",
];

const TOOLS_PATTERNS: &[&str] = &[
    "llama3.1",
    "llama3.2",
    "llama3.3",
    "llama4",
    "llama-4",
    "qwen2.5",
    "qwen3",
    "mistral",
    "mixtral",
    "command-r",
    "firefunction",
    "hermes",
    "functionary",
    "granite3",
    "gpt-oss",
    "gpt-4",
    "gpt-3.5-turbo",
    "gpt-4o",
    "gpt-4.1",
    "o1",
    "o3",
    "o4",
];

const JSON_PATTERNS: &[&str] = &[
    "llama",
    "qwen",
    "mistral",
    "mixtral",
    "gemma",
    "phi",
    "deepseek",
    "command-r",
    "granite",
    "gpt-",
    "chatgpt",
    "claude",
    "gemini",
    "o1",
    "o3",
    "o4",
];

/// Arguments for `tbx ai check`.
#[derive(Args, Debug, Clone)]
pub struct AiCheckArgs {
    /// AI provider to inspect
    #[arg(
        long,
        value_enum,
        env = "TBX_AI_PROVIDER",
        default_value_t = ProviderArg::Ollama,
        ignore_case = true
    )]
    pub provider: ProviderArg,

    /// Model to inspect (defaults: llava for Ollama, gpt-4o-mini for OpenAI-compatible)
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,

    /// Provider base URL (defaults: OLLAMA_HOST or OPENAI_BASE_URL)
    #[arg(long, value_name = "URL")]
    pub base_url: Option<String>,

    /// Diagnostic HTTP timeout in seconds
    #[arg(
        long,
        value_name = "SECONDS",
        env = "TBX_AI_TIMEOUT",
        default_value_t = DEFAULT_CHECK_TIMEOUT_SECONDS
    )]
    pub timeout: u64,

    /// Refuse any provider URL that is not local (localhost, 127.0.0.1, ::1)
    #[arg(long)]
    pub local_only: bool,

    /// Perform a minimal chat request to test chat capability
    #[arg(long)]
    pub chat: bool,

    /// Perform a minimal vision request with a generated tiny PNG
    #[arg(long)]
    pub image: bool,

    /// Perform a minimal embedding request
    #[arg(long)]
    pub embed: bool,

    /// Require tool-calling capability from provider or model metadata
    #[arg(long)]
    pub tools: bool,
}

impl AiCheckArgs {
    /// Resolve provider configuration using the shared AI option rules.
    pub fn resolve_config(&self) -> Result<AiConfig> {
        let options = AiOptions {
            provider: self.provider,
            model: self.model.clone(),
            base_url: self.base_url.clone(),
            timeout: self.timeout,
            local_only: self.local_only,
            temperature: None,
            max_tokens: None,
        };
        options.config()
    }
}

/// Check tool implementation.
#[derive(Debug, Clone)]
pub struct AiCheckTool {
    pub args: AiCheckArgs,
}

impl Tool for AiCheckTool {
    fn name(&self) -> &'static str {
        "ai check"
    }

    fn description(&self) -> &'static str {
        "Diagnose AI provider connectivity, credentials, model list, and capabilities"
    }

    fn run(&self, ctx: &TbxContext) -> Result<()> {
        let config = match self.args.resolve_config() {
            Ok(config) => config,
            Err(error) => {
                if ctx.json {
                    let detail = format!("{error:#}");
                    json_error(
                        &json!({
                            "status": "error",
                            "provider": self.args.provider.to_string(),
                            "base_url": self.args.base_url,
                            "reachable": false,
                            "errors": [detail],
                        }),
                        &detail,
                    );
                }
                return Err(error);
            }
        };
        let report = check_provider(&self.args, &config);
        if ctx.json {
            json_ok(&report.to_json());
        } else {
            print_check_report(ctx, &report);
        }
        Ok(())
    }
}

/// Where a capability statement came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilitySource {
    /// Explicitly reported by the provider probe.
    ProviderProbe,
    /// Inferred from model name, family, or provider metadata.
    ModelMetadata,
    /// Confirmed or rejected by a minimal request.
    Tested,
    /// No reliable information.
    Unknown,
}

impl CapabilitySource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProviderProbe => "provider probe",
            Self::ModelMetadata => "model metadata",
            Self::Tested => "tested",
            Self::Unknown => "unknown",
        }
    }
}

/// One capability statement (`supported` is `None` when unknown).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capability {
    pub supported: Option<bool>,
    pub source: CapabilitySource,
    pub detail: Option<String>,
}

impl Capability {
    fn unknown() -> Self {
        Self {
            supported: None,
            source: CapabilitySource::Unknown,
            detail: None,
        }
    }

    fn probed(supported: bool) -> Self {
        Self {
            supported: Some(supported),
            source: CapabilitySource::ProviderProbe,
            detail: None,
        }
    }

    fn inferred(supported: bool, detail: impl Into<String>) -> Self {
        Self {
            supported: Some(supported),
            source: CapabilitySource::ModelMetadata,
            detail: Some(detail.into()),
        }
    }

    fn tested(supported: bool, detail: impl Into<String>) -> Self {
        Self {
            supported: Some(supported),
            source: CapabilitySource::Tested,
            detail: Some(detail.into()),
        }
    }

    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "supported": self.supported,
            "source": self.source.as_str(),
        });
        if let Some(detail) = &self.detail {
            value["detail"] = json!(detail);
        }
        value
    }
}

/// Capability map reported by `tbx ai check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    pub chat: Capability,
    pub vision: Capability,
    pub json: Capability,
    pub embeddings: Capability,
    pub tools: Capability,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            chat: Capability::unknown(),
            vision: Capability::unknown(),
            json: Capability::unknown(),
            embeddings: Capability::unknown(),
            tools: Capability::unknown(),
        }
    }
}

impl Capabilities {
    pub fn to_json(&self) -> Value {
        json!({
            "chat": self.chat.to_json(),
            "vision": self.vision.to_json(),
            "json": self.json.to_json(),
            "embeddings": self.embeddings.to_json(),
            "tools": self.tools.to_json(),
        })
    }
}

/// Report produced by a provider check.
#[derive(Debug, Clone)]
pub struct AiCheckReport {
    pub provider: Provider,
    pub base_url: String,
    pub model: String,
    /// `None` when the probe was skipped (for example, no OpenAI API key).
    pub reachable: Option<bool>,
    pub key_present: bool,
    pub models: Vec<String>,
    pub models_total: usize,
    pub models_truncated: bool,
    pub capabilities: Capabilities,
    pub errors: Vec<String>,
}

impl AiCheckReport {
    pub fn to_json(&self) -> Value {
        json!({
            "status": "ok",
            "provider": self.provider.as_str(),
            "base_url": self.base_url,
            "model": self.model,
            "reachable": self.reachable,
            "key_present": self.key_present,
            "models": self.models,
            "models_total": self.models_total,
            "models_truncated": self.models_truncated,
            "capabilities": self.capabilities.to_json(),
            "errors": self.errors,
        })
    }
}

fn patterns_match(haystack: &str, patterns: &[&str]) -> bool {
    patterns.iter().any(|pattern| haystack.contains(pattern))
}

/// Infer capabilities conservatively from a provider, model name, and optional family.
pub fn infer_capabilities(provider: Provider, model: &str, family: Option<&str>) -> Capabilities {
    let mut haystack = model.to_ascii_lowercase();
    if let Some(family) = family {
        haystack.push(' ');
        haystack.push_str(&family.to_ascii_lowercase());
    }

    if patterns_match(&haystack, EMBEDDING_PATTERNS) {
        return Capabilities {
            chat: Capability::inferred(false, "embedding model"),
            vision: Capability::inferred(false, "embedding model"),
            json: Capability::inferred(false, "embedding model"),
            embeddings: Capability::inferred(true, "inferred from model name or family"),
            tools: Capability::inferred(false, "embedding model"),
        };
    }

    let vision = patterns_match(&haystack, VISION_PATTERNS);
    let chat = patterns_match(&haystack, CHAT_PATTERNS) || vision;
    let tools = patterns_match(&haystack, TOOLS_PATTERNS);
    let json = patterns_match(&haystack, JSON_PATTERNS) || (provider == Provider::Ollama && chat);

    let mut capabilities = Capabilities::default();
    if chat {
        capabilities.chat = Capability::inferred(true, "inferred from model name or family");
    }
    if vision {
        capabilities.vision = Capability::inferred(true, "inferred from model name or family");
    }
    if tools {
        capabilities.tools = Capability::inferred(true, "inferred from model name or family");
    }
    if json {
        capabilities.json = Capability::inferred(true, "inferred from model name or family");
    }
    if chat || vision {
        capabilities.embeddings =
            Capability::inferred(false, "inferred from a chat or vision model family");
    }
    capabilities
}

/// Interpret an Ollama `/api/show` response, preferring its `capabilities` array.
pub fn capabilities_from_ollama_show(show: &Value, model: &str) -> Capabilities {
    let family = show
        .pointer("/details/family")
        .and_then(Value::as_str)
        .or_else(|| {
            show.pointer("/model_info/general.architecture")
                .and_then(Value::as_str)
        });
    let mut capabilities = infer_capabilities(Provider::Ollama, model, family);
    let reported: Vec<String> = show
        .get("capabilities")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|item| item.to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();

    if !reported.is_empty() {
        let has = |name: &str| reported.iter().any(|item| item == name);
        let chat = has("completion") || has("chat");
        let embeddings = has("embedding") || has("embeddings");
        capabilities.chat = Capability::probed(chat);
        capabilities.vision = Capability::probed(has("vision"));
        capabilities.tools = Capability::probed(has("tools"));
        capabilities.embeddings = Capability::probed(embeddings);
        capabilities.json = if chat {
            Capability::inferred(
                true,
                "Ollama JSON format is inferred from a chat-capable model",
            )
        } else if embeddings {
            Capability::inferred(false, "embedding-only model")
        } else {
            Capability::unknown()
        };
    } else {
        if capabilities.embeddings.supported != Some(true) && capabilities.chat.supported.is_none()
        {
            capabilities.chat = Capability::inferred(
                true,
                "model is installed and not recognized as embedding-only",
            );
        }
        if capabilities.chat.supported == Some(true) && capabilities.json.supported.is_none() {
            capabilities.json = Capability::inferred(
                true,
                "Ollama JSON format is inferred from a chat-capable model",
            );
        }
    }
    capabilities
}

/// Parse Ollama `/api/tags` model names (sorted and deduplicated).
pub fn parse_ollama_models(value: &Value) -> Result<Vec<String>> {
    let models = value
        .get("models")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Ollama /api/tags response did not contain a models array"))?;
    let mut names: Vec<String> = models
        .iter()
        .filter_map(|entry| {
            entry
                .get("name")
                .or_else(|| entry.get("model"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

/// Parse OpenAI-compatible `/models` model ids (sorted and deduplicated).
pub fn parse_openai_models(value: &Value) -> Result<Vec<String>> {
    let models = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("OpenAI /models response did not contain a data array"))?;
    let mut names: Vec<String> = models
        .iter()
        .filter_map(|entry| entry.get("id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

fn bound_models(mut models: Vec<String>) -> (Vec<String>, usize, bool) {
    let total = models.len();
    let truncated = total > MAX_MODELS_REPORTED;
    models.truncate(MAX_MODELS_REPORTED);
    (models, total, truncated)
}

fn truncate_chars(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let mut output: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        output.push('…');
    }
    output
}

fn describe_http_error(provider: &str, error: ureq::Error) -> String {
    match error {
        ureq::Error::Status(status, response) => {
            let body = response.into_string().unwrap_or_default();
            let detail = truncate_chars(body.trim(), 300);
            if detail.is_empty() {
                format!("{provider} request failed with HTTP {status}")
            } else {
                format!("{provider} request failed with HTTP {status}: {detail}")
            }
        }
        ureq::Error::Transport(error) => format!("{provider} request failed: {error}"),
    }
}

fn get_json(agent: &Agent, url: &str, api_key: Option<&str>, provider: &str) -> Result<Value> {
    let mut request = agent.get(url);
    if let Some(key) = api_key {
        request = request.set("Authorization", &format!("Bearer {key}"));
    }
    let response = request
        .call()
        .map_err(|error| anyhow!(describe_http_error(provider, error)))?;
    response
        .into_json::<Value>()
        .with_context(|| format!("{provider} returned invalid JSON from {url}"))
}

fn post_json(
    agent: &Agent,
    url: &str,
    api_key: Option<&str>,
    provider: &str,
    body: &Value,
) -> Result<Value> {
    let mut request = agent.post(url);
    if let Some(key) = api_key {
        request = request.set("Authorization", &format!("Bearer {key}"));
    }
    let response = request
        .send_json(body)
        .map_err(|error| anyhow!(describe_http_error(provider, error)))?;
    response
        .into_json::<Value>()
        .with_context(|| format!("{provider} returned invalid JSON from {url}"))
}

fn tiny_test_png() -> Result<Vec<u8>> {
    let image =
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(8, 8, image::Rgb([255, 0, 0])));
    let mut cursor = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut cursor, image::ImageFormat::Png)
        .context("encode tiny test PNG")?;
    Ok(cursor.into_inner())
}

fn embedding_test_model(provider: Provider, selected_model: &str) -> String {
    let lower = selected_model.to_ascii_lowercase();
    if patterns_match(&lower, EMBEDDING_PATTERNS) {
        selected_model.to_string()
    } else {
        provider.default_embedding_model().to_string()
    }
}

fn run_requested_tests(
    args: &AiCheckArgs,
    config: &AiConfig,
    report: &mut AiCheckReport,
    errors: &mut Vec<String>,
) {
    if !(args.chat || args.image || args.embed) {
        return;
    }
    let client = match AiClient::new(config.clone()) {
        Ok(client) => client,
        Err(error) => {
            errors.push(format!("capability tests skipped: {error:#}"));
            return;
        }
    };

    if args.chat {
        let request = ChatRequest::text("Reply with the single word: ok.").with_max_tokens(8);
        match client.complete(&request) {
            Ok(_) => {
                report.capabilities.chat =
                    Capability::tested(true, "minimal chat request succeeded")
            }
            Err(error) => {
                let detail = truncate_chars(&format!("{error:#}"), 300);
                report.capabilities.chat = Capability::tested(false, detail.clone());
                errors.push(format!("chat test failed: {detail}"));
            }
        }
    }

    if args.image {
        match tiny_test_png() {
            Ok(png) => {
                let request = ChatRequest::text(
                    "This image is a solid color. Reply with the color name only.",
                )
                .with_image(ImageInput::new(png, "image/png"))
                .with_max_tokens(8);
                match client.complete(&request) {
                    Ok(_) => {
                        report.capabilities.vision =
                            Capability::tested(true, "minimal vision request succeeded")
                    }
                    Err(error) => {
                        let detail = truncate_chars(&format!("{error:#}"), 300);
                        report.capabilities.vision = Capability::tested(false, detail.clone());
                        errors.push(format!("vision test failed: {detail}"));
                    }
                }
            }
            Err(error) => {
                let detail = truncate_chars(&format!("{error:#}"), 300);
                report.capabilities.vision = Capability::tested(false, detail.clone());
                errors.push(format!("vision test failed: {detail}"));
            }
        }
    }

    if args.embed {
        let embedding_model = embedding_test_model(config.provider, &config.model);
        let inputs = vec!["tbx capability check".to_string()];
        match client.embed(&embedding_model, &inputs) {
            Ok(vectors) if !vectors.is_empty() => {
                report.capabilities.embeddings = Capability::tested(
                    true,
                    format!(
                        "embedding model '{embedding_model}' returned {} vector(s)",
                        vectors.len()
                    ),
                );
            }
            Ok(_) => {
                let detail = format!("embedding model '{embedding_model}' returned no vectors");
                report.capabilities.embeddings = Capability::tested(false, detail.clone());
                errors.push(format!("embedding test failed: {detail}"));
            }
            Err(error) => {
                let detail = truncate_chars(&format!("{error:#}"), 300);
                report.capabilities.embeddings = Capability::tested(false, detail.clone());
                errors.push(format!("embedding test failed: {detail}"));
            }
        }
    }
}

fn probe_ollama(
    config: &AiConfig,
    agent: &Agent,
    report: &mut AiCheckReport,
    errors: &mut Vec<String>,
) {
    let base = config.base_url.trim_end_matches('/');
    let tags_url = format!("{base}/api/tags");
    match get_json(agent, &tags_url, config.api_key.as_deref(), "Ollama") {
        Ok(value) => {
            report.reachable = Some(true);
            match parse_ollama_models(&value) {
                Ok(models) => {
                    let (bounded, total, truncated) = bound_models(models);
                    report.models = bounded;
                    report.models_total = total;
                    report.models_truncated = truncated;
                }
                Err(error) => errors.push(format!("{error:#}")),
            }
        }
        Err(error) => {
            report.reachable = Some(false);
            errors.push(format!("{error:#}"));
            return;
        }
    }

    let show_url = format!("{base}/api/show");
    let body = json!({"name": config.model, "model": config.model});
    match post_json(agent, &show_url, config.api_key.as_deref(), "Ollama", &body) {
        Ok(value) => {
            report.capabilities = capabilities_from_ollama_show(&value, &config.model);
        }
        Err(error) => errors.push(format!("model probe failed: {error:#}")),
    }
}

fn probe_openai(
    config: &AiConfig,
    agent: &Agent,
    report: &mut AiCheckReport,
    errors: &mut Vec<String>,
) {
    if config.api_key.is_none() {
        // Never call the provider without a key; the user may supply one later.
        errors.push("OPENAI_API_KEY is not set; provider probe skipped".to_string());
        return;
    }
    let models_url = format!("{}/models", config.base_url.trim_end_matches('/'));
    match get_json(agent, &models_url, config.api_key.as_deref(), "OpenAI") {
        Ok(value) => {
            report.reachable = Some(true);
            match parse_openai_models(&value) {
                Ok(models) => {
                    let (bounded, total, truncated) = bound_models(models);
                    report.models = bounded;
                    report.models_total = total;
                    report.models_truncated = truncated;
                }
                Err(error) => errors.push(format!("{error:#}")),
            }
        }
        Err(error) => {
            report.reachable = Some(false);
            errors.push(format!("{error:#}"));
        }
    }
}

/// Probe a provider and (when requested) test capabilities.
///
/// This function never performs a fatal failure: connectivity, model, and test
/// problems are reported in `errors` and in capability details.
pub fn check_provider(args: &AiCheckArgs, config: &AiConfig) -> AiCheckReport {
    let mut errors: Vec<String> = Vec::new();
    let mut report = AiCheckReport {
        provider: config.provider,
        base_url: config.base_url.clone(),
        model: config.model.clone(),
        reachable: None,
        key_present: config.api_key.is_some(),
        models: Vec::new(),
        models_total: 0,
        models_truncated: false,
        capabilities: infer_capabilities(config.provider, &config.model, None),
        errors: Vec::new(),
    };
    let agent = ureq::AgentBuilder::new().timeout(config.timeout).build();

    match config.provider {
        Provider::Ollama => probe_ollama(config, &agent, &mut report, &mut errors),
        Provider::OpenAi => probe_openai(config, &agent, &mut report, &mut errors),
    }

    if report.reachable == Some(true) {
        run_requested_tests(args, config, &mut report, &mut errors);
        if args.tools && report.capabilities.tools.supported.is_none() {
            errors.push(
                "tools capability could not be determined from provider or model metadata"
                    .to_string(),
            );
        }
    } else if args.chat || args.image || args.embed || args.tools {
        errors.push("capability tests skipped: provider probe did not succeed".to_string());
    }

    report.errors = errors;
    report
}

fn supported_label(supported: Option<bool>) -> &'static str {
    match supported {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    }
}

fn print_check_report(ctx: &TbxContext, report: &AiCheckReport) {
    ctx.say(&format!("provider: {}", report.provider.as_str()));
    ctx.say(&format!("base_url: {}", report.base_url));
    ctx.say(&format!("model: {}", report.model));
    ctx.say(&format!(
        "reachable: {}",
        match report.reachable {
            Some(true) => "yes",
            Some(false) => "no",
            None => "unknown",
        }
    ));
    ctx.say(&format!(
        "key_present: {}",
        if report.key_present { "yes" } else { "no" }
    ));
    let model_summary = if report.models_truncated {
        format!(
            "{} (showing {} of {})",
            report.models_total,
            report.models.len(),
            report.models_total
        )
    } else {
        format!("{}", report.models.len())
    };
    ctx.say(&format!("models: {model_summary}"));
    for model in &report.models {
        ctx.say(&format!("  - {model}"));
    }
    ctx.say("capabilities:");
    for (name, capability) in [
        ("chat", &report.capabilities.chat),
        ("vision", &report.capabilities.vision),
        ("json", &report.capabilities.json),
        ("embeddings", &report.capabilities.embeddings),
        ("tools", &report.capabilities.tools),
    ] {
        let mut origin = capability.source.as_str().to_string();
        if let Some(detail) = &capability.detail {
            origin.push_str("; ");
            origin.push_str(detail);
        }
        ctx.say(&format!(
            "  {name}: {} ({origin})",
            supported_label(capability.supported)
        ));
    }
    if !report.errors.is_empty() {
        ctx.say("errors:");
        for error in &report.errors {
            ctx.say(&format!("  - {error}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::ProviderArg;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;
    use tiny_http::{Header, Response, Server};

    #[derive(Debug, Clone)]
    struct CapturedRequest {
        method: String,
        url: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl CapturedRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        }

        fn body_json(&self) -> Value {
            serde_json::from_str(&self.body).unwrap_or(Value::Null)
        }
    }

    fn spawn_json_server<F>(
        expected_requests: usize,
        handler: F,
    ) -> (String, thread::JoinHandle<Vec<CapturedRequest>>)
    where
        F: Fn(&CapturedRequest) -> (u16, Value) + Send + 'static,
    {
        let server = Server::http("127.0.0.1:0").expect("bind mock server");
        let address = server.server_addr().to_ip().expect("mock server address");
        let base_url = format!("http://{address}");
        let handle = thread::spawn(move || {
            let mut captured = Vec::new();
            for _ in 0..expected_requests {
                let Some(mut request) = server
                    .recv_timeout(Duration::from_secs(5))
                    .expect("receive mock request")
                else {
                    break;
                };
                let method = request.method().as_str().to_string();
                let url = request.url().to_string();
                let headers = request
                    .headers()
                    .iter()
                    .map(|header| {
                        (
                            header.field.as_str().to_string(),
                            header.value.as_str().to_string(),
                        )
                    })
                    .collect::<Vec<_>>();
                let mut body = String::new();
                {
                    let _ = std::io::Read::read_to_string(&mut request.as_reader(), &mut body);
                }
                let entry = CapturedRequest {
                    method,
                    url,
                    headers,
                    body,
                };
                let (status, value) = handler(&entry);
                let content_type = Header::from_bytes("Content-Type", "application/json").unwrap();
                let response = Response::from_string(value.to_string())
                    .with_status_code(status)
                    .with_header(content_type);
                let _ = request.respond(response);
                captured.push(entry);
            }
            captured
        });
        (base_url, handle)
    }

    fn check_args(
        provider: ProviderArg,
        model: &str,
        base_url: Option<String>,
        local_only: bool,
    ) -> AiCheckArgs {
        AiCheckArgs {
            provider,
            model: Some(model.to_string()),
            base_url,
            timeout: 2,
            local_only,
            chat: false,
            image: false,
            embed: false,
            tools: false,
        }
    }

    fn check_config(
        provider: Provider,
        model: &str,
        base_url: String,
        api_key: Option<&str>,
    ) -> AiConfig {
        AiConfig {
            provider,
            model: model.to_string(),
            base_url,
            api_key: api_key.map(str::to_string),
            timeout: Duration::from_secs(2),
        }
    }

    fn closed_local_base_url() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        format!("http://{address}")
    }

    fn assert_capability(
        capability: &Capability,
        supported: Option<bool>,
        source: CapabilitySource,
    ) {
        assert_eq!(
            (capability.supported, capability.source),
            (supported, source),
            "capability was {capability:?}"
        );
    }

    #[test]
    fn infers_capabilities_conservatively() {
        let llava = infer_capabilities(Provider::Ollama, "llava:latest", None);
        assert_capability(&llava.chat, Some(true), CapabilitySource::ModelMetadata);
        assert_capability(&llava.vision, Some(true), CapabilitySource::ModelMetadata);
        assert_capability(&llava.json, Some(true), CapabilitySource::ModelMetadata);
        assert_capability(
            &llava.embeddings,
            Some(false),
            CapabilitySource::ModelMetadata,
        );
        assert_eq!(llava.tools.supported, None);

        let embedding = infer_capabilities(Provider::Ollama, "nomic-embed-text:latest", None);
        assert_capability(
            &embedding.chat,
            Some(false),
            CapabilitySource::ModelMetadata,
        );
        assert_capability(
            &embedding.embeddings,
            Some(true),
            CapabilitySource::ModelMetadata,
        );
        assert_capability(
            &embedding.vision,
            Some(false),
            CapabilitySource::ModelMetadata,
        );
        assert_capability(
            &embedding.tools,
            Some(false),
            CapabilitySource::ModelMetadata,
        );
        assert_capability(
            &embedding.json,
            Some(false),
            CapabilitySource::ModelMetadata,
        );

        let bge = infer_capabilities(Provider::Ollama, "bge-m3", None);
        assert_capability(&bge.embeddings, Some(true), CapabilitySource::ModelMetadata);

        let vision = infer_capabilities(Provider::Ollama, "llama3.2-vision:latest", None);
        assert_capability(&vision.vision, Some(true), CapabilitySource::ModelMetadata);
        assert_capability(&vision.chat, Some(true), CapabilitySource::ModelMetadata);
        assert_eq!(vision.tools.supported, Some(true));

        let family_only = infer_capabilities(Provider::Ollama, "my-weights", Some("llava"));
        assert_capability(
            &family_only.vision,
            Some(true),
            CapabilitySource::ModelMetadata,
        );

        let unknown = infer_capabilities(Provider::Ollama, "totally-new-model", None);
        assert_capability(&unknown.chat, None, CapabilitySource::Unknown);
        assert_capability(&unknown.vision, None, CapabilitySource::Unknown);
        assert_capability(&unknown.embeddings, None, CapabilitySource::Unknown);

        let gpt = infer_capabilities(Provider::OpenAi, "gpt-4o-mini", None);
        assert_capability(&gpt.chat, Some(true), CapabilitySource::ModelMetadata);
        assert_capability(&gpt.vision, Some(true), CapabilitySource::ModelMetadata);
        assert_capability(&gpt.json, Some(true), CapabilitySource::ModelMetadata);
        assert_capability(&gpt.tools, Some(true), CapabilitySource::ModelMetadata);
        assert_capability(
            &gpt.embeddings,
            Some(false),
            CapabilitySource::ModelMetadata,
        );

        let gpt_41 = infer_capabilities(Provider::OpenAi, "gpt-4.1", None);
        assert_capability(&gpt_41.vision, Some(true), CapabilitySource::ModelMetadata);

        let openai_embedding = infer_capabilities(Provider::OpenAi, "text-embedding-3-small", None);
        assert_capability(
            &openai_embedding.chat,
            Some(false),
            CapabilitySource::ModelMetadata,
        );
        assert_capability(
            &openai_embedding.embeddings,
            Some(true),
            CapabilitySource::ModelMetadata,
        );
        assert_capability(
            &openai_embedding.vision,
            Some(false),
            CapabilitySource::ModelMetadata,
        );
        assert_capability(
            &openai_embedding.tools,
            Some(false),
            CapabilitySource::ModelMetadata,
        );
        assert_capability(
            &openai_embedding.json,
            Some(false),
            CapabilitySource::ModelMetadata,
        );

        let unknown = infer_capabilities(Provider::OpenAi, "mystery-model", None);
        assert_capability(&unknown.chat, None, CapabilitySource::Unknown);
    }

    #[test]
    fn reads_explicit_capabilities_from_ollama_show() {
        let show = json!({
            "capabilities": ["completion", "tools", "vision", "thinking"],
            "details": {"family": "llama"}
        });
        let capabilities = capabilities_from_ollama_show(&show, "custom-model");
        assert_capability(
            &capabilities.chat,
            Some(true),
            CapabilitySource::ProviderProbe,
        );
        assert_capability(
            &capabilities.vision,
            Some(true),
            CapabilitySource::ProviderProbe,
        );
        assert_capability(
            &capabilities.tools,
            Some(true),
            CapabilitySource::ProviderProbe,
        );
        assert_capability(
            &capabilities.embeddings,
            Some(false),
            CapabilitySource::ProviderProbe,
        );
        assert_capability(
            &capabilities.json,
            Some(true),
            CapabilitySource::ModelMetadata,
        );

        let embedding_show = json!({
            "capabilities": ["embedding"],
            "details": {"family": "nomic-bert"}
        });
        let embedding = capabilities_from_ollama_show(&embedding_show, "nomic-embed-text");
        assert_capability(
            &embedding.chat,
            Some(false),
            CapabilitySource::ProviderProbe,
        );
        assert_capability(
            &embedding.embeddings,
            Some(true),
            CapabilitySource::ProviderProbe,
        );
        assert_capability(
            &embedding.vision,
            Some(false),
            CapabilitySource::ProviderProbe,
        );
        assert_capability(
            &embedding.tools,
            Some(false),
            CapabilitySource::ProviderProbe,
        );
        assert_capability(
            &embedding.json,
            Some(false),
            CapabilitySource::ModelMetadata,
        );

        let legacy_show = json!({"details": {"family": "llava"}});
        let legacy = capabilities_from_ollama_show(&legacy_show, "llava");
        assert_capability(&legacy.chat, Some(true), CapabilitySource::ModelMetadata);
        assert_capability(&legacy.vision, Some(true), CapabilitySource::ModelMetadata);
        assert_capability(&legacy.json, Some(true), CapabilitySource::ModelMetadata);
        assert_eq!(legacy.tools.supported, None);

        let bare_show = json!({"details": {"family": "unknown-family"}});
        let bare = capabilities_from_ollama_show(&bare_show, "custom-model");
        assert_capability(&bare.chat, Some(true), CapabilitySource::ModelMetadata);
        assert_capability(&bare.json, Some(true), CapabilitySource::ModelMetadata);
        assert_capability(&bare.vision, None, CapabilitySource::Unknown);
    }

    #[test]
    fn parses_and_bounds_model_lists() {
        let ollama = json!({
            "models": [
                {"name": "llava:latest"},
                {"model": "nomic-embed-text:latest"},
                {"name": "llava:latest"},
                {"name": ""}
            ]
        });
        let names = parse_ollama_models(&ollama).unwrap();
        assert_eq!(
            names,
            vec![
                "llava:latest".to_string(),
                "nomic-embed-text:latest".to_string()
            ]
        );
        assert!(parse_ollama_models(&json!({})).is_err());

        let openai_ids: Vec<Value> = (0..60)
            .map(|index| json!({"id": format!("model-{index:02}")}))
            .collect();
        let openai = json!({"data": openai_ids});
        let parsed = parse_openai_models(&openai).unwrap();
        assert_eq!(parsed.len(), 60);
        let (bounded, total, truncated) = bound_models(parsed);
        assert_eq!(total, 60);
        assert!(truncated);
        assert_eq!(bounded.len(), MAX_MODELS_REPORTED);
        assert_eq!(bounded[0], "model-00");
        assert!(parse_openai_models(&json!({"data": "nope"})).is_err());
    }

    #[test]
    fn probes_ollama_tags_and_show_with_mock_server() {
        let handler = |request: &CapturedRequest| match request.url.as_str() {
            "/api/tags" => (
                200,
                json!({"models": [
                    {"name": "nomic-embed-text:latest"},
                    {"name": "llava:latest"},
                    {"name": "bge-m3:latest"}
                ]}),
            ),
            "/api/show" => (
                200,
                json!({
                    "capabilities": ["completion", "vision"],
                    "details": {"family": "llama"}
                }),
            ),
            other => (404, json!({"error": format!("unexpected {other}")})),
        };
        let (base_url, handle) = spawn_json_server(2, handler);
        let args = check_args(ProviderArg::Ollama, "llava", Some(base_url.clone()), false);
        let config = check_config(Provider::Ollama, "llava", base_url, None);
        let report = check_provider(&args, &config);

        assert_eq!(report.reachable, Some(true));
        assert!(!report.key_present);
        assert_eq!(
            report.models,
            vec![
                "bge-m3:latest".to_string(),
                "llava:latest".to_string(),
                "nomic-embed-text:latest".to_string()
            ]
        );
        assert_eq!(report.models_total, 3);
        assert!(!report.models_truncated);
        assert_capability(
            &report.capabilities.chat,
            Some(true),
            CapabilitySource::ProviderProbe,
        );
        assert_capability(
            &report.capabilities.vision,
            Some(true),
            CapabilitySource::ProviderProbe,
        );
        assert_capability(
            &report.capabilities.tools,
            Some(false),
            CapabilitySource::ProviderProbe,
        );
        assert_capability(
            &report.capabilities.embeddings,
            Some(false),
            CapabilitySource::ProviderProbe,
        );
        assert_capability(
            &report.capabilities.json,
            Some(true),
            CapabilitySource::ModelMetadata,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);

        let json = report.to_json();
        assert_eq!(json["provider"], "ollama");
        assert_eq!(json["capabilities"]["vision"]["source"], "provider probe");
        assert_eq!(json["reachable"], true);
        assert_eq!(json["key_present"], false);

        let captured = handle.join().unwrap();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0].method, "GET");
        assert_eq!(captured[0].url, "/api/tags");
        assert_eq!(captured[1].method, "POST");
        assert_eq!(captured[1].url, "/api/show");
        let body = captured[1].body_json();
        assert_eq!(body["name"], "llava");
        assert_eq!(body["model"], "llava");
    }

    #[test]
    fn probes_openai_models_and_never_leaks_the_key() {
        let handler = |_request: &CapturedRequest| {
            (
                200,
                json!({"data": [
                    {"id": "text-embedding-3-small"},
                    {"id": "gpt-4o-mini"}
                ]}),
            )
        };
        let (base_url, handle) = spawn_json_server(1, handler);
        let base_url = format!("{base_url}/v1");
        let args = check_args(
            ProviderArg::Openai,
            "gpt-4o-mini",
            Some(base_url.clone()),
            false,
        );
        let config = check_config(
            Provider::OpenAi,
            "gpt-4o-mini",
            base_url,
            Some("sk-test-secret-key"),
        );
        let report = check_provider(&args, &config);

        assert_eq!(report.reachable, Some(true));
        assert!(report.key_present);
        assert_eq!(
            report.models,
            vec![
                "gpt-4o-mini".to_string(),
                "text-embedding-3-small".to_string()
            ]
        );
        assert_capability(
            &report.capabilities.chat,
            Some(true),
            CapabilitySource::ModelMetadata,
        );
        assert_capability(
            &report.capabilities.vision,
            Some(true),
            CapabilitySource::ModelMetadata,
        );
        assert_capability(
            &report.capabilities.tools,
            Some(true),
            CapabilitySource::ModelMetadata,
        );
        assert_capability(
            &report.capabilities.embeddings,
            Some(false),
            CapabilitySource::ModelMetadata,
        );

        let json = report.to_json();
        let rendered = json.to_string();
        assert!(!rendered.contains("sk-test-secret-key"));
        assert_eq!(json["key_present"], true);
        assert_eq!(json["provider"], "openai");
        assert_eq!(json["model"], "gpt-4o-mini");

        let captured = handle.join().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].method, "GET");
        assert_eq!(captured[0].url, "/v1/models");
        assert_eq!(
            captured[0].header("authorization"),
            Some("Bearer sk-test-secret-key")
        );
        assert!(!captured[0].body.contains("sk-test-secret-key"));
    }

    #[test]
    fn openai_without_key_skips_the_probe() {
        let config = check_config(
            Provider::OpenAi,
            "gpt-4o-mini",
            closed_local_base_url(),
            None,
        );
        let args = check_args(ProviderArg::Openai, "gpt-4o-mini", None, false);
        let report = check_provider(&args, &config);
        assert_eq!(report.reachable, None);
        assert!(!report.key_present);
        assert!(report.models.is_empty());
        assert!(report
            .errors
            .iter()
            .any(|error| error.contains("OPENAI_API_KEY")));
        assert_capability(
            &report.capabilities.chat,
            Some(true),
            CapabilitySource::ModelMetadata,
        );
    }

    #[test]
    fn capability_tests_mark_chat_and_vision_as_tested() {
        let handler = |request: &CapturedRequest| match request.url.as_str() {
            "/api/tags" => (200, json!({"models": [{"name": "llava:latest"}]})),
            "/api/show" => (
                200,
                json!({"capabilities": ["completion", "vision"], "details": {"family": "llama"}}),
            ),
            "/api/chat" => (
                200,
                json!({"message": {"role": "assistant", "content": "ok"}}),
            ),
            other => (404, json!({"error": format!("unexpected {other}")})),
        };
        let (base_url, handle) = spawn_json_server(4, handler);
        let mut args = check_args(ProviderArg::Ollama, "llava", Some(base_url.clone()), false);
        args.chat = true;
        args.image = true;
        let config = check_config(Provider::Ollama, "llava", base_url, None);
        let report = check_provider(&args, &config);

        assert_eq!(report.reachable, Some(true));
        assert_capability(
            &report.capabilities.chat,
            Some(true),
            CapabilitySource::Tested,
        );
        assert_capability(
            &report.capabilities.vision,
            Some(true),
            CapabilitySource::Tested,
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);

        let captured = handle.join().unwrap();
        assert_eq!(captured.len(), 4);
        assert_eq!(captured[2].method, "POST");
        assert_eq!(captured[2].url, "/api/chat");
        let chat_body = captured[2].body_json();
        assert_eq!(chat_body["model"], "llava");
        assert!(chat_body["messages"][0]["images"].is_null());
        assert_eq!(chat_body["options"]["num_predict"], 8);

        let vision_body = captured[3].body_json();
        let images = vision_body["messages"][0]["images"]
            .as_array()
            .expect("image payload");
        assert_eq!(images.len(), 1);
        let image_data = images[0].as_str().unwrap();
        assert!(image_data.starts_with("iVBORw0KGgo"));
        assert!(vision_body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("solid color"));
    }

    #[test]
    fn failed_vision_test_reports_the_provider_error() {
        let handler = |request: &CapturedRequest| match request.url.as_str() {
            "/api/tags" => (200, json!({"models": [{"name": "deepseek-r1:latest"}]})),
            "/api/show" => (
                200,
                json!({"capabilities": ["completion", "thinking"], "details": {"family": "deepseek2"}}),
            ),
            "/api/chat" => (400, json!({"error": "this model does not support images"})),
            other => (404, json!({"error": format!("unexpected {other}")})),
        };
        let (base_url, handle) = spawn_json_server(3, handler);
        let mut args = check_args(
            ProviderArg::Ollama,
            "deepseek-r1",
            Some(base_url.clone()),
            false,
        );
        args.image = true;
        let config = check_config(Provider::Ollama, "deepseek-r1", base_url, None);
        let report = check_provider(&args, &config);

        assert_capability(
            &report.capabilities.vision,
            Some(false),
            CapabilitySource::Tested,
        );
        assert!(report
            .capabilities
            .vision
            .detail
            .as_deref()
            .unwrap()
            .contains("does not support images"));
        assert!(report
            .errors
            .iter()
            .any(|error| error.contains("vision test failed")));
        let _ = handle.join().unwrap();
    }

    #[test]
    fn embedding_test_uses_the_default_embedding_model_for_a_chat_model() {
        let handler = |request: &CapturedRequest| match request.url.as_str() {
            "/api/tags" => (200, json!({"models": [{"name": "llava:latest"}]})),
            "/api/show" => (
                200,
                json!({"capabilities": ["completion", "vision"], "details": {"family": "llama"}}),
            ),
            "/api/embed" => (200, json!({"embeddings": [[0.1, 0.2]]})),
            other => (404, json!({"error": format!("unexpected {other}")})),
        };
        let (base_url, handle) = spawn_json_server(3, handler);
        let mut args = check_args(ProviderArg::Ollama, "llava", Some(base_url.clone()), false);
        args.embed = true;
        let config = check_config(Provider::Ollama, "llava", base_url, None);
        let report = check_provider(&args, &config);

        assert_capability(
            &report.capabilities.embeddings,
            Some(true),
            CapabilitySource::Tested,
        );
        assert!(report
            .capabilities
            .embeddings
            .detail
            .as_deref()
            .unwrap()
            .contains("nomic-embed-text"));
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let captured = handle.join().unwrap();
        assert_eq!(captured[2].url, "/api/embed");
        let body = captured[2].body_json();
        assert_eq!(body["model"], "nomic-embed-text");
        assert_eq!(body["input"][0], "tbx capability check");
    }

    #[test]
    fn local_only_rejects_non_local_urls_and_accepts_local_offline_probes() {
        let args = check_args(
            ProviderArg::Openai,
            "gpt-4o-mini",
            Some("https://api.openai.com/v1".to_string()),
            true,
        );
        let error = args.resolve_config().unwrap_err();
        assert!(error
            .to_string()
            .contains("--local-only refuses non-local provider URL"));

        let base_url = closed_local_base_url();
        let mut args = check_args(ProviderArg::Ollama, "llava", Some(base_url.clone()), true);
        args.timeout = 1;
        let config = args.resolve_config().unwrap();
        let report = check_provider(&args, &config);
        assert_eq!(report.reachable, Some(false));
        assert!(!report.errors.is_empty());
        assert!(report.models.is_empty());
    }

    #[test]
    fn tools_flag_reports_unknown_metadata_without_sending_tools() {
        let handler = |request: &CapturedRequest| match request.url.as_str() {
            "/api/tags" => (200, json!({"models": [{"name": "totally-new-model"}]})),
            "/api/show" => (200, json!({"details": {"family": "brand-new"}})),
            other => (404, json!({"error": format!("unexpected {other}")})),
        };
        let (base_url, handle) = spawn_json_server(2, handler);
        let mut args = check_args(
            ProviderArg::Ollama,
            "totally-new-model",
            Some(base_url.clone()),
            false,
        );
        args.tools = true;
        let config = check_config(Provider::Ollama, "totally-new-model", base_url, None);
        let report = check_provider(&args, &config);
        assert_eq!(report.reachable, Some(true));
        assert_eq!(report.capabilities.tools.supported, None);
        assert!(report
            .errors
            .iter()
            .any(|error| error.contains("tools capability could not be determined")));
        let captured = handle.join().unwrap();
        assert_eq!(captured.len(), 2);
    }

    #[allow(dead_code)]
    fn _channel_marker(_: mpsc::Sender<()>) {}
}

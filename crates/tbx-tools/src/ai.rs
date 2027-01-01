//! Shared CLI options for AI-backed tools.

use clap::{Args, ValueEnum};
use std::time::Duration;
use tbx_ai_core::{AiClient, AiConfig, ChatRequest, Provider};

/// AI provider selected on the command line.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderArg {
    /// Local Ollama server (`/api/chat`).
    Ollama,
    /// OpenAI-compatible server (`/chat/completions`).
    #[value(alias = "openai-compatible", alias = "openai_compatible")]
    Openai,
}

impl From<ProviderArg> for Provider {
    fn from(value: ProviderArg) -> Self {
        match value {
            ProviderArg::Ollama => Provider::Ollama,
            ProviderArg::Openai => Provider::OpenAi,
        }
    }
}

impl std::fmt::Display for ProviderArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Ollama => "ollama",
            Self::Openai => "openai",
        })
    }
}

/// Provider connection options shared by AI tools.
#[derive(Args, Debug, Clone)]
pub struct AiOptions {
    /// AI provider to use.
    #[arg(
        long,
        value_enum,
        env = "TBX_AI_PROVIDER",
        default_value_t = ProviderArg::Ollama,
        ignore_case = true
    )]
    pub provider: ProviderArg,

    /// Model name (defaults: llava for Ollama, gpt-4o-mini for OpenAI-compatible).
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,

    /// Provider base URL (defaults: OLLAMA_HOST or OPENAI_BASE_URL).
    #[arg(long, value_name = "URL")]
    pub base_url: Option<String>,

    /// Request timeout in seconds.
    #[arg(
        long,
        value_name = "SECONDS",
        env = "TBX_AI_TIMEOUT",
        default_value_t = 120
    )]
    pub timeout: u64,

    /// Refuse any provider URL that is not local (localhost, 127.0.0.1, ::1)
    #[arg(long)]
    pub local_only: bool,

    /// Sampling temperature (provider default when omitted)
    #[arg(long, value_name = "FLOAT")]
    pub temperature: Option<f32>,

    /// Maximum number of generated tokens (provider default when omitted)
    #[arg(long, value_name = "N")]
    pub max_tokens: Option<u32>,
}

impl AiOptions {
    /// Resolve provider configuration.
    pub fn config(&self) -> anyhow::Result<AiConfig> {
        let config = AiConfig::from_env(
            self.provider.into(),
            self.model.clone(),
            self.base_url.clone(),
            Some(Duration::from_secs(self.timeout)),
        )?;
        if self.local_only && !is_local_url(&config.base_url) {
            anyhow::bail!(
                "--local-only refuses non-local provider URL {}",
                config.base_url
            );
        }
        Ok(config)
    }

    /// Resolve environment options and build the provider client.
    pub fn client(&self) -> anyhow::Result<AiClient> {
        AiClient::new(self.config()?)
    }

    /// Apply shared generation parameters to a request.
    pub fn apply(&self, mut request: ChatRequest) -> ChatRequest {
        if let Some(temperature) = self.temperature {
            request = request.with_temperature(temperature);
        }
        if let Some(max_tokens) = self.max_tokens {
            request = request.with_max_tokens(max_tokens);
        }
        request
    }
}

/// Whether a provider URL points at the local machine.
pub fn is_local_url(url: &str) -> bool {
    let without_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let authority = without_scheme.split('/').next().unwrap_or(without_scheme);
    let host = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    let host = if host.starts_with('[') {
        host.split(']')
            .next()
            .unwrap_or(host)
            .trim_start_matches('[')
    } else {
        host.split(':').next().unwrap_or(host)
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1" | "0.0.0.0"
    )
}

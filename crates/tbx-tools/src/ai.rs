//! Shared CLI options for AI-backed tools.

use clap::{Args, ValueEnum};
use std::time::Duration;
use tbx_ai_core::{AiClient, Provider};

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
}

impl AiOptions {
    /// Resolve environment options and build the provider client.
    pub fn client(&self) -> anyhow::Result<AiClient> {
        AiClient::from_env(
            self.provider.into(),
            self.model.clone(),
            self.base_url.clone(),
            Some(Duration::from_secs(self.timeout)),
        )
    }
}

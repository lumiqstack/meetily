//! The configured summary model, resolved once from settings into everything
//! a call to it needs. The summary service and the meeting-memory questions
//! both go through this, so a provider added here works for both.

use crate::database::repositories::setting::SettingsRepository;
use crate::ollama::metadata::ModelMetadataCache;
use crate::summary::llm_client::{generate_summary, LLMProvider, LlmCompletion};
use crate::summary::CopilotCliConfig;
use crate::utils::url_origin_for_log;
use log::{info, warn};
use reqwest::Client;
use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

static METADATA_CACHE: LazyLock<ModelMetadataCache> =
    LazyLock::new(|| ModelMetadataCache::new(Duration::from_secs(300)));

/// No `Debug`: it holds the API key.
#[derive(Clone)]
pub struct LlmTarget {
    pub provider: LLMProvider,
    /// The provider as settings store it (`ollama`, `custom-openai`, ...).
    pub provider_name: String,
    pub model_name: String,
    pub api_key: String,
    pub ollama_endpoint: Option<String>,
    pub custom_openai_endpoint: Option<String>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    pub copilot_cli_config: Option<CopilotCliConfig>,
    /// Data root, where the built-in models live.
    pub app_data_dir: Option<PathBuf>,
}

impl LlmTarget {
    /// The model chosen in Settings.
    pub async fn from_settings(pool: &SqlitePool) -> Result<Self, String> {
        let config = SettingsRepository::get_model_config(pool)
            .await
            .map_err(|e| format!("Failed to read model config: {e}"))?
            .ok_or_else(|| "No summary model configured — set one in Settings first".to_string())?;
        Self::resolve(pool, &config.provider, &config.model).await
    }

    /// `provider_name` and `model_name` as the summary request names them.
    pub async fn resolve(pool: &SqlitePool, provider_name: &str, model_name: &str) -> Result<Self, String> {
        let provider = LLMProvider::from_str(provider_name)?;

        // Ollama, BuiltInAI, CustomOpenAI and CopilotCli keep no key in the
        // standard column.
        let api_key = match provider {
            LLMProvider::Ollama | LLMProvider::BuiltInAI | LLMProvider::CustomOpenAI | LLMProvider::CopilotCli => {
                String::new()
            }
            _ => match SettingsRepository::get_api_key(pool, provider_name).await {
                Ok(Some(key)) if !key.is_empty() => key,
                Ok(_) => return Err(format!("API key not found for {provider_name}")),
                Err(e) => return Err(format!("Failed to retrieve API key for {provider_name}: {e}")),
            },
        };

        let ollama_endpoint = if provider == LLMProvider::Ollama {
            match SettingsRepository::get_model_config(pool).await {
                Ok(Some(config)) => config.ollama_endpoint,
                Ok(None) => None,
                Err(e) => {
                    info!("Failed to retrieve Ollama endpoint: {}, using default", e);
                    None
                }
            }
        } else {
            None
        };

        let mut target = Self {
            provider: provider.clone(),
            provider_name: provider_name.to_string(),
            model_name: model_name.to_string(),
            api_key,
            ollama_endpoint,
            custom_openai_endpoint: None,
            max_tokens: None,
            temperature: None,
            top_p: None,
            copilot_cli_config: None,
            app_data_dir: Some(crate::storage::root()),
        };

        if provider == LLMProvider::CustomOpenAI {
            match SettingsRepository::get_custom_openai_config(pool).await {
                Ok(Some(config)) => {
                    info!(
                        "✓ Using custom OpenAI endpoint_origin={}",
                        url_origin_for_log(&config.endpoint)
                    );
                    target.custom_openai_endpoint = Some(config.endpoint);
                    target.api_key = config.api_key.unwrap_or_default();
                    target.max_tokens = config.max_tokens.map(|t| t as u32);
                    target.temperature = config.temperature;
                    target.top_p = config.top_p;
                }
                Ok(None) => return Err("Custom OpenAI provider selected but no configuration found".to_string()),
                Err(e) => return Err(format!("Failed to retrieve custom OpenAI config: {e}")),
            }
        }

        // A missing config is fine: the binary is auto-detected and auth
        // falls back to `copilot login` credentials.
        if provider == LLMProvider::CopilotCli {
            match SettingsRepository::get_copilot_cli_config(pool).await {
                Ok(config) => {
                    if config.is_some() {
                        info!("✓ Using stored GitHub Copilot CLI config");
                    }
                    target.copilot_cli_config = config;
                }
                Err(e) => warn!("Failed to retrieve Copilot CLI config: {}, using defaults", e),
            }
        }

        Ok(target)
    }

    /// How many prompt tokens the model takes in one call. Local models
    /// report their context; cloud providers handle large contexts, so they
    /// get a bound that is effectively unlimited.
    pub async fn context_tokens(&self) -> usize {
        match self.provider {
            LLMProvider::Ollama => {
                match METADATA_CACHE
                    .get_or_fetch(&self.model_name, self.ollama_endpoint.as_deref())
                    .await
                {
                    Ok(metadata) => {
                        // Reserve 300 tokens for prompt overhead
                        let optimal = metadata.context_size.saturating_sub(300);
                        info!(
                            "✓ Using dynamic context for {}: {} tokens (chunk size: {})",
                            self.model_name, metadata.context_size, optimal
                        );
                        optimal
                    }
                    Err(e) => {
                        warn!("Failed to fetch context for {}: {}. Using default 4000", self.model_name, e);
                        4000
                    }
                }
            }
            LLMProvider::BuiltInAI => {
                use crate::summary::summary_engine::models;
                match models::get_model_by_name(&self.model_name) {
                    Some(model_def) => {
                        let optimal = model_def.context_size.saturating_sub(300) as usize;
                        info!(
                            "✓ Using BuiltInAI context size: {} tokens (chunk size: {})",
                            model_def.context_size, optimal
                        );
                        optimal
                    }
                    None => {
                        warn!("Unknown model: {}, using default 2048", self.model_name);
                        1748 // 2048 - 300 for overhead
                    }
                }
            }
            _ => 100_000,
        }
    }

    /// One system + user prompt to the model.
    pub(crate) async fn complete(
        &self,
        client: &Client,
        system_prompt: &str,
        user_prompt: &str,
        cancellation_token: Option<&CancellationToken>,
    ) -> Result<LlmCompletion, String> {
        generate_summary(
            client,
            &self.provider,
            &self.model_name,
            &self.api_key,
            system_prompt,
            user_prompt,
            self.ollama_endpoint.as_deref(),
            self.custom_openai_endpoint.as_deref(),
            self.max_tokens,
            self.temperature,
            self.top_p,
            self.app_data_dir.as_ref(),
            self.copilot_cli_config.as_ref(),
            cancellation_token,
        )
        .await
    }
}

//! The Claude API provider (official `anthropic` SDK, streaming).

use std::time::Duration;

use anthropic::types::beta::messages::{
    BetaEffortLevel, BetaFallbacksParam, BetaMessageParam, BetaOutputConfig, BetaStopReason,
    MessageCreateParams,
};
use anthropic::{ApiErrorKind, CallError, StreamError};

use crate::{AiError, AiProvider, Answer, Feature, Level, Prompt, Provider};

/// Server-side fallback when the recap model declines (refusal categories
/// are routed to a model that can answer).
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

pub struct Claude {
    client: anthropic::Client,
    rt: tokio::runtime::Runtime,
}

impl Claude {
    pub fn new(api_key: &str) -> Result<Claude, AiError> {
        crate::init_tls();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| AiError::Other(e.to_string()))?;
        let client = anthropic::Client::builder()
            .api_key(api_key.trim())
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| AiError::Other(e.to_string()))?;
        Ok(Claude { client, rt })
    }

    async fn stream(
        &self,
        prompt: &Prompt,
        on_text: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Answer, AiError> {
        let model = Provider::Claude.model(prompt.feature);
        let effort = match prompt.feature {
            Feature::Explain(Level::Detailed) | Feature::Recap => BetaEffortLevel::Medium,
            Feature::Word | Feature::Sentence | Feature::Explain(_) => BetaEffortLevel::Low,
        };
        let mut params = MessageCreateParams::new(
            model,
            [BetaMessageParam::user(prompt.user.as_str())],
            i64::from(prompt.max_tokens()),
        )
        .system(prompt.system.as_str())
        .output_config(BetaOutputConfig::new().effort(effort));
        if prompt.feature == Feature::Recap {
            params = params
                .add_beta(FALLBACK_BETA)
                .fallbacks(BetaFallbacksParam::Default);
        }
        let mut stream = self
            .client
            .beta()
            .messages()
            .create_stream(params)
            .accumulate()
            .await
            .map_err(call_error)?;
        let mut text = String::new();
        while let Some(event) = stream.try_next().await.map_err(stream_error)? {
            if let Some(delta) = event.text_delta() {
                text.push_str(delta);
                if !on_text(delta) {
                    return Err(AiError::Cancelled);
                }
            }
        }
        let message = stream.final_message().await.map_err(stream_error)?;
        if message.stop_reason == Some(BetaStopReason::Refusal) {
            tracing::info!(details = ?message.stop_details, "claude refused");
            return Err(AiError::Refused);
        }
        let usage = &message.usage;
        let input = usage.input_tokens.max(0) as u64
            + usage.cache_creation_input_tokens.unwrap_or(0).max(0) as u64
            + usage.cache_read_input_tokens.unwrap_or(0).max(0) as u64;
        Ok(Answer {
            text: text.trim().to_string(),
            model: model.to_string(),
            input_tokens: input,
            output_tokens: usage.output_tokens.max(0) as u64,
        })
    }
}

impl AiProvider for Claude {
    fn ask(
        &self,
        prompt: &Prompt,
        on_text: &mut dyn FnMut(&str) -> bool,
    ) -> Result<Answer, AiError> {
        self.rt.block_on(self.stream(prompt, on_text))
    }
}

fn kind_error(kind: ApiErrorKind, text: String) -> AiError {
    match kind {
        ApiErrorKind::Authentication | ApiErrorKind::PermissionDenied => AiError::BadKey,
        ApiErrorKind::RateLimit | ApiErrorKind::Overloaded => AiError::RateLimited,
        ApiErrorKind::PaymentRequired => AiError::NoCredit,
        _ if text.contains("credit balance") => AiError::NoCredit,
        _ => AiError::Other(text),
    }
}

fn call_error(err: CallError) -> AiError {
    tracing::warn!(%err, "claude call failed");
    match err {
        CallError::Api(e) => kind_error(e.kind(), e.to_string()),
        CallError::Timeout(_) => AiError::Timeout,
        CallError::Connection(_) => AiError::Offline,
        other => AiError::Other(other.to_string()),
    }
}

fn stream_error(err: StreamError) -> AiError {
    tracing::warn!(%err, "claude stream failed");
    match err {
        StreamError::Event(e) => kind_error(e.kind(), e.to_string()),
        StreamError::Timeout(_) => AiError::Timeout,
        StreamError::Connection(_) => AiError::Offline,
        other => AiError::Other(other.to_string()),
    }
}

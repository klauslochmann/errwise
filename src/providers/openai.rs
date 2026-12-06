use anyhow::{Context, Result};
use serde_json::Value;

use super::{
    api_key, endpoint, extract_payload, http_client, Completion, ReviewProvider, SYSTEM_PROMPT,
};
use crate::model::ProviderKind;

pub struct OpenAiCompatible {
    http: reqwest::Client,
    endpoint: String,
    api_key: String,
    model: String,
    kind: ProviderKind,
    max_output_tokens: u32,
}

impl OpenAiCompatible {
    pub fn new(kind: ProviderKind, model: String, max_output_tokens: u32) -> Result<Self> {
        Ok(Self {
            http: http_client()?,
            endpoint: endpoint(kind),
            api_key: api_key(kind)?,
            model,
            kind,
            max_output_tokens,
        })
    }

    async fn submit_inner(&self, user_prompt: &str) -> Result<Completion> {
        let body = super::build_request(
            self.kind,
            &self.model,
            SYSTEM_PROMPT,
            user_prompt,
            self.max_output_tokens,
        )?;
        let response = self
            .http
            .post(&self.endpoint)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
            .with_context(|| format!("POST {}", self.endpoint))?;
        let status = response.status();
        let text = response.text().await.context("read provider response")?;
        if !status.is_success() {
            anyhow::bail!(
                "{} returned HTTP {}: {}",
                self.kind.as_str(),
                status,
                truncate(&text, 1000)
            );
        }
        let value: Value = serde_json::from_str(&text)
            .with_context(|| format!("parse {} response as JSON", self.kind.as_str()))?;
        let payload = extract_payload(&value)?;
        Ok(Completion {
            payload,
            usage: value.get("usage").cloned(),
            model: value
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or(&self.model)
                .to_string(),
        })
    }
}

#[async_trait::async_trait]
impl ReviewProvider for OpenAiCompatible {
    async fn submit(&self, user_prompt: &str) -> Result<Completion> {
        self.submit_inner(user_prompt).await
    }

    fn name(&self) -> &'static str {
        self.kind.as_str()
    }

    fn model(&self) -> &str {
        &self.model
    }
}

fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    value.chars().take(max).collect::<String>() + "…"
}

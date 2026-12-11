//! The provider errwise hands to Thegan.
//!
//! Every call that a model serves — the review, the refutation, the
//! adjudication, the curation, the health probe — goes through Thegan's loop
//! now, and that loop owns its HTTP client. So this is a settings carrier: the
//! vendor, the key, the model and the sampling choices, plus the endpoint
//! record a run writes down. It makes no requests of its own.

use anyhow::Result;

use super::{
    bridge_provider_env, endpoint_record, thegan_api, ProviderEndpoint, ProviderKind,
    ReviewProvider, SamplingOptions,
};

/// The vendor, the credentials and the sampling choices of one run.
pub struct OpenAiCompatible {
    kind: ProviderKind,
    model: String,
    sampling: SamplingOptions,
    /// The key, read and validated once when the provider is built, so the
    /// Thegan provider is made from the same value instead of a re-read that
    /// could fail without a reason.
    key: String,
    /// Endpoint and header-name record for `run.json`, resolved once when the
    /// provider is built so a run records what it was configured with.
    endpoint_record: ProviderEndpoint,
    /// Retries pinned for this provider alone, instead of Thegan's
    /// `THEGAN_RETRIES` default, which is process-wide.
    retries: Option<u32>,
}

impl OpenAiCompatible {
    /// Build the provider from the environment. A missing key is an error here,
    /// before anything is sent.
    pub fn new(kind: ProviderKind, model: String, sampling: SamplingOptions) -> Result<Self> {
        // `api_key` fails when the variable is unset, which is the whole point:
        // a run must say so before it opens a connection.
        let key = super::api_key(kind)?;
        let mut endpoint_record = endpoint_record(kind)?;
        // A run that skipped certificate verification is not the same evidence
        // as one that did not, so the record says so. A value errwise does not
        // accept is refused here, before the first request: it is copied to
        // Thegan, which reads more spellings as "on", so a value errwise ignored
        // could switch verification off without the record saying so.
        endpoint_record.insecure_tls = super::insecure_tls()?;
        if endpoint_record.insecure_tls {
            // The same warning Thegan prints, under errwise's own variable name:
            // a run that skipped verification should not be silent about it.
            eprintln!(
                "errwise: warning: {} is set; TLS certificates are not verified for {}",
                super::INSECURE_TLS_ENV,
                endpoint_record.url
            );
        }
        Ok(Self {
            kind,
            model,
            sampling,
            key,
            endpoint_record,
            retries: None,
        })
    }

    /// Make one attempt per call, with no retry after a transient failure. This
    /// provider only: other providers in the process keep their retries.
    pub fn without_retries(mut self) -> Self {
        self.retries = Some(0);
        self
    }

    /// Endpoint and header names, for `run.json`.
    pub fn endpoint_record(&self) -> &ProviderEndpoint {
        &self.endpoint_record
    }
}

#[async_trait::async_trait]
impl ReviewProvider for OpenAiCompatible {
    fn name(&self) -> &'static str {
        self.kind.as_str()
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn endpoint_record(&self) -> Option<&ProviderEndpoint> {
        Some(&self.endpoint_record)
    }

    fn thegan_provider(&self) -> Option<thegan::agent::Provider> {
        bridge_provider_env(self.kind);
        // The reasoning choices are errwise's (`--reasoning-effort`,
        // `--no-reasoning`); Thegan reads its own variables, so they are handed
        // over here, at the one moment the provider is built.
        if let Some(effort) = &self.sampling.reasoning_effort {
            std::env::set_var(thegan::agent::REASONING_EFFORT_ENV, effort);
        }
        match self.sampling.reasoning_enabled {
            Some(false) => std::env::set_var(thegan::agent::REASONING_ENV, "off"),
            Some(true) => std::env::set_var(thegan::agent::REASONING_ENV, "on"),
            None => {}
        }
        let provider = thegan::agent::Provider::new(thegan_api(self.kind), &self.key, &self.model);
        Some(match self.retries {
            // With no retry the backoff base is never used.
            Some(retries) => provider.with_retries(retries, 0),
            None => provider,
        })
    }
}

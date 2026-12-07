pub use super::openai::OpenAiCompatible;

use super::SamplingOptions;

pub fn make(model: String, sampling: SamplingOptions) -> anyhow::Result<OpenAiCompatible> {
    OpenAiCompatible::new(crate::model::ProviderKind::Openrouter, model, sampling)
}

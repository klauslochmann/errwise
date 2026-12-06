pub use super::openai::OpenAiCompatible;

use super::SamplingOptions;

pub fn make(
    model: String,
    max_output_tokens: u32,
    sampling: SamplingOptions,
) -> anyhow::Result<OpenAiCompatible> {
    OpenAiCompatible::new(
        crate::model::ProviderKind::Openrouter,
        model,
        max_output_tokens,
        sampling,
    )
}

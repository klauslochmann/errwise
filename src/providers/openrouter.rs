pub use super::openai::OpenAiCompatible;

pub fn make(model: String, max_output_tokens: u32) -> anyhow::Result<OpenAiCompatible> {
    OpenAiCompatible::new(
        crate::model::ProviderKind::Openrouter,
        model,
        max_output_tokens,
    )
}

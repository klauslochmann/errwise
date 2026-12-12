pub mod markdown;
pub mod sarif;

pub use markdown::render_markdown;
pub use sarif::render_sarif;

use crate::usage::UsageTotals;
use serde_json::{json, Value};

/// The run's consumption as the report's footer.
pub fn with_usage(mut markdown: String, usage: &UsageTotals) -> String {
    markdown.push_str(&format!("\n---\nModel usage: {}\n", usage.line()));
    markdown
}

/// The run's consumption in the SARIF run's property bag.
pub fn sarif_with_usage(mut sarif: Value, usage: &UsageTotals) -> Value {
    sarif["runs"][0]["properties"]["usage"] = json!(usage);
    sarif
}

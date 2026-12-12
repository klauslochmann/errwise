//! What a run's model calls consumed, summed for the console and the result files.
//!
//! The input is the raw `usage` objects the steps record. A price is only ever
//! the one thegan passed on (reported by the provider, or derived from
//! `THEGAN_PRICE_*`); errwise keeps no price table, so a call without one is
//! counted as unpriced instead of as free.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageTotals {
    pub calls: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    /// A part of `completion_tokens`, when a provider reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    /// Calls whose usage carried no token count; the sums above lack them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub calls_without_tokens: u64,
    /// The sum of the known prices. Absent when no call had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Calls without a price: with `cost_usd` present, it is a lower bound.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub calls_without_cost: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl UsageTotals {
    pub fn of<'a>(entries: impl IntoIterator<Item = &'a Value>) -> Self {
        let mut totals = Self::default();
        for entry in entries {
            totals.record(entry);
        }
        totals
    }

    /// Add one recorded `usage` object: a whole turn, `calls` model calls.
    fn record(&mut self, entry: &Value) {
        let field = |name: &str| entry.get(name).and_then(Value::as_u64);
        let calls = field("calls").unwrap_or(1);
        self.calls += calls;
        self.prompt_tokens += field("prompt_tokens").unwrap_or(0);
        self.completion_tokens += field("completion_tokens").unwrap_or(0);
        match field("total_tokens") {
            Some(total) => self.total_tokens += total,
            None => self.calls_without_tokens += calls,
        }
        if let Some(reasoning) = field("reasoning_tokens") {
            *self.reasoning_tokens.get_or_insert(0) += reasoning;
        }
        match entry.get("cost").and_then(Value::as_f64) {
            Some(cost) => *self.cost_usd.get_or_insert(0.0) += cost,
            None => self.calls_without_cost += calls,
        }
    }

    pub fn add(&mut self, other: &Self) {
        self.calls += other.calls;
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.total_tokens += other.total_tokens;
        if let Some(reasoning) = other.reasoning_tokens {
            *self.reasoning_tokens.get_or_insert(0) += reasoning;
        }
        self.calls_without_tokens += other.calls_without_tokens;
        if let Some(cost) = other.cost_usd {
            *self.cost_usd.get_or_insert(0.0) += cost;
        }
        self.calls_without_cost += other.calls_without_cost;
    }

    /// One line, the same on the console and in the reports.
    pub fn line(&self) -> String {
        if self.calls == 0 {
            return "no model calls".to_string();
        }
        let mut line = format!("{} call(s)", self.calls);
        if self.calls_without_tokens < self.calls {
            line.push_str(&format!(", {} tokens", self.total_tokens));
            if self.prompt_tokens > 0 || self.completion_tokens > 0 {
                line.push_str(&format!(
                    " ({} in, {} out)",
                    self.prompt_tokens, self.completion_tokens
                ));
            }
            if self.calls_without_tokens > 0 {
                line.push_str(&format!(
                    " without {} call(s) that reported none",
                    self.calls_without_tokens
                ));
            }
        }
        match self.cost_usd {
            None => line.push_str(", cost unknown"),
            Some(cost) if self.calls_without_cost == 0 => line.push_str(&format!(", ${cost:.5}")),
            Some(cost) => line.push_str(&format!(
                ", at least ${cost:.5} ({} call(s) unpriced)",
                self.calls_without_cost
            )),
        }
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn turns_are_summed_by_their_call_count() {
        let totals = UsageTotals::of(&[
            json!({"calls": 3, "prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120, "cost": 0.5}),
            json!({"calls": 2, "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15, "cost": 0.25, "reasoning_tokens": 4}),
        ]);
        assert_eq!(totals.calls, 5);
        assert_eq!(totals.total_tokens, 135);
        assert_eq!(totals.reasoning_tokens, Some(4));
        assert_eq!(totals.cost_usd, Some(0.75));
        assert_eq!(
            totals.line(),
            "5 call(s), 135 tokens (110 in, 25 out), $0.75000"
        );
    }

    #[test]
    fn an_unpriced_call_is_never_counted_as_free() {
        let unpriced = UsageTotals::of(&[json!({"calls": 2, "total_tokens": 9})]);
        assert_eq!(unpriced.cost_usd, None);
        assert_eq!(unpriced.line(), "2 call(s), 9 tokens, cost unknown");

        let mut mixed = UsageTotals::of(&[json!({"total_tokens": 1, "cost": 0.1})]);
        mixed.add(&unpriced);
        assert_eq!(
            mixed.line(),
            "3 call(s), 10 tokens, at least $0.10000 (2 call(s) unpriced)"
        );
    }

    #[test]
    fn missing_token_counts_are_not_reported_as_zero() {
        let totals = UsageTotals::of(&[json!({})]);
        assert_eq!(totals.line(), "1 call(s), cost unknown");
        assert_eq!(UsageTotals::default().line(), "no model calls");
    }
}

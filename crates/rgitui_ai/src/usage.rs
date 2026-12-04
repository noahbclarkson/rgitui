//! Token counts reported by providers.

use serde_json::Value;

/// Tokens a generation consumed, summed over every round trip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    /// Prompt tokens, cached reads and cache writes included.
    pub input: u64,
    /// Completion tokens, reasoning included where the provider counts it
    /// separately.
    pub output: u64,
}

impl TokenUsage {
    pub fn is_empty(&self) -> bool {
        self.input == 0 && self.output == 0
    }

    pub fn add(&mut self, other: TokenUsage) {
        self.input += other.input;
        self.output += other.output;
    }

    /// `usage` as OpenAI-compatible providers report it.
    pub(crate) fn from_openai(json: &Value) -> Self {
        let usage = &json["usage"];
        Self {
            input: count(&usage["prompt_tokens"]),
            output: count(&usage["completion_tokens"]),
        }
    }

    /// `usage` as Anthropic reports it. Cache reads and writes are billed
    /// input that `input_tokens` leaves out.
    pub(crate) fn from_anthropic(json: &Value) -> Self {
        let usage = &json["usage"];
        Self {
            input: count(&usage["input_tokens"])
                + count(&usage["cache_read_input_tokens"])
                + count(&usage["cache_creation_input_tokens"]),
            output: count(&usage["output_tokens"]),
        }
    }

    /// `usageMetadata` as Gemini reports it. Thinking tokens are billed as
    /// output but counted apart from the candidates.
    pub(crate) fn from_gemini(json: &Value) -> Self {
        let usage = &json["usageMetadata"];
        Self {
            input: count(&usage["promptTokenCount"]),
            output: count(&usage["candidatesTokenCount"]) + count(&usage["thoughtsTokenCount"]),
        }
    }
}

fn count(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

/// A token count the way the usage line shows it: `180`, `1.2k`, `45k`,
/// `1.3M`.
pub fn format_tokens(count: u64) -> String {
    match count {
        0..=999 => count.to_string(),
        1_000..=9_999 => trim_point_zero(format!("{:.1}k", count as f64 / 1_000.0)),
        10_000..=999_999 => format!("{}k", (count as f64 / 1_000.0).round() as u64),
        _ => trim_point_zero(format!("{:.1}M", count as f64 / 1_000_000.0)),
    }
}

fn trim_point_zero(text: String) -> String {
    text.replace(".0k", "k").replace(".0M", "M")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_usage_is_read_from_prompt_and_completion_tokens() {
        let json =
            serde_json::json!({ "usage": { "prompt_tokens": 1200, "completion_tokens": 180 } });
        assert_eq!(
            TokenUsage::from_openai(&json),
            TokenUsage {
                input: 1200,
                output: 180
            }
        );
    }

    #[test]
    fn anthropic_cache_traffic_counts_as_input() {
        let json = serde_json::json!({ "usage": {
            "input_tokens": 100,
            "cache_read_input_tokens": 900,
            "cache_creation_input_tokens": 50,
            "output_tokens": 70
        }});
        assert_eq!(
            TokenUsage::from_anthropic(&json),
            TokenUsage {
                input: 1050,
                output: 70
            }
        );
    }

    #[test]
    fn gemini_thinking_tokens_count_as_output() {
        let json = serde_json::json!({ "usageMetadata": {
            "promptTokenCount": 500,
            "candidatesTokenCount": 40,
            "thoughtsTokenCount": 60
        }});
        assert_eq!(
            TokenUsage::from_gemini(&json),
            TokenUsage {
                input: 500,
                output: 100
            }
        );
    }

    #[test]
    fn a_response_without_usage_counts_nothing() {
        let json = serde_json::json!({ "choices": [] });
        assert!(TokenUsage::from_openai(&json).is_empty());
        assert!(TokenUsage::from_gemini(&json).is_empty());
    }

    #[test]
    fn usage_adds_up_across_round_trips() {
        let mut total = TokenUsage::default();
        total.add(TokenUsage {
            input: 10,
            output: 1,
        });
        total.add(TokenUsage {
            input: 5,
            output: 2,
        });
        assert_eq!(
            total,
            TokenUsage {
                input: 15,
                output: 3
            }
        );
    }

    #[test]
    fn counts_are_shortened_the_way_the_usage_line_shows_them() {
        assert_eq!(format_tokens(180), "180");
        assert_eq!(format_tokens(1_200), "1.2k");
        assert_eq!(format_tokens(1_000), "1k");
        assert_eq!(format_tokens(45_300), "45k");
        assert_eq!(format_tokens(1_260_000), "1.3M");
        assert_eq!(format_tokens(2_000_000), "2M");
    }
}

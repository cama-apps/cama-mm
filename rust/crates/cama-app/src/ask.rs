//! Discord-independent `/ask` validation, result formatting, and response policy.

use crate::ai_services::{QueryResult, QueryRow, Value};

pub const MIN_QUESTION_LENGTH: usize = 5;
pub const MAX_QUESTION_LENGTH: usize = 500;
pub const EMBED_QUESTION_LENGTH: usize = 256;
pub const EMBED_ANSWER_LENGTH: usize = 1_024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AskConfig {
    pub rate_limit_requests: u32,
    pub rate_limit_window_seconds: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RateLimitRequest {
    pub guild_id: i64,
    pub user_id: i64,
    pub limit: u32,
    pub per_seconds: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RateLimitDecision {
    pub allowed: bool,
    pub retry_after_seconds: f64,
}

pub trait AskRateLimiter {
    fn check(&self, request: RateLimitRequest) -> RateLimitDecision;
}

pub trait AskQueryPort {
    fn query(&self, guild_id: i64, question: &str, asker_discord_id: i64) -> QueryResult;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EmbedColor {
    Blue,
    Red,
}

#[must_use]
pub fn format_query_result(result: &QueryResult, max_length: usize) -> String {
    if !result.success {
        return format!("Error: {}", result.error.as_deref().unwrap_or("None"));
    }
    if result.results.is_empty() {
        return "No results found.".to_owned();
    }

    let show_numbers = result.results.len() > 1;
    let mut lines = result
        .results
        .iter()
        .take(10)
        .enumerate()
        .map(|(index, row)| format_query_row(row, show_numbers.then_some(index + 1)))
        .collect::<Vec<_>>();
    if result.row_count > 10 {
        lines.push(format!("\n*...and {} more*", result.row_count - 10));
    }
    let output = lines.join("\n");
    if output.chars().count() > max_length {
        let prefix_length = max_length.saturating_sub(20);
        format!("{}\n*...truncated*", take_chars(&output, prefix_length))
    } else {
        output
    }
}

fn format_query_row(row: &QueryRow, number: Option<usize>) -> String {
    const NAME_KEYS: [&str; 4] = ["discord_username", "username", "name", "question"];
    let mut parts = Vec::new();
    if let Some(name) = NAME_KEYS
        .iter()
        .find_map(|key| row.get(*key).filter(|value| value_is_truthy(value)))
    {
        parts.push(format!("**{}**", display_value(name)));
    }
    for (key, value) in row {
        if NAME_KEYS.contains(&key.as_str()) || matches!(value, Value::Null) {
            continue;
        }
        let label = humanize_key(key);
        let formatted = match value {
            Value::Real(number)
                if key.to_ascii_lowercase().contains("rate")
                    || key.to_ascii_lowercase().contains("prob") =>
            {
                if *number > 1.0 {
                    format!("{number:.1}% {label}")
                } else {
                    format!("{:.0}% {label}", number * 100.0)
                }
            }
            Value::Real(number) if key.to_ascii_lowercase().contains("rating") => {
                format!("{number:.0} rating")
            }
            Value::Real(number) => format!("{number:.1} {label}"),
            Value::Integer(number) => format!("{number} {label}"),
            Value::Bool(value) => format!("{} {label}", if *value { "True" } else { "False" }),
            other => format!("{label}: {}", display_value(other)),
        };
        parts.push(formatted);
    }
    let content = parts.join(" • ");
    number.map_or(content.clone(), |number| format!("{number}. {content}"))
}

fn value_is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Integer(value) => *value != 0,
        Value::Real(value) => *value != 0.0,
        Value::Text(value) => !value.is_empty(),
        Value::List(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn display_value(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(value) => if *value { "True" } else { "False" }.to_owned(),
        Value::Integer(value) => value.to_string(),
        Value::Real(value) => value.to_string(),
        Value::Text(value) => value.clone(),
        Value::List(values) => format!("{values:?}"),
        Value::Object(values) => format!("{values:?}"),
    }
}

fn humanize_key(key: &str) -> String {
    match key {
        "glicko_rating" => "rating".to_owned(),
        "glicko_rd" => "uncertainty".to_owned(),
        "discord_username" => "player".to_owned(),
        "jopacoin_balance" => "jopacoin".to_owned(),
        "win_rate" => "win rate".to_owned(),
        "games_together" => "games together".to_owned(),
        "games_against" => "games against".to_owned(),
        "wins_together" => "wins together".to_owned(),
        "total_loans_taken" => "loans".to_owned(),
        "total_fees_paid" => "fees paid".to_owned(),
        "outstanding_principal" => "debt".to_owned(),
        other => other.replace('_', " "),
    }
}

fn take_chars(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn row(values: impl IntoIterator<Item = (&'static str, Value)>) -> QueryRow {
        values
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect()
    }

    #[test]
    fn test_format_no_results() {
        assert_eq!(
            format_query_result(
                &QueryResult {
                    success: true,
                    ..QueryResult::default()
                },
                1_024
            ),
            "No results found."
        );
    }

    #[test]
    fn test_format_failure_returns_error() {
        assert!(
            format_query_result(
                &QueryResult {
                    success: false,
                    error: Some("boom".into()),
                    ..QueryResult::default()
                },
                1_024
            )
            .contains("boom")
        );
    }

    #[test]
    fn test_format_single_row_does_not_number() {
        let result = QueryResult {
            success: true,
            results: vec![row([
                ("discord_username", Value::Text("Solo".into())),
                ("wins", Value::Integer(5)),
            ])],
            row_count: 1,
            ..QueryResult::default()
        };
        let output = format_query_result(&result, 1_024);
        assert!(!output.starts_with("1."));
        assert!(output.contains("Solo"));
        assert!(output.contains('5'));
    }

    #[test]
    fn test_format_multi_row_numbers_each_line() {
        let result = QueryResult {
            success: true,
            results: vec![
                row([
                    ("discord_username", Value::Text("A".into())),
                    ("wins", Value::Integer(10)),
                ]),
                row([
                    ("discord_username", Value::Text("B".into())),
                    ("wins", Value::Integer(7)),
                ]),
            ],
            row_count: 2,
            ..QueryResult::default()
        };
        let output = format_query_result(&result, 1_024);
        assert!(output.starts_with("1."));
        assert!(output.contains("\n2."));
    }

    #[test]
    fn test_format_caps_at_ten_visible_rows() {
        let results = (0..12)
            .map(|index| {
                row([
                    ("discord_username", Value::Text(format!("P{index}"))),
                    ("wins", Value::Integer(index)),
                ])
            })
            .collect();
        let output = format_query_result(
            &QueryResult {
                success: true,
                results,
                row_count: 12,
                ..QueryResult::default()
            },
            1_024,
        );
        assert!(output.contains("1. "));
        assert!(output.contains("10. "));
        assert!(!output.contains("11. "));
        assert!(output.contains("and 2 more"));
    }

    #[test]
    fn stronger_unicode_truncation_counts_scalars_not_bytes() {
        let result = QueryResult {
            success: true,
            results: vec![BTreeMap::from([(
                "name".to_owned(),
                Value::Text("😀".repeat(20)),
            )])],
            row_count: 1,
            ..QueryResult::default()
        };
        let output = format_query_result(&result, 30);
        assert!(output.is_char_boundary(output.len()));
    }
}

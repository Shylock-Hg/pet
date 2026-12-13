//! Shared JSON types for the pet alert API.
//!
//! Senders can serialize an [`AlertRequest`] directly for POST /v1/alerts.
//! Receivers enable the `validation` feature to validate requests and assign IDs.

#[cfg(feature = "validation")]
mod validation;
#[cfg(feature = "validation")]
pub use validation::AlertError;

use serde::{Deserialize, Serialize};
use std::fmt;

pub const MAX_ALERT_TITLE: usize = 80;
pub const MAX_ALERT_BODY: usize = 1_000;
pub const MAX_ALERT_URL: usize = 2_048;
pub const DEFAULT_ALERT_TTL_MS: u64 = 20_000;

/// Visual urgency of an alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    #[default]
    Info,
    #[serde(alias = "notice", alias = "ok")]
    Success,
    #[serde(alias = "warn", alias = "warning")]
    Warning,
    #[serde(alias = "err", alias = "critical")]
    Error,
}

impl Severity {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "info" | "information" => Some(Self::Info),
            "success" | "ok" | "notice" => Some(Self::Success),
            "warning" | "warn" => Some(Self::Warning),
            "error" | "err" | "critical" => Some(Self::Error),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Info => "Note",
            Self::Success => "Done",
            Self::Warning => "Heads up",
            Self::Error => "Problem",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Incoming alert, before validation and id assignment.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AlertRequest {
    #[serde(default)]
    pub title: String,
    #[serde(default, alias = "message")]
    pub body: String,
    #[serde(default)]
    pub severity: Severity,
    #[serde(default)]
    pub source: Option<String>,
    /// Optional http(s) link opened when the alert bubble is clicked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// How long the alert should stay on screen.  Omitted uses the 20 second
    /// default; values are clamped to 1 second .. 24 hours.
    #[serde(default)]
    pub ttl_seconds: Option<u64>,
}

impl AlertRequest {
    pub fn info(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            body: body.into(),
            ..Self::default()
        }
    }

    pub fn with_severity(mut self, severity: Severity) -> Self {
        self.severity = severity;
        self
    }

    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }
}

/// A validated alert delivered to the frontend.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Alert {
    pub id: String,
    pub title: String,
    pub body: String,
    pub severity: Severity,
    pub source: String,
    /// Optional http(s) link opened when the alert bubble is clicked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    #[serde(default)]
    pub dismissed_at_ms: Option<u64>,
}

impl Alert {
    pub fn is_active(&self, now_ms: u64) -> bool {
        self.dismissed_at_ms.is_none() && now_ms < self.expires_at_ms
    }

    /// Remaining fraction of the alert's lifetime, 0.0..=1.0.
    pub fn remaining_fraction(&self, now_ms: u64) -> f32 {
        let lifetime = self.expires_at_ms.saturating_sub(self.created_at_ms);
        if lifetime == 0 {
            return 0.0;
        }
        let remaining = self.expires_at_ms.saturating_sub(now_ms);
        (remaining as f32 / lifetime as f32).clamp(0.0, 1.0)
    }

    pub fn age_ms(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.created_at_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_deserializes_aliases_and_serializes_stably() {
        let warning: Severity = serde_json::from_str("\"warning\"").unwrap();
        assert_eq!(warning, Severity::Warning);
        let alias: Severity = serde_json::from_str("\"warn\"").unwrap();
        assert_eq!(alias, Severity::Warning);
        assert_eq!(
            serde_json::to_string(&Severity::Success).unwrap(),
            "\"success\""
        );
    }

    #[test]
    fn sender_serializes_canonical_request_fields() {
        let request = AlertRequest::info("Build", "Passed")
            .with_severity(Severity::Success)
            .with_source("ci");
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({
                "title": "Build", "body": "Passed", "severity": "success",
                "source": "ci", "ttl_seconds": null
            })
        );
    }

    #[test]
    fn alert_json_accepts_message_alias() {
        let request: AlertRequest =
            serde_json::from_str(r#"{"message":"Build done","severity":"success"}"#).unwrap();
        assert_eq!(request.body, "Build done");
        assert_eq!(request.severity, Severity::Success);
    }
}

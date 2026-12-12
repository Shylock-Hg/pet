use serde::{Deserialize, Serialize};
use std::fmt;

pub const MAX_ALERT_TITLE: usize = 80;
pub const MAX_ALERT_BODY: usize = 1_000;
pub const MAX_ALERT_URL: usize = 2_048;
pub const DEFAULT_ALERT_TTL_MS: u64 = 20_000;
const MAX_ALERT_TTL_SECONDS: u64 = 24 * 3_600;
const MAX_QUEUED_ALERTS: usize = 32;
const MAX_HISTORY: usize = 64;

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

    /// Validate and create the immutable alert.
    pub fn into_alert(self, now_ms: u64) -> Result<Alert, AlertError> {
        let raw_title = self.title.trim();
        let raw_body = self.body.trim();
        if raw_title.is_empty() && raw_body.is_empty() {
            return Err(AlertError::Empty);
        }

        let title = if raw_title.is_empty() {
            first_line(raw_body)
        } else {
            raw_title.to_owned()
        };
        let body = if raw_body.is_empty() {
            title.clone()
        } else {
            raw_body.to_owned()
        };
        let title = truncate_chars(&sanitize(&title), MAX_ALERT_TITLE);
        let body = truncate_chars(&sanitize(&body), MAX_ALERT_BODY);
        let source = truncate_chars(&sanitize(self.source.as_deref().unwrap_or("api")), 40);
        let url = normalize_url(self.url.as_deref())?;
        let ttl_ms = self
            .ttl_seconds
            .map(|seconds| seconds.clamp(1, MAX_ALERT_TTL_SECONDS) * 1_000)
            .unwrap_or(DEFAULT_ALERT_TTL_MS);
        let created_at_ms = now_ms;

        Ok(Alert {
            id: uuid::Uuid::new_v4().to_string(),
            title,
            body,
            severity: self.severity,
            source,
            url,
            created_at_ms,
            expires_at_ms: created_at_ms.saturating_add(ttl_ms),
            dismissed_at_ms: None,
        })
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

/// Alert queue with expiry and a small dismissed history.
#[derive(Debug, Clone, Default)]
pub struct AlertCenter {
    queued: Vec<Alert>,
    history: Vec<Alert>,
}

impl AlertCenter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, request: AlertRequest, now_ms: u64) -> Result<Alert, AlertError> {
        let alert = request.into_alert(now_ms)?;
        self.prune(now_ms);
        if self.queued.len() >= MAX_QUEUED_ALERTS {
            let oldest = self.queued.remove(0);
            self.remember(oldest);
        }
        self.queued.push(alert.clone());
        Ok(alert)
    }

    /// Return every non-expired, non-dismissed alert, oldest first.  Expired
    /// alerts are moved into history as a side effect.
    pub fn active(&mut self, now_ms: u64) -> Vec<Alert> {
        self.prune(now_ms);
        self.queued.clone()
    }

    /// Expiry is independent of reads and never counts as a confirmation.
    pub fn prune(&mut self, now_ms: u64) {
        let expired: Vec<_> = self
            .queued
            .extract_if(.., |alert| !alert.is_active(now_ms))
            .collect();
        for alert in expired {
            self.remember(alert);
        }
    }

    pub fn dismiss(&mut self, id: &str, now_ms: u64) -> bool {
        self.dismiss_one(id, now_ms).is_some()
    }

    /// Dismiss one alert and return it, so callers can stop its ringtone.
    pub fn dismiss_one(&mut self, id: &str, now_ms: u64) -> Option<Alert> {
        self.prune(now_ms);
        if let Some(index) = self.queued.iter().position(|alert| alert.id == id) {
            let mut alert = self.queued.remove(index);
            alert.dismissed_at_ms = Some(now_ms);
            self.remember(alert.clone());
            Some(alert)
        } else {
            None
        }
    }

    pub fn dismiss_oldest(&mut self, now_ms: u64) -> Option<Alert> {
        self.prune(now_ms);
        if self.queued.is_empty() {
            return None;
        }
        let mut alert = self.queued.remove(0);
        alert.dismissed_at_ms = Some(now_ms);
        self.remember(alert.clone());
        Some(alert)
    }

    pub fn clear(&mut self, now_ms: u64) -> usize {
        self.take_all(now_ms).len()
    }

    /// Dismiss every queued alert and return them, so callers can stop their
    /// ringtones.
    pub fn take_all(&mut self, now_ms: u64) -> Vec<Alert> {
        self.prune(now_ms);
        let drained = std::mem::take(&mut self.queued);
        let mut dismissed = Vec::with_capacity(drained.len());
        for mut alert in drained {
            alert.dismissed_at_ms = Some(now_ms);
            self.remember(alert.clone());
            dismissed.push(alert);
        }
        dismissed
    }

    pub fn history(&self) -> &[Alert] {
        &self.history
    }

    pub fn queued_count(&self) -> usize {
        self.queued.len()
    }

    fn remember(&mut self, alert: Alert) {
        self.history.push(alert);
        if self.history.len() > MAX_HISTORY {
            let excess = self.history.len() - MAX_HISTORY;
            self.history.drain(0..excess);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AlertError {
    #[error("alert must have a title or body")]
    Empty,
    #[error("alert url must be an absolute http:// or https:// URL")]
    InvalidUrl,
}

fn sanitize(value: &str) -> String {
    value
        .chars()
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
        .collect()
}

fn normalize_url(raw: Option<&str>) -> Result<Option<String>, AlertError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let mut url = sanitize(raw).trim().to_owned();
    if url.is_empty() {
        return Ok(None);
    }
    if url.chars().count() > MAX_ALERT_URL || url.chars().any(char::is_whitespace) {
        return Err(AlertError::InvalidUrl);
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(AlertError::InvalidUrl);
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(AlertError::InvalidUrl);
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.starts_with(':') {
        return Err(AlertError::InvalidUrl);
    }
    // Both platform launchers require a lowercase scheme. Preserve the rest verbatim.
    let scheme_len = scheme.len();
    url[..scheme_len].make_ascii_lowercase();
    Ok(Some(url))
}

fn first_line(value: &str) -> String {
    value.lines().next().unwrap_or(value).trim().to_owned()
}

fn truncate_chars(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_owned();
    }
    let mut truncated: String = value.chars().take(max.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_uses_body_as_title_fallback() {
        let request = AlertRequest {
            body: "Build finished\nall green".into(),
            ..Default::default()
        };
        let alert = request.into_alert(1_000).unwrap();
        assert_eq!(alert.title, "Build finished");
        assert_eq!(alert.body, "Build finished\nall green");
        assert_eq!(alert.source, "api");
        assert!(alert.is_active(2_000));
    }

    #[test]
    fn empty_request_is_rejected() {
        assert_eq!(
            AlertRequest::default().into_alert(0).unwrap_err(),
            AlertError::Empty
        );
    }

    #[test]
    fn ttl_is_clamped() {
        let alert = AlertRequest {
            title: "hi".into(),
            ttl_seconds: Some(0),
            ..Default::default()
        }
        .into_alert(0)
        .unwrap();
        assert_eq!(alert.expires_at_ms, 1_000);
    }

    #[test]
    fn text_is_trimmed_and_control_chars_removed() {
        let alert = AlertRequest {
            title: "  hello\u{0007} world  ".to_string(),
            body: "x".repeat(2_000),
            ..Default::default()
        }
        .into_alert(0)
        .unwrap();
        assert_eq!(alert.title, "hello world");
        assert_eq!(alert.body.chars().count(), MAX_ALERT_BODY);
        assert!(alert.body.ends_with('…'));
    }

    #[test]
    fn center_expires_and_dismisses_without_leaking_queue() {
        let mut center = AlertCenter::new();
        let first = center.push(AlertRequest::info("one", "a"), 0).unwrap();
        let second = center.push(AlertRequest::info("two", "b"), 0).unwrap();
        assert_eq!(center.active(10).len(), 2);
        assert!(center.dismiss(&first.id, 20));
        let active = center.active(30);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, second.id);
        assert_eq!(center.active(30_000).len(), 0);
        assert_eq!(center.history().len(), 2);
    }

    #[test]
    fn dismissals_skip_expired_entries_without_a_prior_read() {
        let mut center = AlertCenter::new();
        let short = center
            .push(
                AlertRequest {
                    ttl_seconds: Some(1),
                    ..AlertRequest::info("short", "")
                },
                0,
            )
            .unwrap();
        let live = center.push(AlertRequest::info("live", ""), 1).unwrap();
        let mut by_id = center.clone();
        assert!(by_id.dismiss_one(&short.id, 1_000).is_none());
        assert_eq!(center.clone().clear(1_000), 1);
        assert_eq!(center.dismiss_oldest(1_000).unwrap().id, live.id);
        assert_eq!(center.history()[0].dismissed_at_ms, None);
        assert_eq!(center.history()[1].dismissed_at_ms, Some(1_000));
    }

    #[test]
    fn expired_entries_never_evict_live_alerts() {
        let mut center = AlertCenter::new();
        let live = center.push(AlertRequest::info("live", ""), 0).unwrap();
        for _ in 1..MAX_QUEUED_ALERTS {
            center
                .push(
                    AlertRequest {
                        ttl_seconds: Some(1),
                        ..AlertRequest::info("short", "")
                    },
                    0,
                )
                .unwrap();
        }
        center.push(AlertRequest::info("new", ""), 1_001).unwrap();
        assert_eq!(center.queued_count(), 2);
        assert_eq!(center.active(1_001)[0].id, live.id);
    }

    #[test]
    fn queue_is_bounded() {
        let mut center = AlertCenter::new();
        for i in 0..(MAX_QUEUED_ALERTS + 5) {
            center
                .push(AlertRequest::info(format!("alert {i}"), "body"), 0)
                .unwrap();
        }
        assert_eq!(center.queued_count(), MAX_QUEUED_ALERTS);
        assert!(center.history().len() >= 5);
    }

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
    fn remaining_fraction_moves_towards_zero() {
        let alert = AlertRequest {
            title: "hi".into(),
            ttl_seconds: Some(10),
            ..Default::default()
        }
        .into_alert(0)
        .unwrap();
        assert!((alert.remaining_fraction(0) - 1.0).abs() < f32::EPSILON);
        assert!((alert.remaining_fraction(5_000) - 0.5).abs() < 0.001);
        assert_eq!(alert.remaining_fraction(20_000), 0.0);
    }

    #[test]
    fn url_is_optional_and_validated() {
        let alert = AlertRequest {
            body: "Build done".into(),
            url: Some("  HtTpS://ci.example.com/Builds/42?ok=1#Comment  ".into()),
            ..Default::default()
        }
        .into_alert(0)
        .unwrap();
        assert_eq!(
            alert.url.as_deref(),
            Some("https://ci.example.com/Builds/42?ok=1#Comment")
        );

        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://",
            "https://example.com/has space",
            "example.com",
        ] {
            let request = AlertRequest {
                body: "Build done".into(),
                url: Some(url.into()),
                ..Default::default()
            };
            assert_eq!(request.into_alert(0).unwrap_err(), AlertError::InvalidUrl);
        }
    }

    #[test]
    fn blank_url_becomes_none() {
        let alert = AlertRequest {
            body: "Build done".into(),
            url: Some("   ".into()),
            ..Default::default()
        }
        .into_alert(0)
        .unwrap();
        assert_eq!(alert.url, None);
    }

    #[test]
    fn alert_json_accepts_message_alias() {
        let request: AlertRequest =
            serde_json::from_str(r#"{"message":"Build done","severity":"success"}"#).unwrap();
        assert_eq!(request.body, "Build done");
        assert_eq!(request.severity, Severity::Success);
    }
}

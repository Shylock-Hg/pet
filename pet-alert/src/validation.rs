use crate::{
    Alert, AlertRequest, DEFAULT_ALERT_TTL_MS, MAX_ALERT_BODY, MAX_ALERT_TITLE, MAX_ALERT_URL,
};

const MAX_ALERT_TTL_SECONDS: u64 = 24 * 3_600;

impl AlertRequest {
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
}

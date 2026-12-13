use pet_alert::{Alert, AlertError, AlertRequest};

const MAX_QUEUED_ALERTS: usize = 32;
const MAX_HISTORY: usize = 64;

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

#[cfg(test)]
mod tests {
    use super::*;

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
}

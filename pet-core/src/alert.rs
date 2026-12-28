use pet_alert::{Alert, AlertError, AlertRequest};

const MAX_QUEUED_ALERTS: usize = 32;
const MAX_HISTORY: usize = 64;

#[derive(Debug, Clone)]
struct QueuedAlert {
    alert: Alert,
    // The renderer measures age and fade against display time, but the API
    // and history must keep the original receipt timestamp.
    display_start_ms: u64,
}

/// Alert queue with expiry and a small dismissed history.
#[derive(Debug, Clone, Default)]
pub struct AlertCenter {
    queued: Vec<QueuedAlert>,
    history: Vec<Alert>,
    paused_at_ms: Option<u64>,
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
            self.remember(oldest.alert);
        }
        self.queued.push(QueuedAlert {
            alert: alert.clone(),
            display_start_ms: now_ms,
        });
        Ok(alert)
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at_ms.is_some()
    }

    pub fn set_paused(&mut self, paused: bool, now_ms: u64) {
        if self.is_paused() != paused {
            // Expire stale entries before pausing, or account for the last
            // stretch of paused time before resuming.
            self.prune(now_ms);
            self.paused_at_ms = paused.then_some(now_ms);
        }
    }

    /// The API can still list and dismiss pending alerts during a pause.
    pub fn active(&mut self, now_ms: u64) -> Vec<Alert> {
        self.prune(now_ms);
        self.queued
            .iter()
            .map(|entry| entry.alert.clone())
            .collect()
    }

    /// Display only: exclude paused time from the bubble fade and animation.
    pub fn for_display(&mut self, now_ms: u64) -> Vec<Alert> {
        if self.is_paused() {
            return Vec::new();
        }
        self.prune(now_ms);
        self.queued
            .iter()
            .map(|entry| Alert {
                created_at_ms: entry.display_start_ms,
                ..entry.alert.clone()
            })
            .collect()
    }

    /// Expiry is independent of reads and never counts as a confirmation.
    pub fn prune(&mut self, now_ms: u64) {
        if let Some(paused_at) = &mut self.paused_at_ms {
            // Requests take timestamps before acquiring the queue lock, so
            // time can move backwards. Preserve both the age and remaining
            // TTL at the previous pause time when projecting deadlines.
            for entry in &mut self.queued {
                let age = paused_at.saturating_sub(entry.display_start_ms);
                let remaining = entry.alert.expires_at_ms.saturating_sub(*paused_at);
                entry.display_start_ms = now_ms.saturating_sub(age);
                entry.alert.expires_at_ms = now_ms.saturating_add(remaining);
            }
            *paused_at = now_ms;
            return;
        }
        let expired: Vec<_> = self
            .queued
            .extract_if(.., |entry| !entry.alert.is_active(now_ms))
            .collect();
        for entry in expired {
            self.remember(entry.alert);
        }
    }

    pub fn dismiss(&mut self, id: &str, now_ms: u64) -> bool {
        self.dismiss_one(id, now_ms).is_some()
    }

    /// Dismiss one alert and return it, so callers can stop its ringtone.
    pub fn dismiss_one(&mut self, id: &str, now_ms: u64) -> Option<Alert> {
        self.prune(now_ms);
        if let Some(index) = self.queued.iter().position(|entry| entry.alert.id == id) {
            let mut alert = self.queued.remove(index).alert;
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
        let mut alert = self.queued.remove(0).alert;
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
        for entry in drained {
            let mut alert = entry.alert;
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

    fn short_alert(title: &str) -> AlertRequest {
        AlertRequest {
            ttl_seconds: Some(1),
            ..AlertRequest::info(title, "")
        }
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
    fn pause_freezes_remaining_time_and_preserves_receipt_times() {
        let mut center = AlertCenter::new();
        let expired = center.push(short_alert("expired"), 0).unwrap();
        let first = center.push(short_alert("first"), 500).unwrap();
        center.set_paused(true, 1_000);
        let second = center.push(short_alert("second"), 60_000).unwrap();
        assert!(center.for_display(90_000).is_empty());
        let pending = center.active(120_000);
        assert_eq!(pending[0].expires_at_ms, 120_500);
        assert_eq!(pending[1].expires_at_ms, 121_000);
        assert_eq!(center.history().len(), 1);
        assert_eq!(center.history()[0].id, expired.id);

        center.set_paused(false, 180_000);
        let shown = center.for_display(180_000);
        assert_eq!(shown[0].id, first.id);
        assert_eq!(shown[0].remaining_fraction(180_000), 0.5);
        assert_eq!(shown[1].id, second.id);
        assert_eq!(shown[1].age_ms(180_000), 0);
        assert_eq!(shown[1].remaining_fraction(180_000), 1.0);

        center.set_paused(true, 180_250);
        center.set_paused(false, 200_000);
        assert_eq!(center.active(200_249).len(), 2);
        assert_eq!(center.active(200_250)[0].id, second.id);
        assert!(center.active(200_750).is_empty());
        assert_eq!(center.history()[1].created_at_ms, first.created_at_ms);
        assert_eq!(center.history()[2].created_at_ms, second.created_at_ms);
    }

    #[test]
    fn out_of_order_requests_preserve_paused_display_time() {
        let mut center = AlertCenter::new();
        center.push(short_alert("visible"), 500).unwrap();
        center.set_paused(true, 1_000);

        // HTTP requests timestamped before taking the lock can arrive after
        // a later snapshot, as can the desktop's resume action.
        center.active(5_000);
        let pending = center.push(short_alert("pending"), 3_000).unwrap();
        let listed = center.active(6_000);
        assert_eq!(listed[0].expires_at_ms, 6_500);
        assert_eq!(listed[1].created_at_ms, pending.created_at_ms);
        assert_eq!(listed[1].expires_at_ms, 7_000);

        center.set_paused(false, 5_500);
        let shown = center.for_display(5_500);
        assert_eq!(shown[0].age_ms(5_500), 500);
        assert_eq!(shown[0].expires_at_ms, 6_000);
        assert_eq!(shown[1].age_ms(5_500), 0);
        assert_eq!(shown[1].expires_at_ms, 6_500);
    }

    #[test]
    fn dismissals_skip_expired_entries_without_a_prior_read() {
        let mut center = AlertCenter::new();
        let short = center.push(short_alert("short"), 0).unwrap();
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
            center.push(short_alert("short"), 0).unwrap();
        }
        center.push(AlertRequest::info("new", ""), 1_001).unwrap();
        assert_eq!(center.queued_count(), 2);
        assert_eq!(center.active(1_001)[0].id, live.id);
    }

    #[test]
    fn queue_is_bounded_even_when_paused() {
        for paused in [false, true] {
            let mut center = AlertCenter::new();
            center.set_paused(paused, 0);
            for i in 0..(MAX_QUEUED_ALERTS + 5) {
                center
                    .push(AlertRequest::info(format!("alert {i}"), "body"), 0)
                    .unwrap();
            }
            assert_eq!(center.queued_count(), MAX_QUEUED_ALERTS);
            assert_eq!(center.history().len(), 5);
            assert_eq!(center.dismiss_oldest(1).unwrap().title, "alert 5");
            assert_eq!(center.clear(2), MAX_QUEUED_ALERTS - 1);
            center.set_paused(false, 3);
            assert!(center.for_display(3).is_empty());
        }
    }
}

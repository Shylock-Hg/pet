use pet_alert::{Alert, AlertError, AlertRequest};

const MAX_QUEUED_ALERTS: usize = 32;
const MAX_HISTORY: usize = 64;

#[derive(Debug, Clone)]
struct QueuedAlert {
    alert: Alert,
    // The renderer measures age and fade against display time, but the API
    // and history must keep the original receipt timestamp.
    display_start_ms: u64,
    delivery: Delivery,
}

#[derive(Debug, Clone, Copy)]
enum Delivery {
    Live,
    Held(u64),
    Resumed,
}

impl QueuedAlert {
    fn resume(&mut self, now_ms: u64) {
        if let Delivery::Held(held_at) = self.delivery {
            // A stale timestamp must never start a turn before it was held.
            let now_ms = now_ms.max(held_at);
            let age = held_at.saturating_sub(self.display_start_ms);
            let remaining = self.alert.expires_at_ms.saturating_sub(held_at);
            self.display_start_ms = now_ms.saturating_sub(age);
            self.alert.expires_at_ms = now_ms.saturating_add(remaining);
            self.delivery = Delivery::Resumed;
        }
    }

    fn into_alert(mut self, now_ms: u64) -> Alert {
        self.resume(now_ms);
        self.alert
    }
}

/// Alert queue with expiry and a small dismissed history.
#[derive(Debug, Clone, Default)]
pub struct AlertCenter {
    queued: Vec<QueuedAlert>,
    history: Vec<Alert>,
    paused: bool,
    // A delayed dismissal or eviction cannot start the next bubble before
    // the last time we observed the queue running.
    last_active_ms: u64,
}

impl AlertCenter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, request: AlertRequest, now_ms: u64) -> Result<Alert, AlertError> {
        let alert = request.into_alert(now_ms)?;
        self.prune(now_ms);
        if self.queued.len() >= MAX_QUEUED_ALERTS {
            let oldest = self.remove(0, now_ms.max(self.last_active_ms));
            self.remember(oldest);
        }
        self.queued.push(QueuedAlert {
            alert: alert.clone(),
            display_start_ms: now_ms,
            delivery: if self.paused {
                Delivery::Held(now_ms)
            } else {
                Delivery::Live
            },
        });
        Ok(alert)
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn set_paused(&mut self, paused: bool, now_ms: u64) {
        if self.paused == paused {
            return;
        }
        if paused {
            self.prune(now_ms);
            for entry in &mut self.queued {
                if !matches!(entry.delivery, Delivery::Held(_)) {
                    entry.delivery = Delivery::Held(now_ms);
                }
            }
        } else {
            self.last_active_ms = now_ms;
            if let Some(first) = self.queued.first_mut() {
                first.resume(now_ms);
            }
        }
        self.paused = paused;
    }

    /// After pruning, identify a pending bubble that has reached the front.
    /// Live alerts already triggered their notification on arrival.
    pub fn resumed_front(&self) -> Option<&Alert> {
        let first = self.queued.first()?;
        matches!(first.delivery, Delivery::Resumed).then_some(&first.alert)
    }

    fn remove(&mut self, index: usize, now_ms: u64) -> Alert {
        let removed = self.queued.remove(index);
        if index == 0 && !self.paused {
            if let Some(next) = self.queued.first_mut() {
                next.resume(now_ms);
            }
        }
        removed.into_alert(now_ms)
    }

    /// The API can still list and dismiss pending alerts during a pause.
    pub fn active(&mut self, now_ms: u64) -> Vec<Alert> {
        self.prune(now_ms);
        self.queued
            .iter()
            // Project deadlines on copies so even out-of-order requests
            // cannot advance the clocks of waiting alerts.
            .cloned()
            .map(|entry| entry.into_alert(now_ms))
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
            .cloned()
            .map(|mut entry| {
                entry.resume(now_ms);
                entry.alert.created_at_ms = entry.display_start_ms;
                entry.alert
            })
            .collect()
    }

    /// Expiry is independent of reads and never counts as a confirmation.
    pub fn prune(&mut self, now_ms: u64) {
        if self.paused {
            return;
        }
        self.last_active_ms = self.last_active_ms.max(now_ms);
        // Advance from each actual deadline, even across a gap in polling.
        while let Some(first) = self.queued.first() {
            if first.alert.is_active(now_ms) {
                break;
            }
            let expired = self.remove(0, first.alert.expires_at_ms);
            self.remember(expired);
        }
        // Alerts sent while enabled retain their independent deadlines.
        let expired: Vec<_> = self
            .queued
            .extract_if(.., |entry| {
                !matches!(entry.delivery, Delivery::Held(_)) && !entry.alert.is_active(now_ms)
            })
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
        let index = self.queued.iter().position(|entry| entry.alert.id == id)?;
        Some(self.dismiss_at(index, now_ms))
    }

    /// Only a click on the current bubble may dismiss it and open its link.
    pub fn dismiss_visible(&mut self, id: &str, now_ms: u64) -> Option<Alert> {
        self.prune(now_ms);
        if self.paused || self.queued.first()?.alert.id != id {
            return None;
        }
        Some(self.dismiss_at(0, now_ms))
    }

    pub fn dismiss_oldest(&mut self, now_ms: u64) -> Option<Alert> {
        self.prune(now_ms);
        if self.queued.is_empty() {
            None
        } else {
            Some(self.dismiss_at(0, now_ms))
        }
    }

    fn dismiss_at(&mut self, index: usize, now_ms: u64) -> Alert {
        let now_ms = now_ms.max(self.last_active_ms);
        let mut alert = self.remove(index, now_ms);
        alert.dismissed_at_ms = Some(now_ms);
        self.remember(alert.clone());
        alert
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
            let mut alert = entry.into_alert(now_ms);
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
        assert_eq!(center.for_display(200_750)[0].age_ms(200_750), 500);
        assert!(center.active(201_250).is_empty());
        assert_eq!(center.history()[1].created_at_ms, first.created_at_ms);
        assert_eq!(center.history()[2].created_at_ms, second.created_at_ms);
    }

    #[test]
    fn resumed_alerts_get_a_turn_even_when_nobody_clicks() {
        let mut center = AlertCenter::new();
        center.set_paused(true, 0);
        for title in ["one", "two", "three"] {
            center.push(short_alert(title), 100).unwrap();
        }
        center.set_paused(false, 10_000);
        let mut unread = center.clone();
        for (time, title) in [(10_000, "one"), (11_000, "two"), (12_000, "three")] {
            let shown = center.for_display(time);
            assert_eq!(shown.first().map(|a| a.title.as_str()), Some(title));
            assert_eq!(shown[0].age_ms(time), 0);
            assert_eq!(shown[0].expires_at_ms, time + 1_000);
        }
        assert!(center.active(13_000).is_empty());
        assert!(unread.active(13_000).is_empty());
        assert_eq!(unread.history().len(), 3);
        for (entry, deadline) in unread.history().iter().zip([11_000, 12_000, 13_000]) {
            assert_eq!(entry.expires_at_ms, deadline);
            assert_eq!(entry.created_at_ms, 100);
            assert!(entry.dismissed_at_ms.is_none());
        }
    }

    #[test]
    fn dismissing_or_evicting_the_front_starts_the_next_held_timer() {
        let mut center = AlertCenter::new();
        center.set_paused(true, 0);
        for _ in 0..MAX_QUEUED_ALERTS {
            center.push(short_alert("held"), 0).unwrap();
        }
        center.set_paused(false, 10_000);
        // An enabled arrival evicts the front and retains its own deadline.
        let live = center.push(short_alert("live"), 10_500).unwrap();
        let second = center.dismiss_oldest(10_750).unwrap();
        assert_eq!(second.expires_at_ms, 11_500);
        let shown = center.for_display(11_500);
        assert_eq!(shown.len(), MAX_QUEUED_ALERTS - 2);
        assert_eq!(shown[0].age_ms(11_500), 750);
        assert_eq!(center.history().last().unwrap().id, live.id);
        assert!(center.dismiss_visible(&shown[1].id, 11_500).is_none());
        assert!(center.dismiss(&shown[1].id, 11_500));
        assert!(center.dismiss_visible(&shown[0].id, 11_500).is_some());
        let next = center.for_display(11_500);
        assert_eq!(next[0].id, shown[2].id);
        assert_eq!(next[0].expires_at_ms, 12_500);
    }

    #[test]
    fn delayed_eviction_preserves_the_next_turn_and_natural_expiry() {
        let mut center = AlertCenter::new();
        center.set_paused(true, 0);
        for _ in 0..MAX_QUEUED_ALERTS {
            center.push(short_alert("held"), 0).unwrap();
        }
        center.set_paused(false, 10_000);
        let before = center.for_display(10_500);
        center.push(AlertRequest::info("late", ""), 8_900).unwrap();
        let shown = center.for_display(10_501);
        assert_eq!(shown[0].id, before[1].id);
        assert_eq!(shown[0].created_at_ms, 10_500);
        assert_eq!(shown[0].expires_at_ms, 11_500);

        let next = center.for_display(11_750);
        assert_eq!(next[0].id, before[2].id);
        assert_eq!(next[0].created_at_ms, 11_500);
        assert_eq!(next[0].expires_at_ms, 12_500);
    }

    #[test]
    fn a_stale_resume_time_cannot_predate_a_pending_alert() {
        let mut center = AlertCenter::new();
        center.set_paused(true, 0);
        center.push(short_alert("pending"), 10_000).unwrap();
        center.set_paused(false, 8_900);
        let shown = center.for_display(10_001);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].created_at_ms, 10_000);
        assert_eq!(shown[0].expires_at_ms, 11_000);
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

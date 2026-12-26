//! Keep presses queued during a redraw from acting on the next bubble or pet.

use super::{cancel_frame, App};
use pet_render::AlertTarget;
use smithay_client_toolkit::{
    dispatch2::Dispatch2,
    reexports::{
        client::{
            globals::GlobalList,
            protocol::{wl_callback, wl_surface::WlSurface},
            Connection, QueueHandle,
        },
        protocols::wp::presentation_time::client::{wp_presentation, wp_presentation_feedback},
    },
};

#[derive(Default)]
pub(super) struct AlertInput {
    presentation: Option<wp_presentation::WpPresentation>,
    fallback: Option<wl_callback::WlCallback>,
    target: Option<AlertTarget>,
    generation: u64,
    phase: Phase,
}

#[derive(Default, PartialEq)]
enum Phase {
    Waiting,
    Draining,
    #[default]
    Ready,
}

impl AlertInput {
    pub fn new(globals: &GlobalList, qh: &QueueHandle<App>) -> Self {
        Self {
            presentation: globals.bind(qh, 1..=1, Clock).ok(),
            ..Self::default()
        }
    }

    /// A removed surface cannot send feedback for a replacement frame.
    /// Invalidate outstanding callbacks and let the next surface start fresh.
    pub fn surface_removed(&mut self) {
        cancel_frame(&mut self.fallback);
        if self.target.take().is_some() || self.pending() {
            self.generation = self.generation.wrapping_add(1);
            self.phase = Phase::Ready;
        }
    }

    fn update(&mut self, target: Option<AlertTarget>) {
        if self.target.as_ref().map(|t| &t.id) != target.as_ref().map(|t| &t.id) {
            self.generation = self.generation.wrapping_add(1);
            self.phase = Phase::Waiting;
        }
        self.target = target;
    }

    /// Request feedback on the surface that actually contains the bubble,
    /// before committing its buffer. The toplevel frame callback can be for
    /// an older frame and, with xdg-shell, a different surface altogether.
    pub fn submit(
        &mut self,
        target: Option<AlertTarget>,
        surface: &WlSurface,
        qh: &QueueHandle<App>,
    ) {
        self.update(target);
        // Removing the last bubble exposes the pet to the same queued press.
        // A transition to None needs feedback just like a new alert ID.
        if self.phase != Phase::Waiting {
            return;
        }
        let commit = Commit {
            generation: self.generation,
        };
        if let Some(presentation) = &self.presentation {
            // A newer buffer may supersede this one. Only Presented counts.
            presentation.feedback(surface, qh, commit);
        } else if self.fallback.is_none() {
            // Without wp_presentation, wait through two repaints. A compositor
            // can send the first frame callback before displaying the buffer.
            self.fallback = Some(surface.frame(qh, Frame(commit, Some(surface.clone()))));
        }
    }

    fn presented(&mut self, commit: Commit) -> bool {
        if self.generation != commit.generation || self.phase != Phase::Waiting {
            return false;
        }
        self.phase = Phase::Draining;
        true
    }

    fn drained(&mut self, commit: Commit) {
        if self.generation == commit.generation && self.phase == Phase::Draining {
            self.phase = Phase::Ready;
        }
    }

    pub fn pending(&self) -> bool {
        self.phase != Phase::Ready
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<&str> {
        self.target
            .as_ref()
            .filter(|target| self.phase == Phase::Ready && target.contains(x, y))
            .map(|target| target.id.as_str())
    }
}

struct Clock;

impl Dispatch2<wp_presentation::WpPresentation, App> for Clock {
    fn event(
        &self,
        _: &mut App,
        _: &wp_presentation::WpPresentation,
        _: wp_presentation::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        // Pointer and presentation timestamps need not share a clock.
    }
}

#[derive(Clone, Copy)]
struct Commit {
    generation: u64,
}

impl Commit {
    fn presented(self, app: &mut App, conn: &Connection, qh: &QueueHandle<App>) {
        if app.alert_input.presented(self) {
            // Drain input already queued on this connection before arming.
            conn.display().sync(qh, self);
        }
    }
}

impl Dispatch2<wp_presentation_feedback::WpPresentationFeedback, App> for Commit {
    fn event(
        &self,
        app: &mut App,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        conn: &Connection,
        qh: &QueueHandle<App>,
    ) {
        if matches!(event, wp_presentation_feedback::Event::Presented { .. }) {
            self.presented(app, conn, qh);
        }
    }
}

struct Frame(Commit, Option<WlSurface>);

impl Dispatch2<wl_callback::WlCallback, App> for Frame {
    fn event(
        &self,
        app: &mut App,
        callback: &wl_callback::WlCallback,
        _: wl_callback::Event,
        conn: &Connection,
        qh: &QueueHandle<App>,
    ) {
        let Frame(commit, surface) = self;
        if app.alert_input.fallback.as_ref() != Some(callback) {
            return;
        }
        app.alert_input.fallback = None;
        if commit.generation != app.alert_input.generation {
            // The bubble changed while callbacks were withheld. Start both
            // repaints for the latest target on the next commit.
            app.request_controls_draw();
            return;
        }
        if let Some(surface) = surface {
            app.alert_input.fallback = Some(surface.frame(qh, Frame(*commit, None)));
            app.request_controls_draw();
        } else {
            commit.presented(app, conn, qh);
        }
    }
}

impl Dispatch2<wl_callback::WlCallback, App> for Commit {
    fn event(
        &self,
        app: &mut App,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        app.alert_input.drained(*self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pet_core::AlertRequest;
    use pet_render::{Renderer, Scene};
    use pet_server::Service;

    #[test]
    fn pet_clicks_wait_for_the_last_bubble_to_disappear_but_not_at_startup() {
        let mut input = AlertInput::default();
        input.update(None);
        assert!(!input.pending());

        let renderer = Renderer::new(1.0).unwrap();
        let alert = AlertRequest::info("A", "").into_alert(0).unwrap();
        input.update(renderer.alert_target(&Scene {
            pet: &pet_core::Pet::default_at(0),
            alerts: &[alert],
            now_ms: 500,
        }));
        let bubble = Commit {
            generation: input.generation,
        };
        assert!(input.presented(bubble));
        input.drained(bubble);

        input.update(None);
        let empty = Commit {
            generation: input.generation,
        };
        input.drained(bubble);
        assert!(input.pending());
        assert!(input.presented(empty));
        input.update(None);
        assert!(input.pending());
        input.drained(empty);
        assert!(!input.pending());
    }

    #[test]
    fn press_queued_during_redraw_does_not_open_or_dismiss_the_next_alert() {
        let service = Service::default_pet();
        let a = service.push_alert(AlertRequest::info("A", ""), 0).unwrap();
        let url = "https://example.invalid/second";
        let b = service
            .push_alert(
                AlertRequest {
                    url: Some(url.into()),
                    ..AlertRequest::info("B", "")
                },
                0,
            )
            .unwrap();
        let renderer = Renderer::new(1.0).unwrap();
        let draw = || {
            let state = service.snapshot(500);
            renderer.alert_target(&Scene {
                pet: &state.pet,
                alerts: &state.alerts,
                now_ms: 500,
            })
        };
        let click = |input: &AlertInput| {
            input
                .hit(130.0, 45.0)
                .and_then(|id| service.dismiss_active(id, 500))
        };

        let mut input = AlertInput::default();
        input.update(draw());
        let first = Commit {
            generation: input.generation,
        };
        assert!(input.presented(first));
        input.drained(first);
        assert_eq!(input.hit(130.0, 45.0), Some(a.id.as_str()));
        assert!(service.dismiss_alert(&a.id, 500));

        // A is still visible when the press arrives. Dispatch resumes after
        // B's buffer is committed, possibly alongside late feedback for A.
        let next = draw();
        input.update(next);
        let second = Commit {
            generation: input.generation,
        };
        assert!(!input.presented(first));
        input.drained(first);
        assert!(input.pending());
        assert!(click(&input).is_none());
        assert!(input.presented(second));
        assert!(click(&input).is_none());
        assert_eq!(service.snapshot(500).alerts[0].id, b.id);

        input.drained(second);
        input.update(draw()); // ordinary animation frames keep B clickable
        assert_eq!(click(&input).unwrap().url.as_deref(), Some(url));
        assert!(service.snapshot(500).alerts.is_empty());
    }
}

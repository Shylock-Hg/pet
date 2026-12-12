use pet_render::AlertTarget;

#[derive(Default)]
pub(super) struct AlertInput {
    pub target: Option<AlertTarget>,
    phase: Phase,
}

#[derive(Default)]
enum Phase {
    #[default]
    Initial,
    Waiting,
    ReadyAfter(i64),
}

impl AlertInput {
    /// softbuffer posts to the native window's buffer queue. Allow another
    /// frame after every target change, including the last bubble disappearing.
    /// Only an empty screen at startup has no previous target to guard against.
    pub fn posted(&mut self, target: Option<AlertTarget>, now_ns: i64) {
        if self.target.as_ref().map(|t| &t.id) != target.as_ref().map(|t| &t.id) {
            self.phase = Phase::Waiting;
        } else if matches!(self.phase, Phase::Waiting) {
            self.phase = Phase::ReadyAfter(now_ns);
        }
        self.target = target;
    }

    pub fn accepts(&self, event_ns: i64) -> bool {
        match self.phase {
            Phase::Initial => true,
            Phase::Waiting => false,
            Phase::ReadyAfter(cutoff) => event_ns > cutoff,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pet_core::{AlertRequest, Pet};
    use pet_render::{Renderer, Scene};

    #[test]
    fn tap_queued_during_draw_cannot_activate_the_replacement() {
        let renderer = Renderer::new(1.0).unwrap();
        let pet = Pet::default_at(0);
        let target = |title: &str| {
            let mut alert = AlertRequest::info(title, "").into_alert(0).unwrap();
            alert.id = title.into();
            renderer.alert_target(&Scene {
                pet: &pet,
                alerts: &[alert],
                now_ms: 500,
            })
        };
        let mut input = AlertInput::default();
        input.posted(None, 5);
        assert!(input.accepts(6));
        input.posted(target("A"), 10);
        input.posted(target("A"), 20);
        let during_draw = 25;
        assert!(input.accepts(during_draw));
        input.posted(target("B"), 30);
        assert!(!input.accepts(during_draw));
        assert!(!input.accepts(31));
        input.posted(target("B"), 40);
        input.posted(target("B"), 50);
        assert!(!input.accepts(during_draw));
        assert!(!input.accepts(40));
        assert!(input.accepts(41));
        // A queued tap on the last bubble must not turn into a pet tap.
        input.posted(None, 60);
        assert!(!input.accepts(55));
        assert!(!input.accepts(65));
        input.posted(None, 70);
        input.posted(None, 80);
        assert!(!input.accepts(55));
        assert!(!input.accepts(70));
        assert!(input.accepts(71));
        input.posted(target("B"), 90);
        assert!(!input.accepts(85));
    }
}

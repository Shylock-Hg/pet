//! Render a deterministic preview without opening a window.
//!
//! `cargo run -p pet-render --example snapshot -- docs/screenshot.png`

use pet_core::{Action, AlertRequest, Pet, Severity};
use pet_render::{Renderer, Scene};

fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "docs/screenshot.png".to_owned());
    let now = 100_000_000;
    let mut pet = Pet::new("Mochi", now - 86_400_000);
    pet.xp = 125;
    pet.hunger = 22.0;
    pet.energy = 78.0;
    pet.happiness = 88.0;
    pet.cleanliness = 88.0;
    pet.last_tick_ms = now - 2_000;
    // Trigger the model's normal level recomputation and animation state.
    pet.apply(Action::Cuddle, now - 1_000);
    let alerts = vec![AlertRequest {
        title: "Build finished".into(),
        body: "All 42 checks passed. Your pet is proud of you!".into(),
        severity: Severity::Success,
        source: Some("ci".into()),
        url: None,
        ttl_seconds: Some(60),
    }
    .into_alert(now - 1_500)
    .expect("valid preview alert")];

    let renderer = Renderer::new(2.0).expect("renderer");
    let frame = renderer.render(&Scene {
        pet: &pet,
        alerts: &alerts,
        now_ms: now,
    });
    frame.save_png(&path).expect("write png");
    println!("wrote {path} ({}x{})", frame.width, frame.height);
}

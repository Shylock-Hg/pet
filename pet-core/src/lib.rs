//! Shared state, behaviour and wire types for the `pet` virtual pet.
//!
//! This crate deliberately contains no windowing or platform code.  Both the
//! Wayland desktop frontend and the Android frontend run the same model and the
//! same alert protocol.

mod alert;
mod model;
mod store;
mod time;

pub use alert::AlertCenter;
pub use model::{Action, Mood, Pet, Species};
pub use pet_alert::{
    Alert, AlertError, AlertRequest, Severity, DEFAULT_ALERT_TTL_MS, MAX_ALERT_BODY,
    MAX_ALERT_TITLE, MAX_ALERT_URL,
};
pub use store::{default_state_path, load_or_recover_pet, load_pet, save_pet};
pub use time::{format_age, unix_millis};

/// Default loopback address used by the alert HTTP interface.
pub const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:47831";

/// Default name displayed by a freshly created pet.
pub const DEFAULT_PET_NAME: &str = "Mochi";

//! Android frontend.
//!
//! The actual app is Android-only; on other targets this crate exposes a tiny
//! metadata function so `cargo test --workspace` still builds it.

#[cfg(any(target_os = "android", test))]
mod alert_input;
#[cfg(target_os = "android")]
mod android;

/// Android support is compiled into the `cdylib`; desktop builds just use this
/// crate as a workspace placeholder.
pub fn target() -> &'static str {
    if cfg!(target_os = "android") {
        "android"
    } else {
        "not-android"
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn target_is_reported() {
        assert!(!super::target().is_empty());
    }
}

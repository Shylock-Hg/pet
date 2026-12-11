# Architecture

```
                         ┌──────────────────────────────┐
  curl / editor hook ───▶│ pet-server HTTP (loopback)   │
                         │  alerts + pet interactions   │
                         └──────────────┬───────────────┘
                                        │ Arc<Service>, Mutex<State>
                    ┌───────────────────┴───────────────────┐
                    ▼                                       ▼
          ┌──────────────────┐                    ┌──────────────────┐
          │ pet-desktop      │                    │ petd             │
          │ native Wayland   │                    │ headless daemon  │
          │ + layer shell    │                    │ + persistence    │
          └────────┬─────────┘                    └──────────────────┘
                   │ Scene { Pet, alerts, now }
                   ▼
          ┌──────────────────┐        ┌──────────────────┐
          │ pet-render       │◀───────│ pet-android      │
          │ tiny-skia + font │        │ NativeActivity   │
          │ RGBA Frame       │        │ softbuffer       │
          └──────────────────┘        └──────────────────┘
                   ▲
          ┌────────┴─────────┐
          │ pet-core         │
          │ model + alerts   │
          │ persistence      │
          └──────────────────┘
```

## Design choices

### One model, several frontends

`pet-core` has no platform code. It owns `Pet`, `Mood`, `Action`, `Alert`,
`AlertCenter`, persistence, and time helpers. The desktop app, Android app, and
daemon all drive the same model. This is what keeps the pet's behaviour
consistent and makes the model easy to unit-test without a display server.

The model is time-driven rather than frame-driven: `Pet::tick(now_ms)` applies
elapsed-time changes and caps offline time at eight hours. Rendering only reads
a snapshot, so animation speed does not change the simulation.

### Shared software renderer

`pet-render` uses tiny-skia to draw the pet, nameplate, and alert bubble into an
RGBA8 premultiplied bitmap. It also embeds Roboto Regular/Bold and does its own
word wrapping and glyph rasterisation, so no system font or platform text API is
required.

- The Wayland frontend copies BGRA pixels into a `wl_shm` `ARGB8888` buffer.
- Android converts it to `0xAARRGGBB` words and alpha-composites it onto a
  background before handing it to `softbuffer`.

The renderer is deterministic for a given `(pet, alerts, now_ms, scale)`, which
is why `cargo run -p pet-render --example snapshot` can generate the README
image on a headless machine.

### Wayland layer shell

`pet-desktop` is a native Wayland client: `smithay-client-toolkit` provides the
`zwlr_layer_shell_v1` and `xdg-shell` bindings, `calloop` drives the event loop,
and `wayland-client` supplies the protocol objects. The rendered frame is copied
directly into a shared-memory `wl_shm` buffer, so the desktop binary needs no
GTK, Qt, Cairo, or other C toolkit. The layer surface uses
`KeyboardInteractivity::None`, so the pet never takes keyboard focus or swallows
keystrokes meant for the application underneath it. It is a passive overlay;
close it with the *Quit pet* menu entry. Pointer input is still used for clicks
and the action menu, and no keyboard or `libxkbcommon` code is linked.

If layer shell is unavailable (a compositor without the protocol, or
`--no-layer-shell`), the app falls back to a normal undecorated `xdg-shell`
window and prints a notice. The pet remains functional but cannot be guaranteed
to stay above other windows.

Dragging with the left mouse button moves the layer surface by adjusting its
bottom-right margins. The margins are clamped to the current output so the pet
cannot be dragged completely off-screen. On the `xdg-shell` fallback the client
cannot position its own toplevel, so the app hands the drag to the compositor's
interactive move request. A short press without crossing the drag threshold
remains a click and triggers the usual cuddle/feed action.

The drawing area is the whole 340×360 logical canvas. The transparent region is
still inside the layer surface, so clicks near the pet are captured by the pet
window rather than passed through. A future improvement is to set a tighter
input region for the pet/bubble shapes.

### Alert transport

The HTTP server is implemented with `std::net` rather than a web framework. It
handles one short-lived connection per request on a helper thread, parses only
what the API needs, and shuts down cleanly when its handle is dropped. This keeps
the dependency graph small and makes the interface usable from shell scripts
without installing a client library.

`pet-client` is the same tiny protocol implemented as a Rust client for
`petctl` and tests. It supports content-length and chunked responses so it can
also talk to a small proxy if needed.

### Alert sounds

`pet-audio` synthesises a mono PCM chime in Rust; no sound assets need to
be installed. `Service::with_notifier` invokes a callback after a validated alert
is queued, and each frontend hands that alert to `Notifier::ring_alert`. The
notifier repeats the chime for up to 30 seconds until `Service` reports the alert
as dismissed, then fires `with_dismiss_notifier` so playback stops early. It
throttles bursts and plays on a background thread, so neither the Wayland event
loop nor the HTTP request thread waits for audio.

Linux playback uses the `alsa` crate to write PCM to the system ALSA library;
no player executable is spawned. Android opens an AAudio output stream directly
through the NDK. The feature can be disabled with `PET_SOUND=0` or `--no-sound`,
which is useful for headless deployments without an audio server.

### Alert links

Alerts may carry an optional `url`. The core validates that it is an absolute
`http://` or `https://` URL, so frontends never hand arbitrary schemes to the
desktop or platform URL handler. `pet-render` exposes the rendered bubble
bounds, draws the link row, and uses the same geometry for pointer hit-testing.

The Wayland frontend opens links with the first available standard opener
(`xdg-open`, `gio open`, or `sensible-browser`) and then dismisses the alert.
Android launches the system browser through an `ACTION_VIEW` `Intent` on the
Java main thread; the existing JNI dependency is used directly and no Kotlin or
Java source is added. A click without a URL keeps the original dismiss-only
behaviour.

### Persistence

State is one JSON file. Writes go to a temporary sibling and are atomically
renamed, so a crash cannot leave a half-written pet. `petd` saves every five
seconds and on Ctrl-C; the desktop app saves every 30 seconds and on exit.
Android uses its internal data directory and saves on lifecycle events. A missing
state file starts a fresh pet; a corrupt one is reported and replaced with a
fresh pet rather than preventing startup.

### Android

The Android frontend is a `cdylib` with the `android-activity` crate and the
`native-activity` feature. Android loads it via the manifest's
`android.app.lib_name` metadata. There is no Java/Kotlin source in the project.
`softbuffer` writes directly to the NDK native window; the shared renderer is
centred over a software gradient background.

The current Android activity is full-screen. A real system overlay requires a
foreground service and `TYPE_APPLICATION_OVERLAY` window managed through JNI;
the manifest already declares `SYSTEM_ALERT_WINDOW` and the shared HTTP/render
layers are ready for that next step.

## Testing strategy

- `pet-core`: time simulation, clamping, moods, levels, action aliases, alert
  validation/expiry/queue bounds, URL validation, persistence round-trips.
- `pet-render`: dimensions, scale validation, transparency, deterministic
  frames, alert changes, link rows and hit-testing, long-text wrapping, every
  species/severity.
- `pet-server`: real loopback HTTP requests for health, create/list/dismiss,
  plain text, bare JSON, form links, URL rejection, interactions, auth, error
  paths, and alert notifiers.
- `pet-audio`: deterministic chime synthesis, volume scaling, repeated
  unconfirmed ringtones, cancellation, native playback bindings, and
  silent/disabled notifier behaviour.
- `pet-client`: end-to-end client against an ephemeral server.
- Manual/smoke: desktop app under Xvfb, Android `cargo check` for the target,
  and `petd` + `petctl` end-to-end including persistence on Ctrl-C.

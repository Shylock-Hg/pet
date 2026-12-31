# pet

A small desktop virtual pet written in Rust. It lives on a Wayland desktop in
a transparent, always-on-top `wlr-layer-shell` surface, reacts to clicks, and can
show alerts sent by any local program over a tiny HTTP API.

[Watch the 40-second demo on Bilibili](https://www.bilibili.com/video/BV1rCUxzUEsM/)
(in Chinese) · [跟着视频试一试](docs/intro.zh-CN.md)

![The pet showing a build-finished alert](https://forgejo.shylockhg.me/api/packages/shylock/generic/pet-gpt-animations/gpt-2/preview.gif)

## What works today

- **Wayland-first Linux desktop app** — transparent layer-shell overlay anchored
  to the bottom-right corner, with a graceful undecorated-window fallback on
  compositors without layer-shell support.
- **A real little pet** — mood, hunger, energy, happiness, cleanliness, levels,
  and passive time-based simulation. The bundled GPT animation pack gives it an
  idle loop, sleeping, feeding, playing, cuddling, dancing, cleaning, waking,
  grumpy, and alert-reaction animations. Drag it with the left mouse button to
  move it anywhere on the screen.
- **Alerts with an interface** — `POST` JSON/plain-text/form data to the local
  API; alerts appear as a speech bubble, play a severity-specific chime, and can
  be dismissed by clicking, `petctl`, or `DELETE`. An optional `url` turns the
  bubble into a link that opens in the browser when clicked.
- **CLI + headless daemon** — `petctl` for scripts and terminals, and `petd` for a
  pet without a window.
- **Android NativeActivity frontend** — the same model and renderer packaged as
  a pure-Rust Android app, with the same loopback alert API.
- **Persistence** — state is stored as JSON under `$XDG_STATE_HOME/pet/` (or a
  path of your choice) and saved on exit and periodically.

The Linux desktop frontend is a native Wayland client built with
`smithay-client-toolkit` and `wayland-client`; it renders into a `wl_shm` buffer.
No GTK, Qt, or other C GUI toolkit is required. All pet state, behaviour, alert
handling, and pixel rendering live in Rust crates in this workspace. The Android
app has no Kotlin/Java code. The Linux audio backend uses the `alsa` crate, so
ALSA development headers are needed at build time (for example
`libasound2-dev` on Debian/Ubuntu); no external player executable is used at
runtime.

## Quick start (Linux)

Prerequisites: Rust 1.93+ and a Wayland compositor that supports
`wlr-layer-shell` (Sway, Hyprland, Wayfire, KDE Plasma, …). No GTK or other
toolkit development packages are needed. On the first build, `pet-render`'s
build script downloads the animation packs from the Forgejo generic package
registry; an offline build can use a local copy via `PET_ANIMATIONS_DIR` (see
[Animation assets](#animation-assets)).

```sh
cargo build --release -p pet-desktop
./target/release/pet-desktop
```

The default `layer-shell` feature enables the floating `wlr-layer-shell`
surface. If the compositor does not advertise the protocol, the app falls back
to a normal undecorated `xdg-shell` window and prints a notice. To build without
layer-shell support at all, or to force the fallback at runtime:

```sh
cargo build --release -p pet-desktop --no-default-features
./target/release/pet-desktop --no-layer-shell
```

If the compositor forces the overlay closed (suspend/resume, or the monitor it
was on is unplugged), the surface is recreated instead of the app exiting, so
the pet comes back on the remaining screen. Its saved position is clamped to
the new screen so it cannot come back off-screen. Only the **Quit pet** menu
entry stops it.

In another terminal:

```sh
# Send an alert
cargo run -p petctl -- alert --title "Build finished" \
  --body "All checks passed" --severity success --ttl 30 \
  --link "https://ci.example.com/builds/42"

# Or use curl directly
curl -s http://127.0.0.1:47831/v1/alerts \
  -H 'Content-Type: application/json' \
  -d '{"title":"Water break","message":"Stretch for a minute","severity":"info"}'

# Pet the cat
cargo run -p petctl -- interact cuddle
```

Drag the pet with the left mouse button to move it, click to cuddle, and
double-click to feed. Click a bubble to dismiss it, and right-click for the
[action menu](docs/action-menu.png). Use *Quit pet* to close the overlay.
It never captures keyboard input.

Choose **Disable alerts** to hide bubbles and stop ringing. A small X appears
over the pet’s mouth while alerts are paused.
`petctl alerts` still lists pending alerts and **Dismiss all alerts** clears
them. The queue holds the newest 32 alerts.

**Enable alerts** shows pending bubbles one at a time, oldest first. Each
timer resumes when its bubble reaches the front. If sound is on, the chime
starts then too. Existing alerts keep their remaining time, and alerts
received during the pause get their full display time. Alerts start enabled
each time you launch the desktop app.

### If clicking a bubble opens no tab

Clicking a linked bubble dismisses it immediately and asks the desktop to open
the URL. A successful handoff can still be followed by a browser failure.
If `findmnt` reports no mount at `$XDG_RUNTIME_DIR/doc` and `xdg-mime` reports
`com.google.Chrome.desktop` as the handler for the link's scheme, pet opens
the URL directly with `flatpak run --no-documents-portal com.google.Chrome`.
This avoids a second launch and leaves your default browser settings alone.
Chrome started this way may lack access to files shared through the document
portal. Restore the mount for normal file access.

When systemd starts pet, pet asks the user manager to run the opener in
a separate unit. This keeps pet's hardening in place while allowing Flatpak
to start. The user manager needs the graphical session environment and a
`systemd-run` version that supports `--expand-environment=no`.

If no tab opened, right-click the pet and choose **Retry last link**.
Pet checks the mount again and opens the last linked bubble you clicked in
this desktop session. It leaves current alerts alone. Check for a delayed tab
first to avoid duplicates.

To copy an earlier URL while it remains in the session history, run

```sh
petctl history | jq -r '.alerts[] | select(.url != null) | [.title, .url] | join("\t")'
```

For Flatpak Chrome on KDE, check the HTTPS handler and the document portal
in the affected desktop session. An active service alone does not confirm
that the portal is mounted. Check for a mount at `$XDG_RUNTIME_DIR/doc`,
then test Flatpak startup without opening a tab.

```sh
xdg-mime query default x-scheme-handler/https
systemctl --user is-active xdg-document-portal.service
findmnt --mountpoint "$XDG_RUNTIME_DIR/doc"
flatpak run --command=/usr/bin/true com.google.Chrome
echo "$?"
journalctl --user --since '1 minute ago' --grep='com[.]google[.]Chrome|bwrap'
```

If the mount is missing and the journal shows a `bwrap` error about
`doc/by-app/com.google.Chrome`, save work in sandboxed apps first. Restarting
the document portal can interrupt file access. Leave pet running to keep the
retry target.

```sh
systemctl --user restart xdg-document-portal.service
findmnt --mountpoint "$XDG_RUNTIME_DIR/doc"
flatpak run --command=/usr/bin/true com.google.Chrome
echo "$?"
```

Check for a `fuse.portal` mount and exit status 0. Choose **Retry last link**
once and confirm one new tab lands on the original comment, including the
`#issuecomment-…` fragment. If the mount is still missing, inspect
`journalctl --user -u xdg-document-portal.service -b` for startup errors.

#### Check which desktop build is running

For the default systemd user installation, compare all three hashes from the
repository root. The version string alone can be identical across builds.

```sh
pid=$(systemctl --user show pet-desktop.service -p MainPID --value)
sha256sum target/release/pet-desktop ~/.local/bin/pet-desktop "/proc/$pid/exe"
```

If the installed or running build is stale, save any needed links first.
Restarting pet clears the remembered link. Update the default installation
and repeat the hash check with the new PID.

```sh
cargo build --release -p pet-desktop -p petctl
./contrib/install-user.sh desktop
systemctl --user restart pet-desktop.service
```

### No desktop session?

```sh
cargo run -p petd -- --listen 127.0.0.1:47831
curl -s http://127.0.0.1:47831/health
```

`petd` prints new alerts and persists the pet while it runs. It is useful for
testing alert integrations on a server or CI machine. If stdout stalls, the
daemon buffers up to 32 log lines and drops newer lines until space is
available. Ringtone cancellation continues while the log writer is blocked.
Use `--no-state` on either Linux frontend to start a fresh pet without reading
or writing a save.
If a save cannot be read, startup stops to protect the file. Invalid JSON is
moved to a sibling file with a unique `.corrupt-…` suffix before a fresh start.

## Alert API

The listener binds to `127.0.0.1:47831` by default.

| Method | Path | Purpose |
| --- | --- | --- |
| `GET` | `/health` | liveness/version/alert count |
| `GET` | `/v1/state` | pet, mood, active alerts, server info |
| `GET` | `/v1/pet` | pet + mood |
| `GET` | `/v1/alerts` | active alerts |
| `GET` | `/v1/alerts/history` | dismissed/expired alerts |
| `POST` | `/v1/alerts` | create an alert |
| `POST` | `/v1/alerts/dismiss` | dismiss the oldest alert |
| `DELETE` | `/v1/alerts` | dismiss all alerts |
| `DELETE` | `/v1/alerts/{id}` | dismiss one alert |
| `POST` | `/v1/interact/{action}` | feed, play, cuddle, sleep, wake, clean, dance |

Aliases exist for shorter scripts: `/alert`, `/alerts`, `/state`, `/interact`.
`POST /v1/alerts` accepts:

```json
{
  "title": "Build finished",
  "body": "All 42 checks passed",
  "severity": "success",
  "source": "ci",
  "url": "https://ci.example.com/builds/42",
  "ttl_seconds": 20
}
```

- `title` and `body` are optional individually, but at least one is required.
  `message` is accepted as an alias for `body`.
- `severity` is `info` (default), `success`, `warning`, or `error`.
- `url` is an optional absolute `http://` or `https://` link. Clicking a bubble
  with a URL opens it in the browser and dismisses the alert. Other schemes are
  rejected with `422`.
- `ttl_seconds` is clamped to 1 second–24 hours; the default is 20 seconds.
- Plain text bodies and `application/x-www-form-urlencoded` bodies also work.

Set `PET_API_TOKEN` (or `--token`) to require
`Authorization: Bearer <token>` on every route except `/health`. The server
only listens on loopback by default, but CORS is enabled for convenience; use
`--no-cors` and a token if you expose it to browser pages.

See [docs/protocol.md](docs/protocol.md) for full examples and response codes.

### Rust senders

Add `pet-alert` and `serde_json` to your sender's dependencies to build the
JSON body for `POST /v1/alerts` without pulling in the pet model or HTTP client.

```toml
[dependencies]
pet-alert = { git = "https://forgejo.shylockhg.me/shylock/pet.git" }
serde_json = "1"
```

```rust
use pet_alert::{AlertRequest, Severity};

let request = AlertRequest::info("Build finished", "All tests passed")
    .with_severity(Severity::Success)
    .with_source("ci");
let body = serde_json::to_vec(&request)?;
```

## Alert sounds

New alerts ring a synthesised chime repeatedly for up to 30 seconds, or until
the alert is confirmed by dismissing it. The notes differ by severity: a
two-note chime for `info`, an ascending triad for `success`, a double beep for
`warning`, and a descending three-note phrase for `error`. Sounds are rendered
in-process as 16-bit PCM and played on a background thread, so a busy or missing
audio server never blocks the UI or the HTTP response.

Linux playback uses the `alsa` crate to write PCM to the system ALSA library; no
`paplay`, `aplay`, or other external player program is spawned. Android uses
AAudio through the NDK. Both paths work without bundled sound files or Java
code.

Disable alert sounds with `--no-sound` or `PET_SOUND=0`. `PET_SOUND_VOLUME`
accepts `0.0`–`1.0` (default `0.9`).

## Configuration

Environment variables are shared by the desktop app and daemon:

| Variable | Default | Meaning |
| --- | --- | --- |
| `PET_NAME` | `Mochi` | pet name |
| `PET_SPECIES` | `cat` | legacy `cat`, `fox`, or `slime` state value; the imported animation pack supplies the artwork |
| `PET_LISTEN` | `127.0.0.1:47831` | alert HTTP address |
| `PET_SCALE` | `1.0` | desktop render scale (`0.5`–`4.0`) |
| `PET_STATE_FILE` | XDG state path | persistent JSON file |
| `PET_API_TOKEN` | unset | optional bearer token |
| `PET_CORS` | `1` | set `0` to omit CORS headers |
| `PET_SOUND` | `1` | set `0` to disable alert chimes |
| `PET_SOUND_VOLUME` | `0.9` | chime volume, `0.0`–`1.0` |
| `PET_URL` | `http://127.0.0.1:47831` | `petctl` target |
| `PET_NO_STATE` | unset | set `1` to skip loading and saving in `petd` |

Run `pet-desktop --help`, `petd --help`, or `petctl --help` for flags.
In `petctl`, `--url` and `--token` override their respective environment
variables independently. An explicit URL still uses `PET_API_TOKEN` if set.

## Run as a systemd user service

The [`contrib/`](contrib/) directory contains user-level units for both
long-running frontends. They run as your account and need no root access.

| Unit | Starts | Use it for |
| --- | --- | --- |
| `contrib/petd.user.service` | `petd` | An always-on, headless alert daemon |
| `contrib/pet-desktop.user.service` | `pet-desktop` | The floating pet inside a graphical session |

Build and install the daemon (the default):

```sh
cargo build --release -p petd -p petctl
./contrib/install-user.sh
systemctl --user status petd
journalctl --user -u petd -f
```

For the graphical pet instead:

```sh
cargo build --release -p pet-desktop -p petctl
./contrib/install-user.sh desktop
```

The installer copies the selected binary and `petctl` to `~/.local/bin`, installs
the unit under `~/.config/systemd/user`, and creates a commented
`~/.config/pet/pet.env` from [`contrib/pet.env.example`](contrib/pet.env.example).
When `XDG_CONFIG_HOME` is set, the installer puts both the unit and the
environment file under that directory and adds a drop-in for the file path.
It enables and starts the unit; when no display is available, a desktop install
is only enabled so the next graphical login can start it.

To install the unit manually:

```sh
install -Dm755 target/release/petd ~/.local/bin/petd
install -Dm644 contrib/petd.user.service ~/.config/systemd/user/petd.service
systemctl --user daemon-reload
systemctl --user enable --now petd
```

The daemon unit is wanted by `default.target`. To keep it running after you log
out, enable lingering:

```sh
loginctl enable-linger "$USER"
```

The desktop unit starts with `graphical-session.target`. If your compositor does
not import the Wayland variables into the user manager, do that yourself once
per login:

```sh
systemctl --user import-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP
systemctl --user restart pet-desktop
```

Both units share the default loopback port and state file. Enable only one of
them, or give them separate `PET_LISTEN` and `PET_STATE_FILE` values in
`~/.config/pet/pet.env` before running both.

## Android

The Android frontend is a pure-Rust `NativeActivity` that uses the same
`pet-core`, `pet-render`, and `pet-server` crates. It renders with
`softbuffer` through the NDK native window.

```sh
rustup target add aarch64-linux-android x86_64-linux-android
cargo install cargo-ndk
# ANDROID_NDK_HOME must point at an installed NDK.
./scripts/build-android.sh aarch64-linux-android
cd android && ./gradlew assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

To deliver alerts from a host machine to the app running on a device:

```sh
adb forward tcp:47831 tcp:47831
curl -s http://127.0.0.1:47831/v1/alerts \
  -H 'Content-Type: application/json' \
  -d '{"title":"Hello from adb","body":"The Android pet is alive","url":"https://example.com"}'
```

On Android, clicking a bubble with a URL launches the default browser through
an `ACTION_VIEW` intent.

The current Android release is a full-screen immersive pet. A true
`TYPE_APPLICATION_OVERLAY` system overlay needs a foreground service, the
`SYSTEM_ALERT_WINDOW` permission, and additional JNI plumbing; the manifest
and API are prepared for that follow-up, but it is not claimed as complete yet.
The Wayland desktop app is the fully floating target today.

## Animation assets

The character animation comes from
[`hunmer/aboutme-pets`'s GPT pack](https://github.com/hunmer/aboutme-pets/tree/main/pets/gpt).
It is converted into small random-access frame packs by
`scripts/import_gpt_animations.py`. The packs are build artefacts, not source
files, so they are **not committed to git**. They are published to the Forgejo
generic package registry:

```text
https://forgejo.shylockhg.me/api/packages/shylock/generic/pet-gpt-animations/gpt-2
```

`pet-render/build.rs` looks for local packs in `pet-render/assets/gpt` or the
directory set by `PET_ANIMATIONS_DIR`. It can also download them from the
repository's package registry. If no packs are available, the app builds with
procedural artwork. The registry also serves the animated preview above.
Regenerate local `gpt-1` packs to pick up the corrected frame order. The full
packs are about 2–2.5 MB each. To regenerate or republish them, run the following
from the repository root.

```sh
python3 scripts/import_gpt_animations.py
FORGE_TOKEN=... FORGEJO_LINK_REPO=shylock/pet \
  python3 scripts/upload_gpt_animations.py
```

Linking the package to `shylock/pet` is what makes it appear on the repository
packages page; an uploaded package that is not linked only appears on the
owner's package page. The linked repository must belong to the package owner
(`FORGEJO_PACKAGE_OWNER`, `shylock` by default).

The animation assets are licensed under CC BY-NC-SA 4.0, separately from the
MIT-licensed code. See
[`pet-render/assets/gpt/NOTICE.md`](pet-render/assets/gpt/NOTICE.md) and
[`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).

## Workspace

| Crate | Responsibility |
| --- | --- |
| `pet-alert` | alert request and response types, severity, optional validation |
| `pet-core` | pet model, moods, actions, alert queue, persistence |
| `pet-audio` | alert chime synthesis + native ALSA/AAudio playback |
| `pet-render` | deterministic tiny-skia animation/alert renderer |
| `pet-server` | shared service + dependency-free HTTP API |
| `pet-client` | small HTTP client used by `petctl` |
| `pet-desktop` | native Wayland layer-shell frontend |
| `petd` | headless alert daemon |
| `petctl` | command-line control |
| `pet-android` | pure-Rust Android NativeActivity frontend |

More detail: [docs/architecture.md](docs/architecture.md).

## Development

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets
cargo test --workspace
cargo run -p pet-render --example snapshot -- docs/screenshot.png
```

Run the daemon smoke test with `cargo build -p petd -p petctl` followed by
`scripts/test_petd.sh` (requires `jq`). On Linux, `scripts/test_petd_backpressure.py`
uses Python 3.10+ and an isolated ALSA file sink to test a stalled log reader.

For a virtual KWin session, build `pet-desktop` and run
`scripts/test_xdg_edge.sh`. The script lists its prerequisites. Use `--pause-audio`
to test the layer-shell menu with an isolated ALSA output. It delays device
setup until alerts are paused, checks for silence, then verifies that resuming
starts the chime and pausing again stops repeats.

Run the script with `--service` to test the shipped desktop unit's hardening
and opener handoff with a running systemd user manager and recording launchers.
With `rust-gdb`,
run it again with `--redraw popup` and `--redraw layer` to queue
a click during an alert change on each surface. Use `--redraw dismiss` to
check that a click on the last disappearing bubble leaves a sleeping pet
undisturbed and a fresh pet click wakes it.

To work offline or after changing the imported animation set, prepare the packs
once and point the build at them:

```sh
python3 scripts/import_gpt_animations.py
PET_ANIMATIONS_DIR="$PWD/pet-render/assets/gpt" cargo test --workspace
```

The repository CI check validates the layout and whitespace only; the
self-hosted runner cannot currently provision a Rust toolchain or a Wayland
compositor. Run the commands below locally (or in CI with those dependencies)
for the full suite. The desktop frontend is smoke-tested on a Wayland machine.
To check both desktop paths:

```sh
cargo check -p pet-desktop
cargo check -p pet-desktop --no-default-features
```

For the Android target:

```sh
cargo check -p pet-android --target aarch64-linux-android
```

## License

The code is MIT. The bundled Roboto font is licensed under Apache-2.0; see
`pet-render/assets/Roboto-LICENSE.txt`. The GPT animation assets are licensed
under CC BY-NC-SA 4.0, are not part of the MIT-licensed source tree, and are
published through the package registry; see
[`pet-render/assets/gpt/NOTICE.md`](pet-render/assets/gpt/NOTICE.md).

## Publishing a release

Pushing one `vX.Y.Z` tag starts both Forgejo workflows. `Publish Android APK`
uploads a signed APK and SHA-256 checksum to **Releases**. `Publish pet-alert`
publishes the standalone crate to crates.io. Protect `v*` tags so only trusted
maintainers can create them. Configure the Actions secrets below before tagging.

1. Set `workspace.package.version` in `Cargo.toml` and refresh `Cargo.lock`.
2. Set `versionName` in [`android/app/build.gradle.kts`](android/app/build.gradle.kts)
   to the same version and increment `versionCode`.
3. Commit all three files together. Tag that commit with `v` followed by the
   shared version. For example, when both versions are `0.1.3`, run

   ```sh
   git tag v0.1.3
   git push origin v0.1.3
   ```

### Publishing Android

The APK supports Android 8.0 or later on `arm64-v8a` and `x86_64`. Keep a
secure backup of the signing key. Updates must use the same key.

| Secret | Value |
| --- | --- |
| `ANDROID_KEYSTORE_BASE64` | Base64-encoded release keystore, e.g. the output of `base64 -w 0 pet-release.jks` on Linux |
| `ANDROID_KEYSTORE_PASSWORD` | Keystore password |
| `ANDROID_KEY_ALIAS` | Signing key alias |
| `ANDROID_KEY_PASSWORD` | Signing key password (may be the same as the keystore password) |

The job checks the APK version against the tag, both native libraries and
ZIP alignment before signing. It verifies the signature before uploading
with the workflow's repository token. After downloading both files, run
`sha256sum -c pet-android-0.1.3.apk.sha256` to check the example release.

### Publishing pet-alert

Set the `CRATES_TOKEN` Actions secret to a crates.io token with
permission to publish `pet-alert`, including new crate creation on first use.

The job checks the tag against the workspace version, tests both feature
configurations and verifies the package before uploading. Once published,
senders can use `pet-alert = "0.1.3"` in place of the Git dependency above.

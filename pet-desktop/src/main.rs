#![allow(clippy::chunks_exact_to_as_chunks)]

mod alert_input;
mod drag;
mod links;

use alert_input::AlertInput;
use drag::DragState;
use pet_audio::{Notifier, SoundConfig};
use pet_core::{
    default_state_path, load_or_recover_pet, save_pet, unix_millis, Action, Pet, Species,
    DEFAULT_LISTEN_ADDR, DEFAULT_PET_NAME,
};
use pet_render::{Frame, Menu, Renderer, Scene};
use pet_server::{spawn, ServerOptions, Service};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    delegate_dispatch2, delegate_registry,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::EventLoop,
        calloop_wayland_source::WaylandSource,
        client::{
            globals::{registry_queue_init, GlobalList},
            protocol::{
                wl_callback::WlCallback, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface,
            },
            Connection, Proxy, QueueHandle,
        },
        protocols::xdg::shell::client::xdg_positioner::{
            Anchor as PopupAnchor, ConstraintAdjustment, Gravity,
        },
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        xdg::{
            popup::{Popup, PopupConfigure, PopupHandler},
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgPositioner, XdgShell, XdgSurface,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const APP_ID: &str = "me.shylock.Pet";
const MENU_TITLE: &str = "What should we do?";
const MENU_ITEMS: [&str; 11] = menu_items("Disable alerts");
const PAUSED_MENU_ITEMS: [&str; 11] = menu_items("Enable alerts");

const fn menu_items(toggle: &'static str) -> [&'static str; 11] {
    [
        "Retry last link",
        "Feed",
        "Play",
        "Cuddle",
        "Nap",
        "Wake",
        "Clean",
        "Dance",
        toggle,
        "Dismiss all alerts",
        "Quit pet",
    ]
}

const MENU_ACTIONS: [Action; 7] = [
    Action::Feed,
    Action::Play,
    Action::Cuddle,
    Action::Sleep,
    Action::Wake,
    Action::Clean,
    Action::Dance,
];
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

// Round the silhouette out to small tiles to keep Wayland region requests
// manageable even when the animation has many antialiased edges.
const INPUT_TILE: usize = 4;
type InputRect = (i32, i32, i32, i32);

fn input_rects(pixels: &[u8], width: usize) -> Vec<InputRect> {
    let stride = width * 4;
    let mut rects = Vec::new();
    for (tile_y, rows) in pixels.chunks(stride * INPUT_TILE).enumerate() {
        let mut start = None;
        for x in (0..width).step_by(INPUT_TILE).chain(std::iter::once(width)) {
            let end = (x + INPUT_TILE).min(width);
            let covered = rows.chunks_exact(stride).any(|row| {
                row[x * 4..end * 4]
                    .chunks_exact(4)
                    .any(|pixel| pixel[3] != 0)
            });
            if covered {
                start.get_or_insert(x);
            } else if let Some(left) = start.take() {
                rects.push((
                    left as i32,
                    (tile_y * INPUT_TILE) as i32,
                    (x - left) as i32,
                    (rows.len() / stride) as i32,
                ));
            }
        }
    }
    rects
}

struct Options {
    listen: String,
    name: String,
    species: Species,
    state_file: PathBuf,
    persist: bool,
    token: Option<String>,
    cors: bool,
    scale: f32,
    layer_shell: bool,
    no_http: bool,
    sound: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            listen: std::env::var("PET_LISTEN").unwrap_or_else(|_| DEFAULT_LISTEN_ADDR.to_owned()),
            name: std::env::var("PET_NAME").unwrap_or_else(|_| DEFAULT_PET_NAME.to_owned()),
            species: Species::parse(
                &std::env::var("PET_SPECIES").unwrap_or_else(|_| "cat".to_owned()),
            )
            .unwrap_or(Species::Cat),
            state_file: default_state_path(),
            persist: true,
            token: std::env::var("PET_API_TOKEN")
                .ok()
                .filter(|s| !s.is_empty()),
            cors: std::env::var("PET_CORS").map(|v| v != "0").unwrap_or(true),
            scale: std::env::var("PET_SCALE")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(1.0),
            layer_shell: true,
            no_http: false,
            sound: true,
        }
    }
}

struct ActivateOptions {
    state_file: PathBuf,
    persist: bool,
    scale: f32,
    layer_shell: bool,
}

impl Options {
    fn clone_for_activate(&self) -> ActivateOptions {
        ActivateOptions {
            state_file: self.state_file.clone(),
            persist: self.persist,
            scale: self.scale,
            layer_shell: self.layer_shell,
        }
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("pet-desktop: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let options = parse_args()?;
    let now = unix_millis();
    let mut pet = if options.persist {
        load_or_recover_pet(&options.state_file)
            .map_err(|error| format!("could not load {}: {error}", options.state_file.display()))?
    } else {
        None
    }
    .unwrap_or_else(|| Pet::new(options.name.clone(), now).with_species(options.species));
    pet.tick(now);

    let mut sound_config = SoundConfig::from_env();
    sound_config.enabled &= options.sound;
    let notifier = Arc::new(Notifier::new(sound_config));
    let ring_notifier = Arc::clone(&notifier);
    let confirm_notifier = Arc::clone(&notifier);
    let resume_notifier = Arc::clone(&notifier);
    let service = Arc::new(
        Service::new(pet)
            .with_notifier(move |alert| ring_notifier.ring_alert(alert))
            .with_dismiss_notifier(move |alert| confirm_notifier.confirm(&alert.id))
            .with_resume_notifier(move |previous, current| {
                resume_notifier.resume_alert(previous, current)
            })
            .with_pause_notifier(move || notifier.confirm_all()),
    );
    let stopping = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&stopping);
    ctrlc::set_handler(move || stop.store(true, Ordering::Relaxed))
        .map_err(|error| format!("could not install shutdown handler: {error}"))?;
    let server = if options.no_http {
        None
    } else {
        Some(
            spawn(
                Arc::clone(&service),
                &options.listen,
                ServerOptions {
                    token: options.token.clone(),
                    cors: options.cors,
                },
            )
            .map_err(|error| format!("could not listen on {}: {error}", options.listen))?,
        )
    };
    if let Some(server) = &server {
        println!("pet-desktop: alert API at {}", server.url());
    } else {
        println!("pet-desktop: HTTP interface disabled");
    }
    println!("pet-desktop: state file {}", options.state_file.display());

    let connection = Connection::connect_to_env()
        .map_err(|error| format!("could not connect to a Wayland compositor: {error}"))?;
    let (globals, event_queue) = registry_queue_init(&connection)
        .map_err(|error| format!("could not enumerate Wayland globals: {error}"))?;
    let qh = event_queue.handle();
    let mut event_loop: EventLoop<App> =
        EventLoop::try_new().map_err(|error| format!("could not create event loop: {error}"))?;
    WaylandSource::new(connection, event_queue)
        .insert(event_loop.handle())
        .map_err(|error| format!("could not register Wayland event source: {error}"))?;

    let mut app = App::new(
        &globals,
        &qh,
        &options.clone_for_activate(),
        Arc::clone(&service),
    )?;
    let mut last_save = now;
    let result = loop {
        if app.exit || stopping.load(Ordering::Relaxed) {
            break Ok(());
        }
        if let Err(error) = event_loop.dispatch(Duration::from_millis(16), &mut app) {
            break Err(format!("Wayland event loop failed: {error}"));
        }
        // Put the pet back after a suspend/resume or monitor hotplug closed
        // its layer surface, as soon as an output is available again.
        app.recreate_layer_surface(&qh);
        let now = unix_millis();
        if app.persist && now.saturating_sub(last_save) >= 30_000 {
            app.save();
            last_save = now;
        }
        if let Err(error) = app.draw_if_needed(&qh, now) {
            eprintln!("pet-desktop: could not draw frame: {error}");
        }
    };
    drop(server);
    app.save();
    result
}

/// The compositor can delete a surface's pending callbacks without sending
/// done. Retire our end before destroying the surface so delete_id frees the
/// object slot even in that case.
fn cancel_frame(callback: &mut Option<WlCallback>) {
    if let Some(callback) = callback.take() {
        if let Some(backend) = callback.backend().upgrade() {
            let _ = backend.destroy_object(&callback.id());
        }
    }
}

enum Shell {
    Layer(LayerSurface),
    Window(Window, XdgShell),
}

impl Shell {
    fn surface(&self) -> &wl_surface::WlSurface {
        match self {
            Self::Layer(layer) => layer.wl_surface(),
            Self::Window(window, _) => window.wl_surface(),
        }
    }

    fn commit(&self) {
        match self {
            Self::Layer(layer) => layer.commit(),
            Self::Window(window, _) => window.commit(),
        }
    }

    fn start_window_move(&self, seat: Option<&wl_seat::WlSeat>, serial: u32) {
        if let (Self::Window(window, _), Some(seat)) = (self, seat) {
            window.move_(seat, serial);
        }
    }
}

/// Create the overlay layer surface the pet is drawn on.
///
/// `margin` holds the (right, bottom) offsets chosen by the drag handler. The
/// surface is created without an explicit output, so the compositor puts it
/// on the active one. A compositor closes the surface when that output goes
/// away (suspend/resume, monitor hotplug); the same helper is used to build a
/// replacement instead of exiting.
fn create_layer_surface(
    compositor: &CompositorState,
    layer_shell: &LayerShell,
    qh: &QueueHandle<App>,
    size: (u32, u32),
    margin: (i32, i32),
) -> LayerSurface {
    let surface = compositor.create_surface(qh);
    let layer = layer_shell.create_layer_surface(qh, surface, Layer::Overlay, Some("pet"), None);
    layer.set_anchor(Anchor::BOTTOM | Anchor::RIGHT);
    layer.set_margin(0, margin.0, margin.1, 0);
    layer.set_exclusive_zone(0);
    // The pet is a passive overlay: it must never take keyboard focus or
    // swallow keystrokes meant for the application underneath it.
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.set_size(size.0, size.1);
    layer.commit();
    layer
}

/// Clamp a saved right/bottom margin so the surface fits inside an output.
///
/// Margins are chosen for the output the pet was last dragged on. After that
/// output disappears the replacement may land on a smaller screen, where the
/// old margins would place it completely outside the visible area. When the
/// destination bounds are unknown, bottom-right is the only safe position.
fn clamp_layer_margin(
    margin: (i32, i32),
    surface: (u32, u32),
    bounds: Option<(i32, i32)>,
) -> (i32, i32) {
    let Some((width, height)) = bounds else {
        return (0, 0);
    };
    let max_right = (width - surface.0 as i32).max(0);
    let max_bottom = (height - surface.1 as i32).max(0);
    (margin.0.clamp(0, max_right), margin.1.clamp(0, max_bottom))
}

#[derive(Default)]
struct LastLink(Option<String>);

impl LastLink {
    fn click(&mut self, service: &Service, id: &str, now: u64) -> Option<&str> {
        let url = service.dismiss_active(id, now)?.url?;
        Some(self.0.insert(url))
    }

    // The optional first row shifts both the separator and the action indices.
    fn first_row(&self) -> usize {
        usize::from(self.0.is_none())
    }

    fn menu(&self, open: OpenMenu) -> Menu<'static> {
        let rows = if open.alerts_enabled {
            &MENU_ITEMS
        } else {
            &PAUSED_MENU_ITEMS
        };
        Menu {
            title: MENU_TITLE,
            items: &rows[self.first_row()..],
            separator_before: Some(MENU_ACTIONS.len() + 1 - self.first_row()),
            hovered: open.hovered,
            origin: open.origin,
        }
    }

    fn choice(&self, index: usize) -> Option<MenuChoice<'_>> {
        match index.checked_add(self.first_row())? {
            0 => self.0.as_deref().map(MenuChoice::Retry),
            row @ 1..=7 => Some(MenuChoice::Interact(MENU_ACTIONS[row - 1])),
            8 => Some(MenuChoice::ToggleAlerts),
            9 => Some(MenuChoice::DismissAll),
            10 => Some(MenuChoice::Quit),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq)]
enum MenuChoice<'a> {
    Retry(&'a str),
    Interact(Action),
    ToggleAlerts,
    DismissAll,
    Quit,
}

#[derive(Clone, Copy)]
struct OpenMenu {
    alerts_enabled: bool,
    origin: (f32, f32),
    hovered: Option<usize>,
}

#[derive(Default)]
struct SurfaceFrames {
    pending: Option<WlCallback>,
    last_draw_ms: u64,
}

impl SurfaceFrames {
    fn controls_due(&self, renderer: &Renderer, scene: &Scene<'_>) -> bool {
        self.pending.is_none() && renderer.desktop_controls_due(scene, self.last_draw_ms)
    }

    fn submit(&mut self, surface: &wl_surface::WlSurface, qh: &QueueHandle<App>, now: u64) {
        self.pending
            .get_or_insert_with(|| surface.frame(qh, FrameCallbackData(surface.clone())));
        self.last_draw_ms = now;
    }
}

struct Controls {
    popup: Popup,
    configured: bool,
    needs_draw: bool,
    frames: SurfaceFrames,
    input_rects: Option<Vec<InputRect>>,
}

impl Drop for Controls {
    fn drop(&mut self) {
        cancel_frame(&mut self.frames.pending);
    }
}

struct App {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    pool: SlotPool,
    compositor: CompositorState,
    layer_shell: Option<LayerShell>,
    renderer: Renderer,
    service: Arc<Service>,
    controls: Option<Controls>,
    alert_input: AlertInput,
    shell: Shell,
    surface_size: (u32, u32),
    input_rects: Option<Vec<InputRect>>,
    /// Set when the compositor closed our layer surface (it is not a user
    /// request to quit); the surface is recreated once an output is available.
    recreate_pending: bool,
    configured: bool,
    needs_draw: bool,
    frames: SurfaceFrames,
    last_alert: Option<(String, usize)>,
    exit: bool,
    pointer: Option<wl_pointer::WlPointer>,
    seat: Option<wl_seat::WlSeat>,
    drag: Option<DragState>,
    drag_remainder: (f64, f64),
    layer_margin: (i32, i32),
    output: Option<wl_output::WlOutput>,
    menu: Option<OpenMenu>,
    last_link: LastLink,
    last_tap_ms: u64,
    state_file: PathBuf,
    persist: bool,
}

impl App {
    fn new(
        globals: &GlobalList,
        qh: &QueueHandle<Self>,
        options: &ActivateOptions,
        service: Arc<Service>,
    ) -> Result<Self, String> {
        let renderer = match Renderer::new(options.scale) {
            Ok(renderer) => renderer,
            Err(error) => {
                eprintln!("pet-desktop: {error}; using 1x scale");
                Renderer::new(1.0).map_err(|error| error.to_string())?
            }
        };
        let width = renderer.width();
        let height = renderer.height();
        let pet_size = renderer.desktop_pet_size();
        let shm = Shm::bind(globals, qh).map_err(|error| format!("wl_shm unavailable: {error}"))?;
        let pool = SlotPool::new((width * height * 4) as usize, &shm)
            .map_err(|error| format!("could not allocate shared memory: {error}"))?;
        let compositor = CompositorState::bind(globals, qh)
            .map_err(|error| format!("wl_compositor unavailable: {error}"))?;

        let layer_shell_enabled = options.layer_shell && cfg!(feature = "layer-shell");
        let layer_shell = if layer_shell_enabled {
            match LayerShell::bind(globals, qh) {
                Ok(layer_shell) => Some(layer_shell),
                Err(error) => {
                    eprintln!(
                        "pet-desktop: Wayland layer-shell unavailable ({error}); using a normal window"
                    );
                    None
                }
            }
        } else {
            if options.layer_shell && !cfg!(feature = "layer-shell") {
                eprintln!("pet-desktop: built without layer-shell support; using a normal window");
            }
            None
        };

        let shell = if let Some(layer_shell) = &layer_shell {
            Shell::Layer(create_layer_surface(
                &compositor,
                layer_shell,
                qh,
                pet_size,
                (24, 24),
            ))
        } else {
            if options.layer_shell && cfg!(feature = "layer-shell") {
                eprintln!("pet-desktop: using a normal undecorated window");
            }
            let xdg_shell = XdgShell::bind(globals, qh)
                .map_err(|error| format!("xdg-shell unavailable: {error}"))?;
            let surface = compositor.create_surface(qh);
            let window = xdg_shell.create_window(surface, WindowDecorations::None, qh);
            window.set_title("Pet");
            window.set_app_id(APP_ID);
            window.set_min_size(Some(pet_size));
            window.set_max_size(Some(pet_size));
            window.commit();
            Shell::Window(window, xdg_shell)
        };

        Ok(Self {
            registry_state: RegistryState::new(globals),
            output_state: OutputState::new(globals, qh),
            seat_state: SeatState::new(globals, qh),
            shm,
            pool,
            compositor,
            layer_shell,
            renderer,
            service,
            controls: None,
            alert_input: AlertInput::new(globals, qh),
            shell,
            surface_size: pet_size,
            input_rects: None,
            recreate_pending: false,
            configured: false,
            needs_draw: true,
            frames: SurfaceFrames::default(),
            last_alert: None,
            exit: false,
            pointer: None,
            seat: None,
            drag: None,
            drag_remainder: (0.0, 0.0),
            layer_margin: (24, 24),
            output: None,
            menu: None,
            last_link: LastLink::default(),
            last_tap_ms: 0,
            state_file: options.state_file.clone(),
            persist: options.persist,
        })
    }

    /// Maximum layer-shell margins that keep the whole surface on the output.
    fn layer_limits(&self, size: (u32, u32)) -> (i32, i32) {
        let output_size = self
            .output
            .as_ref()
            .and_then(|output| self.output_state.info(output))
            .and_then(|info| info.logical_size);
        match output_size {
            Some((output_width, output_height)) => (
                (output_width - size.0 as i32).max(0),
                (output_height - size.1 as i32).max(0),
            ),
            // Older compositors may not expose a logical size.  Keep a bound
            // anyway so a long drag cannot overflow the protocol's i32 margin.
            None => (i32::MAX / 2, i32::MAX / 2),
        }
    }

    /// Clamp the saved margin to the smallest output we know about.
    ///
    /// The replacement layer surface is created without an explicit output so
    /// the compositor can choose the active one. Using the smallest known
    /// logical size keeps the pet visible whichever output it picks; the old
    /// output may still be listed while it is being removed. If any candidate
    /// has no logical size (compositors without xdg-output), fall back to the
    /// bottom-right corner instead of trusting a margin from another screen.
    fn clamped_layer_margin(&self) -> (i32, i32) {
        let mut bounds: Option<(i32, i32)> = None;
        let mut unknown = false;
        for output in self.output_state.outputs() {
            match self
                .output_state
                .info(&output)
                .and_then(|info| info.logical_size)
            {
                Some(size) => {
                    bounds = Some(bounds.map_or(size, |current| {
                        (current.0.min(size.0), current.1.min(size.1))
                    }));
                }
                None => unknown = true,
            }
        }
        let bounds = if unknown { None } else { bounds };
        clamp_layer_margin(self.layer_margin, self.renderer.desktop_pet_size(), bounds)
    }

    /// Move a layer surface by a pointer displacement.  Layer surfaces are
    /// anchored bottom-right, so increasing the right/bottom margin moves the
    /// pet left/up.  Returns the displacement that was actually applied.
    fn move_layer_by(&mut self, delta: (f64, f64)) -> (f64, f64) {
        let wanted_x = self.drag_remainder.0 + delta.0;
        let wanted_y = self.drag_remainder.1 + delta.1;
        let step_x = wanted_x.trunc() as i32;
        let step_y = wanted_y.trunc() as i32;
        let (max_right, max_bottom) = self.layer_limits(self.surface_size);
        let old_right = self.layer_margin.0.min(max_right);
        let old_bottom = self.layer_margin.1.min(max_bottom);
        let new_right = (old_right - step_x).clamp(0, max_right);
        let new_bottom = (old_bottom - step_y).clamp(0, max_bottom);
        let applied = (old_right - new_right, old_bottom - new_bottom);
        if applied != (0, 0) {
            if let Shell::Layer(layer) = &self.shell {
                layer.set_margin(0, new_right, new_bottom, 0);
                layer.commit();
            }
            if applied.0 != 0 {
                self.layer_margin.0 = new_right;
            }
            if applied.1 != 0 {
                self.layer_margin.1 = new_bottom;
            }
        }
        // Discard the integer part that was clamped away at an edge, but keep
        // the fractional part so slow, high-resolution drags stay smooth.
        self.drag_remainder = (wanted_x - step_x as f64, wanted_y - step_y as f64);
        (applied.0 as f64, applied.1 as f64)
    }

    fn pet_click(&mut self, now: u64) {
        let action = if now.saturating_sub(self.last_tap_ms) < 380 {
            Action::Feed
        } else {
            Action::Cuddle
        };
        self.service.interact(action, now);
        self.last_tap_ms = now;
        self.needs_draw = true;
    }

    fn choose_menu(&mut self, index: usize) {
        match self.last_link.choice(index) {
            Some(MenuChoice::Retry(url)) => links::open_url(url),
            Some(MenuChoice::Interact(action)) => {
                self.service.interact(action, unix_millis());
            }
            Some(MenuChoice::ToggleAlerts) => self.service.toggle_alerts_with_clock(unix_millis),
            Some(MenuChoice::DismissAll) => {
                self.service.clear_alerts(unix_millis());
            }
            Some(MenuChoice::Quit) => self.exit = true,
            None => {}
        }
        self.menu = None;
        self.needs_draw = true;
    }

    /// Recreate the layer surface the compositor closed.
    ///
    /// A layer surface is forced closed when its output disappears, which is
    /// what happens on suspend/resume and on monitor hotplug. That is not a
    /// request to quit: keep running and rebuild the surface. Returns `true`
    /// once the replacement surface has been created.
    fn recreate_layer_surface(&mut self, qh: &QueueHandle<Self>) -> bool {
        if !self.recreate_pending {
            return false;
        }
        let Some(layer_shell) = self.layer_shell.as_ref() else {
            // A normal toplevel is not tied to an output, so there is nothing
            // to rebuild; a user close still arrives via `request_close`.
            self.recreate_pending = false;
            return false;
        };
        // On resume the compositor removes every output first and re-adds
        // them afterwards. Creating the surface while no output exists can
        // leave it unconfigured, so wait for one to be advertised again.
        // Waiting for its details also means a surface created after a batch
        // of output removals is not replaced again by that same batch.
        if !self
            .output_state
            .outputs()
            .any(|output| self.output_state.info(&output).is_some())
        {
            return false;
        }
        let margin = self.clamped_layer_margin();
        let size = self.renderer.desktop_pet_size();
        let layer = create_layer_surface(&self.compositor, layer_shell, qh, size, margin);
        cancel_frame(&mut self.frames.pending);
        self.shell = Shell::Layer(layer);
        self.alert_input.surface_removed();
        self.surface_size = size;
        self.input_rects = None;
        self.recreate_pending = false;
        self.configured = false;
        self.layer_margin = margin;
        self.output = None;
        self.drag = None;
        self.drag_remainder = (0.0, 0.0);
        self.menu = None;
        self.needs_draw = true;
        true
    }

    fn save(&self) {
        if !self.persist {
            return;
        }
        let pet = self.service.pet(unix_millis());
        if let Err(error) = save_pet(&self.state_file, &pet) {
            eprintln!("pet-desktop: could not save state: {error}");
        }
    }

    fn draw_if_needed(&mut self, qh: &QueueHandle<Self>, now: u64) -> Result<(), String> {
        if !self.configured || self.recreate_pending {
            self.service.tick(now);
            return Ok(());
        }
        let (pet, alerts) = self.service.display_snapshot(now);
        let scene = Scene {
            pet: &pet,
            alerts: &alerts,
            now_ms: now,
        };
        // Input and changes to the visible alert or queue badge can require
        // an immediate commit, even while animation is waiting for a frame.
        let alert = scene.alerts.first().map(|a| (&a.id, scene.alerts.len()));
        let alert_changed = self.last_alert.as_ref().map(|(id, count)| (id, *count)) != alert;
        let menu = self.menu.map(|open| self.last_link.menu(open));
        let pet_due = self.frames.pending.is_none()
            && self
                .renderer
                .desktop_pet_due(&scene, self.frames.last_draw_ms);
        let layer_due = matches!(self.shell, Shell::Layer(_))
            && (alert_changed || self.frames.controls_due(&self.renderer, &scene));
        if self.needs_draw || pet_due || layer_due {
            self.draw_main(qh, &scene, menu.as_ref())?;
        }

        self.draw_popup(qh, &scene, menu.as_ref(), self.needs_draw || alert_changed)?;
        self.needs_draw = false;
        if alert_changed {
            self.last_alert = alert.map(|(id, count)| (id.clone(), count));
        }
        Ok(())
    }

    fn draw_main(
        &mut self,
        qh: &QueueHandle<Self>,
        scene: &Scene<'_>,
        menu: Option<&Menu<'_>>,
    ) -> Result<(), String> {
        let expanded = menu.is_some() || !scene.alerts.is_empty();
        let pet_size = self.renderer.desktop_pet_size();
        let alerts_paused = !self.service.alerts_enabled();
        let (frame, size) = match &self.shell {
            Shell::Window(..) => (
                self.renderer.render_desktop_pet(scene, alerts_paused),
                pet_size,
            ),
            Shell::Layer(_) => {
                let frame = self.renderer.render_desktop(scene, menu, alerts_paused);
                // Keep local coordinates stable during a drag.
                let size = if self.drag.is_some() {
                    self.surface_size
                } else if expanded {
                    (frame.width, frame.height)
                } else {
                    pet_size
                };
                (frame, size)
            }
        };
        let surface = self.shell.surface();
        attach_frame(
            &mut self.pool,
            &self.compositor,
            surface,
            &mut self.input_rects,
            &frame,
            size,
        )?;
        if self.surface_size != size {
            if let Shell::Layer(layer) = &self.shell {
                layer.set_size(size.0, size.1);
                let (max_right, max_bottom) = self.layer_limits(size);
                layer.set_margin(
                    0,
                    self.layer_margin.0.min(max_right),
                    self.layer_margin.1.min(max_bottom),
                    0,
                );
            }
            self.surface_size = size;
        }
        self.frames.submit(surface, qh, scene.now_ms);
        if matches!(self.shell, Shell::Layer(_)) {
            self.alert_input
                .submit(self.renderer.alert_target(scene), surface, qh);
        }
        self.shell.commit();
        Ok(())
    }

    // A popup can extend beyond a fully covered toplevel. Neither
    // surface's animation callback grants permission to draw the other.
    fn draw_popup(
        &mut self,
        qh: &QueueHandle<Self>,
        scene: &Scene<'_>,
        menu: Option<&Menu<'_>>,
        force: bool,
    ) -> Result<(), String> {
        let Shell::Window(window, shell) = &self.shell else {
            return Ok(());
        };
        if menu.is_none() && scene.alerts.is_empty() {
            if self.controls.is_some() {
                self.alert_input.surface_removed();
                self.controls = None;
            }
            return Ok(());
        }
        let Some(controls) = &mut self.controls else {
            // Prefer the same bottom-right alignment as the overlay. Let
            // the compositor slide controls independently at output edges.
            let position = XdgPositioner::new(shell).map_err(|e| e.to_string())?;
            position.set_size(self.renderer.width() as i32, self.renderer.height() as i32);
            let pet_size = self.renderer.desktop_pet_size();
            position.set_anchor_rect(0, 0, pet_size.0 as i32, pet_size.1 as i32);
            position.set_anchor(PopupAnchor::BottomRight);
            position.set_gravity(Gravity::TopLeft);
            position.set_constraint_adjustment(
                ConstraintAdjustment::SlideX | ConstraintAdjustment::SlideY,
            );
            if position.version() >= 3 {
                position.set_reactive();
            }
            let popup = Popup::new(window.xdg_surface(), &position, qh, &self.compositor, shell)
                .map_err(|e| e.to_string())?;
            self.controls = Some(Controls {
                popup,
                configured: false,
                needs_draw: false,
                frames: SurfaceFrames::default(),
                input_rects: None,
            });
            return Ok(());
        };

        let redraw =
            force || controls.needs_draw || controls.frames.controls_due(&self.renderer, scene);
        if !controls.configured || !redraw {
            return Ok(());
        }
        let frame = self.renderer.render_desktop_controls(scene, menu);
        let surface = controls.popup.wl_surface();
        attach_frame(
            &mut self.pool,
            &self.compositor,
            surface,
            &mut controls.input_rects,
            &frame,
            (frame.width, frame.height),
        )?;
        self.alert_input
            .submit(self.renderer.alert_target(scene), surface, qh);
        controls.frames.submit(surface, qh, scene.now_ms);
        surface.commit();
        controls.needs_draw = false;
        Ok(())
    }

    fn request_controls_draw(&mut self) {
        if let Some(controls) = &mut self.controls {
            controls.needs_draw = true;
        } else {
            self.needs_draw = true;
        }
    }
}

fn attach_frame(
    pool: &mut SlotPool,
    compositor: &CompositorState,
    surface: &wl_surface::WlSurface,
    previous_rects: &mut Option<Vec<InputRect>>,
    frame: &Frame,
    size: (u32, u32),
) -> Result<(), String> {
    let (width, height) = (size.0 as i32, size.1 as i32);
    let offset = (frame.width - size.0, frame.height - size.1);
    let (buffer, canvas) = pool
        .create_buffer(width, height, width * 4, wl_shm::Format::Argb8888)
        .map_err(|error| format!("could not create Wayland buffer: {error}"))?;
    let frame_stride = frame.width as usize * 4;
    let stride = width as usize * 4;
    let canvas = &mut canvas[..stride * height as usize];
    let left = offset.0 as usize * 4;
    let source_rows = frame
        .rgba()
        .chunks_exact(frame_stride)
        .skip(offset.1 as usize);
    for (row, source_row) in canvas.chunks_exact_mut(stride).zip(source_rows) {
        for (destination, source) in row
            .chunks_exact_mut(4)
            .zip(source_row[left..left + stride].chunks_exact(4))
        {
            destination.copy_from_slice(&[source[2], source[1], source[0], source[3]]);
        }
    }
    let rects = input_rects(canvas, width as usize);
    let region = if previous_rects.as_ref() == Some(&rects) {
        None
    } else {
        let region = Region::new(compositor)
            .map_err(|error| format!("could not create Wayland input region: {error}"))?;
        for &(x, y, width, height) in &rects {
            region.add(x, y, width, height);
        }
        Some(region)
    };
    buffer
        .attach_to(surface)
        .map_err(|error| format!("could not attach Wayland buffer: {error}"))?;
    if let Some(region) = &region {
        surface.set_input_region(Some(region.wl_region()));
        *previous_rects = Some(rects);
    }
    surface.damage_buffer(0, 0, width, height);
    Ok(())
}

impl PopupHandler for App {
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        popup: &Popup,
        _: PopupConfigure,
    ) {
        if let Some(controls) = self.controls.as_mut().filter(|c| c.popup == *popup) {
            controls.configured = true;
            controls.needs_draw = true;
        }
    }

    fn done(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &Popup) {
        if self.controls.as_ref().is_some_and(|c| c.popup == *popup) {
            self.alert_input.surface_removed();
            self.controls = None;
            self.menu = None;
            self.needs_draw = true;
        }
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_factor: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        // A callback grants permission to animate. It doesn't advance the
        // sprite clock, and late callbacks belong to the old surface.
        if surface == self.shell.surface() {
            self.frames.pending = None;
        } else if let Some(controls) = self
            .controls
            .as_mut()
            .filter(|c| surface == c.popup.wl_surface())
        {
            controls.frames.pending = None;
        }
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        if surface == self.shell.surface() {
            self.output = Some(output.clone());
        }
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        if surface == self.shell.surface() && self.output.as_ref() == Some(output) {
            self.output = None;
        }
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
        // Recreation is deferred to the main loop so all registry changes in
        // this event batch (output removal plus addition on resume) have been
        // processed before a replacement surface is created.
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        // SCTK calls this before removing the output from `OutputState`. If
        // the surface was on this output, its destination is still unknown,
        // or a replacement was created while outputs were disappearing but
        // never got configured, schedule another recreation after the event
        // batch. The main loop then sees the updated output list (or waits for
        // a new output to appear).
        let lost_output = self
            .output
            .as_ref()
            .is_none_or(|current| current == &output);
        if matches!(self.shell, Shell::Layer(_)) && (!self.configured || lost_output) {
            self.alert_input.surface_removed();
            self.recreate_pending = true;
            self.configured = false;
            self.needs_draw = true;
        }
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, layer: &LayerSurface) {
        // The compositor sends `closed` when the surface's output goes away,
        // for example across a suspend/resume cycle. The protocol expects the
        // client to destroy the surface and create a new one, not to quit.
        match &self.shell {
            Shell::Layer(current) if current.wl_surface() == layer.wl_surface() => {}
            // A stale close for a surface we already replaced, or the normal
            // toplevel fallback, does not affect the overlay.
            _ => return,
        }
        self.alert_input.surface_removed();
        self.recreate_pending = true;
        self.configured = false;
        self.needs_draw = true;
        // Do not create the replacement from inside this dispatch: the same
        // batch may still contain the wl_output removal, and SCTK would still
        // list that output as available. The main loop retries after the batch.
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        _configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        // A configure for a surface we already replaced must not mark the new
        // surface as ready before it has received its own configure.
        match &self.shell {
            Shell::Layer(current) if current == layer => {}
            _ => return,
        }
        if !self.configured {
            self.configured = true;
            self.needs_draw = true;
        }
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _window: &Window) {
        self.exit = true;
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _window: &Window,
        _configure: WindowConfigure,
        _serial: u32,
    ) {
        if !self.configured {
            self.configured = true;
            self.needs_draw = true;
        }
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
            self.seat = Some(seat);
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer {
            if let Some(pointer) = self.pointer.take() {
                pointer.release();
            }
            self.seat = None;
            self.drag = None;
        }
    }

    fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {
    }
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            let popup = self
                .controls
                .as_ref()
                .is_some_and(|c| event.surface == *c.popup.wl_surface());
            let controls_surface = popup || matches!(self.shell, Shell::Layer(_));
            if !popup && event.surface != *self.shell.surface() {
                continue;
            }
            // Popup coordinates already refer to the full controls canvas.
            let (dx, dy) = if popup {
                (0, 0)
            } else {
                (
                    self.renderer.width() - self.surface_size.0,
                    self.renderer.height() - self.surface_size.1,
                )
            };
            let x = (event.position.0 as f32 + dx as f32) / self.renderer.scale();
            let y = (event.position.1 as f32 + dy as f32) / self.renderer.scale();
            let menu_hit = self
                .menu
                .filter(|_| controls_surface)
                .and_then(|open| self.renderer.menu_hit(&self.last_link.menu(open), x, y));
            match event.kind {
                PointerEventKind::Motion { .. } => {
                    if let Some(mut open) = self.menu {
                        let hovered = menu_hit;
                        if hovered != open.hovered {
                            open.hovered = hovered;
                            self.menu = Some(open);
                            self.needs_draw = true;
                        }
                    }
                    let Some(mut drag) = self.drag.take() else {
                        continue;
                    };
                    let was_moved = drag.moved();
                    if let Some(delta) = drag.motion((event.position.0, event.position.1)) {
                        if was_moved {
                            let applied = self.move_layer_by(delta);
                            drag.record_applied(delta, applied);
                        } else if matches!(self.shell, Shell::Window(..)) {
                            // Wayland does not let clients position a normal
                            // toplevel, so hand the drag to the compositor.
                            self.shell
                                .start_window_move(self.seat.as_ref(), drag.serial);
                            self.drag_remainder = (0.0, 0.0);
                            continue;
                        } else {
                            let applied = self.move_layer_by(delta);
                            drag.record_applied(delta, applied);
                        }
                    }
                    self.drag = Some(drag);
                }
                PointerEventKind::Press { button, serial, .. } => {
                    if !self.configured || (controls_surface && self.alert_input.pending()) {
                        continue;
                    }
                    let now = unix_millis();
                    if button == BTN_RIGHT {
                        self.menu = self.menu.is_none().then(|| OpenMenu {
                            alerts_enabled: self.service.alerts_enabled(),
                            origin: (x, y),
                            hovered: None,
                        });
                        self.needs_draw = true;
                        continue;
                    }
                    if button != BTN_LEFT {
                        continue;
                    }
                    if self.menu.is_some() {
                        if let Some(index) = menu_hit {
                            self.choose_menu(index);
                        } else {
                            self.menu = None;
                            self.needs_draw = true;
                        }
                        continue;
                    }
                    if let Some(id) = self.alert_input.hit(x, y).filter(|_| controls_surface) {
                        if let Some(url) = self.last_link.click(&self.service, id, now) {
                            links::open_url(url);
                        }
                        self.needs_draw = true;
                        continue;
                    }
                    if popup {
                        continue;
                    }
                    // A plain click still cuddles/feeds; pressing and moving
                    // becomes a drag once the pointer crosses the threshold.
                    self.drag = Some(DragState::new(
                        (event.position.0, event.position.1),
                        now,
                        serial,
                    ));
                }
                PointerEventKind::Release { button, .. } => {
                    if button != BTN_LEFT {
                        continue;
                    }
                    if let Some(drag) = self.drag.take() {
                        if !drag.moved() {
                            self.pet_click(drag.press_ms);
                        }
                    }
                    self.drag_remainder = (0.0, 0.0);
                }
                PointerEventKind::Leave { .. } if controls_surface && self.menu.is_some() => {
                    self.menu = None;
                    self.needs_draw = true;
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_registry!(App);
delegate_dispatch2!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState, SeatState];
}

fn parse_args() -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--listen" | "-l" => options.listen = args.next().ok_or("--listen needs an address")?,
            "--name" | "-n" => options.name = args.next().ok_or("--name needs a value")?,
            "--species" | "-s" => {
                let value = args.next().ok_or("--species needs cat, fox or slime")?;
                options.species =
                    Species::parse(&value).ok_or_else(|| format!("unknown species '{value}'"))?;
            }
            "--state" => {
                options.state_file = PathBuf::from(args.next().ok_or("--state needs a path")?)
            }
            "--no-state" => options.persist = false,
            "--token" => options.token = args.next().filter(|s| !s.is_empty()),
            "--no-cors" => options.cors = false,
            "--no-http" => options.no_http = true,
            "--no-layer-shell" => options.layer_shell = false,
            "--no-sound" => options.sound = false,
            "--scale" => {
                let value = args.next().ok_or("--scale needs a number")?;
                options.scale = value
                    .parse()
                    .map_err(|_| format!("invalid scale '{value}'"))?;
            }
            "--help" | "-h" => {
                print_help();
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument '{other}' (try --help)")),
        }
    }
    Ok(options)
}

fn print_help() {
    println!(
        "pet-desktop — a Wayland-first floating virtual pet\n\
         \n\
         Usage: pet-desktop [OPTIONS]\n\
         \n\
         Options:\n\
           -l, --listen ADDR     alert API address [default: {DEFAULT_LISTEN_ADDR}]\n\
           -n, --name NAME       pet name [default: {DEFAULT_PET_NAME}]\n\
           -s, --species KIND    cat, fox or slime [default: cat]\n\
               --state PATH      state file [default: $XDG_STATE_HOME/pet/pet.json]\n\
               --no-state        keep the pet only in memory\n\
               --scale N         visual scale, 0.5..4.0 [default: 1.0]\n\
               --token TOKEN     require a bearer token on the alert API\n\
               --no-cors         disable CORS response headers\n\
               --no-http         do not start the alert API\n\
               --no-layer-shell  use a normal undecorated window\n\
               --no-sound        do not play a chime for new alerts\n\
           -h, --help            show this help\n\
         \n\
         Drag the pet with the left mouse button to move it, click to cuddle,\n\
         double-click to feed, click a bubble to dismiss it, and right-click for\n\
         the action menu. 'Disable alerts' holds bubbles and chimes until you\n\
         choose 'Enable alerts'. Clicking a linked bubble asks the desktop to open it.\n\
         If no tab appears, choose 'Retry last link' or copy an earlier URL\n\
         from 'petctl history'. Retry remembers the last link until pet exits.\n\
         The pet never captures keyboard input. Use the 'Quit pet' menu\n\
         entry to close it.\n"
    );
}

#[cfg(test)]
mod tests {
    use super::{
        clamp_layer_margin, input_rects, LastLink, MenuChoice, OpenMenu, Service, MENU_ACTIONS,
    };
    use pet_core::AlertRequest;

    #[test]
    fn menu_rows_match_choices_with_and_without_a_link() {
        for url in [None, Some("https://example.org")] {
            let link = LastLink(url.map(String::from));
            let open = OpenMenu {
                alerts_enabled: true,
                origin: (0., 0.),
                hovered: None,
            };
            let menu = link.menu(open);
            let offset = usize::from(url.is_some());
            if let Some(url) = url {
                assert_eq!(menu.items[0], "Retry last link");
                assert_eq!(link.choice(0), Some(MenuChoice::Retry(url)));
            }
            assert_eq!(menu.items[offset], "Feed");
            for (i, action) in MENU_ACTIONS.into_iter().enumerate() {
                assert_eq!(link.choice(offset + i), Some(MenuChoice::Interact(action)));
            }
            let end = offset + MENU_ACTIONS.len();
            assert_eq!(menu.separator_before, Some(end));
            assert_eq!(
                &menu.items[end..],
                ["Disable alerts", "Dismiss all alerts", "Quit pet"]
            );
            let paused = link.menu(OpenMenu {
                alerts_enabled: false,
                ..open
            });
            assert_eq!(paused.items[end], "Enable alerts");
            assert_eq!(link.choice(end), Some(MenuChoice::ToggleAlerts));
            assert_eq!(link.choice(end + 1), Some(MenuChoice::DismissAll));
            assert_eq!(link.choice(end + 2), Some(MenuChoice::Quit));
            assert_eq!(link.choice(end + 3), None);
        }
    }

    #[test]
    fn only_clicking_an_active_link_replaces_the_retry_target() {
        let service = Service::default_pet();
        let mut link = LastLink::default();
        let push = |url: Option<&str>, now| {
            service
                .push_alert(
                    AlertRequest {
                        url: url.map(String::from),
                        ..AlertRequest::info("Review", "https://example.org/body")
                    },
                    now,
                )
                .unwrap()
        };
        let first = push(Some("https://example.org/?a=1&b=2#comment"), 0);
        assert_eq!(link.click(&service, &first.id, 1), first.url.as_deref());
        assert_eq!(link.click(&service, &push(None, 2).id, 2), None);
        let other = Some("https://example.org/other");
        let api = push(other, 3);
        assert!(service.dismiss_alert(&api.id, 3));
        push(other, 4);
        assert_eq!(service.clear_alerts(4), 1);
        let expired = push(other, 5);
        assert_eq!(
            link.click(&service, &expired.id, expired.expires_at_ms),
            None
        );
        let now = expired.expires_at_ms + 1;
        let next = push(other, now);
        assert_eq!(link.click(&service, &first.id, now), None);
        assert_eq!(link.0, first.url);
        assert_eq!(link.click(&service, &next.id, now + 1), other);
        assert_eq!(link.0.as_deref(), other);
    }

    #[test]
    fn input_region_covers_visible_tiles_only() {
        // Ten columns and five rows exercise partial tiles at both edges.
        let mut pixels = [0; 10 * 5 * 4];
        pixels[3] = 255;
        pixels[9 * 4 + 3] = 1;
        pixels[(4 * 10 + 7) * 4 + 3] = 255;
        assert_eq!(
            input_rects(&pixels, 10),
            [(0, 0, 4, 4), (8, 0, 2, 4), (4, 4, 4, 1)]
        );
        assert!(input_rects(&[0; 10 * 5 * 4], 10).is_empty());
    }

    #[test]
    fn replacement_margin_is_clamped_to_a_smaller_output() {
        // A 340x360 pet dragged against the left edge of a 1600x1000 output
        // has a 1260 right margin. On an 800x500 output only 460 fits.
        assert_eq!(
            clamp_layer_margin((1260, 700), (340, 360), Some((800, 500))),
            (460, 140)
        );
    }

    #[test]
    fn replacement_margin_falls_back_to_the_corner_without_output_bounds() {
        // Without xdg-output the compositor still chooses the destination, so
        // an oversized margin from the previous screen must not be trusted.
        assert_eq!(clamp_layer_margin((1260, 700), (340, 360), None), (0, 0));
    }

    #[test]
    fn replacement_margin_cannot_be_negative_or_overflow_a_tiny_output() {
        assert_eq!(
            clamp_layer_margin((-3, -4), (340, 360), Some((200, 100))),
            (0, 0)
        );
    }
}

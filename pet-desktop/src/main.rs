#![allow(clippy::chunks_exact_to_as_chunks)]

mod drag;

use drag::DragState;
use pet_audio::{Notifier, SoundConfig};
use pet_core::{
    default_state_path, load_pet, save_pet, unix_millis, Action, Pet, Species, DEFAULT_LISTEN_ADDR,
    DEFAULT_PET_NAME,
};
use pet_render::{Menu, Renderer, Scene};
use pet_server::{spawn, ServerOptions, Service};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData},
    delegate_dispatch2, delegate_registry,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::EventLoop,
        calloop_wayland_source::WaylandSource,
        client::{
            globals::{registry_queue_init, GlobalList},
            protocol::{wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
            Connection, QueueHandle,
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
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

const APP_ID: &str = "me.shylock.Pet";
const MENU_TITLE: &str = "What should we do?";
const MENU_ITEMS: [&str; 9] = [
    "Feed",
    "Play",
    "Cuddle",
    "Nap",
    "Wake",
    "Clean",
    "Dance",
    "Dismiss all alerts",
    "Quit pet",
];
const MENU_ACTIONS: [Action; 7] = [
    Action::Feed,
    Action::Play,
    Action::Cuddle,
    Action::Sleep,
    Action::Wake,
    Action::Clean,
    Action::Dance,
];
const MENU_SEPARATOR_BEFORE: usize = 7;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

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
    let pet = if options.persist {
        match load_pet(&options.state_file) {
            Ok(Some(mut pet)) => {
                pet.tick(now);
                pet
            }
            Ok(None) => Pet::new(options.name.clone(), now).with_species(options.species),
            Err(error) => {
                eprintln!(
                    "pet-desktop: could not read {} ({error}); starting fresh",
                    options.state_file.display()
                );
                Pet::new(options.name.clone(), now).with_species(options.species)
            }
        }
    } else {
        Pet::new(options.name.clone(), now).with_species(options.species)
    };

    let mut sound_config = SoundConfig::from_env();
    sound_config.enabled &= options.sound;
    let notifier = Arc::new(Notifier::new(sound_config));
    let ring_notifier = Arc::clone(&notifier);
    let confirm_notifier = Arc::clone(&notifier);
    let service = Arc::new(
        Service::new(pet)
            .with_notifier(move |alert| ring_notifier.ring_alert(alert))
            .with_dismiss_notifier(move |alert| confirm_notifier.confirm(&alert.id)),
    );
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
    let mut last_render = 0u64;
    let mut last_save = now;
    while !app.exit {
        event_loop
            .dispatch(Duration::from_millis(16), &mut app)
            .map_err(|error| format!("Wayland event loop failed: {error}"))?;
        // Put the pet back after a suspend/resume or monitor hotplug closed
        // its layer surface, as soon as an output is available again.
        app.recreate_layer_surface(&qh);
        let now = unix_millis();
        app.service.tick(now);
        if app.persist && now.saturating_sub(last_save) >= 30_000 {
            app.save();
            last_save = now;
        }
        if app.needs_draw || now.saturating_sub(last_render) >= 33 {
            if let Err(error) = app.draw(&qh) {
                eprintln!("pet-desktop: could not draw frame: {error}");
            }
            app.needs_draw = false;
            last_render = now;
        }
    }
    app.save();
    if let Some(server) = server {
        server.shutdown();
    }
    Ok(())
}

enum Shell {
    Layer(LayerSurface),
    Window(Window),
}

impl Shell {
    fn surface(&self) -> &wl_surface::WlSurface {
        match self {
            Self::Layer(layer) => layer.wl_surface(),
            Self::Window(window) => window.wl_surface(),
        }
    }

    fn commit(&self) {
        match self {
            Self::Layer(layer) => layer.commit(),
            Self::Window(window) => window.commit(),
        }
    }

    fn start_window_move(&self, seat: Option<&wl_seat::WlSeat>, serial: u32) {
        if let (Self::Window(window), Some(seat)) = (self, seat) {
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

#[derive(Clone, Copy)]
struct OpenMenu {
    origin: (f32, f32),
    hovered: Option<usize>,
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
    shell: Shell,
    /// Set when the compositor closed our layer surface (it is not a user
    /// request to quit); the surface is recreated once an output is available.
    recreate_pending: bool,
    configured: bool,
    needs_draw: bool,
    exit: bool,
    pointer: Option<wl_pointer::WlPointer>,
    seat: Option<wl_seat::WlSeat>,
    pointer_position: (f64, f64),
    drag: Option<DragState>,
    drag_remainder: (f64, f64),
    layer_margin: (i32, i32),
    output: Option<wl_output::WlOutput>,
    menu: Option<OpenMenu>,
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
                (width, height),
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
            window.set_min_size(Some((width, height)));
            window.set_max_size(Some((width, height)));
            window.commit();
            Shell::Window(window)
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
            shell,
            recreate_pending: false,
            configured: false,
            needs_draw: true,
            exit: false,
            pointer: None,
            seat: None,
            pointer_position: (0.0, 0.0),
            drag: None,
            drag_remainder: (0.0, 0.0),
            layer_margin: (24, 24),
            output: None,
            menu: None,
            last_tap_ms: 0,
            state_file: options.state_file.clone(),
            persist: options.persist,
        })
    }

    fn menu(&self, open: OpenMenu) -> Menu<'static> {
        Menu {
            title: MENU_TITLE,
            items: &MENU_ITEMS,
            separator_before: Some(MENU_SEPARATOR_BEFORE),
            hovered: open.hovered,
            origin: open.origin,
        }
    }

    fn logical_position(&self) -> (f32, f32) {
        (
            self.pointer_position.0 as f32 / self.renderer.scale(),
            self.pointer_position.1 as f32 / self.renderer.scale(),
        )
    }

    fn menu_hit(&self, open: OpenMenu) -> Option<usize> {
        let (x, y) = self.logical_position();
        self.renderer.menu_hit(&self.menu(open), x, y)
    }

    /// Maximum layer-shell margins that keep the whole surface on the output.
    fn layer_limits(&self) -> (i32, i32) {
        let width = self.renderer.width() as i32;
        let height = self.renderer.height() as i32;
        let size = self
            .output
            .as_ref()
            .and_then(|output| self.output_state.info(output))
            .and_then(|info| info.logical_size);
        match size {
            Some((output_width, output_height)) => (
                (output_width - width).max(0),
                (output_height - height).max(0),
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
        clamp_layer_margin(
            self.layer_margin,
            (self.renderer.width(), self.renderer.height()),
            bounds,
        )
    }

    /// Move a layer surface by a pointer displacement.  Layer surfaces are
    /// anchored bottom-right, so increasing the right/bottom margin moves the
    /// pet left/up.  Returns the displacement that was actually applied.
    fn move_layer_by(&mut self, delta: (f64, f64)) -> (f64, f64) {
        let wanted_x = self.drag_remainder.0 + delta.0;
        let wanted_y = self.drag_remainder.1 + delta.1;
        let step_x = wanted_x.trunc() as i32;
        let step_y = wanted_y.trunc() as i32;
        let (max_right, max_bottom) = self.layer_limits();
        let (old_right, old_bottom) = self.layer_margin;
        let new_right = (old_right - step_x).clamp(0, max_right);
        let new_bottom = (old_bottom - step_y).clamp(0, max_bottom);
        let applied = (old_right - new_right, old_bottom - new_bottom);
        if applied != (0, 0) {
            if let Shell::Layer(layer) = &self.shell {
                layer.set_margin(0, new_right, new_bottom, 0);
                layer.commit();
            }
            self.layer_margin = (new_right, new_bottom);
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
        let now = unix_millis();
        match index {
            0..=6 => {
                self.service.interact(MENU_ACTIONS[index], now);
            }
            7 => {
                self.service.clear_alerts(now);
            }
            8 => self.exit = true,
            _ => {}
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
        let layer = create_layer_surface(
            &self.compositor,
            layer_shell,
            qh,
            (self.renderer.width(), self.renderer.height()),
            margin,
        );
        self.shell = Shell::Layer(layer);
        self.recreate_pending = false;
        self.configured = false;
        self.layer_margin = margin;
        self.output = None;
        self.pointer_position = (0.0, 0.0);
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

    fn draw(&mut self, qh: &QueueHandle<Self>) -> Result<(), String> {
        if !self.configured {
            return Ok(());
        }
        let now = unix_millis();
        let state = self.service.snapshot(now);
        let scene = Scene {
            pet: &state.pet,
            alerts: &state.alerts,
            now_ms: now,
        };
        let frame = if let Some(open) = self.menu {
            self.renderer.render_menu(&scene, &self.menu(open))
        } else {
            self.renderer.render(&scene)
        };
        let width = frame.width as i32;
        let height = frame.height as i32;
        let (buffer, canvas) = self
            .pool
            .create_buffer(width, height, width * 4, wl_shm::Format::Argb8888)
            .map_err(|error| format!("could not create Wayland buffer: {error}"))?;
        for (destination, source) in canvas.chunks_exact_mut(4).zip(frame.rgba().chunks_exact(4)) {
            destination[0] = source[2];
            destination[1] = source[1];
            destination[2] = source[0];
            destination[3] = source[3];
        }
        let surface = self.shell.surface();
        surface.damage_buffer(0, 0, width, height);
        surface.frame(qh, FrameCallbackData(surface.clone()));
        buffer
            .attach_to(surface)
            .map_err(|error| format!("could not attach Wayland buffer: {error}"))?;
        self.shell.commit();
        Ok(())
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
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        self.needs_draw = true;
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
            if event.surface != *self.shell.surface() {
                continue;
            }
            self.pointer_position = (event.position.0, event.position.1);
            match event.kind {
                PointerEventKind::Motion { .. } => {
                    if let Some(mut open) = self.menu {
                        let hovered = self.menu_hit(open);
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
                        } else if matches!(self.shell, Shell::Window(_)) {
                            // Wayland does not let clients position a normal
                            // toplevel, so hand the drag to the compositor.
                            self.shell
                                .start_window_move(self.seat.as_ref(), drag.serial);
                            self.drag_remainder = (0.0, 0.0);
                            self.pointer_position = (event.position.0, event.position.1);
                            continue;
                        } else {
                            let applied = self.move_layer_by(delta);
                            drag.record_applied(delta, applied);
                        }
                    }
                    self.drag = Some(drag);
                }
                PointerEventKind::Press { button, serial, .. } => {
                    let now = unix_millis();
                    if button == BTN_RIGHT {
                        let (x, y) = self.logical_position();
                        self.menu = Some(OpenMenu {
                            origin: (x, y),
                            hovered: None,
                        });
                        self.needs_draw = true;
                        continue;
                    }
                    if button != BTN_LEFT {
                        continue;
                    }
                    if let Some(open) = self.menu {
                        if let Some(index) = self.menu_hit(open) {
                            self.choose_menu(index);
                        } else {
                            self.menu = None;
                            self.needs_draw = true;
                        }
                        continue;
                    }
                    let state = self.service.snapshot(now);
                    let (x, y) = self.logical_position();
                    let alert_hit = state
                        .alerts
                        .first()
                        .is_some_and(|alert| self.renderer.alert_hit(alert, x, y));
                    if alert_hit {
                        if let Some(url) = state.alerts[0].url.as_deref() {
                            open_url(url);
                        }
                        self.service.dismiss_oldest(now);
                        self.last_tap_ms = now;
                        self.needs_draw = true;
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
                PointerEventKind::Leave { .. } => {
                    // A Wayland pointer keeps its focus while a button is held,
                    // so leaving without a release should not lose the drag.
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

/// Open an http(s) link using the first available desktop opener.
fn open_url(url: &str) {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        eprintln!("pet-desktop: refusing to open non-http URL");
        return;
    }

    let openers: [(&str, &[&str]); 3] = [
        ("xdg-open", &[]),
        ("gio", &["open"]),
        ("sensible-browser", &[]),
    ];
    let mut last_error = None;
    for (program, args) in openers {
        match Command::new(program).args(args).arg(url).spawn() {
            Ok(_) => return,
            Err(error) => last_error = Some(format!("{program}: {error}")),
        }
    }
    eprintln!(
        "pet-desktop: could not open {url} ({}); install xdg-utils or gio",
        last_error.unwrap_or_else(|| "no opener available".to_owned())
    );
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
         the full action menu. A bubble with a URL opens it in your browser when\n\
         clicked. The pet never captures keyboard input; use the 'Quit pet' menu\n\
         entry to close it.\n"
    );
}

#[cfg(test)]
mod layer_margin_tests {
    use super::clamp_layer_margin;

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

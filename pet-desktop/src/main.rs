use gtk::prelude::*;
use gtk4 as gtk;
#[cfg(feature = "layer-shell")]
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell as _};
use pet_core::{
    default_state_path, load_pet, save_pet, unix_millis, Action, Pet, Species, DEFAULT_LISTEN_ADDR,
    DEFAULT_PET_NAME,
};
use pet_render::{Frame, Renderer, Scene};
use pet_server::{spawn, ServerOptions, Service};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

const APP_ID: &str = "me.shylock.Pet";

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

    let service = Arc::new(Service::new(pet));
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

    let app = gtk::Application::builder().application_id(APP_ID).build();
    let service_for_activate = Arc::clone(&service);
    let options_for_activate = options.clone_for_activate();
    let window_holder: Rc<RefCell<Option<gtk::ApplicationWindow>>> = Rc::new(RefCell::new(None));

    app.connect_activate(move |app| {
        if let Some(window) = window_holder.borrow().as_ref() {
            window.present();
            return;
        }
        let window = build_window(app, &service_for_activate, &options_for_activate);
        *window_holder.borrow_mut() = Some(window);
    });

    let service_for_shutdown = Arc::clone(&service);
    let state_file = options.state_file.clone();
    let persist = options.persist;
    app.connect_shutdown(move |_| {
        if persist {
            let pet = service_for_shutdown.pet(unix_millis());
            if let Err(error) = save_pet(&state_file, &pet) {
                eprintln!("pet-desktop: could not save state: {error}");
            }
        }
    });

    let status = app.run_with_args(&["pet-desktop"]);
    if let Some(server) = server {
        server.shutdown();
    }
    if status != gtk::glib::ExitCode::SUCCESS {
        return Err(format!("GTK exited with {status:?}"));
    }
    Ok(())
}

#[cfg(feature = "layer-shell")]
fn setup_layer_shell(window: &gtk::ApplicationWindow, enabled: bool) -> bool {
    let supported = enabled
        && std::env::var_os("WAYLAND_DISPLAY").is_some()
        && gtk4_layer_shell::is_supported();
    if supported {
        window.init_layer_shell();
        window.set_namespace(Some("pet"));
        window.set_layer(Layer::Overlay);
        window.set_anchor(Edge::Bottom, true);
        window.set_anchor(Edge::Right, true);
        window.set_margin(Edge::Bottom, 24);
        window.set_margin(Edge::Right, 24);
        window.set_exclusive_zone(0);
        window.set_keyboard_mode(KeyboardMode::OnDemand);
    }
    supported
}

#[cfg(not(feature = "layer-shell"))]
fn setup_layer_shell(_window: &gtk::ApplicationWindow, _enabled: bool) -> bool {
    false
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

fn build_window(
    app: &gtk::Application,
    service: &Arc<Service>,
    options: &ActivateOptions,
) -> gtk::ApplicationWindow {
    let renderer = match Renderer::new(options.scale) {
        Ok(renderer) => Rc::new(renderer),
        Err(error) => {
            eprintln!("pet-desktop: {error}; using 1x scale");
            Rc::new(Renderer::new(1.0).expect("bundled font"))
        }
    };
    let width = renderer.width() as i32;
    let height = renderer.height() as i32;

    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Pet")
        .decorated(false)
        .resizable(false)
        .default_width(width)
        .default_height(height)
        .build();
    window.set_size_request(width, height);

    install_css();

    let area = gtk::DrawingArea::new();
    area.set_content_width(width);
    area.set_content_height(height);
    area.set_size_request(width, height);
    area.set_hexpand(false);
    area.set_vexpand(false);
    window.set_child(Some(&area));

    let use_layer_shell = setup_layer_shell(&window, options.layer_shell);
    if !use_layer_shell {
        eprintln!(
            "pet-desktop: Wayland layer-shell unavailable; using a normal undecorated window"
        );
    }

    let renderer_for_draw = Rc::clone(&renderer);
    let service_for_draw = Arc::clone(service);
    area.set_draw_func(move |_, context, _, _| {
        let now = unix_millis();
        let state = service_for_draw.snapshot(now);
        let scene = Scene {
            pet: &state.pet,
            alerts: &state.alerts,
            now_ms: now,
        };
        let frame = renderer_for_draw.render(&scene);
        paint_frame(context, &frame);
    });

    // Keep the animation and passive simulation moving.
    let area_for_tick = area.clone();
    let service_for_tick = Arc::clone(service);
    let save_path = options.state_file.clone();
    let persist = options.persist;
    let last_save = Rc::new(Cell::new(unix_millis()));
    gtk::glib::timeout_add_local(Duration::from_millis(50), move || {
        let now = unix_millis();
        let pet = service_for_tick.tick(now);
        if persist && now.saturating_sub(last_save.get()) >= 30_000 {
            if let Err(error) = save_pet(&save_path, &pet) {
                eprintln!("pet-desktop: could not save state: {error}");
            }
            last_save.set(now);
        }
        area_for_tick.queue_draw();
        gtk::glib::ControlFlow::Continue
    });

    let popover = build_menu(&window, service, &area);

    // Left click: dismiss a visible alert, otherwise cuddle the pet.
    let click = gtk::GestureClick::new();
    click.set_button(1);
    let service_for_click = Arc::clone(service);
    let popover_for_click = popover.clone();
    let scale_for_click = renderer.scale();
    click.connect_pressed(move |gesture, presses, _x, y| {
        let button = gesture.current_button();
        if button == 3 {
            popover_for_click.popup();
            return;
        }
        if button != 1 {
            return;
        }
        let now = unix_millis();
        let state = service_for_click.snapshot(now);
        // The bubble occupies the upper part of the canvas. Clicking it
        // dismisses the oldest alert; clicking the pet gives affection.
        if !state.alerts.is_empty() && y < 250.0 * f64::from(scale_for_click) {
            service_for_click.dismiss_oldest(now);
        } else if presses >= 2 {
            service_for_click.interact(Action::Feed, now);
        } else {
            service_for_click.interact(Action::Cuddle, now);
        }
    });
    area.add_controller(click);

    // Right-click opens the action menu.
    let right_click = gtk::GestureClick::new();
    right_click.set_button(3);
    let popover_for_right = popover.clone();
    right_click.connect_pressed(move |gesture, _, x, y| {
        gesture.set_state(gtk::EventSequenceState::Claimed);
        popover_for_right
            .set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover_for_right.popup();
    });
    area.add_controller(right_click);

    // Escape closes the pet when the layer surface has keyboard focus.
    let key = gtk::EventControllerKey::new();
    let window_for_key = window.clone();
    key.connect_key_pressed(move |_, key, _, _| {
        if key == gtk::gdk::Key::Escape {
            window_for_key.close();
            gtk::glib::Propagation::Stop
        } else {
            gtk::glib::Propagation::Proceed
        }
    });
    window.add_controller(key);

    window.present();
    window
}

fn build_menu(
    window: &gtk::ApplicationWindow,
    service: &Arc<Service>,
    area: &gtk::DrawingArea,
) -> gtk::Popover {
    let popover = gtk::Popover::new();
    popover.set_has_arrow(true);
    popover.set_parent(area);

    let container = gtk::Box::new(gtk::Orientation::Vertical, 4);
    container.set_margin_top(8);
    container.set_margin_bottom(8);
    container.set_margin_start(8);
    container.set_margin_end(8);

    let title = gtk::Label::new(Some("What should we do?"));
    title.add_css_class("menu-title");
    container.append(&title);

    for action in [
        Action::Feed,
        Action::Play,
        Action::Cuddle,
        Action::Sleep,
        Action::Wake,
        Action::Clean,
        Action::Dance,
    ] {
        let button = gtk::Button::with_label(action.label());
        button.set_hexpand(true);
        let service = Arc::clone(service);
        let popover_for_button = popover.clone();
        button.connect_clicked(move |_| {
            service.interact(action, unix_millis());
            popover_for_button.popdown();
        });
        container.append(&button);
    }

    let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
    container.append(&separator);

    let dismiss = gtk::Button::with_label("Dismiss all alerts");
    let service_for_dismiss = Arc::clone(service);
    let popover_for_dismiss = popover.clone();
    dismiss.connect_clicked(move |_| {
        service_for_dismiss.clear_alerts(unix_millis());
        popover_for_dismiss.popdown();
    });
    container.append(&dismiss);

    let quit = gtk::Button::with_label("Quit pet");
    let window_for_quit = window.clone();
    let popover_for_quit = popover.clone();
    quit.connect_clicked(move |_| {
        popover_for_quit.popdown();
        window_for_quit.close();
    });
    container.append(&quit);

    popover.set_child(Some(&container));
    popover
}

fn install_css() {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let provider = gtk::CssProvider::new();
    provider.load_from_data(
        "window, window.background, drawingarea { background: transparent; }\n\
         popover > contents { background: #2b2436; color: #f7f1e8; border-radius: 12px; padding: 4px; }\n\
         popover button { background: transparent; color: #f7f1e8; border-radius: 8px; padding: 7px 12px; }\n\
         popover button:hover { background: rgba(255,255,255,0.12); }\n\
         popover .menu-title { font-weight: bold; opacity: 0.75; padding: 4px 8px; }\n",
    );
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

fn paint_frame(context: &gtk::cairo::Context, frame: &Frame) {
    let Ok(mut surface) = gtk::cairo::ImageSurface::create(
        gtk::cairo::Format::ARgb32,
        frame.width as i32,
        frame.height as i32,
    ) else {
        return;
    };
    let bytes = frame.bgra_bytes();
    {
        let Ok(mut data) = surface.data() else {
            return;
        };
        if data.len() < bytes.len() {
            return;
        }
        data[..bytes.len()].copy_from_slice(&bytes);
    }
    surface.mark_dirty();
    let _ = context.set_source_surface(&surface, 0.0, 0.0);
    let _ = context.paint();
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
           -h, --help            show this help\n\
         \n\
         Click the pet to cuddle, double-click to feed, click a bubble to dismiss\n\
         it, and right-click for the full action menu. Escape quits.\n"
    );
}

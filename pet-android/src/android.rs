use crate::alert_input::AlertInput;
use android_activity::input::{InputEvent, MotionAction};
use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
use ndk::native_window::NativeWindow;
use pet_audio::{Notifier, SoundConfig};
use pet_core::{load_or_recover_pet, save_pet, unix_millis, Action, Pet};
use pet_render::{Frame, Renderer, Scene, LOGICAL_HEIGHT, LOGICAL_WIDTH};
use pet_server::{spawn, ServerHandle, ServerOptions, Service};
use raw_window_handle::{
    AndroidDisplayHandle, DisplayHandle, HandleError, HasDisplayHandle, RawDisplayHandle,
};
use rustix::time::{clock_gettime, ClockId};
use softbuffer::{Context, Surface};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

jni::bind_java_type! {
    Uri => "android.net.Uri",
    methods {
        static fn parse(uri_string: JString) -> Uri,
    },
}

jni::bind_java_type! {
    Intent => "android.content.Intent",
    type_map = {
        Uri => "android.net.Uri",
    },
    fields {
        static action_view {
            sig = JString,
            name = "ACTION_VIEW",
            get = action_view,
        },
    },
    constructors {
        fn new(action: JString, uri: Uri),
    },
}

jni::bind_java_type! {
    JavaContext => "android.content.Context",
}

jni::bind_java_type! {
    Activity => "android.app.Activity",
    type_map = {
        JavaContext => "android.content.Context",
        Intent => "android.content.Intent",
    },
    is_instance_of = {
        context: JavaContext,
    },
    methods {
        fn start_activity(intent: Intent),
    },
}

/// `softbuffer` only needs the display handle on desktop; the Android backend
/// ignores it after dispatch, so a zero-sized token is sufficient.
#[derive(Debug)]
struct AndroidDisplay;

impl HasDisplayHandle for AndroidDisplay {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let raw = RawDisplayHandle::Android(AndroidDisplayHandle::new());
        // SAFETY: the Android display handle carries no borrowed resources.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
}

struct RenderSurface {
    _context: Context<AndroidDisplay>,
    surface: Surface<AndroidDisplay, NativeWindow>,
    renderer: Renderer,
    alert_input: AlertInput,
    background: Vec<u32>,
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
}

fn open_url(app: &AndroidApp, url: &str) {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        log::warn!("refusing to open non-http alert URL");
        return;
    }
    let main_thread_app = app.clone();
    let url = url.to_owned();
    app.run_on_java_main_thread(Box::new(move || {
        let jvm = unsafe { jni::JavaVM::from_raw(main_thread_app.vm_as_ptr() as _) };
        if let Err(error) = jvm.attach_current_thread(|env| -> jni::errors::Result<()> {
            let raw_activity = main_thread_app.activity_as_ptr() as jni::sys::jobject;
            let activity =
                unsafe { env.as_cast_raw::<jni::refs::Global<Activity>>(&raw_activity)? };
            let url_string = jni::objects::JString::from_str(env, &url)?;
            let uri = Uri::parse(env, &url_string)?;
            let action = Intent::action_view(env)?;
            let intent = Intent::new(env, &action, &uri)?;
            activity.start_activity(env, &intent)
        }) {
            log::error!("could not open alert link: {error:?}");
        }
    }));
}

#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info),
    );
    log::info!("pet-android starting");

    let now = unix_millis();
    let mut state_path = app.internal_data_path().map(|path| path.join("pet.json"));
    let mut pet = match state_path.as_deref().map(load_or_recover_pet).transpose() {
        Ok(saved) => saved.flatten(),
        Err(error) => {
            log::warn!("could not load pet, disabling persistence: {error}");
            state_path = None;
            None
        }
    }
    .unwrap_or_else(|| Pet::default_at(now));
    pet.tick(now);
    let notifier = Arc::new(Notifier::new(SoundConfig::from_env()));
    let ring_notifier = Arc::clone(&notifier);
    let confirm_notifier = Arc::clone(&notifier);
    let service = Arc::new(
        Service::new(pet)
            .with_notifier(move |alert| ring_notifier.ring_alert(alert))
            .with_dismiss_notifier(move |alert| confirm_notifier.confirm(&alert.id)),
    );

    // `adb forward tcp:47831 tcp:47831` lets a host script reach the app's
    // loopback server, and other apps on the device can use the same API.
    let _server: Option<ServerHandle> = match spawn(
        Arc::clone(&service),
        "127.0.0.1:47831",
        ServerOptions::default(),
    ) {
        Ok(server) => {
            log::info!("pet-android alert API at {}", server.url());
            Some(server)
        }
        Err(error) => {
            log::warn!("pet-android alert API unavailable: {error}");
            None
        }
    };

    let mut display: Option<RenderSurface> = None;
    let mut input_available = false;
    let mut dirty = true;
    let mut destroyed = false;
    let mut save_requested = false;
    let mut last_render = 0u64;
    let mut last_save = now;
    let mut last_tap = 0u64;

    while !destroyed {
        app.poll_events(Some(Duration::from_millis(16)), |event| match event {
            PollEvent::Main(MainEvent::InitWindow { .. })
            | PollEvent::Main(MainEvent::WindowResized { .. }) => {
                if let Some(window) = app.native_window() {
                    match RenderSurface::new(window) {
                        Ok(surface) => {
                            log::info!("native window {}x{}", surface.width, surface.height);
                            display = Some(surface);
                            dirty = true;
                        }
                        Err(error) => log::error!("could not create render surface: {error}"),
                    }
                }
            }
            PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                display = None;
            }
            PollEvent::Main(MainEvent::RedrawNeeded { .. }) => {
                dirty = true;
            }
            PollEvent::Main(MainEvent::InputAvailable) => {
                input_available = true;
            }
            PollEvent::Main(MainEvent::Pause)
            | PollEvent::Main(MainEvent::Stop)
            | PollEvent::Main(MainEvent::SaveState { .. }) => {
                save_requested = true;
            }
            PollEvent::Main(MainEvent::Destroy) => {
                destroyed = true;
            }
            _ => {}
        });

        if input_available {
            input_available = false;
            let app_for_links = app.clone();
            if let Ok(mut iter) = app.input_events_iter() {
                loop {
                    let read = iter.next(|event| {
                        let InputEvent::MotionEvent(motion) = event else {
                            return InputStatus::Unhandled;
                        };
                        if motion.action() != MotionAction::Down {
                            return InputStatus::Handled;
                        }
                        let Some(display) = display.as_ref() else {
                            return InputStatus::Handled;
                        };
                        if !display.alert_input.accepts(motion.event_time()) {
                            return InputStatus::Handled;
                        }
                        let pointer = motion.pointer_at_index(motion.pointer_index());
                        let now = unix_millis();
                        let scale = display.renderer.scale();
                        let x = (pointer.x() - display.origin_x as f32) / scale;
                        let y = (pointer.y() - display.origin_y as f32) / scale;
                        let target = display
                            .alert_input
                            .target
                            .as_ref()
                            .filter(|target| target.contains(x, y));
                        if let Some(target) = target {
                            if let Some(alert) = service.dismiss_active(&target.id, now) {
                                if let Some(url) = alert.url.as_deref() {
                                    open_url(&app_for_links, url);
                                }
                            }
                        } else {
                            let action = if now.saturating_sub(last_tap) < 380 {
                                Action::Feed
                            } else {
                                Action::Cuddle
                            };
                            service.interact(action, now);
                            last_tap = now;
                        }
                        dirty = true;
                        InputStatus::Handled
                    });
                    if !read {
                        break;
                    }
                }
            }
        }

        let now = unix_millis();
        if dirty || now.saturating_sub(last_render) >= 33 {
            if let Some(surface) = display.as_mut() {
                match surface.present(&service, now) {
                    Ok(()) => dirty = false,
                    Err(error) => log::error!("render failed: {error}"),
                }
                last_render = now;
            }
        }

        if (save_requested || now.saturating_sub(last_save) >= 30_000) && state_path.is_some() {
            let pet = service.pet(now);
            if let Some(path) = state_path.as_ref() {
                if let Err(error) = save_pet(path, &pet) {
                    log::warn!("could not save pet: {error}");
                }
            }
            last_save = now;
            save_requested = false;
        }
    }

    if let Some(path) = state_path.as_ref() {
        let _ = save_pet(path, &service.pet(unix_millis()));
    }
    log::info!("pet-android stopped");
}

impl RenderSurface {
    fn new(window: NativeWindow) -> Result<Self, String> {
        let window_width = window.width().max(1) as u32;
        let window_height = window.height().max(1) as u32;
        let scale = ((window_width as f32 / LOGICAL_WIDTH)
            .min(window_height as f32 / LOGICAL_HEIGHT)
            * 0.88)
            .clamp(0.5, 4.0);
        let renderer = Renderer::new(scale).map_err(|error| error.to_string())?;
        let context = Context::new(AndroidDisplay).map_err(|error| error.to_string())?;
        let mut surface = Surface::new(&context, window).map_err(|error| error.to_string())?;
        surface
            .resize(
                NonZeroU32::new(window_width).ok_or("zero window width")?,
                NonZeroU32::new(window_height).ok_or("zero window height")?,
            )
            .map_err(|error| error.to_string())?;
        let background = make_background(window_width, window_height);
        let origin_x = (window_width as i32 - renderer.width() as i32) / 2;
        let origin_y = (window_height as i32 - renderer.height() as i32) / 2;
        Ok(Self {
            _context: context,
            surface,
            renderer,
            alert_input: AlertInput::default(),
            background,
            width: window_width,
            height: window_height,
            origin_x,
            origin_y,
        })
    }

    fn present(&mut self, service: &Service, now_ms: u64) -> Result<(), String> {
        let state = service.snapshot(now_ms);
        let scene = Scene {
            pet: &state.pet,
            alerts: &state.alerts,
            now_ms,
        };
        let frame = self.renderer.render(&scene);
        let mut buffer = self
            .surface
            .buffer_mut()
            .map_err(|error| error.to_string())?;
        let width = buffer.width().get() as usize;
        let height = buffer.height().get() as usize;
        if width != self.background.len() / height.max(1) {
            self.background = make_background(width as u32, height as u32);
        }
        buffer.copy_from_slice(&self.background);
        blit_centered(
            &mut buffer,
            &frame,
            self.origin_x,
            self.origin_y,
            width,
            height,
        );
        buffer.present().map_err(|error| error.to_string())?;
        // MotionEvent.event_time() uses the monotonic clock in nanoseconds.
        let now = clock_gettime(ClockId::Monotonic);
        self.alert_input.posted(
            self.renderer.alert_target(&scene),
            now.tv_sec * 1_000_000_000 + now.tv_nsec,
        );
        Ok(())
    }
}

fn make_background(width: u32, height: u32) -> Vec<u32> {
    let mut pixels = Vec::with_capacity((width * height) as usize);
    let height = height.max(1) as f32;
    for y in 0..height as u32 {
        let t = y as f32 / height;
        let r = (31.0 + 27.0 * t) as u32;
        let g = (27.0 + 17.0 * t) as u32;
        let b = (44.0 + 26.0 * t) as u32;
        let color = 0xff00_0000 | (r << 16) | (g << 8) | b;
        pixels.extend(std::iter::repeat_n(color, width as usize));
    }
    pixels
}

fn blit_centered(
    destination: &mut [u32],
    frame: &Frame,
    origin_x: i32,
    origin_y: i32,
    width: usize,
    height: usize,
) {
    let words = frame.argb_words();
    let frame_width = frame.width as usize;
    let frame_height = frame.height as usize;
    for fy in 0..frame_height {
        let y = origin_y + fy as i32;
        if y < 0 || y >= height as i32 {
            continue;
        }
        for fx in 0..frame_width {
            let x = origin_x + fx as i32;
            if x < 0 || x >= width as i32 {
                continue;
            }
            let source = words[fy * frame_width + fx];
            if source >> 24 == 0 {
                continue;
            }
            let index = y as usize * width + x as usize;
            destination[index] = blend(destination[index], source);
        }
    }
}

fn blend(destination: u32, source: u32) -> u32 {
    let alpha = (source >> 24) & 0xff;
    if alpha == 255 {
        return 0xff00_0000
            | ((source >> 16) & 0xff) << 16
            | ((source >> 8) & 0xff) << 8
            | (source & 0xff);
    }
    let inverse = 255 - alpha;
    let r = ((source >> 16) & 0xff) + (((destination >> 16) & 0xff) * inverse / 255);
    let g = ((source >> 8) & 0xff) + (((destination >> 8) & 0xff) * inverse / 255);
    let b = (source & 0xff) + ((destination & 0xff) * inverse / 255);
    0xff00_0000 | (r.min(255) << 16) | (g.min(255) << 8) | b.min(255)
}

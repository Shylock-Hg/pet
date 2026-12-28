//! Thread-safe pet service plus a small, dependency-free HTTP interface.
//!
//! The HTTP server is intentionally tiny: it binds to loopback by default and
//! understands the handful of routes documented in `docs/protocol.md`.  This
//! keeps the alert surface usable from curl, shell scripts, editors and other
//! local programs without pulling a full web framework into the desktop app.

use pet_core::{
    unix_millis, Action, Alert, AlertCenter, AlertError, AlertRequest, Mood, Pet, Severity,
    DEFAULT_LISTEN_ADDR,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;
// Enough for a full queue of starts and a bulk dismissal.
const NOTIFICATION_BACKLOG: usize = 64;

/// Optional callback invoked when an alert is ready for delivery.
///
/// Notifications run in queue order on a worker, outside the state lock.
/// Keep callbacks short and avoid submitting alert changes from a callback.
/// A full worker queue applies backpressure to alert changes.
pub type AlertNotifier = Arc<dyn Fn(&Alert) + Send + Sync + 'static>;
type ResumeNotifier = Arc<dyn Fn(Option<&str>, Option<&Alert>) + Send + Sync>;

/// Shared state used by every frontend and the HTTP thread.
pub struct Service {
    inner: Mutex<Inner>,
    notifications: Mutex<Notifications>,
    started_at_ms: u64,
    notifier: Option<AlertNotifier>,
    dismiss_notifier: Option<AlertNotifier>,
    pause_notifier: Option<Arc<dyn Fn() + Send + Sync>>,
    resume_notifier: Option<ResumeNotifier>,
}

impl std::fmt::Debug for Service {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Service")
            .field("inner", &self.inner)
            .field("started_at_ms", &self.started_at_ms)
            .field("notifier", &self.notifier.is_some())
            .field("dismiss_notifier", &self.dismiss_notifier.is_some())
            .field("pause_notifier", &self.pause_notifier.is_some())
            .field("resume_notifier", &self.resume_notifier.is_some())
            .finish()
    }
}

#[derive(Debug)]
struct Inner {
    pet: Pet,
    alerts: AlertCenter,
}

type Notification = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Notifications {
    sender: Option<mpsc::SyncSender<Notification>>,
    resumed_id: Option<String>,
}

impl Notifications {
    fn notify(&mut self, callback: &Option<AlertNotifier>, alert: &Alert) {
        let Some(callback) = callback else { return };
        let callback = Arc::clone(callback);
        let alert = alert.clone();
        self.enqueue(Box::new(move || callback(&alert)));
    }

    fn sender(&mut self) -> Option<&mpsc::SyncSender<Notification>> {
        if self.sender.is_none() {
            let (tx, rx) = mpsc::sync_channel::<Notification>(NOTIFICATION_BACKLOG);
            if let Err(error) = thread::Builder::new()
                .name("pet-notifications".into())
                .spawn(move || {
                    for notify in rx {
                        notify();
                    }
                })
            {
                eprintln!("pet-server: could not start notification worker: {error}");
                return None;
            }
            self.sender = Some(tx);
        }
        self.sender.as_ref()
    }

    fn enqueue(&mut self, notification: Notification) {
        if self
            .sender()
            .is_some_and(|sender| sender.send(notification).is_err())
        {
            eprintln!("pet-server: notification worker stopped");
            self.sender = None;
        }
    }
}

/// Serialisable state returned by `GET /v1/state`.
#[derive(Debug, Clone, Serialize)]
pub struct StateSnapshot {
    pub pet: Pet,
    pub mood: Mood,
    pub alerts: Vec<Alert>,
    pub server: ServerInfo,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerInfo {
    pub version: &'static str,
    pub started_at_ms: u64,
    pub uptime_ms: u64,
    pub alert_count: usize,
}

impl Service {
    pub fn new(pet: Pet) -> Self {
        Self {
            inner: Mutex::new(Inner {
                pet,
                alerts: AlertCenter::new(),
            }),
            notifications: Mutex::default(),
            started_at_ms: unix_millis(),
            notifier: None,
            dismiss_notifier: None,
            pause_notifier: None,
            resume_notifier: None,
        }
    }

    /// Start a ringtone on delivery, including when pending alerts resume.
    pub fn with_notifier(mut self, notifier: impl Fn(&Alert) + Send + Sync + 'static) -> Self {
        self.notifier = Some(Arc::new(notifier));
        self
    }

    /// Install a callback that is invoked whenever an alert is confirmed by
    /// being dismissed, so frontends can stop its ringtone early.
    pub fn with_dismiss_notifier(
        mut self,
        notifier: impl Fn(&Alert) + Send + Sync + 'static,
    ) -> Self {
        self.dismiss_notifier = Some(Arc::new(notifier));
        self
    }

    /// Silence all ringtones on pause, including ones that outlived their
    /// bubbles. Run in delivery order so a delayed start cannot escape it.
    pub fn with_pause_notifier(mut self, notifier: impl Fn() + Send + Sync + 'static) -> Self {
        self.pause_notifier = Some(Arc::new(notifier));
        self
    }

    /// Override the usual start callback for pending bubbles. Stop the previous
    /// resumed ringtone by ID even when it expired without a dismissal.
    pub fn with_resume_notifier(
        mut self,
        notifier: impl Fn(Option<&str>, Option<&Alert>) + Send + Sync + 'static,
    ) -> Self {
        self.resume_notifier = Some(Arc::new(notifier));
        self
    }

    pub fn default_pet() -> Self {
        Self::new(Pet::default_at(unix_millis()))
    }

    /// Unlike the HTTP snapshot, this excludes pending alerts and uses
    /// display time for the renderer without pausing the pet's simulation.
    pub fn display_snapshot(&self, now_ms: u64) -> (Pet, Vec<Alert>) {
        // If another change is still sending notifications, let the next
        // frame pick up the visible bubble instead of waiting on that sender.
        let notifications = self.notifications.try_lock().ok();
        let mut inner = self.inner.lock().expect("pet state mutex poisoned");
        inner.pet.tick(now_ms);
        let scene = (inner.pet.clone(), inner.alerts.for_display(now_ms));
        if let Some(mut notifications) = notifications {
            self.sync_resumed(&mut notifications, inner);
        }
        scene
    }

    // HTTP reads can advance expiry before a frame does. Compare the current
    // front with the last one we notified, skipping any that are already gone.
    fn sync_resumed(&self, notifications: &mut Notifications, inner: MutexGuard<'_, Inner>) {
        let current = inner.alerts.resumed_front();
        if current.map(|a| &a.id) == notifications.resumed_id.as_ref() {
            return;
        }
        let current = current.cloned();
        drop(inner);
        let id = current.as_ref().map(|a| a.id.clone());
        let change: Notification = if let Some(callback) = self.resume_notifier.clone() {
            let previous = notifications.resumed_id.clone();
            Box::new(move || callback(previous.as_deref(), current.as_ref()))
        } else if let (Some(callback), Some(alert)) = (self.notifier.clone(), current) {
            Box::new(move || callback(&alert))
        } else {
            notifications.resumed_id = id;
            return;
        };
        // A full queue must not stall drawing. Retry on the next frame
        // against whichever bubble is then visible.
        if let Some(sender) = notifications.sender() {
            match sender.try_send(change) {
                Ok(()) => notifications.resumed_id = id,
                Err(mpsc::TrySendError::Full(_)) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => notifications.sender = None,
            }
        }
    }

    pub fn snapshot(&self, now_ms: u64) -> StateSnapshot {
        let mut inner = self.inner.lock().expect("pet state mutex poisoned");
        inner.pet.tick(now_ms);
        let alerts = inner.alerts.active(now_ms);
        let alert_count = alerts.len();
        StateSnapshot {
            mood: inner.pet.mood(),
            pet: inner.pet.clone(),
            alerts,
            server: ServerInfo {
                version: env!("CARGO_PKG_VERSION"),
                started_at_ms: self.started_at_ms,
                uptime_ms: now_ms.saturating_sub(self.started_at_ms),
                alert_count,
            },
        }
    }

    pub fn pet(&self, now_ms: u64) -> Pet {
        let mut inner = self.inner.lock().expect("pet state mutex poisoned");
        inner.pet.tick(now_ms);
        inner.pet.clone()
    }

    pub fn tick(&self, now_ms: u64) -> Pet {
        self.pet(now_ms)
    }

    // Serialize each alert change with its notifications, so cancellation
    // cannot overtake start. Release the state lock before a bounded send
    // so even a busy worker can still read state and the pet can keep ticking.
    fn alert_change(&self) -> (MutexGuard<'_, Notifications>, MutexGuard<'_, Inner>) {
        let notifications = self
            .notifications
            .lock()
            .expect("notification mutex poisoned");
        let inner = self.inner.lock().expect("pet state mutex poisoned");
        (notifications, inner)
    }

    pub fn alerts_enabled(&self) -> bool {
        let inner = self.inner.lock().expect("pet state mutex poisoned");
        !inner.alerts.is_paused()
    }

    pub fn toggle_alerts(&self, now_ms: u64) {
        self.toggle_alerts_with_clock(|| now_ms);
    }

    /// Sample the desktop clock after any preceding push has joined the queue.
    pub fn toggle_alerts_with_clock(&self, clock: impl FnOnce() -> u64) {
        let (mut notifications, mut inner) = self.alert_change();
        let pause = !inner.alerts.is_paused();
        inner.alerts.set_paused(pause, clock());
        if pause {
            drop(inner);
            notifications.resumed_id = None;
            if let Some(callback) = self.pause_notifier.clone() {
                notifications.enqueue(Box::new(move || callback()));
            }
        } else {
            self.sync_resumed(&mut notifications, inner);
        }
    }

    pub fn push_alert(&self, request: AlertRequest, now_ms: u64) -> Result<Alert, AlertError> {
        self.push_alert_with_clock(request, || now_ms)
    }

    // Sample HTTP time after serialization. Waiting for another alert change
    // must not consume the next bubble's turn if this push evicts the front.
    fn push_alert_with_clock(
        &self,
        request: AlertRequest,
        clock: impl FnOnce() -> u64,
    ) -> Result<Alert, AlertError> {
        let (mut notifications, mut inner) = self.alert_change();
        let now_ms = clock();
        inner.pet.tick(now_ms);
        let alert = inner.alerts.push(request, now_ms)?;
        if !inner.alerts.is_paused() {
            let front = inner.alerts.resumed_front().map(|a| &a.id);
            let changed = notifications.resumed_id.as_ref() != front;
            drop(inner);
            // Eviction can remove the only record of a ringing bubble before
            // clear sees it. Stop it in order, even with no frame to draw.
            // Leave the next pending start to display_snapshot.
            if changed {
                if let (Some(previous), Some(callback)) = (
                    notifications.resumed_id.take(),
                    self.resume_notifier.clone(),
                ) {
                    notifications.enqueue(Box::new(move || callback(Some(&previous), None)));
                }
            }
            notifications.notify(&self.notifier, &alert);
        }
        Ok(alert)
    }

    pub fn dismiss_alert(&self, id: &str, now_ms: u64) -> bool {
        self.dismiss_one(|alerts| alerts.dismiss_one(id, now_ms))
            .is_some()
    }

    /// Return the exact alert the user saw, or nothing if it is now hidden.
    pub fn dismiss_active(&self, id: &str, now_ms: u64) -> Option<Alert> {
        self.dismiss_one(|alerts| alerts.dismiss_visible(id, now_ms))
    }

    pub fn dismiss_oldest(&self, now_ms: u64) -> Option<Alert> {
        self.dismiss_one(|alerts| alerts.dismiss_oldest(now_ms))
    }

    fn dismiss_one(
        &self,
        dismiss: impl FnOnce(&mut AlertCenter) -> Option<Alert>,
    ) -> Option<Alert> {
        let (mut notifications, mut inner) = self.alert_change();
        let alert = dismiss(&mut inner.alerts)?;
        drop(inner);
        notifications.notify(&self.dismiss_notifier, &alert);
        Some(alert)
    }

    pub fn clear_alerts(&self, now_ms: u64) -> usize {
        let (mut notifications, mut inner) = self.alert_change();
        let alerts = inner.alerts.take_all(now_ms);
        drop(inner);
        for alert in &alerts {
            notifications.notify(&self.dismiss_notifier, alert);
        }
        alerts.len()
    }

    pub fn alert_history(&self, now_ms: u64) -> Vec<Alert> {
        let mut inner = self.inner.lock().expect("pet state mutex poisoned");
        inner.alerts.prune(now_ms);
        inner.alerts.history().to_vec()
    }

    pub fn interact(&self, action: Action, now_ms: u64) -> Pet {
        let mut inner = self.inner.lock().expect("pet state mutex poisoned");
        inner.pet.apply(action, now_ms);
        inner.pet.clone()
    }
}

/// Options for the HTTP alert listener.
#[derive(Debug, Clone)]
pub struct ServerOptions {
    /// Optional bearer token.  When set, every route except `/health` requires
    /// `Authorization: Bearer <token>` or `X-Pet-Token: <token>`.
    pub token: Option<String>,
    /// Send permissive CORS headers.  Enabled by default so browser-based
    /// helpers can call the loopback API.
    pub cors: bool,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            token: std::env::var("PET_API_TOKEN")
                .ok()
                .filter(|s| !s.is_empty()),
            cors: true,
        }
    }
}

/// Handle to a running alert server.  Dropping it stops the accept loop.
#[derive(Debug)]
pub struct ServerHandle {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
}

impl ServerHandle {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the blocking accept() call.  There is no portable way to wake it
        // otherwise with std's TcpListener.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(150));
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Bind and spawn the HTTP interface.  Pass port `0` to let the OS choose.
pub fn spawn(
    service: Arc<Service>,
    addr: impl ToSocketAddrs,
    options: ServerOptions,
) -> std::io::Result<ServerHandle> {
    let listener = TcpListener::bind(addr)?;
    let addr = listener.local_addr()?;
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let options = Arc::new(options);

    thread::Builder::new()
        .name("pet-alert-http".into())
        .spawn(move || {
            for incoming in listener.incoming() {
                if thread_stop.load(Ordering::SeqCst) {
                    break;
                }
                match incoming {
                    Ok(stream) => {
                        let service = Arc::clone(&service);
                        let options = Arc::clone(&options);
                        // Handle each request on a short-lived thread so a
                        // slow client cannot stall the UI or another alert.
                        let _ = thread::Builder::new()
                            .name("pet-alert-request".into())
                            .spawn(move || {
                                let _ = handle_connection(stream, &service, &options);
                            });
                    }
                    Err(error) => {
                        if !thread_stop.load(Ordering::SeqCst) {
                            eprintln!("pet-server: accept failed: {error}");
                        }
                    }
                }
            }
        })?;

    Ok(ServerHandle { addr, stop })
}

/// Convenience wrapper using the default loopback address.
pub fn spawn_default(
    service: Arc<Service>,
    options: ServerOptions,
) -> std::io::Result<ServerHandle> {
    spawn(service, DEFAULT_LISTEN_ADDR, options)
}

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct HttpResponse {
    status: u16,
    reason: &'static str,
    body: Vec<u8>,
    content_type: &'static str,
}

impl HttpResponse {
    fn json(status: u16, reason: &'static str, value: Value) -> Self {
        Self {
            status,
            reason,
            body: serde_json::to_vec(&value).unwrap_or_else(|_| b"{\"ok\":false}".to_vec()),
            content_type: "application/json; charset=utf-8",
        }
    }

    fn empty(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            body: Vec::new(),
            content_type: "text/plain; charset=utf-8",
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    service: &Service,
    options: &ServerOptions,
) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let peer = stream.peer_addr().ok();
    let mut reader = BufReader::new(stream.try_clone()?);

    let request = match read_request(&mut reader) {
        Ok(Some(request)) => request,
        Ok(None) => return Ok(()),
        Err(error) => {
            let too_large = error.to_string().contains("too large");
            let response = HttpResponse::json(
                if too_large { 413 } else { 400 },
                if too_large {
                    "Payload Too Large"
                } else {
                    "Bad Request"
                },
                json!({"ok": false, "error": error.to_string()}),
            );
            write_response(&mut stream, response, options)?;
            return Ok(());
        }
    };

    let now = unix_millis();
    let path = request.path.split('?').next().unwrap_or("/");
    let response = route(&request, path, service, options, now);
    if let Err(error) = write_response(&mut stream, response, options) {
        eprintln!("pet-server: response to {peer:?} failed: {error}");
    }
    Ok(())
}

fn read_request(reader: &mut BufReader<TcpStream>) -> std::io::Result<Option<HttpRequest>> {
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(None);
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_ascii_uppercase();
    let target = parts.next().unwrap_or_default().to_owned();
    if method.is_empty() || target.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "malformed request line",
        ));
    }

    let mut headers = HashMap::new();
    let mut header_bytes = request_line.len();
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        header_bytes += read;
        if header_bytes > MAX_HEADER_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "request headers too large",
            ));
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }

    let content_length = headers
        .get("content-length")
        .map(|value| value.parse::<usize>())
        .transpose()
        .map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid Content-Length")
        })?
        .unwrap_or(0);
    if content_length > MAX_BODY_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "request body too large",
        ));
    }
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body)?;

    Ok(Some(HttpRequest {
        method,
        path: target,
        headers,
        body,
    }))
}

fn route(
    request: &HttpRequest,
    path: &str,
    service: &Service,
    options: &ServerOptions,
    now: u64,
) -> HttpResponse {
    if request.method == "OPTIONS" {
        return HttpResponse::empty(204, "No Content");
    }

    let health_route = matches!(path, "/" | "/health" | "/v1/health");
    if !health_route && !authorized(request, options) {
        return HttpResponse::json(
            401,
            "Unauthorized",
            json!({"ok": false, "error": "missing or invalid bearer token"}),
        );
    }

    match (request.method.as_str(), path) {
        ("GET", "/") | ("GET", "/health") | ("GET", "/v1/health") => {
            let state = service.snapshot(now);
            HttpResponse::json(
                200,
                "OK",
                json!({
                    "ok": true,
                    "name": state.pet.name,
                    "version": env!("CARGO_PKG_VERSION"),
                    "uptime_ms": state.server.uptime_ms,
                    "alert_count": state.server.alert_count,
                }),
            )
        }
        ("GET", "/state") | ("GET", "/v1/state") => {
            let state = service.snapshot(now);
            HttpResponse::json(200, "OK", serde_json::to_value(state).unwrap_or_default())
        }
        ("GET", "/pet") | ("GET", "/v1/pet") => {
            let pet = service.pet(now);
            HttpResponse::json(
                200,
                "OK",
                json!({"ok": true, "mood": pet.mood(), "pet": pet}),
            )
        }
        ("GET", "/alerts") | ("GET", "/v1/alerts") => {
            let state = service.snapshot(now);
            HttpResponse::json(200, "OK", json!({"ok": true, "alerts": state.alerts}))
        }
        ("GET", "/alerts/history") | ("GET", "/v1/alerts/history") => {
            let history = service.alert_history(now);
            HttpResponse::json(200, "OK", json!({"ok": true, "alerts": history}))
        }
        ("POST", "/alert") | ("POST", "/alerts") | ("POST", "/v1/alerts") => {
            match parse_alert_request(request) {
                Ok(alert_request) => {
                    match service.push_alert_with_clock(alert_request, unix_millis) {
                        Ok(alert) => {
                            HttpResponse::json(201, "Created", json!({"ok": true, "alert": alert}))
                        }
                        Err(error) => HttpResponse::json(
                            422,
                            "Unprocessable Entity",
                            json!({"ok": false, "error": error.to_string()}),
                        ),
                    }
                }
                Err(error) => HttpResponse::json(
                    400,
                    "Bad Request",
                    json!({"ok": false, "error": error.to_string()}),
                ),
            }
        }
        ("POST", "/alerts/dismiss") | ("POST", "/v1/alerts/dismiss") => {
            match service.dismiss_one(|alerts| alerts.dismiss_oldest(unix_millis())) {
                Some(alert) => {
                    HttpResponse::json(200, "OK", json!({"ok": true, "dismissed": alert.id}))
                }
                None => HttpResponse::json(
                    404,
                    "Not Found",
                    json!({"ok": false, "error": "no active alerts"}),
                ),
            }
        }
        ("DELETE", "/alerts") | ("DELETE", "/v1/alerts") => {
            let count = service.clear_alerts(now);
            HttpResponse::json(200, "OK", json!({"ok": true, "dismissed": count}))
        }
        _ => route_with_id(request, path, service, now),
    }
}

fn route_with_id(request: &HttpRequest, path: &str, service: &Service, now: u64) -> HttpResponse {
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    // /v1/alerts/{id}, /alerts/{id}, /v1/interact/{action}, /interact/{action}
    let (kind, value) = match segments.as_slice() {
        ["v1", "alerts", id] | ["alerts", id] => ("alert", *id),
        ["v1", "alerts", id, "dismiss"] | ["alerts", id, "dismiss"] => ("dismiss", *id),
        ["v1", "interact", action] | ["interact", action] => ("interact", *action),
        _ => ("", ""),
    };

    match (request.method.as_str(), kind) {
        ("DELETE", "alert") | ("POST", "dismiss") => {
            if service
                .dismiss_one(|alerts| alerts.dismiss_one(value, unix_millis()))
                .is_some()
            {
                HttpResponse::json(200, "OK", json!({"ok": true, "dismissed": value}))
            } else {
                HttpResponse::json(
                    404,
                    "Not Found",
                    json!({"ok": false, "error": "alert not found or already dismissed"}),
                )
            }
        }
        ("POST", "interact") => match Action::parse(value) {
            Some(action) => {
                let pet = service.interact(action, now);
                HttpResponse::json(
                    200,
                    "OK",
                    json!({"ok": true, "action": action, "mood": pet.mood(), "pet": pet}),
                )
            }
            None => HttpResponse::json(
                400,
                "Bad Request",
                json!({
                    "ok": false,
                    "error": "unknown action",
                    "actions": ["feed", "play", "cuddle", "sleep", "wake", "clean", "dance"]
                }),
            ),
        },
        _ => {
            if known_path(path) {
                HttpResponse::json(
                    405,
                    "Method Not Allowed",
                    json!({"ok": false, "error": "method not allowed for this route"}),
                )
            } else {
                HttpResponse::json(
                    404,
                    "Not Found",
                    json!({"ok": false, "error": "route not found"}),
                )
            }
        }
    }
}

fn known_path(path: &str) -> bool {
    matches!(
        path,
        "/" | "/health"
            | "/v1/health"
            | "/state"
            | "/v1/state"
            | "/pet"
            | "/v1/pet"
            | "/alert"
            | "/alerts"
            | "/v1/alerts"
            | "/alerts/history"
            | "/v1/alerts/history"
            | "/alerts/dismiss"
            | "/v1/alerts/dismiss"
            | "/interact"
            | "/v1/interact"
    )
}

fn authorized(request: &HttpRequest, options: &ServerOptions) -> bool {
    let Some(expected) = options.token.as_deref() else {
        return true;
    };
    if let Some(value) = request.headers.get("x-pet-token") {
        return value == expected;
    }
    request
        .headers
        .get("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|value| value == expected)
}

fn parse_alert_request(request: &HttpRequest) -> Result<AlertRequest, String> {
    let content_type = request
        .headers
        .get("content-type")
        .map(String::as_str)
        .unwrap_or("text/plain");
    let body = std::str::from_utf8(&request.body)
        .map_err(|_| "request body must be valid UTF-8".to_owned())?;
    if body.trim().is_empty() {
        return Err("alert body is empty".to_owned());
    }

    if content_type.contains("application/json") {
        if let Ok(request) = serde_json::from_str::<AlertRequest>(body) {
            return Ok(request);
        }
        // Accept a bare JSON string as a shortcut: `"Build done"`.
        if let Ok(text) = serde_json::from_str::<String>(body) {
            return Ok(AlertRequest {
                body: text,
                ..Default::default()
            });
        }
        return Err("invalid alert JSON; expected title/body/severity/url/ttl_seconds".to_owned());
    }

    if content_type.contains("application/x-www-form-urlencoded") {
        let fields = parse_form(body);
        let get = |name: &str| fields.get(name).cloned().unwrap_or_default();
        let title = get("title");
        let body = fields
            .get("body")
            .or_else(|| fields.get("message"))
            .cloned()
            .unwrap_or_default();
        let severity = match fields.get("severity") {
            Some(value) => {
                Severity::parse(value).ok_or_else(|| format!("unknown severity '{value}'"))?
            }
            None => Severity::Info,
        };
        let ttl_seconds = fields
            .get("ttl_seconds")
            .map(|value| {
                value
                    .parse::<u64>()
                    .map_err(|_| "ttl_seconds must be an unsigned integer".to_owned())
            })
            .transpose()?;
        return Ok(AlertRequest {
            title,
            body,
            severity,
            source: fields.get("source").cloned(),
            url: fields.get("url").cloned(),
            ttl_seconds,
        });
    }

    Ok(AlertRequest {
        body: body.to_owned(),
        ..Default::default()
    })
}

fn parse_form(input: &str) -> HashMap<String, String> {
    input
        .split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            if key.is_empty() {
                return None;
            }
            Some((percent_decode(key), percent_decode(value)))
        })
        .collect()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                output.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                if let Ok(value) = u8::from_str_radix(&input[index + 1..index + 3], 16) {
                    output.push(value);
                    index += 3;
                } else {
                    output.push(b'%');
                    index += 1;
                }
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn write_response(
    stream: &mut TcpStream,
    response: HttpResponse,
    options: &ServerOptions,
) -> std::io::Result<()> {
    let mut headers = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        response.status,
        response.reason,
        response.content_type,
        response.body.len()
    );
    if options.cors {
        headers.push_str(
            "Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, DELETE, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type, Authorization, X-Pet-Token\r\n",
        );
    }
    headers.push_str("\r\n");
    stream.write_all(headers.as_bytes())?;
    stream.write_all(&response.body)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pet_core::{unix_millis, Pet};
    use std::io::Write;

    fn test_server() -> (Arc<Service>, ServerHandle) {
        let service = Arc::new(Service::new(Pet::new("Test", unix_millis())));
        let handle = spawn(
            Arc::clone(&service),
            "127.0.0.1:0",
            ServerOptions {
                token: None,
                cors: true,
            },
        )
        .unwrap();
        (service, handle)
    }

    fn request(addr: SocketAddr, method: &str, path: &str, body: &str) -> (u16, Value) {
        request_with_type(addr, method, path, "application/json", body)
    }

    fn request_with_type(
        addr: SocketAddr,
        method: &str,
        path: &str,
        content_type: &str,
        body: &str,
    ) -> (u16, Value) {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(
                format!(
                    "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let status = response
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap();
        let payload = response.split("\r\n\r\n").nth(1).unwrap_or("{}");
        (status, serde_json::from_str(payload).unwrap_or(Value::Null))
    }

    #[test]
    fn toggle_holds_bubbles_and_ringtones_but_allows_explicit_dismissal() {
        let (send, events) = mpsc::channel();
        let ring = send.clone();
        let pause = send.clone();
        // Hold the first start until both toggles have been processed, so
        // the worker must order silence between the old and resumed starts.
        let (release, wait) = mpsc::channel();
        let first_start = Mutex::new(Some(wait));
        let service = Service::new(Pet::default_at(0))
            .with_notifier(move |alert| {
                if let Some(wait) = first_start.lock().unwrap().take() {
                    wait.recv_timeout(Duration::from_secs(2)).unwrap();
                }
                ring.send(format!("ring {}", alert.title)).unwrap()
            })
            .with_pause_notifier(move || pause.send("silence".into()).unwrap())
            .with_dismiss_notifier(move |alert| {
                send.send(format!("stop {}", alert.title)).unwrap()
            });
        let push = |title, now| {
            service
                .push_alert(AlertRequest::info(title, ""), now)
                .unwrap()
        };
        let next = || events.recv_timeout(Duration::from_secs(2)).unwrap();

        assert!(service.alerts_enabled());
        let first = push("first", 0);
        service.toggle_alerts(500);
        assert!(!service.alerts_enabled());
        let second = push("second", 1_000);
        let cancelled = push("cancelled", 2_000);
        let (pet, shown) = service.display_snapshot(90_000);
        assert_eq!(pet.last_tick_ms, 90_000);
        assert!(shown.is_empty());
        assert_eq!(service.snapshot(90_000).server.alert_count, 3);
        assert!(service.alert_history(90_000).is_empty());
        assert!(service.dismiss_active(&first.id, 90_000).is_none());
        assert!(service.dismiss_alert(&cancelled.id, 90_000));
        service.toggle_alerts(100_000);
        assert!(service.alerts_enabled());
        let (_, shown) = service.display_snapshot(100_000);
        assert_eq!(shown.len(), 2);
        assert_eq!(shown[0].id, first.id);
        assert_eq!(shown[1].id, second.id);
        assert!(service.dismiss_active(&second.id, 100_001).is_none());
        release.send(()).unwrap();
        assert_eq!(next(), "ring first");
        assert_eq!(next(), "silence");
        assert_eq!(next(), "stop cancelled");
        assert_eq!(next(), "ring first");
        assert!(service.dismiss_active(&first.id, 100_001).is_some());
        service.display_snapshot(100_002);
        assert_eq!(next(), "stop first");
        assert_eq!(next(), "ring second");
    }

    #[test]
    fn delayed_enable_samples_time_after_the_http_push() {
        let (send, starts) = mpsc::channel();
        let service = Service::new(Pet::default_at(0)).with_notifier(move |alert| {
            send.send((alert.id.clone(), alert.expires_at_ms)).unwrap();
        });
        service.toggle_alerts(0);
        let time = std::cell::Cell::new(8_900);
        // Enable is requested first, but the HTTP push wins both locks.
        let enable = || {
            service.toggle_alerts_with_clock(|| {
                assert!(service.notifications.try_lock().is_err());
                assert!(service.inner.try_lock().is_err());
                time.get()
            })
        };
        time.set(10_000);
        let alert = service
            .push_alert_with_clock(
                AlertRequest {
                    ttl_seconds: Some(1),
                    ..AlertRequest::info("pending", "")
                },
                || time.get(),
            )
            .unwrap();
        enable();
        let (_, shown) = service.display_snapshot(10_001);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].created_at_ms, alert.created_at_ms);
        assert_eq!(shown[0].expires_at_ms, 11_000);
        assert_eq!(
            starts.recv_timeout(Duration::from_secs(2)).unwrap(),
            (alert.id, 11_000)
        );
        assert!(service.display_snapshot(11_000).1.is_empty());
    }

    #[test]
    fn eviction_stops_the_resumed_chime_before_notifying_the_arrival() {
        let (send, events) = mpsc::channel();
        let live = send.clone();
        let service = Service::default_pet()
            .with_resume_notifier(move |previous, current| {
                send.send((previous.map(str::to_owned), current.map(|a| a.id.clone())))
                    .unwrap();
            })
            .with_notifier(move |alert| live.send((None, Some(alert.id.clone()))).unwrap());
        let push = |title| {
            service
                .push_alert(AlertRequest::info(title, ""), 100)
                .unwrap()
                .id
        };
        service.toggle_alerts(0);
        let first = push("first");
        let second = push("second");
        for _ in 2..32 {
            push("held");
        }
        service.toggle_alerts(100);
        let arrival = push("overflow");
        let next = || events.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(next(), (None, Some(first.clone())));
        assert_eq!(next(), (Some(first), None));
        assert_eq!(next(), (None, Some(arrival)));
        service.display_snapshot(101);
        assert_eq!(next(), (None, Some(second)));
    }

    #[test]
    fn delayed_dismissal_gives_the_next_pending_bubble_its_full_turn() {
        let (send, starts) = mpsc::channel();
        let service = Service::new(Pet::default_at(0)).with_notifier(move |alert| {
            send.send((alert.id.clone(), alert.expires_at_ms)).unwrap();
        });
        service.toggle_alerts(0);
        let first = service
            .push_alert(AlertRequest::info("A", ""), 100)
            .unwrap();
        let second = service
            .push_alert(
                AlertRequest {
                    ttl_seconds: Some(1),
                    ..AlertRequest::info("B", "")
                },
                200,
            )
            .unwrap();
        service.toggle_alerts(10_000);
        assert!(service.dismiss_alert(&first.id, 8_900));
        let (_, shown) = service.display_snapshot(10_001);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].id, second.id);
        assert_eq!(shown[0].created_at_ms, 10_000);
        assert_eq!(shown[0].expires_at_ms, 11_000);
        let next = || starts.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(next().0, first.id);
        assert_eq!(next(), (second.id, 11_000));
        assert_eq!(
            service.alert_history(10_001)[0].dismissed_at_ms,
            Some(10_000)
        );
        assert_eq!(service.display_snapshot(10_999).1.len(), 1);
        assert!(service.display_snapshot(11_000).1.is_empty());
    }

    #[test]
    fn resumed_chimes_follow_the_visible_front_across_reads_and_expiry() {
        let (send, events) = mpsc::channel();
        let service = Service::new(Pet::default_at(0)).with_resume_notifier(move |old, new| {
            send.send((old.map(str::to_owned), new.map(|a| a.id.clone())))
                .unwrap()
        });
        let next = || events.recv_timeout(Duration::from_secs(2)).unwrap();
        let push = |title| {
            service
                .push_alert(
                    AlertRequest {
                        ttl_seconds: Some(1),
                        ..AlertRequest::info(title, "")
                    },
                    0,
                )
                .unwrap()
                .id
        };
        service.toggle_alerts(0);
        let first = push("first");
        let cancelled = push("cancelled");
        let last = push("last");
        service.toggle_alerts(10_000);
        service.display_snapshot(10_000);
        service.display_snapshot(10_100);
        assert!(service.dismiss_alert(&cancelled, 10_200));
        // An HTTP read can advance the queue before the next desktop frame.
        assert_eq!(service.snapshot(11_000).alerts[0].id, last);
        service.display_snapshot(11_001);
        service.display_snapshot(11_002);
        service.display_snapshot(12_000);
        assert_eq!(next(), (None, Some(first.clone())));
        assert_eq!(next(), (Some(first), Some(last.clone())));
        assert_eq!(next(), (Some(last), None));
        assert!(service
            .alert_history(12_000)
            .last()
            .unwrap()
            .dismissed_at_ms
            .is_none());
    }

    #[test]
    fn busy_notification_queue_retries_only_the_current_bubble() {
        let (send, rings) = mpsc::channel();
        let service = Service::default_pet().with_notifier(move |alert| {
            send.send(alert.title.clone()).unwrap();
        });
        // Control when the worker consumes each notification.
        let (sender, worker) = mpsc::sync_channel(1);
        service.notifications.lock().unwrap().sender = Some(sender);
        service.toggle_alerts(0);
        for title in ["first", "skipped", "last"] {
            service
                .push_alert(AlertRequest::info(title, ""), 1)
                .unwrap();
        }
        service.toggle_alerts(10);
        service.dismiss_oldest(11);
        assert_eq!(service.display_snapshot(12).1[0].title, "skipped");
        service.dismiss_oldest(13);
        worker.try_recv().unwrap()();
        service.display_snapshot(14);
        worker.try_recv().unwrap()();
        assert_eq!(rings.try_recv().unwrap(), "first");
        assert_eq!(rings.try_recv().unwrap(), "last");
    }

    #[test]
    fn notification_worker_orders_dismissal_after_a_delayed_start() {
        let (send, events) = mpsc::channel();
        let start = send.clone();
        let gate = Arc::new(std::sync::Barrier::new(2));
        let worker_gate = Arc::clone(&gate);
        let service = Service::default_pet()
            .with_notifier(move |alert| {
                worker_gate.wait();
                start.send(("start", alert.id.clone())).unwrap();
            })
            .with_dismiss_notifier(move |alert| {
                send.send(("cancel", alert.id.clone())).unwrap();
            });
        let alert = service
            .push_alert(AlertRequest::info("Build", "done"), 0)
            .unwrap();
        // The worker is blocked, but other requests must still be served.
        assert!(service.dismiss_alert(&alert.id, 1));
        gate.wait();
        for event in ["start", "cancel"] {
            assert_eq!(
                events.recv_timeout(Duration::from_secs(2)).unwrap(),
                (event, alert.id.clone())
            );
        }
    }

    #[test]
    fn full_notification_queue_preserves_cancellation_and_releases_state() {
        let (entered, started) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        let paused = Mutex::new(paused);
        let (send, cancelled) = mpsc::channel();
        let timeout = Duration::from_secs(2);
        let service = Arc::new(
            Service::default_pet()
                .with_notifier(move |alert| {
                    if alert.title == "Pause" {
                        entered.send(()).unwrap();
                        paused.lock().unwrap().recv_timeout(timeout).unwrap();
                    }
                })
                .with_dismiss_notifier(move |alert| send.send(alert.id.clone()).unwrap()),
        );
        let push = |title| {
            service
                .push_alert(AlertRequest::info(title, ""), 0)
                .unwrap()
        };
        push("Pause");
        started.recv_timeout(timeout).unwrap();
        for _ in 1..NOTIFICATION_BACKLOG {
            push("Queued");
        }
        let last = push("Last");
        let id = last.id.clone();
        let dismiss = Arc::clone(&service);
        let request = thread::spawn(move || dismiss.dismiss_alert(&id, 1));

        // The dismissal is visible while its notification waits for room.
        let deadline = std::time::Instant::now() + timeout;
        while service.snapshot(1).alerts.iter().any(|a| a.title == "Last") {
            assert!(std::time::Instant::now() < deadline);
            thread::yield_now();
        }
        assert!(!request.is_finished());
        resume.send(()).unwrap();
        assert!(request.join().unwrap());
        assert_eq!(cancelled.recv_timeout(timeout).unwrap(), last.id);
    }

    #[test]
    fn stale_click_does_not_dismiss_the_next_alert() {
        let service = Service::default_pet();
        let first = service
            .push_alert(AlertRequest::info("first", ""), 0)
            .unwrap();
        let second = service
            .push_alert(
                AlertRequest {
                    url: Some("https://example.com/second".into()),
                    ..AlertRequest::info("second", "")
                },
                10_000,
            )
            .unwrap();
        assert!(service
            .dismiss_active(&first.id, first.expires_at_ms)
            .is_none());
        let clicked = service
            .dismiss_active(&second.id, first.expires_at_ms)
            .unwrap();
        assert_eq!(clicked.url, second.url);
        assert!(service
            .dismiss_active(&second.id, first.expires_at_ms)
            .is_none());
    }

    #[test]
    fn dismiss_notifier_runs_for_single_and_bulk_confirmations() {
        let (send, events) = mpsc::channel();
        let service = Service::default_pet()
            .with_dismiss_notifier(move |alert| send.send(alert.id.clone()).unwrap());

        let first = service
            .push_alert(AlertRequest::info("one", "a"), unix_millis())
            .unwrap();
        let second = service
            .push_alert(AlertRequest::info("two", "b"), unix_millis())
            .unwrap();
        assert!(service.dismiss_alert(&first.id, unix_millis()));
        assert_eq!(service.dismiss_oldest(unix_millis()).unwrap().id, second.id);

        let third = service
            .push_alert(AlertRequest::info("three", "c"), unix_millis())
            .unwrap();
        let fourth = service
            .push_alert(AlertRequest::info("four", "d"), unix_millis())
            .unwrap();
        assert_eq!(service.clear_alerts(unix_millis()), 2);
        for id in [first.id, second.id, third.id, fourth.id] {
            assert_eq!(events.recv_timeout(Duration::from_secs(2)).unwrap(), id);
        }
    }

    #[test]
    fn health_and_alert_roundtrip() {
        let (_service, handle) = test_server();
        let (status, health) = request(handle.addr(), "GET", "/health", "");
        assert_eq!(status, 200);
        assert_eq!(health["ok"], true);

        let (status, created) = request(
            handle.addr(),
            "POST",
            "/v1/alerts",
            r#"{"title":"Build","body":"All green","severity":"success","url":"https://ci.example.com/42","ttl_seconds":60}"#,
        );
        assert_eq!(status, 201, "{created}");
        assert_eq!(created["alert"]["title"], "Build");
        assert_eq!(created["alert"]["url"], "https://ci.example.com/42");
        let id = created["alert"]["id"].as_str().unwrap().to_owned();

        let (status, alerts) = request(handle.addr(), "GET", "/v1/alerts", "");
        assert_eq!(status, 200);
        assert_eq!(alerts["alerts"].as_array().unwrap().len(), 1);

        let (status, dismissed) = request(handle.addr(), "DELETE", &format!("/v1/alerts/{id}"), "");
        assert_eq!(status, 200, "{dismissed}");
        let (status, alerts) = request(handle.addr(), "GET", "/v1/alerts", "");
        assert_eq!(status, 200);
        assert_eq!(alerts["alerts"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn plain_text_and_bare_json_alerts_work() {
        let (_service, handle) = test_server();
        let (status, created) = request_with_type(
            handle.addr(),
            "POST",
            "/alert",
            "text/plain",
            "hello from curl",
        );
        assert_eq!(status, 201);
        assert_eq!(created["alert"]["body"], "hello from curl");

        let (status, created) = request(handle.addr(), "POST", "/alert", "\"quoted\"");
        assert_eq!(status, 201);
        assert_eq!(created["alert"]["body"], "quoted");
    }

    #[test]
    fn form_alerts_can_carry_a_link() {
        let (_service, handle) = test_server();
        let body = "title=Build&body=Done&url=https%3A%2F%2Fci.example.com%2Fbuilds%2F42";
        let (status, created) = request_with_type(
            handle.addr(),
            "POST",
            "/v1/alerts",
            "application/x-www-form-urlencoded",
            body,
        );
        assert_eq!(status, 201, "{created}");
        assert_eq!(created["alert"]["url"], "https://ci.example.com/builds/42");
    }

    #[test]
    fn unsafe_alert_links_are_rejected() {
        let (_service, handle) = test_server();
        let (status, value) = request(
            handle.addr(),
            "POST",
            "/v1/alerts",
            r#"{"title":"Build","url":"file:///etc/passwd"}"#,
        );
        assert_eq!(status, 422, "{value}");
        assert_eq!(value["ok"], false);
    }

    #[test]
    fn interaction_changes_pet() {
        let (_service, handle) = test_server();
        let (status, value) = request(handle.addr(), "POST", "/v1/interact/feed", "");
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["action"], "feed");
        assert!(value["pet"]["xp"].as_u64().unwrap() >= 3);
    }

    #[test]
    fn token_protects_mutating_routes() {
        let service = Arc::new(Service::new(Pet::new("Test", unix_millis())));
        let handle = spawn(
            Arc::clone(&service),
            "127.0.0.1:0",
            ServerOptions {
                token: Some("s3cret".into()),
                cors: false,
            },
        )
        .unwrap();
        let (status, _) = request(handle.addr(), "GET", "/v1/state", "");
        assert_eq!(status, 401);
        let (status, _) = request(handle.addr(), "GET", "/health", "");
        assert_eq!(status, 200);
    }

    #[test]
    fn bad_requests_are_rejected_cleanly() {
        let (_service, handle) = test_server();
        let (status, _) = request(handle.addr(), "POST", "/v1/alerts", "{}");
        assert_eq!(status, 422);
        let (status, _) = request(handle.addr(), "POST", "/v1/interact/nope", "");
        assert_eq!(status, 400);
        let (status, _) = request(handle.addr(), "GET", "/nope", "");
        assert_eq!(status, 404);
        let (status, _) = request(handle.addr(), "PUT", "/v1/state", "");
        assert_eq!(status, 405);
    }
}

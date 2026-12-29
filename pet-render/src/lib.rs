#![allow(clippy::chunks_exact_to_as_chunks, clippy::too_many_arguments)]

//! Cross-platform software renderer.
//!
//! A frame is an RGBA8, premultiplied-alpha bitmap.  The Wayland frontend
//! copies it into a `wl_shm` buffer, while the Android frontend copies it into
//! a `softbuffer` surface.  Keeping rendering here means the pet looks identical
//! on every platform and can be snapshot-tested without a display server.

mod animation;
mod menu;
mod mouth;

use animation::{Animation, Clip};
use fontdue::{Font, FontSettings};
use pet_core::{Action, Alert, Mood, Pet, Severity, Species};
use std::cell::{RefCell, RefMut};
use tiny_skia::{
    Color, FillRule, FilterQuality, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap,
    PixmapPaint, Stroke, Transform,
};

const REGULAR_FONT: &[u8] = include_bytes!("../assets/Roboto-Regular.ttf");
const BOLD_FONT: &[u8] = include_bytes!("../assets/Roboto-Bold.ttf");

pub const LOGICAL_WIDTH: f32 = 340.0;
pub const LOGICAL_HEIGHT: f32 = 360.0;
const BUBBLE_X: f32 = 18.0;
const BUBBLE_W: f32 = LOGICAL_WIDTH - 2.0 * BUBBLE_X;
const BUBBLE_Y: f32 = 12.0;
const BUBBLE_PAD: f32 = 13.0;
const PET_CX: f32 = LOGICAL_WIDTH / 2.0;
const PET_CY: f32 = 268.0;
// The imported 280x252 animation frames sit just above the nameplate and below
// most alert bubbles.
const SPRITE_X: f32 = 30.0;
const SPRITE_Y: f32 = 79.0;
const SPRITE_WIDTH: f32 = 280.0;
const SPRITE_HEIGHT: f32 = 252.0;
// Cross-fade briefly when the active clip changes.  Keeping the previous pose
// visible while the next clip starts avoids a hard jump (and any one-frame gap)
// between idle, actions, alerts, and sleep.
const SPRITE_CROSSFADE_MS: u64 = 180;

const MENU_WIDTH: f32 = 220.0;
const MENU_MARGIN: f32 = 6.0;
const MENU_PAD: f32 = 8.0;
const MENU_HEADER_HEIGHT: f32 = 30.0;
// Leave room for all eleven desktop rows, including the optional link retry.
const MENU_ITEM_HEIGHT: f32 = 25.0;
const MENU_SEPARATOR_HEIGHT: f32 = 9.0;

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("scale must be finite and between 0.5 and 4.0")]
    InvalidScale,
    #[error("could not load the bundled font")]
    Font,
    #[error("could not allocate a {width}x{height} pixmap")]
    Allocation { width: u32, height: u32 },
    #[error("could not encode PNG: {0}")]
    Png(String),
}

/// A rendered frame.  Pixels are RGBA, premultiplied alpha, row-major.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Frame {
    pub fn rgba(&self) -> &[u8] {
        &self.pixels
    }

    /// Convert to `0xAARRGGBB` words for `softbuffer` / Android.
    pub fn argb_words(&self) -> Vec<u32> {
        self.pixels
            .chunks_exact(4)
            .map(|p| {
                u32::from(p[3]) << 24
                    | u32::from(p[0]) << 16
                    | u32::from(p[1]) << 8
                    | u32::from(p[2])
            })
            .collect()
    }

    /// Convert to native-endian `ARGB32` bytes for little-endian Wayland
    /// `wl_shm` `ARGB8888` buffers (BGRA byte order).
    pub fn bgra_bytes(&self) -> Vec<u8> {
        let mut output = Vec::with_capacity(self.pixels.len());
        for rgba in self.pixels.chunks_exact(4) {
            output.extend_from_slice(&[rgba[2], rgba[1], rgba[0], rgba[3]]);
        }
        output
    }

    pub fn save_png(&self, path: impl AsRef<std::path::Path>) -> Result<(), RenderError> {
        let size = tiny_skia::IntSize::from_wh(self.width, self.height)
            .ok_or(RenderError::InvalidScale)?;
        let pixmap =
            Pixmap::from_vec(self.pixels.clone(), size).ok_or(RenderError::Allocation {
                width: self.width,
                height: self.height,
            })?;
        pixmap
            .save_png(path)
            .map_err(|error| RenderError::Png(error.to_string()))
    }
}

/// Everything needed for one frame.
#[derive(Debug, Clone, Copy)]
pub struct Scene<'a> {
    pub pet: &'a Pet,
    pub alerts: &'a [Alert],
    pub now_ms: u64,
}

/// Click target from one rendered scene, in logical canvas coordinates.
pub struct AlertTarget {
    pub id: String,
    bounds: (f32, f32, f32, f32),
}

impl AlertTarget {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let (bx, by, bw, bh) = self.bounds;
        x >= bx && x < bx + bw && y >= by && y < by + bh
    }
}

struct AlertLayout {
    id: String,
    title: Vec<String>,
    body: Vec<String>,
    link: Option<String>,
    height: f32,
}

/// A small action menu drawn over the pet canvas.
#[derive(Debug, Clone, Copy)]
pub struct Menu<'a> {
    pub title: &'a str,
    pub items: &'a [&'a str],
    /// Draw a separator immediately before this item index.
    pub separator_before: Option<usize>,
    pub hovered: Option<usize>,
    /// Where the user opened the menu, in logical canvas coordinates.
    pub origin: (f32, f32),
}

/// Placement of a [`Menu`] and its rows in logical canvas coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MenuLayout {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub item_count: usize,
    pub separator_before: Option<usize>,
}

impl MenuLayout {
    /// The canvas-space rectangle of one menu row.
    pub fn item_rect(&self, index: usize) -> Option<(f32, f32, f32, f32)> {
        if index >= self.item_count {
            return None;
        }
        let separator = if self.separator_before.is_some_and(|before| index >= before) {
            MENU_SEPARATOR_HEIGHT
        } else {
            0.0
        };
        let y =
            self.y + MENU_PAD + MENU_HEADER_HEIGHT + index as f32 * MENU_ITEM_HEIGHT + separator;
        Some((
            self.x + MENU_PAD,
            y,
            self.width - MENU_PAD * 2.0,
            MENU_ITEM_HEIGHT,
        ))
    }
}

struct CachedFrame {
    clip: Clip,
    index: usize,
    pixmap: Pixmap,
    previous: Option<PreviousFrame>,
}

struct PreviousFrame {
    mouth: (f32, f32),
    pixmap: Pixmap,
    started_ms: u64,
}

/// Renderer owns the parsed fonts so the desktop and Android loops can render
/// 12-30 frames per second without re-parsing a font or animation frame.
pub struct Renderer {
    scale: f32,
    regular: Font,
    bold: Font,
    sprite_cache: RefCell<Option<CachedFrame>>,
    alert_cache: RefCell<Option<AlertLayout>>,
}

impl Renderer {
    pub fn new(scale: f32) -> Result<Self, RenderError> {
        if !scale.is_finite() || !(0.5..=4.0).contains(&scale) {
            return Err(RenderError::InvalidScale);
        }
        let regular = Font::from_bytes(REGULAR_FONT, FontSettings::default())
            .map_err(|_| RenderError::Font)?;
        let bold =
            Font::from_bytes(BOLD_FONT, FontSettings::default()).map_err(|_| RenderError::Font)?;
        Ok(Self {
            scale,
            regular,
            bold,
            sprite_cache: RefCell::new(None),
            alert_cache: RefCell::new(None),
        })
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    pub fn width(&self) -> u32 {
        (LOGICAL_WIDTH * self.scale).round().max(1.0) as u32
    }

    pub fn height(&self) -> u32 {
        (LOGICAL_HEIGHT * self.scale).round().max(1.0) as u32
    }

    pub fn render(&self, scene: &Scene<'_>) -> Frame {
        Self::frame(self.render_scene(scene))
    }

    /// Size of the resting Wayland surface at this scale.
    pub fn desktop_pet_size(&self) -> (u32, u32) {
        (
            (SPRITE_WIDTH * self.scale).round() as u32,
            (SPRITE_HEIGHT * self.scale).round() as u32,
        )
    }

    /// Compare against the pose actually rendered. Sampling the clip's own
    /// timeline avoids accumulating timer rounding or compositor delays.
    pub fn desktop_pet_due(&self, scene: &Scene<'_>, last_draw_ms: u64) -> bool {
        // Vector motion and cross-fades also change between sprite frames.
        let effects_due = scene.now_ms / 33 != last_draw_ms / 33;
        let Some((animation, index)) = self.scene_animation(scene) else {
            return effects_due;
        };
        let cache = self.sprite_cache.borrow();
        let Some(cached) = cache.as_ref() else {
            return true;
        };
        cached.clip != animation.clip()
            || cached.index != index
            || (effects_due && cached.previous.is_some())
    }

    /// The controls may be visible on a separate surface while the pet is
    /// covered. Sample the bubble transition and update its age independently.
    pub fn desktop_controls_due(&self, scene: &Scene<'_>, last_draw_ms: u64) -> bool {
        let now = scene.now_ms;
        now / 33 != last_draw_ms / 33
            && scene.alerts.first().is_some_and(|alert| {
                bubble_appearance(alert, now) != bubble_appearance(alert, last_draw_ms)
                    || alert.age_ms(now) / 1_000 != alert.age_ms(last_draw_ms) / 1_000
            })
    }

    /// Place the animation at the bottom right of the canvas so the desktop
    /// can crop to the sprite and expand up and left for alerts and menus.
    pub fn render_desktop(
        &self,
        scene: &Scene<'_>,
        menu: Option<&Menu<'_>>,
        alerts_paused: bool,
    ) -> Frame {
        let mut pixmap = self.desktop_pet(scene, alerts_paused);
        self.draw_controls(&mut pixmap, scene, menu);
        Self::frame(pixmap)
    }

    /// Render the desktop animation and controls on separate Wayland surfaces.
    pub fn render_desktop_pet(&self, scene: &Scene<'_>, alerts_paused: bool) -> Frame {
        Self::frame(self.desktop_pet(scene, alerts_paused))
    }

    pub fn render_desktop_controls(&self, scene: &Scene<'_>, menu: Option<&Menu<'_>>) -> Frame {
        let mut pixmap = self.canvas();
        self.draw_controls(&mut pixmap, scene, menu);
        Self::frame(pixmap)
    }

    fn draw_controls(&self, pixmap: &mut Pixmap, scene: &Scene<'_>, menu: Option<&Menu<'_>>) {
        self.draw_scene_alert(pixmap, scene);
        if let Some(menu) = menu {
            self.draw_menu(pixmap, menu, false);
        }
    }

    fn canvas(&self) -> Pixmap {
        let width = self.width();
        let height = self.height();
        Pixmap::new(width, height).unwrap_or_else(|| {
            // A 1x1 fallback is preferable to panicking inside a UI draw call.
            Pixmap::new(1, 1).expect("1x1 pixmap")
        })
    }

    fn render_scene(&self, scene: &Scene<'_>) -> Pixmap {
        let mut pixmap = self.canvas();
        let transform = Transform::from_scale(self.scale, self.scale);
        let sprite_transform =
            transform.post_translate(SPRITE_X * self.scale, SPRITE_Y * self.scale);
        if !self.draw_sprite_pet(&mut pixmap, scene, sprite_transform, false) {
            self.draw_vector_pet(&mut pixmap, scene, transform, false);
        }
        self.draw_sleep_zs(&mut pixmap, scene);
        self.draw_nameplate(&mut pixmap, scene.pet, transform);
        self.draw_scene_alert(&mut pixmap, scene);
        pixmap
    }

    fn desktop_pet(&self, scene: &Scene<'_>, alerts_paused: bool) -> Pixmap {
        let mut pixmap = self.canvas();
        let transform = Transform::from_scale(self.scale, self.scale);
        let (width, height) = self.desktop_pet_size();
        let x = (self.width() - width) as f32;
        let y = (self.height() - height) as f32;
        let sprite_transform = transform.post_translate(x, y);
        if !self.draw_sprite_pet(&mut pixmap, scene, sprite_transform, alerts_paused) {
            // The procedural pet's ground shadow ends at logical y=340.
            let vector_transform = transform.post_translate(
                x - SPRITE_X * self.scale,
                pixmap.height() as f32 - 340.0 * self.scale,
            );
            self.draw_vector_pet(&mut pixmap, scene, vector_transform, alerts_paused);
        }
        pixmap
    }

    fn draw_scene_alert(&self, pixmap: &mut Pixmap, scene: &Scene<'_>) {
        if let Some(alert) = scene.alerts.first() {
            self.draw_alert(
                pixmap,
                scene,
                alert,
                scene.alerts.len().saturating_sub(1),
                Transform::from_scale(self.scale, self.scale),
            );
        }
    }

    fn frame(pixmap: Pixmap) -> Frame {
        Frame {
            width: pixmap.width(),
            height: pixmap.height(),
            pixels: pixmap.take(),
        }
    }

    /// The bubble rectangle for an alert in logical canvas coordinates:
    /// `(x, y, width, height)`. Use `alert_target` for animated frames.
    pub fn alert_bounds(&self, alert: &Alert) -> (f32, f32, f32, f32) {
        (
            BUBBLE_X,
            BUBBLE_Y,
            BUBBLE_W,
            self.alert_layout(alert).height,
        )
    }

    /// Whether a logical canvas coordinate falls inside the visible alert
    /// bubble.  The bubble tail is intentionally excluded.
    pub fn alert_hit(&self, alert: &Alert, x: f32, y: f32) -> bool {
        let (bx, by, bw, bh) = self.alert_bounds(alert);
        x >= bx && x < bx + bw && y >= by && y < by + bh
    }

    /// Save this alongside the presented frame. A queue snapshot taken at
    /// click time can already refer to a different alert.
    pub fn alert_target(&self, scene: &Scene<'_>) -> Option<AlertTarget> {
        let alert = scene.alerts.first()?;
        let (_, y) = bubble_appearance(alert, scene.now_ms)?;
        Some(AlertTarget {
            id: alert.id.clone(),
            bounds: (BUBBLE_X, y, BUBBLE_W, self.alert_layout(alert).height),
        })
    }

    // Alerts are immutable after creation. A renderer has a fixed scale and
    // only draws the oldest alert, so one cached layout suffices.
    fn alert_layout(&self, alert: &Alert) -> RefMut<'_, AlertLayout> {
        let mut cache = self.alert_cache.borrow_mut();
        if cache.as_ref().is_none_or(|layout| layout.id != alert.id) {
            let width = BUBBLE_W - BUBBLE_PAD * 2.0;
            let title = wrap_text(&self.bold, &alert.title, 17.0, self.scale, width - 18.0, 2);
            let body = wrap_text(&self.regular, &alert.body, 13.5, self.scale, width, 5);
            let link = alert
                .url
                .as_ref()
                .and_then(|url| wrap_text(&self.regular, url, 10.0, self.scale, width, 1).pop());
            let height = alert_bubble_height(&title, &body, link.is_some());
            *cache = Some(AlertLayout {
                id: alert.id.clone(),
                title,
                body,
                link,
                height,
            });
        }
        RefMut::map(cache, |layout| layout.as_mut().unwrap())
    }

    /// Place a menu near its origin while keeping the whole panel on the canvas.
    pub fn menu_layout(&self, menu: &Menu<'_>) -> MenuLayout {
        let item_count = menu.items.len();
        let separator = if menu
            .separator_before
            .is_some_and(|index| index < item_count)
        {
            MENU_SEPARATOR_HEIGHT
        } else {
            0.0
        };
        let height =
            MENU_PAD * 2.0 + MENU_HEADER_HEIGHT + item_count as f32 * MENU_ITEM_HEIGHT + separator;
        let max_x = (LOGICAL_WIDTH - MENU_WIDTH - MENU_MARGIN).max(MENU_MARGIN);
        let max_y = (LOGICAL_HEIGHT - height - MENU_MARGIN).max(MENU_MARGIN);
        let x = (menu.origin.0 - MENU_WIDTH / 2.0).clamp(MENU_MARGIN, max_x);
        let y = (menu.origin.1 - height / 2.0).clamp(MENU_MARGIN, max_y);
        MenuLayout {
            x,
            y,
            width: MENU_WIDTH,
            height,
            item_count,
            separator_before: menu.separator_before.filter(|index| *index < item_count),
        }
    }

    /// Return the row under a logical canvas coordinate, if any.
    pub fn menu_hit(&self, menu: &Menu<'_>, x: f32, y: f32) -> Option<usize> {
        let layout = self.menu_layout(menu);
        (0..layout.item_count).find(|index| {
            layout
                .item_rect(*index)
                .is_some_and(|(rx, ry, rw, rh)| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
        })
    }

    /// Render the pet and alert bubble, then draw a menu over the canvas.
    pub fn render_menu(&self, scene: &Scene<'_>, menu: &Menu<'_>) -> Frame {
        let mut pixmap = self.render_scene(scene);
        self.draw_menu(&mut pixmap, menu, true);
        Self::frame(pixmap)
    }

    fn draw_alert(
        &self,
        pixmap: &mut Pixmap,
        scene: &Scene<'_>,
        alert: &Alert,
        waiting: usize,
        transform: Transform,
    ) {
        let Some((alpha, bubble_y)) = bubble_appearance(alert, scene.now_ms) else {
            return;
        };
        let title_size = 17.0;
        let body_size = 13.5;
        let link_size = 10.0;
        let meta_size = 9.5;
        let layout = self.alert_layout(alert);
        let title_height = layout.title.len() as f32 * 20.0;
        let body_height = layout.body.len() as f32 * 16.5;
        let bubble_h = layout.height;
        let bubble_bottom = bubble_y + bubble_h;

        // Soft drop shadow.
        let shadow = rounded_rect(BUBBLE_X + 2.0, bubble_y + 4.0, BUBBLE_W, bubble_h, 15.0);
        fill_path(pixmap, &shadow, color(35, 29, 50, 0.13 * alpha), transform);

        // Bubble body.
        let bubble = rounded_rect(BUBBLE_X, bubble_y, BUBBLE_W, bubble_h, 15.0);
        fill_path(
            pixmap,
            &bubble,
            color(255, 251, 246, 0.97 * alpha),
            transform,
        );
        let border = severity_color(alert.severity);
        stroke_path(
            pixmap,
            &bubble,
            color(border[0], border[1], border[2], 0.32 * alpha),
            1.0,
            transform,
        );

        // Tail pointing down at the pet.
        if let Some(tail) = bubble_tail(PET_CX, bubble_bottom) {
            fill_path(pixmap, &tail, color(255, 251, 246, 0.97 * alpha), transform);
        }

        // Severity badge.
        let badge_cx = BUBBLE_X + 20.0;
        let badge_cy = bubble_y + 20.0;
        if let Some(circle) = circle_path(badge_cx, badge_cy, 7.2) {
            fill_path(
                pixmap,
                &circle,
                color(border[0], border[1], border[2], alpha),
                transform,
            );
        }
        draw_severity_icon(pixmap, alert.severity, badge_cx, badge_cy, alpha, transform);

        let icon_gap = 20.0;
        let text_x = BUBBLE_X + BUBBLE_PAD + icon_gap;
        let mut title_y = bubble_y + BUBBLE_PAD - 1.0;
        for line in &layout.title {
            draw_text(
                pixmap,
                &self.bold,
                line,
                text_x,
                title_y,
                title_size,
                self.scale,
                [43, 37, 51],
                1.0 * alpha,
            );
            title_y += 20.0;
        }

        let body_x = BUBBLE_X + BUBBLE_PAD;
        let mut body_y = bubble_y + BUBBLE_PAD + title_height + 3.0;
        for line in &layout.body {
            draw_text(
                pixmap,
                &self.regular,
                line,
                body_x,
                body_y,
                body_size,
                self.scale,
                [72, 65, 82],
                0.94 * alpha,
            );
            body_y += 16.5;
        }

        // A link row makes it obvious that clicking the bubble will open a URL.
        if let Some(line) = &layout.link {
            let link_y = bubble_y + BUBBLE_PAD + title_height + 3.0 + body_height + 1.0;
            draw_text(
                pixmap,
                &self.regular,
                line,
                body_x,
                link_y,
                link_size,
                self.scale,
                [54, 92, 168],
                alpha,
            );
            let width = text_width(&self.regular, line, link_size, self.scale);
            if let Some(underline) = line_path(body_x, link_y + 12.0, body_x + width, link_y + 12.0)
            {
                stroke_path(
                    pixmap,
                    &underline,
                    color(54, 92, 168, 0.55 * alpha),
                    1.0,
                    transform,
                );
            }
        }

        // Source and age metadata.
        let meta = format!(
            "{}  ·  {}",
            alert.source,
            pet_core::format_age(alert.age_ms(scene.now_ms))
        );
        let meta_width = text_width(&self.regular, &meta, meta_size, self.scale);
        draw_text(
            pixmap,
            &self.regular,
            &meta,
            BUBBLE_X + BUBBLE_W - BUBBLE_PAD - meta_width,
            bubble_bottom - 15.0,
            meta_size,
            self.scale,
            [145, 136, 151],
            0.9 * alpha,
        );

        if waiting > 0 {
            let badge = circle_path(BUBBLE_X + BUBBLE_W - 17.0, bubble_y + 17.0, 9.0);
            if let Some(badge) = badge {
                fill_path(pixmap, &badge, color(58, 48, 68, 0.9 * alpha), transform);
            }
            let count = format!("+{waiting}");
            let count_width = text_width(&self.bold, &count, 8.5, self.scale);
            draw_text(
                pixmap,
                &self.bold,
                &count,
                BUBBLE_X + BUBBLE_W - 17.0 - count_width / 2.0,
                bubble_y + 12.0,
                8.5,
                self.scale,
                [255, 255, 255],
                alpha,
            );
        }
    }

    /// Draw the bundled GPT animation frame for the current scene.
    fn draw_sprite_pet(
        &self,
        pixmap: &mut Pixmap,
        scene: &Scene<'_>,
        transform: Transform,
        alerts_paused: bool,
    ) -> bool {
        let Some((animation, index)) = self.scene_animation(scene) else {
            return false;
        };
        let clip = animation.clip();
        let now = scene.now_ms;
        let mut cache = self.sprite_cache.borrow_mut();
        match cache.as_mut() {
            None => {
                let Some(frame) = animation.decode(index) else {
                    return false;
                };
                *cache = Some(CachedFrame {
                    clip,
                    index,
                    pixmap: frame,
                    previous: None,
                });
            }
            Some(cached) => {
                if cached.clip != clip {
                    if let Some(frame) = animation.decode(index) {
                        cached.previous = Some(PreviousFrame {
                            mouth: mouth::position(cached.clip, cached.index),
                            pixmap: std::mem::replace(&mut cached.pixmap, frame),
                            started_ms: now,
                        });
                        cached.clip = clip;
                        cached.index = index;
                    }
                } else if cached.index != index {
                    if let Some(frame) = animation.decode(index) {
                        cached.pixmap = frame;
                        cached.index = index;
                    }
                }
                if cached.previous.as_ref().is_some_and(|previous| {
                    now.saturating_sub(previous.started_ms) >= SPRITE_CROSSFADE_MS
                }) {
                    cached.previous = None;
                }
            }
        }
        let Some(cached) = cache.as_ref() else {
            return false;
        };
        // Each pose fades in place. Mark it at sprite resolution before
        // blending and scaling, leaving the cached originals ready for resume.
        let marked = alerts_paused.then(|| {
            mouth::marked_sprite(&cached.pixmap, mouth::position(cached.clip, cached.index))
        });
        let current = marked.as_ref().unwrap_or(&cached.pixmap);
        let blended = cached.previous.as_ref().and_then(|previous| {
            let elapsed = now.saturating_sub(previous.started_ms);
            let progress = (elapsed as f32 / SPRITE_CROSSFADE_MS as f32).clamp(0.0, 1.0);
            let marked_previous =
                alerts_paused.then(|| mouth::marked_sprite(&previous.pixmap, previous.mouth));
            let from = marked_previous.as_ref().unwrap_or(&previous.pixmap);
            blend_pixmaps(from, current, progress)
        });
        let sprite = blended.as_ref().unwrap_or(current);
        let paint = PixmapPaint {
            quality: FilterQuality::Bilinear,
            ..PixmapPaint::default()
        };
        pixmap.draw_pixmap(0, 0, sprite.as_ref(), &paint, transform, None);
        true
    }

    fn scene_animation(&self, scene: &Scene<'_>) -> Option<(Animation, usize)> {
        let pet = scene.pet;
        let now = scene.now_ms;

        if pet.asleep {
            let animation = Animation::load(Clip::Sleep)?;
            let start = if pet.sleep_since_ms != 0 {
                pet.sleep_since_ms
            } else if pet.last_action == Some(Action::Sleep) {
                pet.last_action_ms
            } else {
                // Legacy state saved before `sleep_since_ms` existed: use a
                // global phase rather than restarting the clip every frame.
                0
            };
            return Some((
                animation,
                animation.frame_index(now.saturating_sub(start), true),
            ));
        }

        if let Some(action) = pet.last_action {
            if let Some(clip) = animation_for_action(action) {
                let animation = Animation::load(clip)?;
                let elapsed = now.saturating_sub(pet.last_action_ms);
                if elapsed < animation.duration_ms() {
                    return Some((animation, animation.frame_index(elapsed, false)));
                }
            }
        }

        if let Some(alert) = scene.alerts.first() {
            let animation = Animation::load(Clip::Alert)?;
            let elapsed = alert.age_ms(now);
            if elapsed < animation.duration_ms() {
                return Some((animation, animation.frame_index(elapsed, false)));
            }
        }

        if pet.mood() == Mood::Grumpy {
            let animation = Animation::load(Clip::Grumpy)?;
            return Some((animation, animation.frame_index(now, true)));
        }

        let animation = Animation::load(Clip::Idle)?;
        Some((animation, animation.frame_index(now, true)))
    }

    fn draw_vector_pet(
        &self,
        pixmap: &mut Pixmap,
        scene: &Scene<'_>,
        transform: Transform,
        alerts_paused: bool,
    ) {
        let pet = scene.pet;
        let mood = pet.mood();
        let alert_present = !scene.alerts.is_empty();
        let time = scene.now_ms as f32 / 1_000.0;
        let asleep = pet.asleep;
        let wobble = if asleep {
            (time * 1.1).sin() * 1.2
        } else if alert_present {
            (time * 7.0).sin() * 3.4
        } else {
            (time * 2.2).sin() * 3.0
        };
        let bob = wobble;
        let palette = Palette::for_pet(pet);
        let body_cy = PET_CY + bob;
        let head_y = body_cy - 20.0;
        let breath = if asleep {
            (time * 1.7).sin() * 0.025
        } else {
            (time * 2.2).sin() * 0.012
        };

        // Ground shadow.
        if let Some(shadow) = ellipse_path(PET_CX, 330.0, 73.0, 10.0) {
            fill_path(pixmap, &shadow, color(38, 30, 48, 0.16), transform);
        }

        // Tail behind the body.
        let wag = (time * 3.0).sin() * 10.0;
        if let Some(tail) = tails(&palette, pet.species, body_cy, wag) {
            stroke_path(
                pixmap,
                &tail,
                Color::from_rgba8(palette.dark[0], palette.dark[1], palette.dark[2], 255),
                17.0,
                transform,
            );
            if let Some(tip) = tail_tip(pet.species, body_cy, wag, &palette) {
                stroke_path(
                    pixmap,
                    &tip,
                    Color::from_rgba8(255, 244, 232, 255),
                    9.0,
                    transform,
                );
            }
        }

        // Feet.
        for fx in [PET_CX - 42.0, PET_CX + 42.0] {
            if let Some(foot) = ellipse_path(fx + wobble * 0.15, 316.0, 29.0, 16.0) {
                fill_path(
                    pixmap,
                    &foot,
                    Color::from_rgba8(palette.dark[0], palette.dark[1], palette.dark[2], 255),
                    transform,
                );
            }
        }

        // Ears (drawn before the body so their bases tuck underneath).
        match pet.species {
            Species::Cat => {
                for (ex, direction) in [(PET_CX - 48.0, -1.0), (PET_CX + 48.0, 1.0)] {
                    let ear = triangle(
                        ex,
                        head_y - 51.0,
                        ex + direction * 33.0,
                        head_y - 57.0,
                        ex + direction * 12.0,
                        head_y - 12.0,
                    );
                    if let Some(ear) = ear {
                        fill_path(
                            pixmap,
                            &ear,
                            Color::from_rgba8(
                                palette.body[0],
                                palette.body[1],
                                palette.body[2],
                                255,
                            ),
                            transform,
                        );
                    }
                    let inner = triangle(
                        ex + direction * 4.0,
                        head_y - 48.0,
                        ex + direction * 24.0,
                        head_y - 52.0,
                        ex + direction * 11.0,
                        head_y - 22.0,
                    );
                    if let Some(inner) = inner {
                        fill_path(pixmap, &inner, color(244, 157, 171, 0.9), transform);
                    }
                }
            }
            Species::Fox => {
                for (ex, direction) in [(PET_CX - 51.0, -1.0), (PET_CX + 51.0, 1.0)] {
                    let ear = triangle(
                        ex,
                        head_y - 55.0,
                        ex + direction * 37.0,
                        head_y - 62.0,
                        ex + direction * 16.0,
                        head_y - 10.0,
                    );
                    if let Some(ear) = ear {
                        fill_path(
                            pixmap,
                            &ear,
                            Color::from_rgba8(
                                palette.body[0],
                                palette.body[1],
                                palette.body[2],
                                255,
                            ),
                            transform,
                        );
                    }
                    let inner = triangle(
                        ex + direction * 5.0,
                        head_y - 50.0,
                        ex + direction * 27.0,
                        head_y - 55.0,
                        ex + direction * 13.0,
                        head_y - 22.0,
                    );
                    if let Some(inner) = inner {
                        fill_path(pixmap, &inner, color(92, 54, 54, 0.82), transform);
                    }
                }
            }
            Species::Slime => {
                // A little antenna and sparkle instead of ears.
                if let Some(stem) =
                    line_path(PET_CX + 20.0, head_y - 52.0, PET_CX + 27.0, head_y - 67.0)
                {
                    stroke_path(
                        pixmap,
                        &stem,
                        color(palette.dark[0], palette.dark[1], palette.dark[2], 1.0),
                        4.0,
                        transform,
                    );
                }
                if let Some(spark) = circle_path(PET_CX + 28.0, head_y - 69.0, 5.0) {
                    fill_path(pixmap, &spark, color(255, 224, 120, 0.95), transform);
                }
            }
        }

        // Body.
        if let Some(body) = ellipse_path(
            PET_CX,
            body_cy,
            74.0 * (1.0 + breath),
            67.0 * (1.0 + breath),
        ) {
            fill_path(
                pixmap,
                &body,
                Color::from_rgba8(palette.body[0], palette.body[1], palette.body[2], 255),
                transform,
            );
        }
        // Highlight on the upper-left of the body.
        if let Some(highlight) = ellipse_path(PET_CX - 27.0, body_cy - 30.0, 25.0, 20.0) {
            fill_path(pixmap, &highlight, color(255, 255, 255, 0.13), transform);
        }
        // Belly.
        if let Some(belly) = ellipse_path(PET_CX, body_cy + 24.0, 41.0, 34.0) {
            fill_path(
                pixmap,
                &belly,
                Color::from_rgba8(palette.belly[0], palette.belly[1], palette.belly[2], 235),
                transform,
            );
        }

        // Arms.
        for (ax, dir) in [(PET_CX - 68.0, -1.0), (PET_CX + 68.0, 1.0)] {
            if let Some(arm) =
                ellipse_path(ax - dir * 4.0, body_cy + 13.0 - wobble * 0.25, 18.0, 27.0)
            {
                fill_path(
                    pixmap,
                    &arm,
                    Color::from_rgba8(palette.body[0], palette.body[1], palette.body[2], 255),
                    transform,
                );
            }
        }

        // Face.
        let eye_y = body_cy - 12.0;
        let blink_cycle = scene.now_ms % 4_600;
        let blinking = !asleep && (blink_cycle > 4_260 && blink_cycle < 4_390);
        let eyes_closed = asleep || blinking;
        for ex in [PET_CX - 25.0, PET_CX + 25.0] {
            if eyes_closed {
                if let Some(eye) = arc_path(
                    ex - 9.0,
                    eye_y,
                    18.0,
                    12.0,
                    0.15,
                    std::f32::consts::PI - 0.15,
                ) {
                    stroke_path(
                        pixmap,
                        &eye,
                        Color::from_rgba8(55, 42, 55, 255),
                        3.0,
                        transform,
                    );
                }
            } else {
                let eye_r = if alert_present { 9.5 } else { 8.5 };
                if let Some(eye) = circle_path(ex, eye_y, eye_r) {
                    fill_path(pixmap, &eye, Color::from_rgba8(52, 40, 54, 255), transform);
                }
                if let Some(glint) =
                    circle_path(ex - eye_r * 0.3, eye_y - eye_r * 0.35, eye_r * 0.32)
                {
                    fill_path(pixmap, &glint, color(255, 255, 255, 0.95), transform);
                }
                if alert_present {
                    if let Some(glint2) = circle_path(ex + eye_r * 0.35, eye_y + eye_r * 0.28, 1.6)
                    {
                        fill_path(pixmap, &glint2, color(255, 255, 255, 0.75), transform);
                    }
                }
            }
        }

        // Cheeks.
        for cx in [PET_CX - 46.0, PET_CX + 46.0] {
            if let Some(cheek) = ellipse_path(cx, body_cy + 15.0, 11.0, 6.0) {
                fill_path(pixmap, &cheek, color(244, 140, 153, 0.35), transform);
            }
        }

        // Nose.
        if let Some(nose) = triangle(
            PET_CX,
            body_cy + 3.0,
            PET_CX - 5.0,
            body_cy + 10.0,
            PET_CX + 5.0,
            body_cy + 10.0,
        ) {
            fill_path(
                pixmap,
                &nose,
                Color::from_rgba8(palette.nose[0], palette.nose[1], palette.nose[2], 255),
                transform,
            );
        }

        // Mouth.
        match mood {
            _ if alerts_paused => mouth::draw_x(pixmap, (PET_CX, body_cy + 20.0), transform),
            Mood::Sleeping => {
                if let Some(mouth) = ellipse_path(PET_CX, body_cy + 20.0, 3.0, 4.0) {
                    fill_path(pixmap, &mouth, color(100, 66, 74, 0.8), transform);
                }
            }
            Mood::Hungry | Mood::Excited => {
                if let Some(mouth) = ellipse_path(PET_CX, body_cy + 19.0, 7.5, 6.0) {
                    fill_path(pixmap, &mouth, color(111, 67, 75, 0.9), transform);
                }
                if let Some(tongue) = ellipse_path(PET_CX, body_cy + 23.0, 4.0, 2.7) {
                    fill_path(pixmap, &tongue, color(239, 137, 150, 0.85), transform);
                }
            }
            Mood::Grumpy => {
                if let Some(mouth) = arc_path(
                    PET_CX - 8.0,
                    body_cy + 23.0,
                    16.0,
                    12.0,
                    1.1,
                    std::f32::consts::PI - 1.1,
                ) {
                    stroke_path(pixmap, &mouth, color(104, 68, 77, 0.9), 2.4, transform);
                }
            }
            _ => {
                if let Some(mouth) = arc_path(
                    PET_CX - 9.0,
                    body_cy + 13.0,
                    18.0,
                    11.0,
                    0.22,
                    std::f32::consts::PI - 0.22,
                ) {
                    stroke_path(pixmap, &mouth, color(104, 68, 77, 0.9), 2.4, transform);
                }
            }
        }

        if mood == Mood::Grumpy {
            // Eyebrows.
            for (sx, dir) in [(PET_CX - 35.0, 1.0), (PET_CX + 35.0, -1.0)] {
                if let Some(brow) = line_path(sx, body_cy - 28.0, sx + dir * 18.0, body_cy - 32.0) {
                    stroke_path(pixmap, &brow, color(54, 41, 55, 0.85), 2.6, transform);
                }
            }
        }

        // Whiskers for cats and foxes.
        if matches!(pet.species, Species::Cat | Species::Fox) {
            for (x0, x1, y0, y1) in [
                (PET_CX - 12.0, PET_CX - 43.0, body_cy + 9.0, body_cy + 5.0),
                (PET_CX - 12.0, PET_CX - 44.0, body_cy + 14.0, body_cy + 15.0),
                (PET_CX + 12.0, PET_CX + 43.0, body_cy + 9.0, body_cy + 5.0),
                (PET_CX + 12.0, PET_CX + 44.0, body_cy + 14.0, body_cy + 15.0),
            ] {
                if let Some(whisker) = line_path(x0, y0, x1, y1) {
                    stroke_path(pixmap, &whisker, color(116, 83, 77, 0.46), 1.2, transform);
                }
            }
        }

        // Dirt spots when the pet needs a bath.
        if mood == Mood::Dirty || pet.cleanliness <= 35.0 {
            for (dx, dy, r) in [
                (PET_CX - 46.0, body_cy + 38.0, 5.0),
                (PET_CX + 49.0, body_cy + 25.0, 3.5),
                (PET_CX + 28.0, body_cy + 47.0, 4.0),
            ] {
                if let Some(spot) = circle_path(dx, dy, r) {
                    fill_path(pixmap, &spot, color(128, 91, 61, 0.34), transform);
                }
            }
        }
    }

    fn draw_sleep_zs(&self, pixmap: &mut Pixmap, scene: &Scene<'_>) {
        if !scene.pet.asleep {
            return;
        }
        let time = scene.now_ms as f32 / 1_000.0;
        for (index, size) in [15.0_f32, 11.0, 8.0].iter().enumerate() {
            let phase = (time * 0.8 + index as f32 * 0.7).fract();
            let zx = PET_CX + 55.0 + index as f32 * 11.0;
            let zy = PET_CY - 70.0 - phase * 24.0 - index as f32 * 15.0;
            draw_text(
                pixmap,
                &self.bold,
                "z",
                zx,
                zy,
                *size,
                self.scale,
                [90, 82, 112],
                (1.0 - phase) * 0.55,
            );
        }
    }

    fn draw_nameplate(&self, pixmap: &mut Pixmap, pet: &Pet, transform: Transform) {
        let mood = pet.mood();
        let plate = rounded_rect(PET_CX - 99.0, 336.0, 198.0, 20.0, 10.0);
        fill_path(pixmap, &plate, color(42, 34, 54, 0.56), transform);
        let status_color = mood_color(mood);
        if let Some(dot) = circle_path(PET_CX - 85.0, 346.0, 3.2) {
            fill_path(
                pixmap,
                &dot,
                color(status_color[0], status_color[1], status_color[2], 0.95),
                transform,
            );
        }
        let plate_text = format!("{}  ·  Lv {}  ·  {}", pet.name, pet.level, mood.quip());
        let plate_width = text_width(&self.regular, &plate_text, 10.5, self.scale);
        draw_text(
            pixmap,
            &self.regular,
            &plate_text,
            PET_CX - plate_width / 2.0 + 4.0,
            341.0,
            10.5,
            self.scale,
            [248, 243, 238],
            0.95,
        );
    }
}

struct Palette {
    body: [u8; 3],
    dark: [u8; 3],
    belly: [u8; 3],
    nose: [u8; 3],
}

impl Palette {
    fn for_pet(pet: &Pet) -> Self {
        match pet.species {
            Species::Cat => Self {
                body: [247, 201, 164],
                dark: [226, 162, 122],
                belly: [255, 238, 221],
                nose: [213, 126, 134],
            },
            Species::Fox => Self {
                body: [244, 158, 92],
                dark: [211, 116, 64],
                belly: [255, 232, 207],
                nose: [92, 62, 63],
            },
            Species::Slime => Self {
                body: [152, 216, 171],
                dark: [102, 184, 132],
                belly: [225, 248, 231],
                nose: [80, 143, 105],
            },
        }
    }
}

/// Linearly blend two premultiplied-alpha frames.  Both frames come from the
/// same sprite pack and therefore share dimensions.
fn blend_pixmaps(from: &Pixmap, to: &Pixmap, progress: f32) -> Option<Pixmap> {
    let (width, height) = (from.width(), from.height());
    if (width, height) != (to.width(), to.height()) {
        return None;
    }
    let size = tiny_skia::IntSize::from_wh(width, height)?;
    let progress = (progress.clamp(0.0, 1.0) * 255.0).round() as u32;
    let inverse = 255 - progress;
    let mut pixels = Vec::with_capacity(from.data().len());
    for (from, to) in from.data().chunks_exact(4).zip(to.data().chunks_exact(4)) {
        for channel in 0..4 {
            pixels.push(
                ((u32::from(from[channel]) * inverse + u32::from(to[channel]) * progress + 127)
                    / 255) as u8,
            );
        }
    }
    Pixmap::from_vec(pixels, size)
}

fn severity_color(severity: Severity) -> [u8; 3] {
    match severity {
        Severity::Info => [74, 144, 226],
        Severity::Success => [59, 178, 115],
        Severity::Warning => [224, 161, 0],
        Severity::Error => [224, 82, 82],
    }
}

fn animation_for_action(action: Action) -> Option<Clip> {
    match action {
        Action::Feed => Some(Clip::Feed),
        Action::Play => Some(Clip::Play),
        Action::Cuddle => Some(Clip::Cuddle),
        Action::Sleep => Some(Clip::Sleep),
        Action::Wake => Some(Clip::Wake),
        Action::Clean => Some(Clip::Clean),
        Action::Dance => Some(Clip::Dance),
    }
}

fn mood_color(mood: Mood) -> [u8; 3] {
    match mood {
        Mood::Sleeping => [143, 148, 210],
        Mood::Hungry => [238, 155, 78],
        Mood::Sleepy => [127, 150, 211],
        Mood::Grumpy => [220, 104, 116],
        Mood::Dirty => [160, 128, 93],
        Mood::Excited => [244, 178, 58],
        Mood::Happy => [82, 190, 132],
        Mood::Curious => [95, 164, 219],
    }
}

fn color(r: u8, g: u8, b: u8, alpha: f32) -> Color {
    Color::from_rgba8(r, g, b, (alpha.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn fill_path(pixmap: &mut Pixmap, path: &Path, fill: Color, transform: Transform) {
    let mut paint = Paint::default();
    paint.set_color(fill);
    paint.anti_alias = true;
    pixmap.fill_path(path, &paint, FillRule::Winding, transform, None);
}

fn stroke_path(pixmap: &mut Pixmap, path: &Path, fill: Color, width: f32, transform: Transform) {
    let mut brush = Paint::default();
    brush.set_color(fill);
    brush.anti_alias = true;
    let stroke = Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(path, &brush, &stroke, transform, None);
}

fn circle_path(cx: f32, cy: f32, r: f32) -> Option<Path> {
    if r <= 0.0 {
        return None;
    }
    PathBuilder::from_circle(cx, cy, r)
}

fn ellipse_path(cx: f32, cy: f32, rx: f32, ry: f32) -> Option<Path> {
    if rx <= 0.0 || ry <= 0.0 {
        return None;
    }
    let k = 0.552_284_8;
    let mut builder = PathBuilder::new();
    builder.move_to(cx, cy - ry);
    builder.cubic_to(cx + rx * k, cy - ry, cx + rx, cy - ry * k, cx + rx, cy);
    builder.cubic_to(cx + rx, cy + ry * k, cx + rx * k, cy + ry, cx, cy + ry);
    builder.cubic_to(cx - rx * k, cy + ry, cx - rx, cy + ry * k, cx - rx, cy);
    builder.cubic_to(cx - rx, cy - ry * k, cx - rx * k, cy - ry, cx, cy - ry);
    builder.close();
    builder.finish()
}

fn rounded_rect(x: f32, y: f32, width: f32, height: f32, radius: f32) -> Path {
    let r = radius.min(width / 2.0).min(height / 2.0).max(0.0);
    let k = 0.552_284_8;
    let mut builder = PathBuilder::new();
    builder.move_to(x + r, y);
    builder.line_to(x + width - r, y);
    builder.cubic_to(
        x + width - r + r * k,
        y,
        x + width,
        y + r - r * k,
        x + width,
        y + r,
    );
    builder.line_to(x + width, y + height - r);
    builder.cubic_to(
        x + width,
        y + height - r + r * k,
        x + width - r + r * k,
        y + height,
        x + width - r,
        y + height,
    );
    builder.line_to(x + r, y + height);
    builder.cubic_to(
        x + r - r * k,
        y + height,
        x,
        y + height - r + r * k,
        x,
        y + height - r,
    );
    builder.line_to(x, y + r);
    builder.cubic_to(x, y + r - r * k, x + r - r * k, y, x + r, y);
    builder.close();
    builder.finish().expect("rounded rectangle path")
}

fn triangle(x1: f32, y1: f32, x2: f32, y2: f32, x3: f32, y3: f32) -> Option<Path> {
    let mut builder = PathBuilder::new();
    builder.move_to(x1, y1);
    builder.line_to(x2, y2);
    builder.line_to(x3, y3);
    builder.close();
    builder.finish()
}

fn line_path(x1: f32, y1: f32, x2: f32, y2: f32) -> Option<Path> {
    let mut builder = PathBuilder::new();
    builder.move_to(x1, y1);
    builder.line_to(x2, y2);
    builder.finish()
}

fn arc_path(cx: f32, cy: f32, rx: f32, ry: f32, start: f32, end: f32) -> Option<Path> {
    let segments = 18;
    let mut builder = PathBuilder::new();
    for index in 0..=segments {
        let t = index as f32 / segments as f32;
        let angle = start + (end - start) * t;
        let x = cx + rx * angle.cos();
        let y = cy + ry * angle.sin();
        if index == 0 {
            builder.move_to(x, y);
        } else {
            builder.line_to(x, y);
        }
    }
    builder.finish()
}

fn bubble_appearance(alert: &Alert, now_ms: u64) -> Option<(f32, f32)> {
    let enter = (alert.age_ms(now_ms) as f32 / 180.0).clamp(0.0, 1.0);
    let exit = (alert.remaining_fraction(now_ms) / 0.12).clamp(0.0, 1.0);
    let alpha = enter.min(exit);
    let slide = (1.0 - enter) * (1.0 - enter) * -14.0;
    (alpha > 0.001).then_some((alpha, BUBBLE_Y + slide))
}

fn alert_bubble_height(title_lines: &[String], body_lines: &[String], has_link: bool) -> f32 {
    let title_height = title_lines.len() as f32 * 20.0;
    let body_height = body_lines.len() as f32 * 16.5;
    let link_height = if has_link { 15.0 } else { 0.0 };
    (BUBBLE_PAD * 2.0 + title_height + 3.0 + body_height + link_height + 13.0).max(62.0)
}

fn bubble_tail(cx: f32, bottom: f32) -> Option<Path> {
    let mut builder = PathBuilder::new();
    builder.move_to(cx - 13.0, bottom - 1.0);
    builder.cubic_to(
        cx - 8.0,
        bottom + 7.0,
        cx - 2.0,
        bottom + 16.0,
        cx + 5.0,
        bottom + 17.0,
    );
    builder.cubic_to(
        cx + 1.0,
        bottom + 10.0,
        cx + 7.0,
        bottom + 4.0,
        cx + 14.0,
        bottom - 1.0,
    );
    builder.close();
    builder.finish()
}

fn tails(palette: &Palette, species: Species, body_cy: f32, wag: f32) -> Option<Path> {
    let mut builder = PathBuilder::new();
    match species {
        Species::Cat => {
            builder.move_to(PET_CX + 56.0, body_cy + 33.0);
            builder.cubic_to(
                PET_CX + 99.0,
                body_cy + 34.0,
                PET_CX + 109.0 + wag,
                body_cy - 12.0,
                PET_CX + 93.0 + wag,
                body_cy - 33.0,
            );
        }
        Species::Fox => {
            builder.move_to(PET_CX + 52.0, body_cy + 30.0);
            builder.cubic_to(
                PET_CX + 105.0,
                body_cy + 54.0,
                PET_CX + 127.0 + wag,
                body_cy + 5.0,
                PET_CX + 104.0 + wag,
                body_cy - 41.0,
            );
        }
        Species::Slime => {
            builder.move_to(PET_CX + 51.0, body_cy + 31.0);
            builder.cubic_to(
                PET_CX + 83.0,
                body_cy + 27.0,
                PET_CX + 92.0 + wag * 0.5,
                body_cy + 10.0,
                PET_CX + 80.0 + wag * 0.5,
                body_cy - 2.0,
            );
        }
    }
    let _ = palette;
    builder.finish()
}

fn tail_tip(species: Species, body_cy: f32, wag: f32, palette: &Palette) -> Option<Path> {
    let _ = palette;
    let (x, y) = match species {
        Species::Cat => (PET_CX + 92.0 + wag, body_cy - 31.0),
        Species::Fox => (PET_CX + 104.0 + wag, body_cy - 39.0),
        Species::Slime => (PET_CX + 80.0 + wag * 0.5, body_cy - 1.0),
    };
    line_path(x - 2.0, y + 2.0, x, y)
}

fn draw_severity_icon(
    pixmap: &mut Pixmap,
    severity: Severity,
    cx: f32,
    cy: f32,
    alpha: f32,
    transform: Transform,
) {
    let white = color(255, 255, 255, alpha);
    match severity {
        Severity::Success => {
            let mut builder = PathBuilder::new();
            builder.move_to(cx - 4.0, cy);
            builder.line_to(cx - 1.0, cy + 3.0);
            builder.line_to(cx + 4.5, cy - 3.5);
            if let Some(path) = builder.finish() {
                stroke_path(pixmap, &path, white, 1.7, transform);
            }
        }
        Severity::Info => {
            if let Some(path) = line_path(cx, cy - 4.0, cx, cy + 4.0) {
                stroke_path(pixmap, &path, white, 1.7, transform);
            }
            if let Some(dot) = circle_path(cx, cy + 1.8, 1.0) {
                fill_path(pixmap, &dot, white, transform);
            }
        }
        Severity::Warning | Severity::Error => {
            if let Some(path) = line_path(cx, cy - 4.5, cx, cy + 1.5) {
                stroke_path(pixmap, &path, white, 1.8, transform);
            }
            if let Some(dot) = circle_path(cx, cy + 4.3, 1.1) {
                fill_path(pixmap, &dot, white, transform);
            }
        }
    }
}

fn measure_text(font: &Font, text: &str, size: f32, scale: f32) -> f32 {
    let size_px = (size * scale).max(0.1);
    text.chars()
        .map(|ch| font.metrics(ch, size_px).advance_width)
        .sum::<f32>()
        / scale
}

fn text_width(font: &Font, text: &str, size: f32, scale: f32) -> f32 {
    measure_text(font, text, size, scale)
}

fn wrap_text(
    font: &Font,
    text: &str,
    size: f32,
    scale: f32,
    max_width: f32,
    max_lines: usize,
) -> Vec<String> {
    if max_lines == 0 {
        return Vec::new();
    }
    let advance = |ch| font.metrics(ch, size * scale).advance_width / scale;
    let space = advance(' ');
    let mut lines = Vec::new();
    let mut truncated = false;
    'paragraphs: for paragraph in text.lines() {
        if lines.len() == max_lines {
            truncated = true;
            break;
        }
        let mut line = String::new();
        let mut width = 0.0;
        for word in paragraph.split_whitespace() {
            // Keep whole words together whenever possible.
            if !line.is_empty() {
                let joined = width + space + measure_text(font, word, size, scale);
                if joined <= max_width {
                    line.push(' ');
                    line.push_str(word);
                    width = joined;
                    continue;
                }
                lines.push(std::mem::take(&mut line));
                if lines.len() == max_lines {
                    truncated = true;
                    break 'paragraphs;
                }
                width = 0.0;
            }
            // Split an oversized word in one pass, stopping at the last
            // visible line even for a long, unbroken link.
            for ch in word.chars() {
                let next = advance(ch);
                if !line.is_empty() && width + next > max_width {
                    lines.push(std::mem::take(&mut line));
                    if lines.len() == max_lines {
                        truncated = true;
                        break 'paragraphs;
                    }
                    width = 0.0;
                }
                line.push(ch);
                width += next;
            }
        }
        if !line.is_empty() || !lines.is_empty() {
            lines.push(line);
        }
    }
    if truncated {
        let last = lines.last_mut().unwrap();
        let mut width = measure_text(font, last, size, scale) + advance('…');
        while width > max_width {
            let Some(ch) = last.pop() else { break };
            width -= advance(ch);
        }
        last.push('…');
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn draw_text(
    pixmap: &mut Pixmap,
    font: &Font,
    text: &str,
    x: f32,
    y_top: f32,
    size: f32,
    scale: f32,
    rgb: [u8; 3],
    alpha: f32,
) {
    let size_px = (size * scale).max(0.1);
    let metrics = font.horizontal_line_metrics(size_px);
    let ascent = metrics.map(|m| m.ascent).unwrap_or(size_px * 0.8);
    let baseline = y_top * scale + ascent;
    let mut pen_x = x * scale;
    for ch in text.chars() {
        let (glyph, bitmap) = font.rasterize(ch, size_px);
        if glyph.width > 0 && glyph.height > 0 {
            let gx = pen_x + glyph.xmin as f32;
            let gy = baseline - (glyph.ymin as f32 + glyph.height as f32);
            for row in 0..glyph.height {
                for col in 0..glyph.width {
                    let coverage = bitmap[row * glyph.width + col];
                    if coverage == 0 {
                        continue;
                    }
                    blend_pixel(
                        pixmap,
                        (gx + col as f32).round() as i32,
                        (gy + row as f32).round() as i32,
                        rgb,
                        alpha * (coverage as f32 / 255.0),
                    );
                }
            }
        }
        pen_x += glyph.advance_width;
    }
}

fn blend_pixel(pixmap: &mut Pixmap, x: i32, y: i32, rgb: [u8; 3], alpha: f32) {
    let width = pixmap.width() as i32;
    let height = pixmap.height() as i32;
    if x < 0 || y < 0 || x >= width || y >= height {
        return;
    }
    let alpha = alpha.clamp(0.0, 1.0);
    let source_alpha = (alpha * 255.0).round() as u32;
    if source_alpha == 0 {
        return;
    }
    let dest_alpha = 255 - source_alpha;
    let index = ((y * width + x) * 4) as usize;
    let data = pixmap.data_mut();
    for channel in 0..3 {
        let source = u32::from(rgb[channel]) * source_alpha / 255;
        data[index + channel] =
            (source + u32::from(data[index + channel]) * dest_alpha / 255).min(255) as u8;
    }
    data[index + 3] = (source_alpha + u32::from(data[index + 3]) * dest_alpha / 255).min(255) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;
    use pet_core::{unix_millis, AlertRequest, Pet};

    fn pet() -> Pet {
        Pet::new("Mochi", 0)
    }

    fn alert(title: &str, body: &str) -> Alert {
        AlertRequest::info(title, body).into_alert(0).unwrap()
    }

    #[test]
    fn frame_has_expected_dimensions_and_transparency() {
        let renderer = Renderer::new(1.0).unwrap();
        let pet = pet();
        let frame = renderer.render(&Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 1_000,
        });
        assert_eq!(frame.width, 340);
        assert_eq!(frame.height, 360);
        assert!(frame.pixels.iter().skip(3).step_by(4).any(|a| *a == 0));
        assert!(frame.pixels.iter().skip(3).step_by(4).any(|a| *a == 255));
        assert_eq!(frame.bgra_bytes().len(), frame.pixels.len());
        assert_eq!(
            frame.argb_words().len(),
            (frame.width * frame.height) as usize
        );
    }

    #[test]
    fn scale_changes_dimensions() {
        let renderer = Renderer::new(2.0).unwrap();
        let pet = pet();
        let frame = renderer.render(&Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 1_000,
        });
        assert_eq!(frame.width, 680);
        assert_eq!(frame.height, 720);
    }

    #[test]
    fn desktop_pet_fits_in_the_scaled_animation_viewport() {
        for (scale, size) in [(1.0, (280, 252)), (1.33, (372, 335))] {
            let renderer = Renderer::new(scale).unwrap();
            assert_eq!(renderer.desktop_pet_size(), size);
            for species in [Species::Cat, Species::Fox, Species::Slime] {
                let frame = renderer.render_desktop(
                    &Scene {
                        pet: &pet().with_species(species),
                        alerts: &[],
                        now_ms: 1_000,
                    },
                    None,
                    false,
                );
                let left = (frame.width - size.0) as usize;
                let top = (frame.height - size.1) as usize;
                let mut visible = false;
                for (index, alpha) in frame.rgba().iter().skip(3).step_by(4).enumerate() {
                    if *alpha != 0 {
                        visible = true;
                        assert!(index % frame.width as usize >= left);
                        assert!(index / frame.width as usize >= top);
                    }
                }
                assert!(visible);
            }
        }
    }

    #[test]
    fn invalid_scales_are_rejected() {
        assert!(matches!(Renderer::new(0.0), Err(RenderError::InvalidScale)));
        assert!(matches!(Renderer::new(9.0), Err(RenderError::InvalidScale)));
        assert!(matches!(
            Renderer::new(f32::NAN),
            Err(RenderError::InvalidScale)
        ));
    }

    #[test]
    fn alert_changes_the_frame() {
        let renderer = Renderer::new(1.0).unwrap();
        let pet = pet();
        let plain = renderer.render(&Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 1_000,
        });
        let alerts = vec![alert("Build finished", "All checks passed in 42 seconds")];
        let with_alert = renderer.render(&Scene {
            pet: &pet,
            alerts: &alerts,
            now_ms: 1_000,
        });
        assert_ne!(plain.pixels, with_alert.pixels);
    }

    #[test]
    fn alert_hit_tracks_the_bubble_and_links_add_height() {
        let renderer = Renderer::new(1.0).unwrap();
        let plain = alert("Build finished", "All checks passed");
        let linked = AlertRequest {
            title: "Build finished".into(),
            body: "All checks passed".into(),
            url: Some("https://ci.example.com/builds/42".into()),
            ..Default::default()
        }
        .into_alert(0)
        .unwrap();

        let (bx, by, bw, bh) = renderer.alert_bounds(&plain);
        assert!(renderer.alert_hit(&plain, bx + 1.0, by + 1.0));
        assert!(renderer.alert_hit(&plain, bx + bw - 1.0, by + bh - 1.0));
        assert!(!renderer.alert_hit(&plain, bx - 1.0, by + 1.0));
        assert!(!renderer.alert_hit(&plain, bx + 1.0, by + bh));
        assert!(renderer.alert_bounds(&linked).3 > bh);
    }

    #[test]
    fn target_tracks_the_visible_frame_and_keeps_its_id() {
        let renderer = Renderer::new(1.0).unwrap();
        let pet = pet();
        let alerts = [alert("first", "shown"), alert("second", "queued")];
        let mut scene = Scene {
            pet: &pet,
            alerts: &alerts,
            now_ms: 0,
        };
        assert!(renderer.alert_target(&scene).is_none());
        scene.now_ms = 45;
        let first = renderer.alert_target(&scene).unwrap();
        assert!(first.contains(100.0, BUBBLE_Y - 2.0));
        scene.now_ms = 1_000;
        scene.alerts = &alerts[1..];
        let second = renderer.alert_target(&scene).unwrap();
        assert!(!second.contains(100.0, BUBBLE_Y - 2.0));
        assert_eq!(first.id, alerts[0].id);
        assert_eq!(second.id, alerts[1].id);
        scene.now_ms = alerts[1].expires_at_ms;
        assert!(renderer.alert_target(&scene).is_none());
    }

    #[test]
    fn long_links_and_unicode_words_fit_their_line_limits() {
        let renderer = Renderer::new(1.5).unwrap();
        let base = "https://example.com/";
        let linked = AlertRequest {
            url: Some(format!(
                "{base}{}",
                "x".repeat(pet_core::MAX_ALERT_URL - base.len())
            )),
            body: "é".repeat(pet_core::MAX_ALERT_BODY),
            ..Default::default()
        }
        .into_alert(0)
        .unwrap();
        let layout = renderer.alert_layout(&linked);
        let link = layout.link.as_deref().unwrap();
        assert!(link.starts_with(base) && link.ends_with('…'));
        let width = BUBBLE_W - 2.0 * BUBBLE_PAD;
        assert!(measure_text(&renderer.regular, link, 10.0, renderer.scale()) <= width);
        assert_eq!(layout.body.len(), 5);
        assert!(layout.body.last().unwrap().ends_with('…'));
        for line in &layout.body {
            assert!(measure_text(&renderer.regular, line, 13.5, renderer.scale()) <= width);
        }
    }

    #[test]
    fn alert_with_a_link_changes_the_frame() {
        let renderer = Renderer::new(1.0).unwrap();
        let pet = pet();
        let plain = vec![alert("Build finished", "All checks passed")];
        let linked = vec![AlertRequest {
            title: "Build finished".into(),
            body: "All checks passed".into(),
            url: Some("https://ci.example.com/builds/42".into()),
            ..Default::default()
        }
        .into_alert(0)
        .unwrap()];
        let plain_frame = renderer.render(&Scene {
            pet: &pet,
            alerts: &plain,
            now_ms: 1_000,
        });
        let linked_frame = renderer.render(&Scene {
            pet: &pet,
            alerts: &linked,
            now_ms: 1_000,
        });
        assert_ne!(plain_frame.pixels, linked_frame.pixels);
    }

    #[test]
    fn pausing_marks_only_the_mouth_and_resuming_restores_the_same_frame() {
        let mut pet = pet();
        pet.hunger = 80.0; // Exercise the open mouth in the vector fallback.
        let scene = Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 0,
        };
        for scale in [0.5, 1.0, 1.33, 2.0] {
            let renderer = Renderer::new(scale).unwrap();
            let plain = renderer.render_desktop_pet(&scene, false);
            let paused = renderer.render_desktop_pet(&scene, true);
            assert_eq!(paused, renderer.render_desktop(&scene, None, true));
            assert_eq!(plain, renderer.render_desktop(&scene, None, false));

            let (x, y) = if Animation::load(Clip::Idle).is_some() {
                (193.0, 221.0)
            } else {
                // The desktop moves the vector pet right 30 and down 20.
                (PET_CX + 30.0, PET_CY + 40.0)
            };
            let mut changed = 0;
            for (i, (a, b)) in plain
                .rgba()
                .chunks_exact(4)
                .zip(paused.rgba().chunks_exact(4))
                .enumerate()
            {
                if a != b {
                    let px = (i % plain.width as usize) as f32 / scale;
                    let py = (i / plain.width as usize) as f32 / scale;
                    assert!((px - x).abs() <= 12.0 && (py - y).abs() <= 12.0);
                    changed += 1;
                }
            }
            assert!(changed > 0);
        }
    }

    #[test]
    fn paused_mark_follows_the_yawn_and_cross_fades_back_to_idle() {
        if Animation::load(Clip::Wake).is_none() || Animation::load(Clip::Idle).is_none() {
            return;
        }
        let renderer = Renderer::new(1.0).unwrap();
        let mut pet = pet();
        pet.apply(Action::Wake, 0);
        let mut scene = Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 6_000,
        };
        let marked = |scene: &Scene<'_>, x: usize, y: usize| {
            let plain = renderer.render_desktop_pet(scene, false);
            let paused = renderer.render_desktop_pet(scene, true);
            let i = (y * paused.width as usize + x) * 4;
            assert_ne!(&plain.pixels[i..i + 4], &paused.pixels[i..i + 4]);
            paused
        };
        let yawn = marked(&scene, 199, 202);
        scene.now_ms = 10_000;
        assert_eq!(yawn, marked(&scene, 199, 202));
        scene.now_ms += SPRITE_CROSSFADE_MS / 2;
        marked(&scene, 199, 202);
        marked(&scene, 193, 221);
        scene.now_ms += SPRITE_CROSSFADE_MS / 2;
        marked(&scene, 193, 221);
    }

    #[test]
    fn paused_feed_to_cuddle_marks_both_mouths_and_resumes_mid_fade() {
        if Animation::load(Clip::Feed).is_none() || Animation::load(Clip::Cuddle).is_none() {
            return;
        }
        let renderer = Renderer::new(1.0).unwrap();
        let control = Renderer::new(1.0).unwrap();
        let mut pet = pet();
        pet.apply(Action::Feed, 0);
        let feed = Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 7_950, // Feed frame 95
        };
        renderer.render_desktop_pet(&feed, true);
        control.render_desktop_pet(&feed, false);

        pet.apply(Action::Cuddle, 7_951);
        let mut scene = Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 7_951,
        };
        renderer.render_desktop_pet(&scene, true);
        control.render_desktop_pet(&scene, false);
        scene.now_ms += SPRITE_CROSSFADE_MS / 2;
        let paused = renderer.render_desktop_pet(&scene, true);
        let plain = control.render_desktop_pet(&scene, false);

        // Feed (131, 154) and Cuddle (133, 113) at desktop offset (60, 108).
        let mut mouths = [false; 2];
        for (i, (a, b)) in paused
            .rgba()
            .chunks_exact(4)
            .zip(plain.rgba().chunks_exact(4))
            .enumerate()
        {
            if a == b {
                continue;
            }
            let x = i % paused.width as usize;
            let y = i / paused.width as usize;
            if x.abs_diff(191) <= 6 && y.abs_diff(262) <= 6 {
                mouths[0] = true;
            } else if x.abs_diff(193) <= 6 && y.abs_diff(221) <= 6 {
                mouths[1] = true;
            } else {
                panic!("mark outside either mouth at ({x}, {y})");
            }
        }
        assert_eq!(mouths, [true, true]);
        assert_eq!(renderer.render_desktop_pet(&scene, false), plain);
    }

    #[test]
    fn desktop_redraws_follow_clip_frames_and_cross_fades() {
        if Animation::load(Clip::Idle).is_none() || Animation::load(Clip::Dance).is_none() {
            return;
        }
        let renderer = Renderer::new(1.0).unwrap();
        let mut pet = pet();
        let mut scene = Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 1_000,
        };
        renderer.render_desktop_pet(&scene, false);
        scene.now_ms += 83;
        assert!(!renderer.desktop_pet_due(&scene, 1_000));
        scene.now_ms += 1;
        assert!(renderer.desktop_pet_due(&scene, 1_000));

        // Action frames use the action's own start time. While fading, the
        // blend changes even between two samples of the same sprite frame.
        pet.apply(Action::Dance, 1_111);
        let mut scene = Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 1_111,
        };
        renderer.render_desktop_pet(&scene, false);
        scene.now_ms += 33;
        assert!(renderer.desktop_pet_due(&scene, 1_111));
        scene.now_ms = 1_111 + SPRITE_CROSSFADE_MS;
        renderer.render_desktop_pet(&scene, false);
        scene.now_ms = 1_111 + 249;
        assert!(!renderer.desktop_pet_due(&scene, 1_111 + SPRITE_CROSSFADE_MS));
        scene.now_ms += 1;
        assert!(renderer.desktop_pet_due(&scene, 1_111 + SPRITE_CROSSFADE_MS));
    }

    #[test]
    fn bubble_motion_redraws_between_sprite_frames() {
        let renderer = Renderer::new(1.0).unwrap();
        let mut scene = Scene {
            pet: &pet(),
            alerts: &[alert("Hello", "")],
            now_ms: 0,
        };
        renderer.render_desktop(&scene, None, false);
        scene.now_ms = 33;
        assert!(renderer.desktop_controls_due(&scene, 0));
        scene.now_ms = 179;
        renderer.render_desktop(&scene, None, false);
        scene.now_ms += 33;
        assert!(renderer.desktop_controls_due(&scene, 179));
        scene.now_ms = 500;
        assert!(!renderer.desktop_controls_due(&scene, 212));
        scene.now_ms = 1_000;
        assert!(renderer.desktop_controls_due(&scene, 212));
    }

    #[test]
    fn pet_animation_advances_over_time() {
        let renderer = Renderer::new(1.0).unwrap();
        let pet = pet();
        let first = renderer.render(&Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 1_000,
        });
        let later = renderer.render(&Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 1_125,
        });
        assert_ne!(first.pixels, later.pixels);
    }

    #[test]
    fn natural_sleep_advances_the_sleep_clip() {
        if Animation::load(Clip::Sleep).is_none() {
            return;
        }
        let renderer = Renderer::new(1.0).unwrap();
        let mut pet = pet();
        pet.energy = 0.1;
        assert!(pet.tick(10_000));
        assert!(pet.asleep);
        let (_, first) = renderer
            .scene_animation(&Scene {
                pet: &pet,
                alerts: &[],
                now_ms: 10_000,
            })
            .unwrap();
        let (_, later) = renderer
            .scene_animation(&Scene {
                pet: &pet,
                alerts: &[],
                now_ms: 11_000,
            })
            .unwrap();
        assert_ne!(first, later);
    }

    #[test]
    fn an_interaction_selects_its_animation_clip() {
        if Animation::load(Clip::Dance).is_none() {
            return;
        }
        let renderer = Renderer::new(1.0).unwrap();
        let mut pet = pet();
        pet.apply(Action::Dance, 5_000);
        let mut control = pet.clone();
        control.last_action = None;
        control.last_action_ms = 0;
        let animated = renderer.render(&Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 5_500,
        });
        // Use a fresh renderer so this compares clip selection rather than the
        // cross-fade between the two frames just rendered above.
        let fallback = Renderer::new(1.0).unwrap().render(&Scene {
            pet: &control,
            alerts: &[],
            now_ms: 5_500,
        });
        assert_ne!(animated.pixels, fallback.pixels);
    }

    #[test]
    fn switching_clips_cross_fades_from_the_previous_pose() {
        let Some(dance) = Animation::load(Clip::Dance) else {
            return;
        };
        let renderer = Renderer::new(1.0).unwrap();
        let mut pet = pet();
        pet.apply(Action::Dance, 5_000);
        let end = 5_000 + dance.duration_ms();
        let last_action_frame = renderer.render(&Scene {
            pet: &pet,
            alerts: &[],
            now_ms: end - 1,
        });
        let first_idle_frame = renderer.render(&Scene {
            pet: &pet,
            alerts: &[],
            now_ms: end,
        });
        let after_switch = renderer.render(&Scene {
            pet: &pet,
            alerts: &[],
            now_ms: end + SPRITE_CROSSFADE_MS + 100,
        });
        // At progress zero the old pose is still fully visible, so the switch
        // cannot produce an empty or abruptly changed frame.
        assert_eq!(first_idle_frame, last_action_frame);
        assert_ne!(after_switch.pixels, last_action_frame.pixels);
    }

    #[test]
    fn render_is_deterministic_for_the_same_instant() {
        let renderer = Renderer::new(1.0).unwrap();
        let pet = pet();
        let first = renderer.render(&Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 12_345,
        });
        let second = renderer.render(&Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 12_345,
        });
        assert_eq!(first, second);
    }

    #[test]
    fn very_long_text_is_wrapped_and_does_not_grow_out_of_canvas() {
        let renderer = Renderer::new(1.0).unwrap();
        let pet = pet();
        let alerts = vec![alert(
            "A very long alert title that should be wrapped rather than overflowing the bubble",
            &"supercalifragilisticexpialidocious ".repeat(20),
        )];
        let frame = renderer.render(&Scene {
            pet: &pet,
            alerts: &alerts,
            now_ms: 1_000,
        });
        assert_eq!(frame.width, 340);
        assert_eq!(frame.height, 360);
        assert_eq!(frame.pixels.len(), 340 * 360 * 4);
    }

    #[test]
    fn all_severities_and_species_render() {
        let renderer = Renderer::new(1.0).unwrap();
        for species in [Species::Cat, Species::Fox, Species::Slime] {
            let pet = Pet::new("Mochi", 0).with_species(species);
            for severity in [
                Severity::Info,
                Severity::Success,
                Severity::Warning,
                Severity::Error,
            ] {
                let alerts = vec![AlertRequest::info("Title", "Body")
                    .with_severity(severity)
                    .into_alert(unix_millis())
                    .unwrap()];
                let frame = renderer.render(&Scene {
                    pet: &pet,
                    alerts: &alerts,
                    now_ms: unix_millis(),
                });
                assert!(frame.pixels.iter().skip(3).step_by(4).any(|a| *a > 0));
            }
        }
    }

    #[test]
    fn menu_layout_stays_on_canvas_and_hit_tests_rows() {
        let renderer = Renderer::new(1.0).unwrap();
        let items = ["Action"; 11];
        let menu = Menu {
            title: "What should we do?",
            items: &items,
            separator_before: Some(8),
            hovered: None,
            origin: (10_000.0, 10_000.0),
        };
        let layout = renderer.menu_layout(&menu);
        assert!(layout.x >= 0.0);
        assert!(layout.y >= 0.0);
        assert!(layout.x + layout.width <= LOGICAL_WIDTH);
        assert!(layout.y + layout.height <= LOGICAL_HEIGHT - MENU_MARGIN);

        for index in 0..items.len() {
            let (x, y, width, height) = layout.item_rect(index).unwrap();
            assert_eq!(
                renderer.menu_hit(&menu, x + width / 2.0, y + height / 2.0),
                Some(index)
            );
        }
        assert_eq!(renderer.menu_hit(&menu, 0.0, 0.0), None);
        assert_eq!(layout.item_rect(items.len()), None);
    }

    #[test]
    fn desktop_menu_highlights_only_the_hit_row_at_scale() {
        let renderer = Renderer::new(1.5).unwrap();
        let scene = Scene {
            pet: &pet(),
            alerts: &[],
            now_ms: 1_000,
        };
        let mut menu = Menu {
            title: "What should we do?",
            items: &["Dance", "Dismiss all alerts", "Quit pet"],
            separator_before: Some(1),
            hovered: None,
            origin: (LOGICAL_WIDTH, LOGICAL_HEIGHT),
        };
        let layout = renderer.menu_layout(&menu);
        let (x, y, width, height) = layout.item_rect(1).unwrap();
        let center = x + width / 2.0;
        assert_eq!(renderer.menu_hit(&menu, center, layout.y + 5.0), None);
        assert_eq!(
            renderer.menu_hit(&menu, center, y - MENU_SEPARATOR_HEIGHT / 2.0),
            None
        );

        let idle = renderer.render_desktop_controls(&scene, Some(&menu));
        menu.hovered = renderer.menu_hit(&menu, center, y + height / 2.0);
        assert_eq!(menu.hovered, Some(1));
        let popup = renderer.render_desktop_controls(&scene, Some(&menu));
        let overlay = renderer.render_desktop(&scene, Some(&menu), false);
        assert_eq!(popup.rgba()[3], 0);
        let stride = popup.width as usize;
        let idle = idle.argb_words();
        let popup = popup.argb_words();
        let overlay = overlay.argb_words();

        for index in 0..menu.items.len() {
            let (_, top, _, _) = layout.item_rect(index).unwrap();
            let px = (center * renderer.scale()) as usize;
            let py = ((top + height / 2.0) * renderer.scale()) as usize;
            let pixel = py * stride + px;
            assert_eq!(popup[pixel], overlay[pixel]);
            assert_eq!(popup[pixel] != idle[pixel], index == 1);
        }
    }

    #[test]
    fn menu_render_changes_the_frame() {
        let renderer = Renderer::new(1.0).unwrap();
        let pet = pet();
        let scene = Scene {
            pet: &pet,
            alerts: &[],
            now_ms: 1_000,
        };
        let items = ["Feed", "Play", "Quit pet"];
        let menu = Menu {
            title: "What should we do?",
            items: &items,
            separator_before: Some(2),
            hovered: Some(1),
            origin: (170.0, 268.0),
        };
        let plain = renderer.render(&scene);
        let with_menu = renderer.render_menu(&scene, &menu);
        assert_eq!(plain.width, with_menu.width);
        assert_eq!(plain.height, with_menu.height);
        assert_ne!(plain.pixels, with_menu.pixels);
    }
}

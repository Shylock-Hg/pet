//! The action menu is drawn on both the layer surface and the xdg popup.

use super::{
    circle_path, color, draw_text, ellipse_path, fill_path, line_path, rounded_rect, stroke_path,
    text_width, Menu, Renderer, LOGICAL_HEIGHT, LOGICAL_WIDTH, MENU_HEADER_HEIGHT, MENU_PAD,
    MENU_SEPARATOR_HEIGHT,
};
use tiny_skia::{PathBuilder, Pixmap, Transform};

const RADIUS: f32 = 15.0;
const TEXT_INSET: f32 = 10.0;
const TITLE_SIZE: f32 = 15.0;
const LABEL_SIZE: f32 = 14.0;

impl Renderer {
    pub(super) fn draw_menu(&self, pixmap: &mut Pixmap, menu: &Menu<'_>, dim_canvas: bool) {
        let transform = Transform::from_scale(self.scale, self.scale);
        let layout = self.menu_layout(menu);
        let (x, y, w, h) = (layout.x, layout.y, layout.width, layout.height);

        if dim_canvas {
            let dim = rounded_rect(0.0, 0.0, LOGICAL_WIDTH, LOGICAL_HEIGHT, 0.0);
            fill_path(pixmap, &dim, color(20, 16, 28, 0.20), transform);
        }

        // Keep the soft edge inside the canvas margin, even at the corners.
        for spread in [3.0, 1.5, 0.0] {
            let shadow = rounded_rect(
                x - spread,
                y + 3.0 - spread,
                w + 2.0 * spread,
                h + 2.0 * spread,
                RADIUS + spread,
            );
            fill_path(pixmap, &shadow, color(35, 29, 50, 0.09), transform);
        }

        let panel = rounded_rect(x, y, w, h, RADIUS);
        fill_path(pixmap, &panel, color(229, 220, 255, 1.0), transform);
        let body = rounded_rect(x, y + MENU_HEADER_HEIGHT, w, h - MENU_HEADER_HEIGHT, RADIUS);
        fill_path(pixmap, &body, color(255, 251, 246, 1.0), transform);
        stroke_path(pixmap, &panel, color(63, 46, 99, 0.26), 1.0, transform);

        let title_x = x + MENU_PAD + TEXT_INSET;
        draw_text(
            pixmap,
            &self.bold,
            menu.title,
            title_x,
            y + MENU_HEADER_HEIGHT / 2.0 - 9.0,
            TITLE_SIZE,
            self.scale,
            [60, 44, 92],
            1.0,
        );
        // Give longer menu strings priority over the decorative artwork.
        let cat_x = x + w - 34.0;
        if title_x + text_width(&self.bold, menu.title, TITLE_SIZE, self.scale) < cat_x - 18.0 {
            draw_cat(
                pixmap,
                transform
                    .pre_translate(cat_x, y + MENU_HEADER_HEIGHT)
                    .pre_scale(0.85, 0.85),
            );
        }

        for (index, label) in menu.items.iter().enumerate() {
            let Some((x, y, width, height)) = layout.item_rect(index) else {
                continue;
            };
            if layout.separator_before == Some(index) {
                let mid = y - MENU_SEPARATOR_HEIGHT / 2.0;
                if let Some(line) = line_path(x + TEXT_INSET, mid, x + width - TEXT_INSET, mid) {
                    stroke_path(pixmap, &line, color(88, 62, 126, 0.20), 1.0, transform);
                }
            }
            let hovered = menu.hovered == Some(index);
            let center = y + height / 2.0;
            if hovered {
                let row = rounded_rect(x, y, width, height, 8.0);
                fill_path(pixmap, &row, color(109, 78, 170, 1.0), transform);
                let paw_x = x + width - 18.0;
                if x + TEXT_INSET + text_width(&self.regular, label, LABEL_SIZE, self.scale)
                    < paw_x - 12.0
                {
                    draw_paw(pixmap, transform.pre_translate(paw_x, center));
                }
            }
            draw_text(
                pixmap,
                &self.regular,
                label,
                x + TEXT_INSET,
                center - 8.5,
                LABEL_SIZE,
                self.scale,
                if hovered { [255; 3] } else { [43, 37, 51] },
                1.0,
            );
        }
    }
}

// Local origin is the middle of the cat at the lower edge of the header.
fn draw_cat(pixmap: &mut Pixmap, transform: Transform) {
    let ink = color(84, 65, 115, 1.0);
    let fur = color(255, 251, 246, 1.0);
    let mut head = PathBuilder::new();
    head.move_to(-16.0, 0.0);
    head.quad_to(-18.0, -9.0, -15.0, -16.0);
    head.quad_to(-16.0, -34.0, -6.0, -22.0);
    head.quad_to(0.0, -24.0, 6.0, -22.0);
    head.quad_to(16.0, -34.0, 15.0, -16.0);
    head.quad_to(18.0, -9.0, 16.0, 0.0);
    if let Some(path) = head.finish() {
        fill_path(pixmap, &path, fur, transform);
        stroke_path(pixmap, &path, ink, 1.5, transform);
    }
    for side in [-1.0, 1.0] {
        if let Some(eye) = circle_path(side * 7.0, -12.0, 1.7) {
            fill_path(pixmap, &eye, ink, transform);
        }
        if let Some(cheek) = ellipse_path(side * 10.0, -8.0, 3.0, 1.7) {
            fill_path(pixmap, &cheek, color(251, 178, 173, 1.0), transform);
        }
        let paw = rounded_rect(side * 12.0 - 4.5, -4.0, 9.0, 8.0, 4.0);
        fill_path(pixmap, &paw, fur, transform);
        stroke_path(pixmap, &paw, ink, 1.5, transform);
    }
    let mut smile = PathBuilder::new();
    smile.move_to(-3.5, -9.0);
    smile.quad_to(-2.0, -6.0, 0.0, -9.0);
    smile.quad_to(2.0, -6.0, 3.5, -9.0);
    if let Some(path) = smile.finish() {
        stroke_path(pixmap, &path, ink, 1.4, transform);
    }
}

fn draw_paw(pixmap: &mut Pixmap, transform: Transform) {
    let white = color(255, 255, 255, 1.0);
    if let Some(pad) = ellipse_path(0.0, 3.0, 4.5, 3.5) {
        fill_path(pixmap, &pad, white, transform);
    }
    for x in [-6.0_f32, -2.0, 2.0, 6.0] {
        let y = if x.abs() > 2.0 { -1.5 } else { -4.5 };
        if let Some(toe) = ellipse_path(x, y, 1.6, 2.0) {
            fill_path(pixmap, &toe, white, transform);
        }
    }
}

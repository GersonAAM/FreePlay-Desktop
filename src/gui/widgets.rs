//! Widgets pintados a mano: iconos vectoriales, sliders finos, degradados y
//! portadas con esquinas redondeadas. No dependen de fuentes de iconos, asi
//! que se ven igual en Linux y Windows.

use std::sync::Arc;

use eframe::egui::text::{LayoutJob, TextWrapping};
use eframe::egui::{
    self, epaint, pos2, vec2, Color32, CornerRadius, FontId, Galley, Mesh, Painter, Pos2, Rect,
    Response, Sense, Shape, Stroke, Ui, Vec2,
};

use crate::gui::covers::CoverArt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Play,
    Pause,
    Prev,
    Next,
    Shuffle,
    Repeat,
    RepeatOne,
    Volume,
    Mute,
    Back,
    Pin,
    Add,
    /// Ventana con un recuadro en la esquina: mini-reproductor.
    Mini,
    /// Volver a la ventana completa.
    Expand,
    Close,
}

pub fn paint_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let stroke = Stroke::new((s * 0.09).max(1.4), color);
    match icon {
        Icon::Play => {
            let h = s * 0.62;
            let w = h * 0.88;
            let x0 = c.x - w * 0.42;
            painter.add(Shape::convex_polygon(
                vec![
                    pos2(x0, c.y - h / 2.0),
                    pos2(x0 + w, c.y),
                    pos2(x0, c.y + h / 2.0),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Pause => {
            let h = s * 0.58;
            let bw = s * 0.17;
            let gap = s * 0.13;
            for dx in [-(gap / 2.0 + bw), gap / 2.0] {
                painter.rect_filled(
                    Rect::from_min_size(pos2(c.x + dx, c.y - h / 2.0), vec2(bw, h)),
                    CornerRadius::same(2),
                    color,
                );
            }
        }
        Icon::Prev | Icon::Next => {
            let h = s * 0.48;
            let w = h * 0.85;
            let dir = if icon == Icon::Next { 1.0 } else { -1.0 };
            let tip = c.x + dir * w * 0.45;
            let base = c.x - dir * w * 0.55;
            painter.add(Shape::convex_polygon(
                vec![
                    pos2(base, c.y - h / 2.0),
                    pos2(tip, c.y),
                    pos2(base, c.y + h / 2.0),
                ],
                color,
                Stroke::NONE,
            ));
            let bar_x = tip + dir * s * 0.02;
            let bw = s * 0.09;
            let bar = if dir > 0.0 {
                Rect::from_min_size(pos2(bar_x, c.y - h / 2.0), vec2(bw, h))
            } else {
                Rect::from_min_size(pos2(bar_x - bw, c.y - h / 2.0), vec2(bw, h))
            };
            painter.rect_filled(bar, CornerRadius::same(1), color);
        }
        Icon::Shuffle => {
            let w = s * 0.62;
            let h = s * 0.42;
            let l = c.x - w / 2.0;
            let r = c.x + w / 2.0;
            let t = c.y - h / 2.0;
            let b = c.y + h / 2.0;
            painter.line_segment([pos2(l, b), pos2(r - s * 0.08, t)], stroke);
            painter.line_segment([pos2(l, t), pos2(r - s * 0.08, b)], stroke);
            arrow_head(painter, pos2(r, t), vec2(1.0, -0.15), s * 0.16, stroke);
            arrow_head(painter, pos2(r, b), vec2(1.0, 0.15), s * 0.16, stroke);
        }
        Icon::Repeat | Icon::RepeatOne => {
            let r = Rect::from_center_size(c, vec2(s * 0.62, s * 0.42));
            painter.rect_stroke(
                r,
                CornerRadius::same((s * 0.14) as u8),
                stroke,
                egui::StrokeKind::Middle,
            );
            arrow_head(
                painter,
                pos2(r.center().x + s * 0.06, r.top()),
                vec2(1.0, 0.0),
                s * 0.14,
                stroke,
            );
            if icon == Icon::RepeatOne {
                painter.text(
                    c,
                    egui::Align2::CENTER_CENTER,
                    "1",
                    FontId::proportional(s * 0.34),
                    color,
                );
            }
        }
        Icon::Volume | Icon::Mute => {
            let h = s * 0.30;
            let x0 = c.x - s * 0.30;
            let body = vec![
                pos2(x0, c.y - h / 2.0),
                pos2(x0 + s * 0.14, c.y - h / 2.0),
                pos2(x0 + s * 0.32, c.y - s * 0.30),
                pos2(x0 + s * 0.32, c.y + s * 0.30),
                pos2(x0 + s * 0.14, c.y + h / 2.0),
                pos2(x0, c.y + h / 2.0),
            ];
            painter.add(Shape::convex_polygon(body, color, Stroke::NONE));
            let ox = x0 + s * 0.42;
            if icon == Icon::Mute {
                let d = s * 0.12;
                painter.line_segment([pos2(ox, c.y - d), pos2(ox + 2.0 * d, c.y + d)], stroke);
                painter.line_segment([pos2(ox, c.y + d), pos2(ox + 2.0 * d, c.y - d)], stroke);
            } else {
                for (i, rad) in [s * 0.12, s * 0.24].iter().enumerate() {
                    let pts: Vec<Pos2> = (0..=10)
                        .map(|k| {
                            let a = -0.85 + 1.7 * k as f32 / 10.0;
                            pos2(ox - s * 0.08 + rad * a.cos(), c.y + rad * a.sin())
                        })
                        .collect();
                    painter.add(Shape::line(
                        pts,
                        Stroke::new(stroke.width, color.gamma_multiply(1.0 - i as f32 * 0.3)),
                    ));
                }
            }
        }
        Icon::Back => {
            let d = s * 0.20;
            painter.line_segment(
                [pos2(c.x + d * 0.5, c.y - d), pos2(c.x - d * 0.5, c.y)],
                stroke,
            );
            painter.line_segment(
                [pos2(c.x - d * 0.5, c.y), pos2(c.x + d * 0.5, c.y + d)],
                stroke,
            );
        }
        Icon::Pin => {
            let top_y = c.y - s * 0.28;
            let mid_y = c.y + s * 0.06;
            let tip_y = c.y + s * 0.34;
            let hw_top = s * 0.16;
            let hw_mid = s * 0.24;
            painter.line_segment(
                [pos2(c.x - hw_top, top_y), pos2(c.x + hw_top, top_y)],
                stroke,
            );
            painter.add(Shape::convex_polygon(
                vec![
                    pos2(c.x - hw_top * 0.72, top_y),
                    pos2(c.x + hw_top * 0.72, top_y),
                    pos2(c.x + hw_mid, mid_y),
                    pos2(c.x - hw_mid, mid_y),
                ],
                color,
                Stroke::NONE,
            ));
            painter.line_segment([pos2(c.x, mid_y), pos2(c.x, tip_y)], stroke);
        }
        Icon::Add => {
            let r = s * 0.40;
            let d = s * 0.18;
            painter.circle_stroke(c, r, stroke);
            painter.line_segment([pos2(c.x - d, c.y), pos2(c.x + d, c.y)], stroke);
            painter.line_segment([pos2(c.x, c.y - d), pos2(c.x, c.y + d)], stroke);
        }
        Icon::Mini => {
            let outer = Rect::from_center_size(c, vec2(s * 0.82, s * 0.64));
            painter.rect_stroke(
                outer,
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Middle,
            );
            let inner = Rect::from_min_max(
                pos2(c.x + s * 0.02, c.y + s * 0.02),
                outer.max - vec2(s * 0.10, s * 0.09),
            );
            painter.rect_filled(inner, CornerRadius::same(1), color);
        }
        Icon::Expand => {
            let d = s * 0.30;
            let head = s * 0.16;
            for (tip, dir) in [
                (pos2(c.x + d, c.y - d), vec2(1.0, -1.0)),
                (pos2(c.x - d, c.y + d), vec2(-1.0, 1.0)),
            ] {
                painter.line_segment([tip - dir * d * 0.75, tip], stroke);
                painter.line_segment([tip, tip - vec2(dir.x * head, 0.0)], stroke);
                painter.line_segment([tip, tip - vec2(0.0, dir.y * head)], stroke);
            }
        }
        Icon::Close => {
            let d = s * 0.26;
            painter.line_segment([pos2(c.x - d, c.y - d), pos2(c.x + d, c.y + d)], stroke);
            painter.line_segment([pos2(c.x - d, c.y + d), pos2(c.x + d, c.y - d)], stroke);
        }
    }
}

fn arrow_head(painter: &Painter, tip: Pos2, dir: Vec2, size: f32, stroke: Stroke) {
    let d = dir.normalized();
    let n = vec2(-d.y, d.x);
    painter.line_segment([tip, tip - d * size + n * size * 0.75], stroke);
    painter.line_segment([tip, tip - d * size - n * size * 0.75], stroke);
}

/// Boton de icono circular con fondo sutil al pasar el raton.
pub fn icon_button(
    ui: &mut Ui,
    icon: Icon,
    size: f32,
    color: Color32,
    hover_color: Color32,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let hovered = resp.hovered();
    if hovered {
        ui.painter()
            .circle_filled(rect.center(), size * 0.5, Color32::from_white_alpha(14));
    }
    let col = if hovered { hover_color } else { color };
    paint_icon(ui.painter(), rect.shrink(size * 0.18), icon, col);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Boton circular relleno (Play/Pause principal).
pub fn round_fill_button(
    ui: &mut Ui,
    icon: Icon,
    size: f32,
    fill: Color32,
    fg: Color32,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let scale = if resp.is_pointer_button_down_on() {
        0.94
    } else if resp.hovered() {
        1.05
    } else {
        1.0
    };
    let r = size * 0.5 * scale;
    ui.painter().circle_filled(rect.center(), r, fill);
    // Sobre el acento frambuesa, un halo violeta simula un degradado
    if fill == Color32::from_rgb(0xe5, 0x31, 0x74) {
        ui.painter().circle_filled(
            rect.center() + vec2(r * 0.18, r * 0.18),
            r * 0.78,
            Color32::from_rgba_unmultiplied(0xc4, 0x30, 0xd0, 110),
        );
    }
    paint_icon(
        ui.painter(),
        Rect::from_center_size(rect.center(), Vec2::splat(r * 1.15)),
        icon,
        fg,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Barra deslizante fina estilo Apple Music. Devuelve la respuesta y, si el
/// usuario esta interactuando, el valor en `[0, 1]` bajo el puntero.
pub fn thin_slider(
    ui: &mut Ui,
    width: f32,
    value: f32,
    fill: Color32,
    track: Color32,
) -> (Response, Option<f32>) {
    let height = 16.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click_and_drag());
    let active = resp.hovered() || resp.dragged();
    let bar_h = if active { 6.0 } else { 4.0 };
    let bar = Rect::from_center_size(rect.center(), vec2(rect.width(), bar_h));

    let mut v = value.clamp(0.0, 1.0);
    let mut picked = None;
    if resp.dragged() || resp.clicked() || resp.drag_stopped() {
        if let Some(p) = resp.interact_pointer_pos() {
            v = ((p.x - bar.left()) / bar.width()).clamp(0.0, 1.0);
            picked = Some(v);
        }
    }

    let painter = ui.painter();
    let radius = CornerRadius::same((bar_h / 2.0) as u8);
    painter.rect_filled(bar, radius, track);
    let filled = Rect::from_min_max(bar.min, pos2(bar.left() + bar.width() * v, bar.bottom()));
    painter.rect_filled(
        filled,
        radius,
        if active {
            fill
        } else {
            fill.gamma_multiply(0.85)
        },
    );
    if active {
        painter.circle_filled(pos2(filled.right(), bar.center().y), 6.5, Color32::WHITE);
    }
    (resp.on_hover_cursor(egui::CursorIcon::PointingHand), picked)
}

/// Rellena `rect` con un degradado de cuatro esquinas.
pub fn paint_gradient(
    painter: &Painter,
    rect: Rect,
    tl: Color32,
    tr: Color32,
    bl: Color32,
    br: Color32,
) {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), tl);
    mesh.colored_vertex(rect.right_top(), tr);
    mesh.colored_vertex(rect.left_bottom(), bl);
    mesh.colored_vertex(rect.right_bottom(), br);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    painter.add(Shape::mesh(mesh));
}

/// Degradado vertical simple.
pub fn paint_vertical_gradient(painter: &Painter, rect: Rect, top: Color32, bottom: Color32) {
    paint_gradient(painter, rect, top, top, bottom, bottom);
}

pub fn soft_shadow(painter: &Painter, rect: Rect, radius: u8, blur: u8, alpha: u8) {
    let shadow = epaint::Shadow {
        offset: [0, (blur / 3) as i8],
        blur,
        spread: 0,
        color: Color32::from_black_alpha(alpha),
    };
    painter.add(shadow.as_shape(rect, CornerRadius::same(radius)));
}

/// Color determinista a partir de un texto (para portadas de reserva).
pub fn seed_color(seed: &str) -> Color32 {
    let mut h: u32 = 2166136261;
    for b in seed.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    let hue = (h % 360) as f32 / 360.0;
    let c = egui::ecolor::Hsva::new(hue, 0.55, 0.62, 1.0);
    Color32::from(c)
}

pub fn darken(c: Color32, factor: f32) -> Color32 {
    Color32::from_rgb(
        (c.r() as f32 * factor) as u8,
        (c.g() as f32 * factor) as u8,
        (c.b() as f32 * factor) as u8,
    )
}

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// Paso de una transicion de `cur` hacia `target`. A diferencia de
/// `lerp_color`, cada canal avanza al menos una unidad, asi que el redondeo no
/// lo deja a medias y la transicion siempre termina en `target`.
pub fn approach_color(cur: Color32, target: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let step = |x: u8, y: u8| {
        let diff = y as f32 - x as f32;
        let delta = (diff.abs() * t).round().max(1.0).min(diff.abs());
        (x as f32 + delta * diff.signum()) as u8
    };
    Color32::from_rgb(
        step(cur.r(), target.r()),
        step(cur.g(), target.g()),
        step(cur.b(), target.b()),
    )
}

/// Pinta una portada con esquinas redondeadas, o un degradado con la inicial
/// del titulo si aun no hay imagen.
pub fn paint_cover(ui: &Ui, rect: Rect, art: Option<&CoverArt>, radius: u8, seed: &str) {
    if let Some(art) = art {
        egui::Image::from_texture(egui::load::SizedTexture::from_handle(&art.texture))
            .corner_radius(CornerRadius::same(radius))
            .paint_at(ui, rect);
        return;
    }
    let base = seed_color(seed);
    let painter = ui.painter();
    let r = CornerRadius::same(radius);
    painter.rect_filled(rect, r, darken(base, 0.42));
    // Brillo superior para dar volumen sin salirse de las esquinas redondeadas.
    let glow = Rect::from_min_max(rect.min, pos2(rect.max.x, rect.center().y));
    painter.rect_filled(
        glow,
        CornerRadius {
            nw: radius,
            ne: radius,
            sw: 0,
            se: 0,
        },
        base.gamma_multiply(0.35),
    );
    let initial: String = seed
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "♪".to_string());
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initial,
        FontId::proportional(rect.height() * 0.42),
        Color32::from_white_alpha(200),
    );
}

/// Indicador animado de "reproduciendo" (tres barras). El ritmo es lento para
/// que se vea bien con el repintado de la barra de progreso, sin pedir mas.
pub fn paint_playing_bars(painter: &Painter, rect: Rect, t: f32, playing: bool, color: Color32) {
    let bw = rect.width() / 5.0;
    for i in 0..3 {
        let phase = t * 3.5 + i as f32 * 1.7;
        let amp = if playing {
            0.35 + 0.65 * (0.5 + 0.5 * phase.sin()).powf(1.4)
        } else {
            0.35
        };
        let h = rect.height() * amp;
        let x = rect.left() + bw * (i as f32 * 2.0);
        painter.rect_filled(
            Rect::from_min_size(pos2(x, rect.bottom() - h), vec2(bw, h)),
            CornerRadius::same(1),
            color,
        );
    }
}

/// Etiqueta en forma de pildora.
pub fn pill(painter: &Painter, center_right: Pos2, text: &str, fg: Color32, bg: Color32) -> Rect {
    let galley = painter.layout_no_wrap(text.to_string(), FontId::proportional(10.5), fg);
    let size = galley.size() + vec2(14.0, 6.0);
    let rect = Rect::from_min_size(
        pos2(center_right.x - size.x, center_right.y - size.y / 2.0),
        size,
    );
    painter.rect_filled(rect, CornerRadius::same((size.y / 2.0) as u8), bg);
    painter.galley(rect.min + vec2(7.0, 3.0), galley, fg);
    rect
}

/// Boton de texto plano con pildora al pasar el raton.
pub fn soft_button(ui: &mut Ui, text: &str, active: bool, accent: Color32) -> Response {
    let fg = if active {
        accent
    } else {
        Color32::from_rgb(0xd6, 0xd3, 0xcb)
    };
    let btn = egui::Button::new(egui::RichText::new(text).color(fg).size(12.5))
        .fill(if active {
            accent.gamma_multiply(0.16)
        } else {
            Color32::TRANSPARENT
        })
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(14))
        .min_size(vec2(0.0, 28.0));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Galeria de texto de una sola linea truncada con "…".
pub fn trunc_galley(ui: &Ui, text: &str, size: f32, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_string(), FontId::proportional(size), color);
    job.wrap = TextWrapping::truncate_at_width(max_w.max(10.0));
    ui.fonts_mut(|f| f.layout_job(job))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_transicion_de_color_siempre_termina() {
        let pairs = [
            (
                Color32::from_rgb(80, 17, 40),
                Color32::from_rgb(123, 25, 87),
            ),
            (Color32::from_rgb(0, 255, 8), Color32::from_rgb(255, 0, 0)),
            (
                Color32::from_rgb(119, 21, 83),
                Color32::from_rgb(123, 25, 87),
            ),
        ];
        for t in [0.06, 0.10] {
            for (from, to) in pairs {
                let mut cur = from;
                let mut frames = 0;
                while cur != to {
                    cur = approach_color(cur, to, t);
                    frames += 1;
                    assert!(frames < 120, "sin converger: {cur:?} -> {to:?} (t = {t})");
                }
                assert_eq!(approach_color(cur, to, t), to);
            }
        }
    }
}

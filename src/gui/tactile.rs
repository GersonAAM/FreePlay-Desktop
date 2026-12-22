//! Controles con volumen: degradado vertical muy leve, brillo en el borde
//! superior, sombra en dos capas y respuesta al pasar y pulsar.

use std::sync::Arc;

use eframe::egui::{
    self, epaint::Shadow, pos2, vec2, Color32, CornerRadius, Galley, Mesh, Painter, Pos2, Rect,
    Response, Sense, Shape, Stroke, StrokeKind, Ui, Vec2, Widget, WidgetInfo, WidgetType,
};

use crate::gui::theme::{ease, luminance, readable_on, semibold, theme, MOTION, R_CONTROL};
use crate::gui::widgets::{lerp_color, paint_icon, Icon};

/// Segmentos por esquina al trazar un contorno redondeado.
const CORNER_STEPS: usize = 10;

/// Puntos del contorno de un rectángulo redondeado con su normal exterior,
/// en sentido horario desde la esquina superior izquierda.
fn outline(rect: Rect, radius: f32) -> Vec<(Pos2, Vec2)> {
    let r = radius.min(rect.width() / 2.0).min(rect.height() / 2.0);
    let corners = [
        (pos2(rect.left() + r, rect.top() + r), 180.0_f32),
        (pos2(rect.right() - r, rect.top() + r), 270.0),
        (pos2(rect.right() - r, rect.bottom() - r), 0.0),
        (pos2(rect.left() + r, rect.bottom() - r), 90.0),
    ];
    let mut pts = Vec::with_capacity(4 * (CORNER_STEPS + 1));
    for (center, start) in corners {
        for k in 0..=CORNER_STEPS {
            let a = (start + 90.0 * k as f32 / CORNER_STEPS as f32).to_radians();
            let n = vec2(a.cos(), a.sin());
            pts.push((center + n * r, n));
        }
    }
    pts
}

/// Rellena un rectángulo redondeado con el color que devuelve `color` en cada
/// punto, con el borde suavizado.
pub fn paint_rounded_gradient(
    painter: &Painter,
    rect: Rect,
    radius: f32,
    color: impl Fn(Pos2) -> Color32,
) {
    if !rect.is_positive() {
        return;
    }
    let feather = 0.5 / painter.pixels_per_point();
    let pts = outline(rect, radius);
    let n = pts.len() as u32;
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.center(), color(rect.center()));
    for (p, normal) in &pts {
        mesh.colored_vertex(*p - *normal * feather, color(*p));
        mesh.colored_vertex(*p + *normal * feather, Color32::TRANSPARENT);
    }
    for i in 0..n {
        let j = (i + 1) % n;
        let (a, b) = (1 + 2 * i, 1 + 2 * j);
        mesh.add_triangle(0, a, b);
        mesh.add_triangle(a, a + 1, b + 1);
        mesh.add_triangle(a, b + 1, b);
    }
    painter.add(Shape::mesh(mesh));
}

/// Línea de luz de un píxel por dentro del borde superior; se desvanece al
/// bajar por las esquinas.
fn paint_top_highlight(painter: &Painter, rect: Rect, radius: f32, color: Color32) {
    let pts: Vec<_> = outline(rect.shrink(1.0), radius - 1.0)
        .into_iter()
        .filter(|(_, n)| n.y < -0.02)
        .collect();
    if pts.len() < 2 {
        return;
    }
    let mut mesh = Mesh::default();
    for (p, n) in &pts {
        let c = color.gamma_multiply(n.y * n.y);
        mesh.colored_vertex(*p, c);
        mesh.colored_vertex(*p - *n, c);
    }
    for i in 0..pts.len() as u32 - 1 {
        let a = 2 * i;
        mesh.add_triangle(a, a + 1, a + 2);
        mesh.add_triangle(a + 1, a + 3, a + 2);
    }
    painter.add(Shape::mesh(mesh));
}

/// Sombra difusa en dos capas: una de contacto y otra ambiental. `lift` va de
/// -1 (hundido) a 1 (elevado).
pub fn paint_soft_shadow(painter: &Painter, rect: Rect, radius: f32, lift: f32) {
    let color = theme().shadow_soft;
    let r = CornerRadius::same(radius.min(rect.height() / 2.0) as u8);
    let k = (lift + 1.0) / 2.0;
    for (dy, blur, alpha) in [
        (1.0, 3.0, 0.55),
        (2.0 + 3.0 * k, 8.0 + 8.0 * k, 0.30 + 0.35 * k),
    ] {
        let shadow = Shadow {
            offset: [0, dy as i8],
            blur: blur as u8,
            spread: 0,
            color: color.gamma_multiply(alpha),
        };
        painter.add(shadow.as_shape(rect, r));
    }
}

/// Superficie con relieve: sombra, degradado, borde y brillo superior.
pub fn paint_raised(painter: &Painter, rect: Rect, radius: f32, fill: Color32, lift: f32) {
    let tk = theme();
    paint_soft_shadow(painter, rect, radius, lift);
    let top = lerp_color(fill, Color32::WHITE, 0.035);
    let bottom = lerp_color(fill, Color32::BLACK, 0.045);
    paint_rounded_gradient(painter, rect, radius, |p| {
        lerp_color(top, bottom, (p.y - rect.top()) / rect.height())
    });
    let edge = if tk.dark {
        lerp_color(fill, Color32::WHITE, 0.09)
    } else {
        lerp_color(fill, Color32::BLACK, 0.13)
    };
    painter.rect_stroke(
        rect,
        CornerRadius::same(radius.min(rect.height() / 2.0).round() as u8),
        Stroke::new(1.0_f32, edge),
        StrokeKind::Inside,
    );
    // Un relleno oscuro en un tema claro pide un brillo discreto.
    let highlight = if luminance(fill) < 0.2 {
        Color32::from_white_alpha(34)
    } else {
        tk.btn_highlight
    };
    paint_top_highlight(painter, rect, radius, highlight);
}

/// Anillo de enfoque para la navegación con teclado.
pub fn paint_focus_ring(painter: &Painter, rect: Rect, radius: f32) {
    let ring = rect.expand(3.0);
    painter.rect_stroke(
        ring,
        CornerRadius::same((radius + 3.0).min(ring.height() / 2.0) as u8),
        Stroke::new(2.0_f32, theme().accent_text),
        StrokeKind::Middle,
    );
}

/// Elevación animada de un control: `(hover, pulsado)`, ambos en `[0, 1]`.
pub fn motion(ui: &Ui, resp: &Response) -> (f32, f32) {
    let ctx = ui.ctx();
    let on = ui.is_enabled();
    let hover = ctx.animate_bool_with_time_and_easing(
        resp.id.with("hover"),
        on && resp.hovered(),
        MOTION,
        ease,
    );
    let press = ctx.animate_bool_with_time(
        resp.id.with("press"),
        on && resp.is_pointer_button_down_on(),
        0.06,
    );
    (hover, press)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    /// Acción principal de la vista.
    Primary,
    Secondary,
    /// Sin superficie hasta pasar el ratón.
    Ghost,
    /// Opción elegida de un grupo.
    Selected,
    /// Acción destructiva.
    Danger,
    /// Sobre la portada o el fondo inmersivo, siempre oscuros.
    Stage,
}

/// Botón de la aplicación. Se usa como cualquier widget de egui.
pub struct TactileButton<'a> {
    text: &'a str,
    icon: Option<Icon>,
    kind: ButtonKind,
    min: Vec2,
    size: f32,
    pad: f32,
    radius: f32,
    fill: Option<Color32>,
}

impl<'a> TactileButton<'a> {
    pub fn new(text: &'a str, kind: ButtonKind) -> Self {
        Self {
            text,
            icon: None,
            kind,
            min: vec2(0.0, 34.0),
            size: 13.0,
            pad: 15.0,
            radius: f32::from(R_CONTROL) + 1.0,
            fill: None,
        }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn min_size(mut self, min: Vec2) -> Self {
        self.min = min;
        self
    }

    pub fn text_size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    pub fn padding(mut self, pad: f32) -> Self {
        self.pad = pad;
        self
    }

    /// Forma de píldora.
    pub fn round(mut self) -> Self {
        self.radius = 999.0;
        self
    }

    /// Sustituye el color de relleno; el texto se adapta a él.
    pub fn fill(mut self, fill: Color32) -> Self {
        self.fill = Some(fill);
        self
    }
}

impl Widget for TactileButton<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let tk = theme();
        let galley: Arc<Galley> = ui.painter().layout_no_wrap(
            self.text.to_string(),
            semibold(self.size),
            Color32::PLACEHOLDER,
        );
        let icon_side = self.size + 3.0;
        let gap = if self.text.is_empty() { 0.0 } else { 7.0 };
        let icon_w = if self.icon.is_some() {
            icon_side + gap
        } else {
            0.0
        };
        let content_w = icon_w + galley.size().x;
        let desired = vec2(content_w + self.pad * 2.0, galley.size().y + 12.0).max(self.min);
        let (rect, resp) = ui.allocate_at_least(desired, Sense::click());
        let enabled = ui.is_enabled();
        resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, self.text));
        if !ui.is_rect_visible(rect) {
            return resp;
        }

        let (hover, press) = motion(ui, &resp);
        let rect = rect.translate(vec2(0.0, press - hover * (1.0 - press)));
        let radius = self.radius.min(rect.height() / 2.0);
        let painter = ui.painter();
        let brighten = |c: Color32| {
            let to = if luminance(c) < 0.5 {
                Color32::WHITE
            } else {
                Color32::BLACK
            };
            lerp_color(c, to, 0.07 * hover)
        };
        let lift = hover - press * 2.0;
        let fg = match (self.kind, self.fill) {
            // Sin relieve ni relleno: se distingue por la forma, no por un
            // texto ilegible.
            _ if !enabled => {
                painter.rect_stroke(
                    rect,
                    CornerRadius::same(radius as u8),
                    Stroke::new(1.0_f32, tk.border_subtle),
                    StrokeKind::Inside,
                );
                tk.text_on_control
            }
            (_, Some(fill)) => {
                paint_raised(painter, rect, radius, brighten(fill), lift);
                readable_on(fill)
            }
            (ButtonKind::Primary, _) => {
                // Aclarar poco: el texto ya va justo de contraste.
                paint_raised(
                    painter,
                    rect,
                    radius,
                    lerp_color(tk.accent, Color32::BLACK, 0.06 * hover),
                    lift,
                );
                tk.on_accent
            }
            (ButtonKind::Selected, _) => {
                paint_raised(painter, rect, radius, tk.selected, lift);
                tk.on_selected
            }
            (ButtonKind::Danger, _) => {
                paint_raised(painter, rect, radius, tk.danger, lift);
                readable_on(tk.danger)
            }
            (ButtonKind::Secondary, _) => {
                let fill = lerp_color(tk.bg_control, tk.bg_control_hover, hover);
                paint_raised(painter, rect, radius, fill, lift);
                tk.text_on_control
            }
            (ButtonKind::Ghost, _) => {
                painter.rect_filled(
                    rect,
                    CornerRadius::same(radius as u8),
                    tk.wash(0.09 * hover + 0.03 * press),
                );
                lerp_color(tk.text_secondary, tk.text_primary, hover)
            }
            (ButtonKind::Stage, _) => {
                painter.rect_filled(
                    rect,
                    CornerRadius::same(radius as u8),
                    Color32::from_white_alpha((20.0 + 22.0 * hover) as u8),
                );
                painter.rect_stroke(
                    rect,
                    CornerRadius::same(radius as u8),
                    Stroke::new(1.0_f32, Color32::from_white_alpha(26)),
                    StrokeKind::Inside,
                );
                Color32::WHITE
            }
        };
        if resp.has_focus() {
            paint_focus_ring(painter, rect, radius);
        }
        let mut x = rect.center().x - content_w / 2.0;
        if let Some(icon) = self.icon {
            let r = Rect::from_min_size(
                pos2(x, rect.center().y - icon_side / 2.0),
                Vec2::splat(icon_side),
            );
            paint_icon(painter, r, icon, fg);
            x += icon_w;
        }
        painter.galley(pos2(x, rect.center().y - galley.size().y / 2.0), galley, fg);
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    }
}

/// Interruptor deslizante sin texto.
pub fn switch(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(40.0, 24.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let (enabled, value) = (ui.is_enabled(), *on);
    resp.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, enabled, value, label));
    let tk = theme();
    let t = ui
        .ctx()
        .animate_bool_with_time_and_easing(resp.id.with("on"), *on, MOTION, ease);
    let painter = ui.painter();
    let track = lerp_color(tk.bg_control, tk.accent, t);
    painter.rect_filled(rect, CornerRadius::same(12), track);
    painter.rect_stroke(
        rect,
        CornerRadius::same(12),
        Stroke::new(
            1.0_f32,
            lerp_color(
                lerp_color(tk.bg_control, tk.text_primary, 0.35),
                tk.accent,
                t,
            ),
        ),
        StrokeKind::Inside,
    );
    let knob = pos2(
        egui::lerp((rect.left() + 12.0)..=(rect.right() - 12.0), t),
        rect.center().y,
    );
    let knob_color = lerp_color(
        if tk.dark {
            tk.text_primary
        } else {
            Color32::WHITE
        },
        tk.on_accent,
        t,
    );
    let knob_rect = Rect::from_center_size(knob, Vec2::splat(18.0));
    paint_soft_shadow(painter, knob_rect, 9.0, -0.6);
    painter.circle_filled(knob, 9.0, knob_color);
    if resp.has_focus() {
        paint_focus_ring(painter, rect, 12.0);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

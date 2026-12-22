//! Sistema de diseño: tokens semánticos de color, radios, tipografía y
//! movimiento, con las paletas de cada tema.
//!
//! Las vistas nunca usan colores literales: piden el tema activo con
//! [`theme`] y toman el token que describe el papel del elemento. Para añadir
//! un tema basta con una entrada en [`ThemeId`] y su paleta en [`palette`].

use std::cell::Cell;
use std::sync::Arc;

use eframe::egui::{
    self, epaint::Shadow, vec2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily,
    FontId, Stroke,
};

use crate::core::preferences::ThemeId;

/// Radio de contenedores principales y modales.
pub const R_PANEL: u8 = 18;
/// Radio de tarjetas y bloques interiores.
pub const R_CARD: u8 = 14;
/// Radio de botones rectangulares, filas y campos.
pub const R_CONTROL: u8 = 10;
/// Duración de las transiciones de la interfaz, en segundos.
pub const MOTION: f32 = 0.18;

/// Opacidad de los controles deshabilitados.
const DISABLED_ALPHA: f32 = 0.8;

const SEMIBOLD: &str = "semibold";

/// Colores por papel. Los pares `x` / `on_x` son fondo y texto sobre él.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tokens {
    pub dark: bool,
    pub bg_base: Color32,
    /// Barra lateral, reproductor y paneles primarios.
    pub bg_surface: Color32,
    /// Tarjetas sobre el fondo base.
    pub bg_elevated: Color32,
    /// Modales, menús y avisos flotantes.
    pub bg_overlay: Color32,
    pub bg_control: Color32,
    pub bg_control_hover: Color32,
    pub bg_input: Color32,
    pub border_subtle: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub text_on_control: Color32,
    pub text_placeholder: Color32,
    pub icon_idle: Color32,
    /// Relleno de las acciones principales.
    pub accent: Color32,
    pub on_accent: Color32,
    /// Acento legible como texto o icono sobre cualquier superficie.
    pub accent_text: Color32,
    /// Opción elegida en chips y selectores segmentados.
    pub selected: Color32,
    pub on_selected: Color32,
    pub nav_active: Color32,
    pub on_nav_active: Color32,
    pub nav_active_icon: Color32,
    pub success: Color32,
    pub danger: Color32,
    pub info: Color32,
    /// Luz ambiental de las vistas sin portada.
    pub glow: Color32,
    /// Fondo del modo inmersivo sin portada; siempre oscuro.
    pub stage: [Color32; 2],
    pub shadow_soft: Color32,
    /// Brillo del borde superior de los controles.
    pub btn_highlight: Color32,
}

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

const fn white(alpha: u8) -> Color32 {
    Color32::from_rgba_premultiplied(alpha, alpha, alpha, alpha)
}

const DARK: Tokens = Tokens {
    dark: true,
    bg_base: hex(0x000000),
    bg_surface: hex(0x0f0f0f),
    bg_elevated: hex(0x1e1e1e),
    bg_overlay: hex(0x1e1e1e),
    bg_control: hex(0x2c2c2c),
    bg_control_hover: hex(0x3b3b3b),
    bg_input: hex(0x2c2c2c),
    border_subtle: hex(0x3b3b3b),
    text_primary: hex(0xf5f5f5),
    text_secondary: hex(0xa3a3a3),
    text_muted: hex(0x969696),
    text_on_control: hex(0xf5f5f5),
    text_placeholder: hex(0xa3a3a3),
    icon_idle: hex(0xa3a3a3),
    accent: hex(0xd9296b),
    on_accent: hex(0xffffff),
    accent_text: hex(0xff6b9a),
    selected: hex(0xf5f5f5),
    on_selected: hex(0x0f0f0f),
    nav_active: hex(0x2c2c2c),
    on_nav_active: hex(0xf5f5f5),
    nav_active_icon: hex(0xff6b9a),
    success: hex(0x5fc98a),
    danger: hex(0xff7a7a),
    info: hex(0x8ab4f8),
    glow: hex(0xd9296b),
    stage: [hex(0x3a1a28), hex(0x0f0f0f)],
    shadow_soft: Color32::from_black_alpha(150),
    btn_highlight: white(31),
};

const MINIMAL_DARK: Tokens = Tokens {
    dark: true,
    bg_base: hex(0x111827),
    bg_surface: hex(0x1f2937),
    bg_elevated: hex(0x2a3342),
    bg_overlay: hex(0x2a3342),
    bg_control: hex(0x374151),
    bg_control_hover: hex(0x4b5563),
    bg_input: hex(0x374151),
    border_subtle: hex(0x4b5563),
    text_primary: hex(0xf9fafb),
    text_secondary: hex(0x9ca3af),
    text_muted: hex(0x9ca3af),
    text_on_control: hex(0xf9fafb),
    text_placeholder: hex(0xb3bac5),
    icon_idle: hex(0x9ca3af),
    accent: hex(0xf9fafb),
    on_accent: hex(0x111827),
    accent_text: hex(0xf9fafb),
    selected: hex(0xf9fafb),
    on_selected: hex(0x111827),
    nav_active: hex(0x374151),
    on_nav_active: hex(0xf9fafb),
    nav_active_icon: hex(0xf9fafb),
    success: hex(0x6ee7a8),
    danger: hex(0xff9a9a),
    info: hex(0x93c5fd),
    glow: hex(0x4b5563),
    stage: [hex(0x374151), hex(0x111827)],
    shadow_soft: Color32::from_black_alpha(110),
    btn_highlight: white(31),
};

// #6E5B5B no llega a 4.5:1 sobre #C9B79C ni #E4D5B7, así que queda para los
// iconos (3:1) y el texto secundario usa el mismo tono algo más oscuro.
const MINIMAL_LIGHT: Tokens = Tokens {
    dark: false,
    bg_base: hex(0xe4d5b7),
    bg_surface: hex(0xc9b79c),
    bg_elevated: hex(0xc9b79c),
    bg_overlay: hex(0xe4d5b7),
    bg_control: hex(0xa78a7f),
    bg_control_hover: hex(0xb39a90),
    bg_input: hex(0xc9b79c),
    border_subtle: hex(0xa78a7f),
    text_primary: hex(0x3f3a3a),
    text_secondary: hex(0x4f4242),
    text_muted: hex(0x544646),
    text_on_control: hex(0x231f1f),
    text_placeholder: hex(0x544646),
    icon_idle: hex(0x6e5b5b),
    accent: hex(0x3f3a3a),
    on_accent: hex(0xe4d5b7),
    accent_text: hex(0x3f3a3a),
    selected: hex(0x3f3a3a),
    on_selected: hex(0xe4d5b7),
    nav_active: hex(0xe4d5b7),
    on_nav_active: hex(0x3f3a3a),
    nav_active_icon: hex(0x3f3a3a),
    success: hex(0x1f4d2e),
    danger: hex(0x7a1420),
    info: hex(0x274060),
    glow: hex(0xa78a7f),
    stage: [hex(0x5a4a44), hex(0x2a2525)],
    shadow_soft: Color32::from_rgba_premultiplied(14, 10, 8, 62),
    btn_highlight: white(110),
};

const LIGHT: Tokens = Tokens {
    dark: false,
    bg_base: hex(0xf4f1ec),
    bg_surface: hex(0xe8e2d8),
    bg_elevated: hex(0xffffff),
    bg_overlay: hex(0xffffff),
    bg_control: hex(0xdad3c6),
    bg_control_hover: hex(0xcfc7b8),
    bg_input: hex(0xdad3c6),
    border_subtle: hex(0xcfc7b8),
    text_primary: hex(0x1f1d1a),
    text_secondary: hex(0x5e584f),
    text_muted: hex(0x5e584f),
    text_on_control: hex(0x1f1d1a),
    text_placeholder: hex(0x5e584f),
    icon_idle: hex(0x5e584f),
    accent: hex(0xd9296b),
    on_accent: hex(0xffffff),
    accent_text: hex(0xb01e55),
    selected: hex(0x1f1d1a),
    on_selected: hex(0xffffff),
    nav_active: hex(0xffffff),
    on_nav_active: hex(0x1f1d1a),
    nav_active_icon: hex(0xb01e55),
    success: hex(0x1b6b3a),
    danger: hex(0xa8201a),
    info: hex(0x1f4f8f),
    glow: hex(0xe6a3b8),
    stage: [hex(0x4a2334), hex(0x1f1d1a)],
    shadow_soft: Color32::from_rgba_premultiplied(10, 8, 5, 46),
    btn_highlight: white(153),
};

const SLATE_GREY: Tokens = Tokens {
    dark: false,
    bg_base: hex(0xd7dcef),
    bg_surface: hex(0xb3c0d5),
    bg_elevated: hex(0xb3c0d5),
    bg_overlay: hex(0xd7dcef),
    bg_control: hex(0x8b9fb2),
    bg_control_hover: hex(0x9aacbd),
    bg_input: hex(0x8b9fb2),
    border_subtle: hex(0x8b9fb2),
    text_primary: hex(0x1b2a2f),
    text_secondary: hex(0x2f444b),
    text_muted: hex(0x34494f),
    text_on_control: hex(0x1b2a2f),
    text_placeholder: hex(0x22343a),
    icon_idle: hex(0x45636b),
    accent: hex(0x52737c),
    on_accent: hex(0xf2f6f9),
    accent_text: hex(0x22464f),
    selected: hex(0x52737c),
    on_selected: hex(0xf2f6f9),
    nav_active: hex(0x52737c),
    on_nav_active: hex(0xf2f6f9),
    nav_active_icon: hex(0xf2f6f9),
    success: hex(0x0f4a2c),
    danger: hex(0x7a1524),
    info: hex(0x1d3f6e),
    glow: hex(0x7294a0),
    stage: [hex(0x2f4a53), hex(0x1b2a2f)],
    shadow_soft: Color32::from_rgba_premultiplied(5, 9, 14, 58),
    btn_highlight: white(115),
};

pub fn palette(id: ThemeId) -> Tokens {
    match id {
        ThemeId::Dark => DARK,
        ThemeId::MinimalDark => MINIMAL_DARK,
        ThemeId::MinimalLight => MINIMAL_LIGHT,
        ThemeId::Light => LIGHT,
        ThemeId::SlateGrey => SLATE_GREY,
    }
}

impl Tokens {
    /// Mezcla dos temas, para la transición al cambiar de uno a otro.
    pub fn lerp(&self, to: &Tokens, t: f32) -> Tokens {
        let t = t.clamp(0.0, 1.0);
        let ch = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
        let mix = |a: Color32, b: Color32| {
            Color32::from_rgba_premultiplied(
                ch(a.r(), b.r()),
                ch(a.g(), b.g()),
                ch(a.b(), b.b()),
                ch(a.a(), b.a()),
            )
        };
        macro_rules! blend {
            ($($field:ident),* $(,)?) => {
                Tokens {
                    dark: if t < 0.5 { self.dark } else { to.dark },
                    stage: [mix(self.stage[0], to.stage[0]), mix(self.stage[1], to.stage[1])],
                    $($field: mix(self.$field, to.$field),)*
                }
            };
        }
        blend!(
            bg_base,
            bg_surface,
            bg_elevated,
            bg_overlay,
            bg_control,
            bg_control_hover,
            bg_input,
            border_subtle,
            text_primary,
            text_secondary,
            text_muted,
            text_on_control,
            text_placeholder,
            icon_idle,
            accent,
            on_accent,
            accent_text,
            selected,
            on_selected,
            nav_active,
            on_nav_active,
            nav_active_icon,
            success,
            danger,
            info,
            glow,
            shadow_soft,
            btn_highlight,
        )
    }

    /// Velo del color del texto: resalta una fila sobre cualquier fondo.
    pub fn wash(&self, alpha: f32) -> Color32 {
        self.text_primary.gamma_multiply(alpha)
    }

    /// Tiñe `base` con `color` hasta donde el texto secundario sigue siendo
    /// legible encima.
    pub fn tinted(&self, base: Color32, color: Color32) -> Color32 {
        let max = if self.dark { 0.34 } else { 0.26 };
        (0..=8)
            .map(|k| mix_opaque(base, color, max * (1.0 - k as f32 / 8.0)))
            .find(|c| contrast(self.text_secondary, *c) >= 4.5)
            .unwrap_or(base)
    }

    pub fn popup_shadow(&self) -> Shadow {
        Shadow {
            offset: [0, 12],
            blur: 36,
            spread: 0,
            color: self.shadow_soft,
        }
    }
}

thread_local! {
    static ACTIVE: Cell<Tokens> = const { Cell::new(DARK) };
}

/// Tokens del tema activo. La interfaz se pinta en un único hilo.
pub fn theme() -> Tokens {
    ACTIVE.with(Cell::get)
}

/// Activa unos tokens y los traslada a los widgets propios de egui.
pub fn activate(ctx: &egui::Context, tk: Tokens) {
    ACTIVE.with(|a| a.set(tk));
    // Los dos estilos de egui llevan lo mismo: manda el tema de la app y no el
    // claro/oscuro del sistema.
    ctx.set_theme(if tk.dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });
    ctx.all_styles_mut(|style| apply_style(style, &tk));
}

fn apply_style(style: &mut egui::Style, tk: &Tokens) {
    let v = &mut style.visuals;
    v.dark_mode = tk.dark;
    v.panel_fill = tk.bg_base;
    v.window_fill = tk.bg_overlay;
    v.window_stroke = Stroke::new(1.0_f32, tk.border_subtle);
    v.window_corner_radius = CornerRadius::same(R_PANEL);
    v.window_shadow = tk.popup_shadow();
    v.menu_corner_radius = CornerRadius::same(R_CARD);
    v.popup_shadow = tk.popup_shadow();
    v.extreme_bg_color = tk.bg_input;
    v.text_edit_bg_color = Some(tk.bg_input);
    v.faint_bg_color = tk.bg_elevated;
    v.weak_text_color = Some(tk.text_placeholder);
    v.selection.bg_fill = tk.accent;
    v.selection.stroke = Stroke::new(1.5_f32, tk.on_accent);
    v.text_cursor.stroke = Stroke::new(2.0_f32, tk.accent_text);
    v.hyperlink_color = tk.info;
    v.error_fg_color = tk.danger;
    v.warn_fg_color = tk.danger;
    // Los controles deshabilitados se atenúan sin dejar de poder leerse.
    v.disabled_alpha = DISABLED_ALPHA;
    for w in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
        &mut v.widgets.noninteractive,
    ] {
        w.corner_radius = CornerRadius::same(R_CONTROL);
        w.expansion = 0.0;
        w.bg_stroke = Stroke::NONE;
    }
    v.widgets.noninteractive.bg_fill = tk.bg_overlay;
    v.widgets.noninteractive.weak_bg_fill = tk.bg_overlay;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, tk.border_subtle.gamma_multiply(0.7));
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, tk.text_primary);
    v.widgets.inactive.bg_fill = tk.bg_control;
    v.widgets.inactive.weak_bg_fill = tk.bg_control;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, tk.border_subtle);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, tk.text_primary);
    for w in [
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.bg_fill = tk.bg_control_hover;
        w.weak_bg_fill = tk.bg_control_hover;
        w.bg_stroke = Stroke::new(1.0_f32, tk.border_subtle);
        w.fg_stroke = Stroke::new(1.5_f32, tk.text_on_control);
    }
    style.animation_time = MOTION;
    style.spacing.item_spacing = vec2(8.0, 6.0);
    style.spacing.button_padding = vec2(12.0, 7.0);
    style.spacing.menu_margin = egui::Margin::same(8);
    style.spacing.window_margin = egui::Margin::same(22);
    style.spacing.slider_rail_height = 5.0;
    let scroll = &mut style.spacing.scroll;
    *scroll = egui::style::ScrollStyle::floating();
    scroll.bar_width = 8.0;
    scroll.floating_width = 4.0;
    scroll.floating_allocated_width = 10.0;
}

/// Registra Inter en dos pesos. Las fuentes de egui quedan de respaldo para
/// los símbolos que Inter no incluye.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "inter".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../assets/fonts/Inter-Regular.ttf"
        ))),
    );
    fonts.font_data.insert(
        "inter_semibold".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../assets/fonts/Inter-SemiBold.ttf"
        ))),
    );
    let regular = fonts.families.entry(FontFamily::Proportional).or_default();
    let mut bold = regular.clone();
    regular.insert(0, "inter".into());
    bold.insert(0, "inter_semibold".into());
    fonts
        .families
        .insert(FontFamily::Name(SEMIBOLD.into()), bold);
    ctx.set_fonts(fonts);
}

/// Fuente de títulos, botones y todo lo que lleva énfasis.
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

/// Curva `cubic-bezier(0.2, 0.8, 0.2, 1)`: arranca rápido y frena suave.
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let bezier = |s: f32, p1: f32, p2: f32| {
        let r = 1.0 - s;
        3.0 * r * r * s * p1 + 3.0 * r * s * s * p2 + s * s * s
    };
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..14 {
        let mid = (lo + hi) * 0.5;
        if bezier(mid, 0.2, 0.2) < t {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    bezier((lo + hi) * 0.5, 0.8, 1.0)
}

fn mix_opaque(a: Color32, b: Color32, t: f32) -> Color32 {
    crate::gui::widgets::lerp_color(a, b, t)
}

/// Luminancia relativa según WCAG.
pub fn luminance(c: Color32) -> f32 {
    let ch = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
}

/// Relación de contraste WCAG entre dos colores opacos.
pub fn contrast(a: Color32, b: Color32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Aclara u oscurece `color` lo justo para alcanzar `min` sobre `bg`.
pub fn ensure_contrast(color: Color32, bg: Color32, min: f32) -> Color32 {
    let end = readable_on(bg);
    (0..=20)
        .map(|k| mix_opaque(color, end, k as f32 / 20.0))
        .find(|c| contrast(*c, bg) >= min)
        .unwrap_or(end)
}

/// Blanco o negro, el que mejor se lea sobre `bg`.
pub fn readable_on(bg: Color32) -> Color32 {
    if contrast(Color32::WHITE, bg) >= contrast(Color32::BLACK, bg) {
        Color32::WHITE
    } else {
        Color32::BLACK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(id: ThemeId, what: &str, fg: Color32, bg: Color32, min: f32) {
        let c = contrast(fg, bg);
        assert!(c >= min, "{id:?}: {what} tiene {c:.2}:1 y necesita {min}:1");
    }

    #[test]
    fn todos_los_temas_cumplen_wcag_aa() {
        for id in ThemeId::ALL {
            let t = palette(id);
            for (name, bg) in [
                ("base", t.bg_base),
                ("panel", t.bg_surface),
                ("tarjeta", t.bg_elevated),
                ("modal", t.bg_overlay),
            ] {
                for (role, fg) in [
                    ("texto principal", t.text_primary),
                    ("texto secundario", t.text_secondary),
                    ("texto tenue", t.text_muted),
                    ("acento", t.accent_text),
                    ("éxito", t.success),
                    ("peligro", t.danger),
                    ("información", t.info),
                ] {
                    check(id, &format!("{role} sobre {name}"), fg, bg, 4.5);
                }
                check(id, &format!("icono sobre {name}"), t.icon_idle, bg, 3.0);
            }
            for (role, fg, bg) in [
                ("control", t.text_on_control, t.bg_control),
                ("control resaltado", t.text_on_control, t.bg_control_hover),
                ("marcador de campo", t.text_placeholder, t.bg_input),
                ("texto de campo", t.text_on_control, t.bg_input),
                ("botón principal", t.on_accent, t.accent),
                ("opción elegida", t.on_selected, t.selected),
                ("navegación activa", t.on_nav_active, t.nav_active),
                ("icono activo", t.nav_active_icon, t.nav_active),
                ("botón de peligro", readable_on(t.danger), t.danger),
                ("inmersivo", Color32::WHITE, t.stage[0]),
            ] {
                check(id, role, fg, bg, 4.5);
            }
        }
    }

    #[test]
    fn los_botones_deshabilitados_se_pueden_leer() {
        for id in ThemeId::ALL {
            let t = palette(id);
            for bg in [t.bg_base, t.bg_surface, t.bg_elevated, t.bg_overlay] {
                let fg = mix_opaque(bg, t.text_on_control, DISABLED_ALPHA);
                check(id, "botón deshabilitado", fg, bg, 4.5);
            }
        }
    }

    #[test]
    fn el_tinte_de_portada_nunca_tapa_el_texto() {
        for id in ThemeId::ALL {
            let t = palette(id);
            for cover in [0xffffff, 0x000000, 0xffe600, 0x0040ff, 0x808080] {
                for base in [t.bg_base, t.bg_surface] {
                    let bg = t.tinted(base, hex(cover));
                    check(id, "secundario sobre tinte", t.text_secondary, bg, 4.5);
                    check(id, "principal sobre tinte", t.text_primary, bg, 4.5);
                    let accent = ensure_contrast(hex(cover), bg, 4.5);
                    check(id, "acento de portada", accent, bg, 4.5);
                }
            }
        }
    }

    #[test]
    fn la_transicion_empieza_y_acaba_en_cada_tema() {
        let (a, b) = (palette(ThemeId::Dark), palette(ThemeId::Light));
        assert_eq!(a.lerp(&b, 0.0), a);
        assert_eq!(a.lerp(&b, 1.0), b);
    }

    #[test]
    fn la_curva_de_movimiento_es_creciente() {
        assert!(ease(0.0) < 0.01 && ease(1.0) > 0.99);
        let steps: Vec<f32> = (0..=20).map(|k| ease(k as f32 / 20.0)).collect();
        assert!(steps.windows(2).all(|w| w[0] <= w[1]));
    }
}

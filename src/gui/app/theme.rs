use eframe::egui::{self, vec2, Color32, CornerRadius, Stroke};

// Paleta oscura inspirada en Apple Music / Spotify
// Paleta: base #20062D; acentos #EC375D, #E53174, #E12F9F, #D836BF, #C430D0
pub(super) const PAL_CREAM: Color32 = Color32::from_rgb(0xf9, 0xf0, 0xf6);
pub(super) const PAL_ROSE: Color32 = Color32::from_rgb(0xec, 0x37, 0x5d);
pub(super) const PAL_RASPBERRY: Color32 = Color32::from_rgb(0xe5, 0x31, 0x74);
pub(super) const PAL_MAGENTA: Color32 = Color32::from_rgb(0xe1, 0x2f, 0x9f);
pub(super) const PAL_ORCHID: Color32 = Color32::from_rgb(0xd8, 0x36, 0xbf);
pub(super) const PAL_VIOLET: Color32 = Color32::from_rgb(0xc4, 0x30, 0xd0);
pub(super) const PAL_PLUM: Color32 = Color32::from_rgb(0x4a, 0x14, 0x60);
pub(super) const PAL_BASE: Color32 = Color32::from_rgb(0x20, 0x06, 0x2d);

pub(super) const BG_BASE: Color32 = PAL_BASE;
pub(super) const BG_SIDEBAR: Color32 = Color32::from_rgb(0x17, 0x04, 0x21);
pub(super) const BG_BAR: Color32 = Color32::from_rgb(0x2a, 0x0a, 0x3a);
pub(super) const BG_CARD: Color32 = Color32::from_rgb(0x2e, 0x0c, 0x40);
pub(super) const BG_ELEVATED: Color32 = Color32::from_rgb(0x3d, 0x15, 0x53);
pub(super) const BG_HOVER: Color32 = Color32::from_rgb(0x36, 0x11, 0x4a);
pub(super) const BORDER_SUBTLE: Color32 = Color32::from_rgb(0x47, 0x1a, 0x5e);
pub(super) const ACCENT_PRIMARY: Color32 = PAL_RASPBERRY;
pub(super) const ACCENT_CYAN: Color32 = PAL_ORCHID;
pub(super) const ACCENT_GREEN: Color32 = Color32::from_rgb(0x5f, 0xc9, 0x8a);
pub(super) const ACCENT_RED: Color32 = PAL_ROSE;
pub(super) const TEXT_PRIMARY: Color32 = PAL_CREAM;
pub(super) const TEXT_SECONDARY: Color32 = Color32::from_rgb(0xc8, 0xb6, 0xd2);
pub(super) const TEXT_MUTED: Color32 = Color32::from_rgb(0x8e, 0x78, 0x9c);


pub(super) fn apply_theme(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    let v = &mut style.visuals;
    v.dark_mode = true;
    v.panel_fill = BG_BASE;
    v.window_fill = BG_CARD;
    v.window_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    v.window_corner_radius = CornerRadius::same(14);
    v.menu_corner_radius = CornerRadius::same(10);
    v.extreme_bg_color = BG_ELEVATED;
    v.faint_bg_color = BG_CARD;
    v.selection.bg_fill = ACCENT_PRIMARY;
    v.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.hyperlink_color = ACCENT_CYAN;
    for w in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
        &mut v.widgets.noninteractive,
    ] {
        w.corner_radius = CornerRadius::same(8);
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    v.widgets.inactive.bg_fill = BG_ELEVATED;
    v.widgets.inactive.weak_bg_fill = BG_ELEVATED;
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    v.widgets.hovered.bg_fill = BG_HOVER;
    v.widgets.hovered.weak_bg_fill = BG_HOVER;
    v.widgets.hovered.bg_stroke = Stroke::NONE;
    v.widgets.hovered.fg_stroke = Stroke::new(1.5_f32, Color32::WHITE);
    v.widgets.active.bg_fill = ACCENT_PRIMARY;
    v.widgets.active.weak_bg_fill = PAL_PLUM;
    v.widgets.active.fg_stroke = Stroke::new(1.5_f32, Color32::WHITE);
    style.spacing.item_spacing = vec2(8.0, 6.0);
    style.spacing.button_padding = vec2(12.0, 5.0);
    style.spacing.slider_rail_height = 5.0;
    ctx.set_style(style);
}

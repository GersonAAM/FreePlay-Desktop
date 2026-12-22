//! Mini-reproductor flotante: la ventana principal se encoge a una barra o a
//! un cuadrado con la portada, sin bordes, siempre encima y acoplada a una
//! esquina de la pantalla. Los controles aparecen al pasar el raton.
//!
//! En Wayland el compositor decide la posicion y si la ventana queda encima,
//! asi que alli solo cambian el tamano y la apariencia.

use eframe::egui::{Pos2, ViewportCommand, WindowLevel};

use crate::core::preferences::{MiniStyle, ScreenCorner};

use super::*;

const MINI_BAR: Vec2 = vec2(380.0, 92.0);
const MINI_SQUARE: Vec2 = vec2(240.0, 240.0);
/// Tamano minimo de la ventana completa (el mismo que al arrancar).
pub(super) const FULL_MIN_SIZE: Vec2 = vec2(960.0, 600.0);
/// Distancia a los bordes de la pantalla. Abajo se deja sitio a la barra de
/// tareas o al panel del escritorio.
const EDGE_MARGIN: f32 = 20.0;
const BOTTOM_MARGIN: f32 = 64.0;

/// Texto secundario sobre la portada, que siempre se oscurece.
const ON_STAGE_DIM: Color32 = Color32::from_rgb(0xd2, 0xd2, 0xd6);

/// Como estaba la ventana antes de encogerla, para dejarla igual al volver.
pub(super) struct MiniPlayer {
    inner_size: Option<Vec2>,
    outer_pos: Option<Pos2>,
    maximized: bool,
}

fn mini_size(style: MiniStyle) -> Vec2 {
    match style {
        MiniStyle::Bar => MINI_BAR,
        MiniStyle::Square => MINI_SQUARE,
    }
}

/// Esquina superior izquierda de la ventana acoplada a `corner`.
fn corner_position(corner: ScreenCorner, monitor: Vec2, size: Vec2) -> Pos2 {
    let x = if corner.is_left() {
        EDGE_MARGIN
    } else {
        monitor.x - size.x - EDGE_MARGIN
    };
    let y = if corner.is_top() {
        EDGE_MARGIN
    } else {
        monitor.y - size.y - BOTTOM_MARGIN
    };
    pos2(x.max(0.0), y.max(0.0))
}

impl FreePlayGui {
    pub(super) fn toggle_mini_player(&mut self) {
        if self.mini.is_some() {
            self.leave_mini_player();
        } else {
            self.enter_mini_player();
        }
    }

    pub(super) fn enter_mini_player(&mut self) {
        if self.mini.is_some() {
            return;
        }
        let Some(ctx) = self.ui_ctx.get().cloned() else {
            return;
        };
        if self.window_hidden {
            self.show_window();
        }
        self.palette = None;
        let (inner, outer, maximized) = ctx.input(|i| {
            let vp = i.viewport();
            (vp.inner_rect, vp.outer_rect, vp.maximized.unwrap_or(false))
        });
        self.mini = Some(MiniPlayer {
            inner_size: inner.map(|r| r.size()),
            outer_pos: outer.map(|r| r.min),
            maximized,
        });
        if maximized {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(false));
        }
        ctx.send_viewport_cmd(ViewportCommand::Decorations(false));
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
        self.apply_mini_geometry(&ctx);
    }

    /// Ajusta tamano y posicion al estilo y la esquina elegidos.
    fn apply_mini_geometry(&self, ctx: &egui::Context) {
        let size = mini_size(self.prefs.mini_style);
        ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(size));
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
        if let Some(monitor) = ctx.input(|i| i.viewport().monitor_size) {
            let pos = corner_position(self.prefs.mini_corner, monitor, size);
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
        }
        ctx.request_repaint();
    }

    /// Vuelve a la ventana completa. No hace nada si no estaba en modo mini.
    pub(super) fn leave_mini_player(&mut self) {
        let Some(mini) = self.mini.take() else {
            return;
        };
        let Some(ctx) = self.ui_ctx.get().cloned() else {
            return;
        };
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::Normal));
        ctx.send_viewport_cmd(ViewportCommand::Decorations(true));
        ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(FULL_MIN_SIZE));
        let size = mini
            .inner_size
            .filter(|s| s.x >= FULL_MIN_SIZE.x && s.y >= FULL_MIN_SIZE.y);
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(
            size.unwrap_or(vec2(1240.0, 800.0)),
        ));
        if let Some(pos) = mini.outer_pos {
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
        }
        if mini.maximized {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
        }
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        ctx.request_repaint();
    }

    fn set_mini_style(&mut self, style: MiniStyle) {
        self.prefs.mini_style = style;
        self.prefs.save(&self.db.preferences_path());
        if let Some(ctx) = self.ui_ctx.get().cloned() {
            self.apply_mini_geometry(&ctx);
        }
    }

    fn set_mini_corner(&mut self, corner: ScreenCorner) {
        self.prefs.mini_corner = corner;
        self.prefs.save(&self.db.preferences_path());
        if let Some(ctx) = self.ui_ctx.get().cloned() {
            self.apply_mini_geometry(&ctx);
        }
    }

    /// Cierra el mini-reproductor: a la bandeja si se puede, si no vuelve a
    /// la ventana completa.
    fn close_mini(&mut self) {
        if self.tray_available() {
            self.hide_window();
        } else {
            self.leave_mini_player();
        }
    }

    pub(super) fn render_mini_player(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme().bg_base)
                    .inner_margin(egui::Margin::same(0)),
            )
            .show(ctx, |ui| {
                let full = ui.max_rect();
                // Toda la superficie arrastra la ventana; los controles van encima.
                let bg = ui.interact(full, ui.id().with("mini_drag"), Sense::click_and_drag());
                if bg.drag_started() {
                    ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
                }
                if bg.double_clicked() {
                    self.leave_mini_player();
                    return;
                }
                bg.context_menu(|ui| self.mini_context_menu(ui));

                let hovered = ui
                    .ctx()
                    .input(|i| i.pointer.hover_pos())
                    .is_some_and(|p| full.contains(p));
                let reveal =
                    ui.ctx()
                        .animate_bool_with_time(ui.id().with("mini_hover"), hovered, 0.15);
                match self.prefs.mini_style {
                    MiniStyle::Bar => self.paint_mini_bar(ui, full, reveal),
                    MiniStyle::Square => self.paint_mini_square(ui, full, reveal),
                }
            });
    }

    fn mini_context_menu(&mut self, ui: &mut egui::Ui) {
        if ui.button("Volver a la ventana completa").clicked() {
            self.leave_mini_player();
            ui.close();
            return;
        }
        ui.separator();
        ui.label(RichText::new("Forma").color(theme().text_muted).size(11.5));
        for (style, label) in [
            (MiniStyle::Bar, "Barra compacta"),
            (MiniStyle::Square, "Cuadrado de carátula"),
        ] {
            if ui.radio(self.prefs.mini_style == style, label).clicked() {
                self.set_mini_style(style);
                ui.close();
            }
        }
        ui.separator();
        ui.label(
            RichText::new("Acoplar en")
                .color(theme().text_muted)
                .size(11.5),
        );
        for corner in ScreenCorner::ALL {
            if ui
                .radio(self.prefs.mini_corner == corner, corner.label())
                .clicked()
            {
                self.set_mini_corner(corner);
                ui.close();
            }
        }
    }

    fn paint_mini_bar(&mut self, ui: &mut egui::Ui, full: Rect, reveal: f32) {
        let [a, b] = self.viz_state.cover.map(accent::stage_tone);
        paint_gradient(
            ui.painter(),
            full,
            a,
            darken(b, 0.85),
            darken(a, 0.6),
            darken(b, 0.5),
        );
        ui.painter().rect_stroke(
            full,
            0.0,
            Stroke::new(1.0_f32, Color32::from_white_alpha(28)),
            egui::StrokeKind::Inside,
        );

        let Some(tr) = self.cached_status.current_track.clone() else {
            ui.painter().text(
                full.center(),
                Align2::CENTER_CENTER,
                "Sin reproducción",
                FontId::proportional(13.0),
                ON_STAGE_DIM,
            );
            self.mini_window_buttons(ui, full, 1.0);
            return;
        };

        let pad = 12.0;
        let side = full.height() - pad * 2.0 - 4.0;
        let cover = Rect::from_min_size(full.min + vec2(pad, pad), Vec2::splat(side));
        let art = self.cover_for(&tr, side);
        soft_shadow(ui.painter(), cover, 10, 10, 110);
        paint_cover(ui, cover, art.as_ref(), 10, &tr.titulo);

        // Con el raton encima, los controles ocupan el sitio de los textos.
        let text_left = cover.right() + 12.0;
        let text_w = (full.right() - pad - text_left).max(10.0);
        let text_alpha = 1.0 - reveal;
        if text_alpha > 0.01 {
            let title = trunc_galley_font(
                ui,
                &tr.titulo,
                semibold(13.5),
                Color32::WHITE.gamma_multiply(text_alpha),
                text_w,
            );
            let artist = trunc_galley(
                ui,
                &tr.canal,
                12.0,
                ON_STAGE_DIM.gamma_multiply(text_alpha),
                text_w,
            );
            let y = cover.center().y - (title.size().y + artist.size().y + 4.0) / 2.0;
            ui.painter()
                .galley(pos2(text_left, y), title.clone(), Color32::WHITE);
            ui.painter().galley(
                pos2(text_left, y + title.size().y + 4.0),
                artist,
                ON_STAGE_DIM,
            );
        }
        if reveal > 0.01 {
            let controls = Rect::from_min_max(
                pos2(text_left, full.top()),
                pos2(full.right() - 36.0, full.bottom() - 6.0),
            );
            self.mini_transport(ui, controls, reveal);
            self.mini_window_buttons(ui, full, reveal);
        }
        self.mini_progress(ui, full, reveal);
    }

    fn paint_mini_square(&mut self, ui: &mut egui::Ui, full: Rect, reveal: f32) {
        let Some(tr) = self.cached_status.current_track.clone() else {
            let [a, b] = self.viz_state.cover.map(accent::stage_tone);
            paint_gradient(
                ui.painter(),
                full,
                a,
                darken(b, 0.85),
                darken(a, 0.6),
                darken(b, 0.5),
            );
            ui.painter().text(
                full.center(),
                Align2::CENTER_CENTER,
                "Sin reproducción",
                FontId::proportional(13.0),
                ON_STAGE_DIM,
            );
            self.mini_window_buttons(ui, full, 1.0);
            return;
        };
        let art = self.cover_for(&tr, full.width());
        paint_cover(ui, full, art.as_ref(), 0, &tr.titulo);

        if reveal > 0.01 {
            let p = ui.painter();
            p.rect_filled(full, 0.0, Color32::from_black_alpha((150.0 * reveal) as u8));
            let w = full.width() - 24.0;
            let title = trunc_galley_font(
                ui,
                &tr.titulo,
                semibold(13.5),
                Color32::WHITE.gamma_multiply(reveal),
                w - 56.0,
            );
            let artist = trunc_galley(
                ui,
                &tr.canal,
                12.0,
                Color32::from_white_alpha(190).gamma_multiply(reveal),
                w,
            );
            let title_h = title.size().y;
            p.galley(full.min + vec2(12.0, 12.0), title, Color32::WHITE);
            p.galley(
                full.min + vec2(12.0, 16.0 + title_h),
                artist,
                Color32::WHITE,
            );
            let controls =
                Rect::from_center_size(full.center() + vec2(0.0, 10.0), vec2(full.width(), 56.0));
            self.mini_transport(ui, controls, reveal);
            self.mini_window_buttons(ui, full, reveal);
        }
        self.mini_progress(ui, full, reveal);
    }

    /// Anterior, reproducir/pausar y siguiente, centrados en `rect`.
    fn mini_transport(&mut self, ui: &mut egui::Ui, rect: Rect, reveal: f32) {
        let small = 30.0;
        let big = 38.0;
        let gap = 10.0;
        let total = small * 2.0 + big + gap * 2.0;
        let row = Rect::from_center_size(rect.center(), vec2(total, big));
        let playing = self.cached_status.is_playing;
        let fade = |c: Color32| c.gamma_multiply(reveal);
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(row)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = gap;
                if icon_button(ui, Icon::Prev, small, fade(Color32::WHITE), Color32::WHITE)
                    .on_hover_text("Anterior")
                    .clicked()
                {
                    self.prev_track();
                }
                let icon = if playing { Icon::Pause } else { Icon::Play };
                if round_fill_button(
                    ui,
                    icon,
                    big,
                    fade(Color32::WHITE),
                    Color32::from_rgb(0x10, 0x10, 0x14),
                )
                .on_hover_text(if playing { "Pausar" } else { "Reproducir" })
                .clicked()
                {
                    self.toggle_pause_or_resume();
                }
                if icon_button(ui, Icon::Next, small, fade(Color32::WHITE), Color32::WHITE)
                    .on_hover_text("Siguiente")
                    .clicked()
                {
                    self.next_track();
                }
            },
        );
    }

    /// Volver a la ventana completa y cerrar, en la esquina superior derecha.
    fn mini_window_buttons(&mut self, ui: &mut egui::Ui, full: Rect, reveal: f32) {
        let size = 22.0;
        let row = Rect::from_min_size(
            pos2(full.right() - size * 2.0 - 8.0, full.top() + 6.0),
            vec2(size * 2.0 + 4.0, size),
        );
        let col = Color32::from_white_alpha(200).gamma_multiply(reveal);
        let mut expand = false;
        let mut close = false;
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(row)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                expand = icon_button(ui, Icon::Expand, size, col, Color32::WHITE)
                    .on_hover_text(format!(
                        "Volver a la ventana completa{}",
                        self.shortcut_hint(ShortcutAction::MiniPlayer)
                    ))
                    .clicked();
                let close_tip = if self.tray_available() {
                    "Ocultar en la bandeja"
                } else {
                    "Volver a la ventana completa"
                };
                close = icon_button(ui, Icon::Close, size, col, Color32::WHITE)
                    .on_hover_text(close_tip)
                    .clicked();
            },
        );
        if expand {
            self.leave_mini_player();
        } else if close {
            self.close_mini();
        }
    }

    /// Barra de progreso pegada al borde inferior. Crece al pasar el raton y
    /// permite saltar a cualquier punto con un clic.
    fn mini_progress(&mut self, ui: &mut egui::Ui, full: Rect, reveal: f32) {
        let st = &self.cached_status;
        if st.current_track.is_none() {
            return;
        }
        let ratio = (st.progress_ratio as f32).clamp(0.0, 1.0);
        let can_seek = st.duration.is_finite() && st.duration > 0.0;
        let h = 3.0 + 3.0 * reveal;
        let hit = Rect::from_min_max(pos2(full.left(), full.bottom() - 10.0), full.max);
        let resp = ui.interact(hit, ui.id().with("mini_seek"), Sense::click());
        let bar = Rect::from_min_max(pos2(full.left(), full.bottom() - h), full.max);
        let p = ui.painter();
        p.rect_filled(bar, 0.0, Color32::from_white_alpha(40));
        let done = Rect::from_min_max(
            bar.min,
            pos2(bar.left() + bar.width() * ratio, bar.bottom()),
        );
        p.rect_filled(done, 0.0, self.stage_accent());
        if reveal > 0.01 {
            let text = format!(
                "{} / {}",
                format_seconds(st.time_pos),
                format_seconds(st.duration)
            );
            p.text(
                pos2(full.right() - 8.0, bar.top() - 4.0),
                Align2::RIGHT_BOTTOM,
                text,
                FontId::proportional(10.5),
                Color32::from_white_alpha(170).gamma_multiply(reveal),
            );
        }
        if can_seek && resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let r = ((pos.x - bar.left()) / bar.width()).clamp(0.0, 1.0);
                self.player.seek_ratio(r as f64);
            }
        }
        if can_seek {
            resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cada_esquina_queda_dentro_de_la_pantalla() {
        let monitor = vec2(1920.0, 1080.0);
        for style in [MiniStyle::Bar, MiniStyle::Square] {
            let size = mini_size(style);
            for corner in ScreenCorner::ALL {
                let pos = corner_position(corner, monitor, size);
                let rect = Rect::from_min_size(pos, size);
                assert!(
                    Rect::from_min_size(Pos2::ZERO, monitor).contains_rect(rect),
                    "{corner:?} {style:?}"
                );
                assert_eq!(rect.center().x < monitor.x / 2.0, corner.is_left());
                assert_eq!(rect.center().y < monitor.y / 2.0, corner.is_top());
            }
        }
    }
}

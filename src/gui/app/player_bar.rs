use super::*;

impl FreePlayGui {
    pub(super) fn render_player_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("player_bar")
            .exact_height(90.0)
            .frame(
                egui::Frame::new()
                    .fill(BG_BAR)
                    .inner_margin(egui::Margin::symmetric(16, 10))
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                let [tl, tr] = self.bar_tint();
                paint_gradient(
                    ui.painter(),
                    ui.max_rect().expand2(vec2(16.0, 10.0)),
                    tl,
                    tr,
                    darken(tl, 0.7),
                    darken(tr, 0.7),
                );
                let full = ui.max_rect();
                // En ventanas estrechas (mosaico, HiDPI) las columnas se reparten
                // el ancho disponible sin invertirse ni solaparse.
                let avail = full.width().max(0.0);
                let mut left_w = (avail * 0.27).clamp(190.0, 330.0);
                let mut right_w = (avail * 0.32).clamp(240.0, 440.0);
                let min_center = 220.0;
                let overflow = left_w + right_w + 32.0 + min_center - avail;
                if overflow > 0.0 {
                    let scale = ((left_w + right_w - overflow) / (left_w + right_w)).max(0.0);
                    left_w *= scale;
                    right_w *= scale;
                }
                let left = Rect::from_min_size(full.min, vec2(left_w, full.height()));
                let right = Rect::from_min_max(pos2(full.right() - right_w, full.top()), full.max);
                let center_l = left.right() + 16.0;
                let center = Rect::from_min_max(
                    pos2(center_l, full.top()),
                    pos2((right.left() - 16.0).max(center_l), full.bottom()),
                );
                ui.scope_builder(
                    UiBuilder::new()
                        .max_rect(left)
                        .layout(Layout::left_to_right(Align::Center)),
                    |ui| self.bar_now_playing(ui),
                );
                ui.scope_builder(
                    UiBuilder::new()
                        .max_rect(center)
                        .layout(Layout::top_down(Align::Center)),
                    |ui| self.bar_transport(ui),
                );
                ui.scope_builder(
                    UiBuilder::new()
                        .max_rect(right)
                        .layout(Layout::right_to_left(Align::Center)),
                    |ui| self.bar_actions(ui, right_w),
                );
            });
    }

    pub(super) fn bar_now_playing(&mut self, ui: &mut egui::Ui) {
        let Some(tr) = self.cached_status.current_track.clone() else {
            let (r, _) = ui.allocate_exact_size(Vec2::splat(PLAYER_COVER), Sense::hover());
            ui.painter()
                .rect_filled(r, CornerRadius::same(8), BG_ELEVATED);
            ui.add_space(10.0);
            ui.vertical(|ui| {
                ui.add_space(16.0);
                ui.label(
                    RichText::new("Sin reproducción")
                        .color(TEXT_SECONDARY)
                        .size(14.0),
                );
                ui.label(
                    RichText::new("Busca o elige una canción")
                        .color(TEXT_MUTED)
                        .size(12.0),
                );
            });
            return;
        };
        let art = self.cover_for(&tr, PLAYER_COVER);
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(PLAYER_COVER), Sense::click());
        soft_shadow(ui.painter(), rect, 8, 12, 120);
        paint_cover(ui, rect, art.as_ref(), 8, &tr.titulo);
        let mut open = resp
            .on_hover_text("Abrir «Ahora suena»")
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked();
        ui.add_space(10.0);
        let save_w = 30.0;
        let text_w = (ui.available_width() - save_w - 6.0).max(0.0);
        ui.vertical(|ui| {
            ui.set_max_width(text_w);
            ui.add_space(16.0);
            let title = ui.add(
                egui::Label::new(
                    RichText::new(&tr.titulo)
                        .color(TEXT_PRIMARY)
                        .size(14.0)
                        .strong(),
                )
                .truncate()
                .sense(Sense::click()),
            );
            if title
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                open = true;
            }
            let tag = if tr.local_ok {
                "Offline"
            } else if self.auto_radio_enabled {
                "Radio"
            } else {
                "Stream"
            };
            ui.add(
                egui::Label::new(
                    RichText::new(format!("{}  ·  {tag}", tr.canal))
                        .color(TEXT_SECONDARY)
                        .size(12.0),
                )
                .truncate(),
            );
        });
        if icon_button(ui, Icon::Add, save_w, TEXT_SECONDARY, TEXT_PRIMARY)
            .on_hover_text("Guardar en biblioteca o playlist")
            .clicked()
        {
            self.open_save_modal((*tr).clone());
        }
        if open {
            self.open_now_playing();
        }
    }

    pub(super) fn bar_transport(&mut self, ui: &mut egui::Ui) {
        let w = ui.available_width();
        ui.add_space(2.0);
        ui.allocate_ui_with_layout(vec2(w, 40.0), Layout::left_to_right(Align::Center), |ui| {
            let gap = 14.0;
            let total = 32.0 * 4.0 + 40.0 + gap * 4.0;
            ui.add_space(((w - total) / 2.0).max(0.0));
            ui.spacing_mut().item_spacing.x = gap;
            self.transport_buttons(
                ui,
                32.0,
                40.0,
                Color32::WHITE,
                Color32::from_rgb(0x10, 0x10, 0x14),
                TEXT_SECONDARY,
            );
        });
        ui.add_space(4.0);
        self.progress_row(ui, w.min(620.0), false);
    }

    pub(super) fn transport_buttons(
        &mut self,
        ui: &mut egui::Ui,
        small: f32,
        big: f32,
        play_fill: Color32,
        play_fg: Color32,
        idle: Color32,
    ) {
        let shuffle = self.cached_status.shuffle;
        let loop_mode = self.cached_status.loop_mode;
        let playing = self.cached_status.is_playing;
        let accent = self.accent();

        let shuffle_col = if shuffle { accent } else { idle };
        if icon_button(
            ui,
            Icon::Shuffle,
            small,
            shuffle_col,
            if shuffle { accent } else { TEXT_PRIMARY },
        )
        .on_hover_text(if shuffle {
            "Aleatorio: activado"
        } else {
            "Aleatorio"
        })
        .clicked()
        {
            self.toggle_shuffle();
        }
        if icon_button(ui, Icon::Prev, small, TEXT_PRIMARY, Color32::WHITE)
            .on_hover_text("Anterior")
            .clicked()
        {
            self.prev_track();
        }
        let play_icon = if playing { Icon::Pause } else { Icon::Play };
        if round_fill_button(ui, play_icon, big, play_fill, play_fg)
            .on_hover_text(if playing { "Pausar" } else { "Reproducir" })
            .clicked()
        {
            self.toggle_pause_or_resume();
        }
        if icon_button(ui, Icon::Next, small, TEXT_PRIMARY, Color32::WHITE)
            .on_hover_text("Siguiente")
            .clicked()
        {
            self.next_track();
        }
        let (rep_icon, rep_col, rep_tip) = match loop_mode {
            LoopMode::Off => (Icon::Repeat, idle, "Repetir: desactivado"),
            LoopMode::Queue => (Icon::Repeat, accent, "Repetir: cola"),
            LoopMode::One => (Icon::RepeatOne, accent, "Repetir: una"),
        };
        if icon_button(
            ui,
            rep_icon,
            small,
            rep_col,
            if loop_mode == LoopMode::Off {
                TEXT_PRIMARY
            } else {
                accent
            },
        )
        .on_hover_text(rep_tip)
        .clicked()
        {
            self.player.cycle_loop();
        }
    }

    pub(super) fn progress_row(&mut self, ui: &mut egui::Ui, width: f32, immersive: bool) {
        let dur = self.cached_status.duration;
        let has_dur = dur.is_finite() && dur > 0.0;
        let ratio = self
            .seek_drag
            .unwrap_or(self.cached_status.progress_ratio as f32);
        let shown_pos = if has_dur && self.seek_drag.is_some() {
            ratio as f64 * dur
        } else {
            self.cached_status.time_pos
        };
        let time_w = 48.0;
        let lbl_col = if immersive {
            Color32::from_white_alpha(170)
        } else {
            TEXT_SECONDARY
        };
        ui.allocate_ui_with_layout(
            vec2(width, 18.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.add_sized(
                    [time_w, 16.0],
                    egui::Label::new(
                        RichText::new(format_seconds(shown_pos))
                            .monospace()
                            .size(11.0)
                            .color(lbl_col),
                    ),
                );
                let bar_w = (width - 2.0 * time_w - 16.0).max(60.0);
                let track_col = Color32::from_white_alpha(if immersive { 55 } else { 40 });
                let fill = if immersive {
                    Color32::WHITE
                } else {
                    self.accent()
                };
                let (resp, picked) = thin_slider(ui, bar_w, ratio, fill, track_col);
                if has_dur {
                    if let Some(v) = picked {
                        if resp.drag_stopped() || resp.clicked() {
                            self.player.seek_ratio(v as f64);
                            self.seek_drag = None;
                        } else {
                            self.seek_drag = Some(v);
                        }
                    } else if resp.drag_stopped() {
                        if let Some(v) = self.seek_drag.take() {
                            self.player.seek_ratio(v as f64);
                        }
                    } else if self.seek_drag.is_some() && !ui.input(|i| i.pointer.any_down()) {
                        self.seek_drag = None;
                    }
                }
                let remaining = if has_dur {
                    format!("-{}", format_seconds((dur - shown_pos).max(0.0)))
                } else {
                    "--:--".to_string()
                };
                ui.add_sized(
                    [time_w, 16.0],
                    egui::Label::new(
                        RichText::new(remaining)
                            .monospace()
                            .size(11.0)
                            .color(lbl_col),
                    ),
                );
            },
        );
    }

    pub(super) fn bar_actions(&mut self, ui: &mut egui::Ui, right_w: f32) {
        let compact = right_w < 400.0;
        ui.spacing_mut().item_spacing.x = 6.0;
        let muted = self.cached_status.muted;
        let vol = self.cached_status.volume as f32 / 100.0;
        let (vresp, picked) = thin_slider(
            ui,
            if compact { 72.0 } else { 96.0 },
            if muted { 0.0 } else { vol },
            PAL_CREAM,
            Color32::from_white_alpha(40),
        );
        vresp.on_hover_text(format!("Volumen {}%", self.cached_status.volume));
        if let Some(v) = picked {
            self.player
                .set_volume_and_mute((v * 100.0).round() as i32, false);
        }
        let vol_icon = if muted || self.cached_status.volume == 0 {
            Icon::Mute
        } else {
            Icon::Volume
        };
        if icon_button(
            ui,
            vol_icon,
            30.0,
            if muted { ACCENT_RED } else { TEXT_SECONDARY },
            TEXT_PRIMARY,
        )
        .on_hover_text(if muted { "Activar sonido" } else { "Silenciar" })
        .clicked()
        {
            self.player.toggle_mute();
        }
        ui.add_space(4.0);
        let accent = self.accent();
        if icon_button(ui, Icon::Mini, 30.0, TEXT_SECONDARY, accent)
            .on_hover_text(format!(
                "Mini-reproductor flotante{}",
                self.shortcut_hint(ShortcutAction::MiniPlayer)
            ))
            .clicked()
        {
            self.enter_mini_player();
        }
        let settings_lbl = if compact { "Ajustes" } else { "Configuración" };
        if soft_button(
            ui,
            settings_lbl,
            self.active_view == ViewKind::Settings,
            accent,
        )
        .clicked()
        {
            self.open_settings();
        }
        let viz_lbl = if compact { "Visual" } else { "Visualizador" };
        if soft_button(
            ui,
            viz_lbl,
            self.active_view == ViewKind::Visualizer,
            accent,
        )
        .clicked()
        {
            self.active_view = ViewKind::Visualizer;
        }
        if soft_button(ui, "Letras", self.active_view == ViewKind::Lyrics, accent).clicked() {
            if self.active_view == ViewKind::Lyrics {
                self.close_now_playing();
            } else {
                self.open_now_playing();
            }
        }
    }
}

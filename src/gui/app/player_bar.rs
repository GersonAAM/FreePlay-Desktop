use super::*;

impl FreePlayGui {
    pub(super) fn render_player_bar(&mut self, ctx: &egui::Context) {
        const PAD: Vec2 = vec2(16.0, 10.0);
        let edge = GUTTER as i8;
        egui::TopBottomPanel::bottom("player_bar")
            .exact_height(PLAYER_BAR_H + GUTTER)
            .show_separator_line(false)
            .frame(egui::Frame::new().inner_margin(egui::Margin {
                left: PAD.x as i8 + edge,
                right: PAD.x as i8 + edge,
                top: PAD.y as i8,
                bottom: PAD.y as i8 + edge,
            }))
            .show(ctx, |ui| {
                let [left, right] = self.bar_tint();
                paint_panel(ui.painter(), ui.max_rect().expand2(PAD), left, right);
                let full = ui.max_rect();
                // En ventanas estrechas (mosaico, HiDPI) las columnas se reparten
                // el ancho disponible sin invertirse ni solaparse.
                let avail = full.width().max(0.0);
                let mut left_w = (avail * 0.27).clamp(190.0, 330.0);
                let mut right_w = (avail * 0.29).clamp(290.0, 345.0);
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
            paint_raised(ui.painter(), r, 10.0, theme().bg_control, -1.0);
            paint_icon(
                ui.painter(),
                r.shrink(16.0),
                Icon::Queue,
                theme().text_on_control,
            );
            ui.add_space(10.0);
            ui.vertical(|ui| {
                ui.add_space(16.0);
                ui.label(bold("Sin reproducción", 13.5));
                ui.label(
                    RichText::new("Busca o elige una canción")
                        .color(theme().text_secondary)
                        .size(12.0),
                );
            });
            return;
        };
        let art = self.cover_for(&tr, PLAYER_COVER);
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(PLAYER_COVER), Sense::click());
        paint_soft_shadow(ui.painter(), rect, 10.0, 0.0);
        paint_cover(ui, rect, art.as_ref(), 10, &tr.titulo);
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
                egui::Label::new(bold(&tr.titulo, 13.5))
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
                        .color(theme().text_secondary)
                        .size(12.0),
                )
                .truncate(),
            );
        });
        if icon_button(
            ui,
            Icon::Add,
            save_w,
            theme().text_secondary,
            theme().text_primary,
        )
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
            let tk = theme();
            let colors = TransportColors {
                play: tk.selected,
                on_play: tk.on_selected,
                idle: tk.text_secondary,
                strong: tk.text_primary,
                accent: self.accent(),
            };
            self.transport_buttons(ui, 32.0, 40.0, colors);
        });
        ui.add_space(4.0);
        self.progress_row(ui, w.min(620.0), false);
    }

    pub(super) fn transport_buttons(
        &mut self,
        ui: &mut egui::Ui,
        small: f32,
        big: f32,
        colors: TransportColors,
    ) {
        let TransportColors {
            play,
            on_play,
            idle,
            strong,
            accent,
        } = colors;
        let shuffle = self.cached_status.shuffle;
        let loop_mode = self.cached_status.loop_mode;
        let playing = self.cached_status.is_playing;

        let shuffle_col = if shuffle { accent } else { idle };
        if icon_button(
            ui,
            Icon::Shuffle,
            small,
            shuffle_col,
            if shuffle { accent } else { strong },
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
        if icon_button(ui, Icon::Prev, small, strong, strong)
            .on_hover_text("Anterior")
            .clicked()
        {
            self.prev_track();
        }
        let play_icon = if playing { Icon::Pause } else { Icon::Play };
        if round_fill_button(ui, play_icon, big, play, on_play)
            .on_hover_text(if playing { "Pausar" } else { "Reproducir" })
            .clicked()
        {
            self.toggle_pause_or_resume();
        }
        if icon_button(ui, Icon::Next, small, strong, strong)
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
                strong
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
            theme().text_secondary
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
                            .size(11.5)
                            .color(lbl_col),
                    ),
                );
                let bar_w = (width - 2.0 * time_w - 16.0).max(60.0);
                let track_col = if immersive {
                    Color32::from_white_alpha(55)
                } else {
                    theme().wash(0.18)
                };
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
                    egui::Label::new(RichText::new(remaining).size(11.5).color(lbl_col)),
                );
            },
        );
    }

    pub(super) fn bar_actions(&mut self, ui: &mut egui::Ui, right_w: f32) {
        let tk = theme();
        let compact = right_w < 325.0;
        ui.spacing_mut().item_spacing.x = 6.0;
        let muted = self.cached_status.muted;
        let vol = self.cached_status.volume as f32 / 100.0;
        let (vresp, picked) = thin_slider(
            ui,
            if compact { 58.0 } else { 90.0 },
            if muted { 0.0 } else { vol },
            tk.text_primary,
            tk.wash(0.18),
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
            if muted {
                theme().danger
            } else {
                theme().text_secondary
            },
            theme().text_primary,
        )
        .on_hover_text(if muted { "Activar sonido" } else { "Silenciar" })
        .clicked()
        {
            self.player.toggle_mute();
        }
        self.audio_output_button(ui);
        ui.add_space(4.0);
        let accent = self.accent();
        if icon_button(ui, Icon::Mini, 30.0, theme().text_secondary, accent)
            .on_hover_text(format!(
                "Mini-reproductor flotante{}",
                self.shortcut_hint(ShortcutAction::MiniPlayer)
            ))
            .clicked()
        {
            self.enter_mini_player();
        }
        let view = self.active_view;
        if view_toggle(ui, Icon::Settings, view == ViewKind::Settings, accent)
            .on_hover_text(format!(
                "Configuración{}",
                self.shortcut_hint(ShortcutAction::Settings)
            ))
            .clicked()
        {
            self.open_settings();
        }
        if view_toggle(ui, Icon::Bars, view == ViewKind::Visualizer, accent)
            .on_hover_text(format!(
                "Visualizador{}",
                self.shortcut_hint(ShortcutAction::Visualizer)
            ))
            .clicked()
        {
            self.active_view = ViewKind::Visualizer;
        }
        if view_toggle(ui, Icon::Mic, view == ViewKind::Lyrics, accent)
            .on_hover_text(format!(
                "Letras{}",
                self.shortcut_hint(ShortcutAction::NowPlaying)
            ))
            .clicked()
        {
            if view == ViewKind::Lyrics {
                self.close_now_playing();
            } else {
                self.open_now_playing();
            }
        }
    }
}

/// Colores de los controles de reproduccion segun el fondo que los contiene.
pub(super) struct TransportColors {
    pub(super) play: Color32,
    pub(super) on_play: Color32,
    pub(super) idle: Color32,
    pub(super) strong: Color32,
    pub(super) accent: Color32,
}

/// Acceso directo a una vista; se ilumina mientras esta abierta.
fn view_toggle(ui: &mut egui::Ui, icon: Icon, active: bool, accent: Color32) -> egui::Response {
    let tk = theme();
    let halo = ui.painter().add(egui::Shape::Noop);
    let resp = icon_button(
        ui,
        icon,
        30.0,
        if active { accent } else { tk.text_secondary },
        if active { accent } else { tk.text_primary },
    );
    if active {
        ui.painter().set(
            halo,
            egui::Shape::circle_filled(resp.rect.center(), 15.0, accent.gamma_multiply(0.16)),
        );
    }
    resp
}

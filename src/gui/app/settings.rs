use super::*;

use crate::core::preferences::{MiniStyle, ScreenCorner};

impl FreePlayGui {
    pub(super) fn render_settings(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("settings_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.label(
                    RichText::new("Configuración")
                        .size(34.0)
                        .color(TEXT_PRIMARY)
                        .strong(),
                );
                ui.label(
                    RichText::new(
                        "Ajusta el sonido y personaliza las portadas de tu música offline.",
                    )
                    .color(TEXT_SECONDARY)
                    .size(13.5),
                );
                ui.add_space(20.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.settings_sound(ui);
                });
                ui.add_space(18.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.settings_covers(ui);
                });
                ui.add_space(18.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.settings_recommendations(ui);
                });
                ui.add_space(18.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.settings_desktop(ui);
                });
                ui.add_space(18.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.settings_shortcuts(ui);
                });
                ui.add_space(18.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.settings_memory(ui);
                });
                ui.add_space(28.0);
            });
    }

    pub(super) fn settings_recommendations(&mut self, ui: &mut egui::Ui) {
        section_title(
            ui,
            "Recomendaciones",
            "Qué pesa al elegir la siguiente canción cuando se acaba tu cola o tu playlist.",
        );
        ui.add_space(14.0);

        let mut save = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Modo").color(TEXT_SECONDARY).size(12.5));
            ui.add_space(6.0);
            for mode in [
                WeightMode::Manual,
                WeightMode::Automatico,
                WeightMode::Hibrido,
            ] {
                if chip(ui, mode.label(), self.rec_settings.mode == mode).clicked() {
                    self.rec_settings.mode = mode;
                    save = true;
                }
            }
        });
        let hint = match self.rec_settings.mode {
            WeightMode::Manual => "Los porcentajes solo cambian cuando tú los mueves.",
            WeightMode::Automatico => {
                "Los porcentajes se ajustan solos según lo que escuchas, saltas o guardas."
            }
            WeightMode::Hibrido => {
                "Fija con candado lo que quieras mantener; el resto se ajusta solo."
            }
        };
        ui.add_space(4.0);
        ui.label(RichText::new(hint).color(TEXT_MUTED).size(12.0));
        ui.add_space(14.0);

        let hybrid = self.rec_settings.mode == WeightMode::Hibrido;
        let learning = self.rec_settings.mode != WeightMode::Manual;
        for i in 0..NUM_DIMS {
            let dim = self.rec_settings.dims[i];
            egui::Frame::new()
                .fill(BG_ELEVATED)
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let mut active = dim.active;
                        if ui.checkbox(&mut active, "").changed() {
                            self.rec_settings.dims[i].active = active;
                            save = true;
                        }
                        ui.vertical(|ui| {
                            let color = if dim.active { TEXT_PRIMARY } else { TEXT_MUTED };
                            ui.label(RichText::new(DIM_NAMES[i]).color(color).size(14.0).strong());
                            ui.label(
                                RichText::new(DIM_DESCRIPTIONS[i])
                                    .color(TEXT_MUTED)
                                    .size(11.5),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if hybrid {
                                let lbl = if dim.locked { "Fijo" } else { "Libre" };
                                if chip(ui, lbl, dim.locked).clicked() {
                                    self.rec_settings.dims[i].locked = !dim.locked;
                                    save = true;
                                }
                                ui.add_space(8.0);
                            }
                            let share = self.rec_settings.effective_share(i) * 100.0;
                            ui.label(
                                RichText::new(format!("{share:.0} %"))
                                    .color(if dim.active { ACCENT_CYAN } else { TEXT_MUTED })
                                    .size(15.0)
                                    .strong(),
                            );
                        });
                    });
                    ui.add_space(4.0);
                    ui.add_enabled_ui(dim.active, |ui| {
                        ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(80.0);
                        let mut w = dim.weight;
                        let resp = ui.add(
                            egui::Slider::new(&mut w, 0.0..=100.0)
                                .show_value(false)
                                .trailing_fill(true),
                        );
                        if resp.changed() {
                            self.rec_settings.set_user_weight(i, w);
                        }
                        if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                            save = true;
                        }
                        // Marca fantasma: valor que fijo el usuario frente al aprendido.
                        let cfg = self.rec_settings.dims[i].configured;
                        if learning
                            && dim.active
                            && (cfg - self.rec_settings.dims[i].weight).abs() >= 1.0
                        {
                            let rect = resp.rect;
                            let r = rect.height() / 2.5;
                            let x =
                                rect.left() + r + (rect.width() - 2.0 * r) * (cfg as f32 / 100.0);
                            ui.painter().line_segment(
                                [pos2(x, rect.top() + 1.0), pos2(x, rect.bottom() - 1.0)],
                                Stroke::new(2.0_f32, TEXT_SECONDARY.gamma_multiply(0.6)),
                            );
                            let cfg_share = self.rec_settings.configured_share(i) * 100.0;
                            ui.label(
                                RichText::new(format!(
                                    "Tu valor: {cfg_share:.0} % · aprendido: {:.0} %",
                                    self.rec_settings.effective_share(i) * 100.0
                                ))
                                .color(TEXT_MUTED)
                                .size(11.0),
                            );
                        }
                    });
                });
            ui.add_space(8.0);
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if learning && outline_button(ui, "Volver a mis valores").clicked() {
                for d in self.rec_settings.dims.iter_mut() {
                    d.weight = d.configured;
                }
                save = true;
            }
            if outline_button(ui, "Restablecer").clicked() {
                self.rec_settings = RecommenderSettings::default();
                save = true;
            }
        });

        if save {
            // Lo pendiente ya es mas viejo que esto.
            let mut pending = self.rec_to_save.lock_safe();
            *pending = None;
            self.rec_settings.save(&self.db.recommender_settings_path());
        }
    }

    pub(super) fn settings_sound(&mut self, ui: &mut egui::Ui) {
        section_title(
            ui,
            "Sonido y ecualización",
            "Los cambios se aplican en tiempo real al filtro lavfi de mpv.",
        );
        ui.add_space(16.0);

        let gains = self.player.eq_gains();
        let preset = self.player.eq_preset_name();
        let mut new_gains = gains;
        let mut changed = false;

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Preset").color(TEXT_SECONDARY).size(12.5));
            ui.add_space(6.0);
            for (name, _) in EQ_PRESETS {
                if chip(ui, name, preset == name).clicked() {
                    self.player.apply_eq_preset(name);
                    self.save_session();
                }
            }
            if !EQ_PRESETS.iter().any(|(n, _)| *n == preset) {
                chip(ui, "Personalizado", true);
            }
        });
        ui.add_space(16.0);

        // Controles de tono: Graves = 60/230 Hz, Medios = 910 Hz, Agudos = 3.6/14 kHz.
        // Mover un control desplaza sus bandas manteniendo la forma del preset.
        let bass = ((gains[0] + gains[1]) as f32 / 2.0).round() as i32;
        let mid = gains[2];
        let treble = ((gains[3] + gains[4]) as f32 / 2.0).round() as i32;
        ui.columns(3, |cols| {
            if let Some(v) = tone_card(&mut cols[0], "Graves", "60 – 230 Hz", bass) {
                let d = v - bass;
                new_gains[0] = (gains[0] + d).clamp(EQ_MIN_DB, EQ_MAX_DB);
                new_gains[1] = (gains[1] + d).clamp(EQ_MIN_DB, EQ_MAX_DB);
                changed = true;
            }
            if let Some(v) = tone_card(&mut cols[1], "Medios", "910 Hz", mid) {
                new_gains[2] = v;
                changed = true;
            }
            if let Some(v) = tone_card(&mut cols[2], "Agudos", "3.6 – 14 kHz", treble) {
                let d = v - treble;
                new_gains[3] = (gains[3] + d).clamp(EQ_MIN_DB, EQ_MAX_DB);
                new_gains[4] = (gains[4] + d).clamp(EQ_MIN_DB, EQ_MAX_DB);
                changed = true;
            }
        });

        ui.add_space(14.0);
        ui.horizontal(|ui| {
            let lbl = if self.show_eq_detail {
                "Ocultar ecualizador detallado"
            } else {
                "Ecualizador detallado (5 bandas)"
            };
            if outline_button(ui, lbl).clicked() {
                self.show_eq_detail = !self.show_eq_detail;
            }
            if outline_button(ui, "Restablecer").clicked() {
                self.player.apply_eq_preset("Plano");
                self.save_session();
            }
        });

        if self.show_eq_detail {
            ui.add_space(12.0);
            egui::Frame::new()
                .fill(BG_ELEVATED)
                .corner_radius(CornerRadius::same(14))
                .inner_margin(egui::Margin::same(16))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().slider_width = 150.0;
                        ui.spacing_mut().slider_rail_height = 6.0;
                        for (i, lbl) in EQ_BAND_LABELS.iter().enumerate() {
                            ui.allocate_ui_with_layout(
                                vec2(72.0, 210.0),
                                Layout::top_down(Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(db_label(new_gains[i]))
                                            .size(12.5)
                                            .color(TEXT_PRIMARY),
                                    );
                                    let mut g = new_gains[i];
                                    let resp = ui.add(
                                        egui::Slider::new(&mut g, EQ_MIN_DB..=EQ_MAX_DB)
                                            .vertical()
                                            .show_value(false)
                                            .trailing_fill(true),
                                    );
                                    if resp.changed() {
                                        new_gains[i] = g;
                                        changed = true;
                                    }
                                    ui.label(RichText::new(*lbl).size(11.5).color(TEXT_MUTED));
                                },
                            );
                        }
                    });
                });
        }

        if changed {
            let matched = EQ_PRESETS
                .iter()
                .find(|(_, g)| *g == new_gains)
                .map(|(n, _)| *n)
                .unwrap_or("Personalizado");
            self.player.set_eq_gains(new_gains, matched);
            self.eq_save_pending = true;
        }
        // Al arrastrar, el sonido cambia en vivo pero se guarda al soltar.
        if self.eq_save_pending && !ui.input(|i| i.pointer.any_down()) {
            self.save_session();
        }
    }

    pub(super) fn settings_covers(&mut self, ui: &mut egui::Ui) {
        section_title(
            ui,
            "Portadas offline",
            "Asigna una imagen de tu PC (.jpg, .png, .webp). La portada personalizada siempre tiene prioridad sobre la miniatura de YouTube.",
        );
        ui.add_space(14.0);

        ui.label(
            RichText::new("Playlists")
                .size(15.0)
                .color(TEXT_PRIMARY)
                .strong(),
        );
        ui.add_space(4.0);
        if self.playlists.is_empty() {
            ui.label(
                RichText::new("Aún no tienes playlists.")
                    .color(TEXT_MUTED)
                    .size(12.5),
            );
        }
        let playlists = self.playlists.clone();
        for pl in playlists.iter() {
            let sub = format!(
                "{} canciones · {}",
                pl.total_canciones,
                if pl.offline {
                    "Descargada offline"
                } else {
                    "Streaming"
                }
            );
            self.cover_manager_row(ui, CoverTarget::Playlist(pl.id), &pl.nombre, &sub);
        }

        ui.add_space(14.0);
        ui.label(
            RichText::new(format!(
                "Canciones descargadas ({})",
                self.settings_offline_songs.len()
            ))
            .size(15.0)
            .color(TEXT_PRIMARY)
            .strong(),
        );
        ui.add_space(4.0);
        if self.settings_offline_songs.is_empty() {
            ui.label(
                RichText::new("Descarga una playlist offline para gestionar aquí las portadas de sus canciones.")
                    .color(TEXT_MUTED)
                    .size(12.5),
            );
        }
        // Lista virtualizada: solo se construyen las filas visibles.
        const COVER_ROW_H: f32 = 80.0;
        let total = self.settings_offline_songs.len();
        if total > 0 {
            egui::ScrollArea::vertical()
                .id_salt("settings_offline_songs")
                .max_height((COVER_ROW_H * 6.0).min(COVER_ROW_H * total as f32))
                .auto_shrink([false, true])
                .show_rows(ui, COVER_ROW_H, total, |ui, range| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for i in range {
                        let Some(tr) = self.settings_offline_songs.get(i).cloned() else {
                            break;
                        };
                        let title = tr.titulo.clone();
                        let sub = tr.canal.clone();
                        self.cover_manager_row(ui, CoverTarget::Song(tr), &title, &sub);
                    }
                });
        }
    }

    pub(super) fn cover_manager_row(
        &mut self,
        ui: &mut egui::Ui,
        target: CoverTarget,
        title: &str,
        subtitle: &str,
    ) {
        let w = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(w, 80.0), Sense::hover());
        if !ui.is_rect_visible(rect) || rect.width() < 320.0 {
            return;
        }
        let painter = ui.painter().clone();
        if ui.rect_contains_pointer(rect) {
            painter.rect_filled(rect, CornerRadius::same(10), Color32::from_white_alpha(6));
        }
        let thumb = Rect::from_min_size(
            pos2(rect.left() + 8.0, rect.center().y - 32.0),
            Vec2::splat(64.0),
        );
        let art = match &target {
            CoverTarget::Song(t) => self.cover_for(t, thumb.width()),
            CoverTarget::Playlist(id) => self.playlist_art(*id, thumb.width()),
        };
        soft_shadow(&painter, thumb, 8, 12, 110);
        paint_cover(ui, thumb, art.as_ref(), 8, title);

        let has_custom = self.has_custom_cover(&target);
        let salt = target.file_key();
        let r_restore = Rect::from_min_size(
            pos2(rect.right() - 8.0 - 96.0, rect.center().y - 15.0),
            vec2(96.0, 30.0),
        );
        let r_change = Rect::from_min_size(
            pos2(r_restore.left() - 8.0 - 150.0, r_restore.top()),
            vec2(150.0, 30.0),
        );

        let mut change_ui =
            ui.new_child(UiBuilder::new().max_rect(r_change).id_salt(("chg", &salt)));
        let change = change_ui.add_sized(
            r_change.size(),
            egui::Button::new(
                RichText::new("Cambiar Portada...")
                    .size(12.5)
                    .color(TEXT_PRIMARY),
            )
            .fill(BG_ELEVATED)
            .corner_radius(CornerRadius::same(15)),
        );
        let mut restore_ui =
            ui.new_child(UiBuilder::new().max_rect(r_restore).id_salt(("rst", &salt)));
        let restore = restore_ui.add_enabled(
            has_custom,
            egui::Button::new(RichText::new("Restaurar").size(12.5))
                .fill(Color32::TRANSPARENT)
                .stroke(Stroke::new(1.0_f32, Color32::from_white_alpha(50)))
                .corner_radius(CornerRadius::same(15))
                .min_size(r_restore.size()),
        );

        let tx = thumb.right() + 14.0;
        let max_w = (r_change.left() - tx - 12.0).max(60.0);
        painter.galley(
            pos2(tx, rect.center().y - 20.0),
            trunc_galley(ui, title, 14.0, TEXT_PRIMARY, max_w),
            TEXT_PRIMARY,
        );
        let state = if has_custom {
            "Portada personalizada"
        } else {
            "Portada por defecto"
        };
        painter.galley(
            pos2(tx, rect.center().y + 2.0),
            trunc_galley(
                ui,
                &format!("{subtitle} · {state}"),
                12.0,
                TEXT_SECONDARY,
                max_w,
            ),
            TEXT_SECONDARY,
        );

        if change.clicked() {
            self.pick_cover(target);
        } else if restore.clicked() {
            self.reset_cover(target);
        }
    }

    pub(super) fn settings_desktop(&mut self, ui: &mut egui::Ui) {
        section_title(
            ui,
            "Escritorio",
            "Cómo se integra FreePlay con la bandeja y las notificaciones del sistema.",
        );
        ui.add_space(14.0);
        let mut changed = false;
        let tray_ok = self.tray_available();

        ui.add_enabled_ui(tray_ok, |ui| {
            changed |= ui
                .checkbox(
                    &mut self.prefs.close_to_tray,
                    "Al cerrar la ventana, seguir en la bandeja del sistema",
                )
                .changed();
        });
        let tray_note = if tray_ok {
            "La música sigue sonando y la app se recupera desde el icono de la bandeja."
        } else if cfg!(target_os = "linux") {
            "No se encontró una bandeja del sistema. En GNOME instala y activa la extensión AppIndicator; mientras tanto, cerrar la ventana cierra la app."
        } else {
            "La bandeja del sistema no está disponible; cerrar la ventana cierra la app."
        };
        ui.label(RichText::new(tray_note).color(TEXT_MUTED).size(11.5));
        ui.add_space(10.0);

        changed |= ui
            .checkbox(
                &mut self.prefs.notify_track_change,
                "Notificar al cambiar de canción",
            )
            .changed();
        ui.label(
            RichText::new(
                "Solo cuando la ventana está en segundo plano, minimizada o en la bandeja.",
            )
            .color(TEXT_MUTED)
            .size(11.5),
        );
        ui.add_space(10.0);

        changed |= ui
            .checkbox(
                &mut self.prefs.cover_accents,
                "Teñir la interfaz con los colores de la portada",
            )
            .changed();
        ui.label(
            RichText::new(
                "La barra del reproductor, la barra de progreso y los botones activos toman el color de la \
                 canción que suena. El visualizador tiene además su propio modo de color «Portada».",
            )
            .color(TEXT_MUTED)
            .size(11.5),
        );
        ui.add_space(14.0);

        ui.label(
            RichText::new("Mini-reproductor flotante")
                .color(TEXT_PRIMARY)
                .size(14.0)
                .strong(),
        );
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Forma").color(TEXT_SECONDARY).size(12.5));
            for (style, label) in [
                (MiniStyle::Bar, "Barra compacta"),
                (MiniStyle::Square, "Cuadrado de carátula"),
            ] {
                if chip(ui, label, self.prefs.mini_style == style).clicked() {
                    self.prefs.mini_style = style;
                    changed = true;
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Esquina").color(TEXT_SECONDARY).size(12.5));
            for corner in ScreenCorner::ALL {
                if chip(ui, corner.label(), self.prefs.mini_corner == corner).clicked() {
                    self.prefs.mini_corner = corner;
                    changed = true;
                }
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if outline_button(ui, "Abrir mini-reproductor").clicked() {
                self.enter_mini_player();
            }
            ui.label(
                RichText::new(format!(
                    "Siempre visible encima de otras ventanas.{}",
                    self.shortcut_hint(ShortcutAction::MiniPlayer)
                ))
                .color(TEXT_MUTED)
                .size(11.5),
            );
        });
        let mini_note = if self.is_wayland {
            "En Wayland el compositor decide dónde se coloca la ventana y si queda por encima de las demás."
        } else {
            "Arrástralo para moverlo, clic derecho para cambiar forma o esquina y doble clic para volver."
        };
        ui.label(RichText::new(mini_note).color(TEXT_MUTED).size(11.5));

        if changed {
            self.prefs.save(&self.db.preferences_path());
        }
    }

    pub(super) fn settings_shortcuts(&mut self, ui: &mut egui::Ui) {
        section_title(
            ui,
            "Atajos de teclado",
            "Funcionan con la ventana de FreePlay enfocada. Las teclas multimedia del teclado se atienden \
             desde el sistema (MPRIS / controles de Windows) aunque la ventana esté oculta.",
        );
        ui.add_space(12.0);
        let mut start_capture = None;
        let mut clear = None;
        egui::Grid::new("shortcuts_grid")
            .num_columns(3)
            .spacing(vec2(18.0, 8.0))
            .show(ui, |ui| {
                for action in ShortcutAction::ALL {
                    ui.label(RichText::new(action.label()).color(TEXT_PRIMARY).size(13.0));
                    let capturing = self.shortcut_capture == Some(action);
                    let text = if capturing {
                        "Pulsa una combinación…".to_string()
                    } else {
                        self.binding(action)
                            .map(|c| c.display())
                            .unwrap_or_else(|| "Sin atajo".to_string())
                    };
                    let accent = self.accent();
                    let btn = egui::Button::new(RichText::new(text).monospace().size(12.0).color(
                        if capturing {
                            Color32::BLACK
                        } else {
                            TEXT_PRIMARY
                        },
                    ))
                    .fill(if capturing {
                        accent
                    } else {
                        Color32::from_white_alpha(14)
                    })
                    .corner_radius(CornerRadius::same(8))
                    .min_size(vec2(170.0, 28.0));
                    if ui
                        .add(btn)
                        .on_hover_text(
                            "Clic y pulsa la nueva combinación. Esc cancela; Retroceso la quita.",
                        )
                        .clicked()
                    {
                        start_capture = Some(action);
                    }
                    if self.binding(action).is_some() && !capturing {
                        if icon_button(ui, Icon::Close, 24.0, TEXT_MUTED, TEXT_PRIMARY)
                            .on_hover_text("Quitar atajo")
                            .clicked()
                        {
                            clear = Some(action);
                        }
                    } else {
                        ui.label("");
                    }
                    ui.end_row();
                }
            });
        if let Some(action) = start_capture {
            self.shortcut_capture = if self.shortcut_capture == Some(action) {
                None
            } else {
                Some(action)
            };
        }
        if let Some(action) = clear {
            self.set_shortcut(action, None);
        }
        ui.add_space(10.0);
        if outline_button(ui, "Restablecer atajos por defecto").clicked() {
            self.shortcut_capture = None;
            self.reset_shortcuts();
        }
    }
}

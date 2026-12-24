use super::*;

use crate::core::player::CROSSFADE_MAX;
use crate::core::preferences::{MiniStyle, ScreenCorner};

impl FreePlayGui {
    pub(super) fn render_settings(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("settings_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                page_title(
                    ui,
                    "Configuración",
                    "Ajusta la apariencia, el sonido y las portadas de tu música.",
                );
                ui.add_space(20.0);
                let sections: [fn(&mut Self, &mut egui::Ui); 8] = [
                    Self::settings_appearance,
                    Self::settings_sound,
                    Self::settings_covers,
                    Self::settings_recommendations,
                    Self::settings_desktop,
                    Self::settings_shortcuts,
                    Self::settings_memory,
                    Self::settings_diagnostics,
                ];
                for section in sections {
                    // Margen para que la sombra de la tarjeta no se recorte.
                    egui::Frame::new()
                        .inner_margin(egui::Margin {
                            left: 0,
                            right: 14,
                            top: 0,
                            bottom: 16,
                        })
                        .show(ui, |ui| {
                            card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                section(self, ui);
                            });
                        });
                }
                ui.add_space(28.0);
            });
    }

    /// Selector de tema con una vista previa de cada paleta.
    pub(super) fn settings_appearance(&mut self, ui: &mut egui::Ui) {
        section_title(
            ui,
            "Apariencia",
            "Elige un tema. Se aplica al momento y se recuerda al volver a abrir FreePlay.",
        );
        ui.add_space(14.0);
        const GAP: f32 = 12.0;
        let width = ui.available_width();
        let per_row = (((width + GAP) / (150.0 + GAP)) as usize).clamp(1, ThemeId::ALL.len());
        let card_w = (width - GAP * (per_row - 1) as f32) / per_row as f32;
        let mut chosen = None;
        ui.spacing_mut().item_spacing = vec2(GAP, GAP);
        for row in ThemeId::ALL.chunks(per_row) {
            ui.horizontal(|ui| {
                for id in row {
                    if theme_card(ui, *id, card_w, self.prefs.theme == *id).clicked() {
                        chosen = Some(*id);
                    }
                }
            });
        }
        if let Some(id) = chosen {
            self.set_theme(id);
        }
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        ui.add_space(12.0);
        if switch_row(
            ui,
            &mut self.prefs.cover_accents,
            "Teñir la interfaz con los colores de la portada",
            "La barra del reproductor, la barra de progreso y los botones activos toman el color de la \
             canción que suena. El visualizador tiene además su propio modo de color «Portada».",
        )
        .changed()
        {
            self.prefs.save(&self.db.preferences_path());
        }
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
            row_label(ui, "Modo", 30.0);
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
        super::components::hint(ui, hint);
        ui.add_space(14.0);

        let hybrid = self.rec_settings.mode == WeightMode::Hibrido;
        let learning = self.rec_settings.mode != WeightMode::Manual;
        for i in 0..NUM_DIMS {
            let dim = self.rec_settings.dims[i];
            well_frame()
                .inner_margin(egui::Margin::symmetric(16, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let mut active = dim.active;
                        if switch(ui, &mut active, DIM_NAMES[i]).changed() {
                            self.rec_settings.dims[i].active = active;
                            save = true;
                        }
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            let color = if dim.active {
                                theme().text_primary
                            } else {
                                theme().text_muted
                            };
                            ui.label(bold(DIM_NAMES[i], 13.5).color(color));
                            ui.label(
                                RichText::new(DIM_DESCRIPTIONS[i])
                                    .color(theme().text_muted)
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
                                    .color(if dim.active {
                                        theme().accent_text
                                    } else {
                                        theme().text_muted
                                    })
                                    .font(semibold(15.0)),
                            );
                        });
                    });
                    ui.add_space(4.0);
                    ui.add_enabled_ui(dim.active, |ui| {
                        ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(80.0);
                        let mut w = dim.weight;
                        let resp = themed_slider(
                            ui,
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
                                Stroke::new(2.0_f32, theme().text_secondary.gamma_multiply(0.6)),
                            );
                            let cfg_share = self.rec_settings.configured_share(i) * 100.0;
                            ui.label(
                                RichText::new(format!(
                                    "Tu valor: {cfg_share:.0} % · aprendido: {:.0} %",
                                    self.rec_settings.effective_share(i) * 100.0
                                ))
                                .color(theme().text_muted)
                                .size(11.0),
                            );
                        }
                    });
                });
            ui.add_space(8.0);
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if learning && secondary_button(ui, "Volver a mis valores").clicked() {
                for d in self.rec_settings.dims.iter_mut() {
                    d.weight = d.configured;
                }
                save = true;
            }
            if secondary_button(ui, "Restablecer").clicked() {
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
            "Los cambios se aplican al momento, sin parar la música.",
        );
        ui.add_space(16.0);
        self.settings_audio_output(ui);
        ui.add_space(16.0);

        let gains = self.player.eq_gains();
        let preset = self.player.eq_preset_name();
        let mut new_gains = gains;
        let mut changed = false;

        ui.horizontal_wrapped(|ui| {
            row_label(ui, "Preset", 30.0);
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
            if secondary_button(ui, lbl).clicked() {
                self.show_eq_detail = !self.show_eq_detail;
            }
            if secondary_button(ui, "Restablecer").clicked() {
                self.player.apply_eq_preset("Plano");
                self.save_session();
            }
        });

        if self.show_eq_detail {
            ui.add_space(12.0);
            well_frame().show(ui, |ui| {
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
                                        .color(theme().text_primary),
                                );
                                let mut g = new_gains[i];
                                let resp = themed_slider(
                                    ui,
                                    egui::Slider::new(&mut g, EQ_MIN_DB..=EQ_MAX_DB)
                                        .vertical()
                                        .show_value(false)
                                        .trailing_fill(true),
                                );
                                if resp.changed() {
                                    new_gains[i] = g;
                                    changed = true;
                                }
                                ui.label(RichText::new(*lbl).size(11.5).color(theme().text_muted));
                            },
                        );
                    }
                });
            });
        }

        ui.add_space(18.0);
        ui.separator();
        ui.add_space(14.0);
        self.settings_transitions(ui);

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

    /// Volumen parejo y enlace entre canciones.
    fn settings_transitions(&mut self, ui: &mut egui::Ui) {
        let mut changed = switch_row(
            ui,
            &mut self.prefs.normalize_volume,
            "Igualar el volumen de las canciones",
            "Sube las que suenan bajo y baja las que suenan fuerte (-14 LUFS). Usa algo más de procesador.",
        )
        .changed();
        if changed {
            self.player.set_normalize(self.prefs.normalize_volume);
        }
        ui.add_space(14.0);

        ui.label(
            RichText::new("Fundido entre canciones")
                .color(theme().text_primary)
                .size(13.5),
        );
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().slider_width = 260.0;
            let secs = &mut self.prefs.crossfade_secs;
            let resp = themed_slider(
                ui,
                egui::Slider::new(secs, 0..=CROSSFADE_MAX)
                    .show_value(false)
                    .trailing_fill(true),
            );
            ui.add_space(6.0);
            let value = match *secs {
                0 => "Desactivado".to_string(),
                n => format!("{n} s"),
            };
            ui.label(bold(value, 13.0).color(theme().text_primary));
            // Al arrastrar solo cambia el numero; se aplica al soltar.
            changed |= resp.drag_stopped() || (resp.changed() && !resp.dragged());
        });
        hint(
            ui,
            "El final de una canción se mezcla con el principio de la siguiente. Usa un segundo motor de audio.",
        );
        ui.add_space(14.0);

        ui.add_enabled_ui(self.prefs.crossfade_secs == 0, |ui| {
            let note = if self.prefs.crossfade_secs == 0 {
                "Une una canción con la siguiente sin silencio. Ideal para conciertos y álbumes continuos."
            } else {
                "Con el fundido activado no hace falta: las canciones ya se enlazan."
            };
            changed |= switch_row(ui, &mut self.prefs.gapless, "Reproducción sin pausas", note)
                .changed();
        });

        if changed {
            self.player
                .set_transitions(self.prefs.crossfade_secs, self.prefs.gapless);
            self.unlink_next();
            self.prefs.save(&self.db.preferences_path());
        }
    }

    pub(super) fn settings_covers(&mut self, ui: &mut egui::Ui) {
        section_title(
            ui,
            "Portadas offline",
            "Asigna una imagen de tu PC (.jpg, .png, .webp). La portada personalizada siempre tiene prioridad sobre la miniatura de YouTube.",
        );
        ui.add_space(14.0);

        ui.label(bold("Playlists", 14.5));
        ui.add_space(4.0);
        if self.playlists.is_empty() {
            ui.label(
                RichText::new("Aún no tienes playlists.")
                    .color(theme().text_muted)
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
        ui.label(bold(
            format!(
                "Canciones descargadas ({})",
                self.settings_offline_songs.len()
            ),
            14.5,
        ));
        ui.add_space(4.0);
        if self.settings_offline_songs.is_empty() {
            ui.label(
                RichText::new("Descarga una playlist offline para gestionar aquí las portadas de sus canciones.")
                    .color(theme().text_muted)
                    .size(12.5),
            );
        }
        // Lista virtualizada: solo se construyen las filas visibles.
        const COVER_ROW_H: f32 = 80.0;
        let total = self.settings_offline_songs.len();
        if total > 0 {
            let list_h = COVER_ROW_H * total.min(5) as f32;
            egui::ScrollArea::vertical()
                .id_salt("settings_offline_songs")
                .max_height(list_h)
                .min_scrolled_height(list_h)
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
            painter.rect_filled(rect, CornerRadius::same(R_CARD), theme().wash(0.05));
        }
        let thumb = Rect::from_min_size(
            pos2(rect.left() + 8.0, rect.center().y - 32.0),
            Vec2::splat(64.0),
        );
        let art = match &target {
            CoverTarget::Song(t) => self.cover_for(t, thumb.width()),
            CoverTarget::Playlist(id) => self.playlist_art(*id, thumb.width()),
        };
        paint_soft_shadow(&painter, thumb, 10.0, 0.0);
        paint_cover(ui, thumb, art.as_ref(), 10, title);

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
        let change = change_ui.add(
            TactileButton::new("Cambiar portada…", ButtonKind::Secondary)
                .text_size(12.5)
                .padding(8.0)
                .min_size(r_change.size()),
        );
        let mut restore_ui =
            ui.new_child(UiBuilder::new().max_rect(r_restore).id_salt(("rst", &salt)));
        let restore = restore_ui.add_enabled(
            has_custom,
            TactileButton::new("Restaurar", ButtonKind::Ghost)
                .text_size(12.5)
                .padding(8.0)
                .min_size(r_restore.size()),
        );

        let tx = thumb.right() + 14.0;
        let max_w = (r_change.left() - tx - 12.0).max(60.0);
        painter.galley(
            pos2(tx, rect.center().y - 20.0),
            trunc_galley_font(ui, title, semibold(13.5), theme().text_primary, max_w),
            theme().text_primary,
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
                theme().text_secondary,
                max_w,
            ),
            theme().text_secondary,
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

        let tray_note = if tray_ok {
            "La música sigue sonando y la app se recupera desde el icono de la bandeja."
        } else if cfg!(target_os = "linux") {
            "No se encontró una bandeja del sistema. En GNOME instala y activa la extensión AppIndicator; mientras tanto, cerrar la ventana cierra la app."
        } else {
            "La bandeja del sistema no está disponible; cerrar la ventana cierra la app."
        };
        ui.add_enabled_ui(tray_ok, |ui| {
            changed |= switch_row(
                ui,
                &mut self.prefs.close_to_tray,
                "Al cerrar la ventana, seguir en la bandeja del sistema",
                tray_note,
            )
            .changed();
        });
        ui.add_space(10.0);

        changed |= switch_row(
            ui,
            &mut self.prefs.notify_track_change,
            "Notificar al cambiar de canción",
            "Solo cuando la ventana está en segundo plano, minimizada o en la bandeja.",
        )
        .changed();
        ui.add_space(10.0);

        changed |= switch_row(
            ui,
            &mut self.prefs.background_saver,
            "Ahorrar recursos en segundo plano",
            "Mientras usas otra ventana (un juego, por ejemplo) se detienen el visualizador y las animaciones. La música no cambia. Desactívalo para ver el visualizador en otra pantalla.",
        )
        .changed();
        ui.add_space(16.0);

        ui.label(bold("Mini-reproductor flotante", 14.5));
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            row_label(ui, "Forma", 30.0);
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
            row_label(ui, "Esquina", 30.0);
            for corner in ScreenCorner::ALL {
                if chip(ui, corner.label(), self.prefs.mini_corner == corner).clicked() {
                    self.prefs.mini_corner = corner;
                    changed = true;
                }
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if secondary_icon_button(ui, Icon::Mini, "Abrir mini-reproductor").clicked() {
                self.enter_mini_player();
            }
            ui.label(
                RichText::new(format!(
                    "Siempre visible encima de otras ventanas.{}",
                    self.shortcut_hint(ShortcutAction::MiniPlayer)
                ))
                .color(theme().text_muted)
                .size(11.5),
            );
        });
        let mini_note = if self.is_wayland {
            "En Wayland el compositor decide dónde se coloca la ventana y si queda por encima de las demás."
        } else {
            "Arrástralo para moverlo, clic derecho para cambiar forma o esquina y doble clic para volver."
        };
        ui.label(
            RichText::new(mini_note)
                .color(theme().text_muted)
                .size(11.5),
        );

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
                    ui.label(
                        RichText::new(action.label())
                            .color(theme().text_primary)
                            .size(13.0),
                    );
                    let capturing = self.shortcut_capture == Some(action);
                    let text = if capturing {
                        "Pulsa una combinación…".to_string()
                    } else {
                        self.binding(action)
                            .map(|c| c.display())
                            .unwrap_or_else(|| "Sin atajo".to_string())
                    };
                    let kind = if capturing {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Secondary
                    };
                    let btn = TactileButton::new(&text, kind)
                        .text_size(12.0)
                        .min_size(vec2(180.0, 30.0));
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
                        if icon_button(
                            ui,
                            Icon::Close,
                            24.0,
                            theme().text_muted,
                            theme().text_primary,
                        )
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
        if secondary_button(ui, "Restablecer atajos por defecto").clicked() {
            self.shortcut_capture = None;
            self.reset_shortcuts();
        }
    }
}

/// Tarjeta del selector de temas: una ventana en miniatura con la paleta, el
/// nombre y sus colores.
fn theme_card(ui: &mut egui::Ui, id: ThemeId, width: f32, active: bool) -> egui::Response {
    let tk = theme();
    let pal = theme::palette(id);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 164.0), Sense::click());
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, active, id.label())
    });
    let (hover, press) = motion(ui, &resp);
    let card = rect.translate(vec2(0.0, press - hover));
    let p = ui.painter();
    let r = f32::from(R_CARD);
    paint_soft_shadow(p, card, r, hover - press);
    p.rect_filled(card, CornerRadius::same(R_CARD), tk.bg_base);

    // Ventana en miniatura.
    let win = Rect::from_min_size(card.min + vec2(8.0, 8.0), vec2(width - 16.0, 84.0));
    p.rect_filled(win, CornerRadius::same(9), pal.bg_base);
    let side = Rect::from_min_size(win.min + vec2(5.0, 5.0), vec2(win.width() * 0.27, 53.0));
    p.rect_filled(side, CornerRadius::same(5), pal.bg_surface);
    for k in 0..3 {
        let line = Rect::from_min_size(
            side.min + vec2(5.0, 7.0 + 13.0 * k as f32),
            vec2(side.width() - 10.0, 7.0),
        );
        let col = if k == 0 {
            pal.nav_active
        } else {
            pal.text_secondary.gamma_multiply(0.45)
        };
        p.rect_filled(line, CornerRadius::same(3), col);
    }
    let main_x = side.right() + 6.0;
    p.rect_filled(
        Rect::from_min_size(pos2(main_x, win.top() + 8.0), vec2(win.width() * 0.34, 6.0)),
        CornerRadius::same(3),
        pal.text_primary,
    );
    let tile = (win.right() - 5.0 - main_x - 10.0) / 3.0;
    for k in 0..3 {
        let t = Rect::from_min_size(
            pos2(main_x + (tile + 5.0) * k as f32, win.top() + 21.0),
            vec2(tile, 37.0),
        );
        p.rect_filled(t, CornerRadius::same(5), pal.bg_elevated);
        p.rect_filled(
            Rect::from_min_max(pos2(t.left(), t.bottom() - 13.0), t.max),
            CornerRadius::same(5),
            pal.bg_control,
        );
    }
    let bar = Rect::from_min_max(
        pos2(win.left() + 5.0, win.bottom() - 21.0),
        win.max - vec2(5.0, 5.0),
    );
    p.rect_filled(bar, CornerRadius::same(5), pal.bg_surface);
    p.circle_filled(bar.center(), 5.5, pal.accent);
    p.rect_stroke(
        win,
        CornerRadius::same(9),
        Stroke::new(1.0_f32, pal.border_subtle),
        egui::StrokeKind::Inside,
    );

    let left = card.left() + 12.0;
    p.galley(
        pos2(left, win.bottom() + 8.0),
        trunc_galley_font(
            ui,
            id.label(),
            semibold(13.0),
            tk.text_primary,
            width - 24.0,
        ),
        tk.text_primary,
    );
    p.galley(
        pos2(left, win.bottom() + 25.0),
        trunc_galley(ui, id.description(), 11.0, tk.text_secondary, width - 24.0),
        tk.text_secondary,
    );
    for (k, c) in [
        pal.bg_base,
        pal.bg_surface,
        pal.bg_control,
        pal.text_secondary,
        pal.accent,
    ]
    .into_iter()
    .enumerate()
    {
        let c_pos = pos2(left + 7.0 + 18.0 * k as f32, card.bottom() - 15.0);
        p.circle_filled(c_pos, 7.0, c);
        p.circle_stroke(c_pos, 7.0, Stroke::new(1.0_f32, tk.wash(0.35)));
    }

    let (ring_w, ring) = if active {
        (2.0_f32, tk.accent_text)
    } else {
        (
            1.0,
            lerp_color(tk.border_subtle, tk.text_secondary, hover * 0.6),
        )
    };
    p.rect_stroke(
        card,
        CornerRadius::same(R_CARD),
        Stroke::new(ring_w, ring),
        egui::StrokeKind::Inside,
    );
    if active {
        let badge =
            Rect::from_center_size(card.right_bottom() - vec2(17.0, 15.0), Vec2::splat(18.0));
        p.circle_filled(badge.center(), 9.0, tk.accent);
        paint_icon(p, badge.shrink(4.0), Icon::Check, tk.on_accent);
    }
    if resp.has_focus() {
        paint_focus_ring(p, card, r);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

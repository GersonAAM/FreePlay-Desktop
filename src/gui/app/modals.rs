use super::*;

impl FreePlayGui {
    pub(super) fn render_modals(&mut self, ctx: &egui::Context) {
        let open = self.import_modal.is_some()
            || self.new_playlist_modal.is_some()
            || self.rename_playlist_modal.is_some()
            || self.delete_song_modal.is_some()
            || self.delete_playlist_modal.is_some()
            || self.save_modal_track.is_some();
        let veil = ctx.animate_bool_with_time(egui::Id::new("modal_veil"), open, theme::MOTION);
        if veil > 0.0 {
            // Atenua la app bajo el modal sin interceptar los clics.
            ctx.layer_painter(egui::LayerId::background()).rect_filled(
                ctx.content_rect(),
                0.0,
                Color32::from_black_alpha((120.0 * veil) as u8),
            );
        }

        if let Some(mut modal) = self.import_modal.take() {
            let mut keep = true;
            let mut submit = false;
            modal_window(ctx, "Importar playlist", |ui| {
                ui.set_width(440.0);
                ui.label(
                        RichText::new(
                            "Trae tus playlists de Spotify, YouTube Music o Apple Music sin iniciar sesión, \
                             o pega un código de FreePlay que te hayan compartido.",
                        )
                            .color(theme().text_secondary)
                            .size(13.0),
                    );
                ui.add_space(10.0);
                import_step(ui, 1, "Abre la playlist en su aplicación", &[]);
                import_step(
                    ui,
                    2,
                    "Hazla pública",
                    &[
                        "Spotify: menú «•••» de la playlist → «Hacer pública» (o «Añadir al perfil»).",
                        "YouTube Music: Editar playlist → Privacidad: «Pública» o «No listada».",
                        "Apple Music: menú «•••» → «Mostrar en mi perfil y en búsquedas».",
                    ],
                );
                import_step(
                    ui,
                    3,
                    "Copia el enlace",
                    &["Toca Compartir → «Copiar enlace»."],
                );
                import_step(
                        ui,
                        4,
                        "Pega el enlace aquí",
                        &["¿Te compartieron un código «freeplay:…»? Pégalo aquí; no necesita conexión."],
                    );
                ui.add_space(4.0);
                let resp = ui.add(text_field(
                    &mut modal.url,
                    "https://open.spotify.com/playlist/... o freeplay:...",
                ));
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }
                let source = importer::detect_source(&modal.url);
                let (hint, hint_col) = match source {
                    Some(src) => (format!("Detectado: {}", src.label()), theme().success),
                    None if modal.url.trim().is_empty() => (String::new(), theme().text_muted),
                    None => ("Enlace no reconocido".to_string(), theme().danger),
                };
                if !hint.is_empty() {
                    ui.label(RichText::new(hint).color(hint_col).size(12.0));
                }
                ui.add_space(6.0);
                ui.add(text_field(
                    &mut modal.name,
                    "Nombre (opcional, se usa el original)",
                ));
                ui.add_space(6.0);
                ui.label(
                        RichText::new(
                            "Las canciones de Spotify y Apple Music se buscan en YouTube en segundo plano. \
                             Spotify solo comparte las primeras 100 canciones sin iniciar sesión.",
                        )
                        .color(theme().text_muted)
                        .size(11.5),
                    );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let btn = TactileButton::new("Importar", ButtonKind::Primary);
                    if ui.add_enabled(source.is_some(), btn).clicked() {
                        submit = true;
                    }
                    if ui
                        .add(TactileButton::new("Cancelar", ButtonKind::Ghost))
                        .clicked()
                    {
                        keep = false;
                    }
                });
            });
            if submit && importer::detect_source(&modal.url).is_some() {
                self.start_playlist_import(modal.url, modal.name);
            } else if keep {
                self.import_modal = Some(modal);
            }
        }

        if let Some(mut modal) = self.new_playlist_modal.take() {
            let mut keep = true;
            modal_window(ctx, "Nueva playlist", |ui| {
                let resp = ui.add(text_field(&mut modal.name, "Nombre de la playlist"));
                if modal.focus_pending {
                    resp.request_focus();
                    modal.focus_pending = false;
                }
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if (primary_button(ui, "Crear").clicked() || enter)
                        && !modal.name.trim().is_empty()
                    {
                        match self.db.create_playlist(&modal.name) {
                            Ok(pl) => {
                                self.refresh_playlists();
                                self.notify(
                                    &format!("Playlist '{}' creada", pl.nombre),
                                    theme().success,
                                );
                                keep = false;
                            }
                            Err(e) => self.notify(
                                &playlist_name_error(&e, modal.name.trim()),
                                theme().danger,
                            ),
                        }
                    }
                    if ui
                        .add(TactileButton::new("Cancelar", ButtonKind::Ghost))
                        .clicked()
                    {
                        keep = false;
                    }
                });
            });
            if keep {
                self.new_playlist_modal = Some(modal);
            }
        }

        if let Some(mut modal) = self.rename_playlist_modal.take() {
            let mut keep = true;
            let pl_id = modal.playlist_id.unwrap_or_default();
            modal_window(ctx, "Editar playlist", |ui| {
                let resp = ui.add(text_field(&mut modal.name, "Nombre de la playlist"));
                if modal.focus_pending {
                    resp.request_focus();
                    modal.focus_pending = false;
                }
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if (primary_button(ui, "Guardar").clicked() || enter)
                        && !modal.name.trim().is_empty()
                    {
                        match self.db.rename_playlist(pl_id, &modal.name) {
                            Ok(new_name) => {
                                if self.active_playlist_id == Some(pl_id) {
                                    self.active_playlist_name = new_name.clone();
                                }
                                self.refresh_playlists();
                                self.notify(
                                    &format!("Playlist renombrada a '{new_name}'"),
                                    theme().success,
                                );
                                keep = false;
                            }
                            Err(e) => self.notify(
                                &playlist_name_error(&e, modal.name.trim()),
                                theme().danger,
                            ),
                        }
                    }
                    if ui
                        .add(TactileButton::new("Cancelar", ButtonKind::Ghost))
                        .clicked()
                    {
                        keep = false;
                    }
                });
            });
            if keep {
                self.rename_playlist_modal = Some(modal);
            }
        }

        if let Some(track) = self.delete_song_modal.take() {
            let mut keep = true;
            modal_window(ctx, "Eliminar de la biblioteca", |ui| {
                ui.label(bold(
                    format!("¿Eliminar «{}» de tu biblioteca?", track.titulo),
                    14.0,
                ));
                ui.label(
                    RichText::new(
                        "También se quitará de todas tus playlists y se borrará su descarga.",
                    )
                    .size(12.0)
                    .color(theme().text_muted),
                );
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(TactileButton::new("Eliminar", ButtonKind::Danger))
                        .clicked()
                    {
                        self.delete_song_from_library(&track);
                        keep = false;
                    }
                    if ui
                        .add(TactileButton::new("Cancelar", ButtonKind::Ghost))
                        .clicked()
                    {
                        keep = false;
                    }
                });
            });
            if keep {
                self.delete_song_modal = Some(track);
            }
        }

        if let Some(pl) = self.delete_playlist_modal.take() {
            let mut keep = true;
            modal_window(ctx, "Eliminar playlist", |ui| {
                ui.label(bold(
                    format!("¿Eliminar la playlist «{}»?", pl.nombre),
                    14.0,
                ));
                ui.label(
                    RichText::new("Las canciones seguirán disponibles en tu Biblioteca.")
                        .size(12.0)
                        .color(theme().text_muted),
                );
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(TactileButton::new("Eliminar", ButtonKind::Danger))
                        .clicked()
                    {
                        self.forget_custom_cover(&CoverTarget::Playlist(pl.id));
                        match self.db.delete_playlist(pl.id) {
                            Ok(()) => {
                                if let Some(task) = self.downloading_playlists.remove(&pl.id) {
                                    task.abort();
                                }
                                if self.active_view == ViewKind::Playlist
                                    && self.active_playlist_id == Some(pl.id)
                                {
                                    self.active_playlist_name.clear();
                                    self.load_home();
                                }
                                self.refresh_playlists();
                                self.notify(
                                    &format!("Playlist '{}' eliminada", pl.nombre),
                                    theme().info,
                                );
                            }
                            Err(e) => {
                                self.notify(&format!("No se pudo eliminar: {e}"), theme().danger)
                            }
                        }
                        keep = false;
                    }
                    if ui
                        .add(TactileButton::new("Cancelar", ButtonKind::Ghost))
                        .clicked()
                    {
                        keep = false;
                    }
                });
            });
            if keep {
                self.delete_playlist_modal = Some(pl);
            }
        }

        if let Some(track) = self.save_modal_track.clone() {
            let mut close = false;
            let mut saved_to: Option<Option<i64>> = None;
            modal_window(ctx, "Guardar canción", |ui| {
                let art = self.cover_for(&track, 44.0);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(44.0), Sense::hover());
                    paint_cover(ui, r, art.as_ref(), 8, &track.titulo);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.add_space(3.0);
                        ui.add(egui::Label::new(bold(&track.titulo, 14.0)).truncate());
                        ui.add(
                            egui::Label::new(
                                RichText::new(&track.canal)
                                    .size(12.0)
                                    .color(theme().text_secondary),
                            )
                            .truncate(),
                        );
                    });
                });
                ui.add_space(10.0);
                let row = |ui: &mut egui::Ui, text: &str, icon| {
                    let size = vec2(ui.available_width(), 36.0);
                    ui.add(
                        TactileButton::new(text, ButtonKind::Secondary)
                            .icon(icon)
                            .min_size(size),
                    )
                };
                if row(ui, "Solo en Biblioteca", Icon::Library).clicked() {
                    match self.db.upsert_song(&track) {
                        Ok(_) => {
                            self.notify("Guardada en Biblioteca", theme().success);
                            saved_to = Some(None);
                            close = true;
                        }
                        Err(e) => self.save_modal_error = Some(format!("No se pudo guardar: {e}")),
                    }
                }
                let playlists = self.playlists.clone();
                ui.add_space(6.0);
                section_label(ui, "Playlists");
                // Con muchas playlists la lista se desplaza dentro del modal.
                let mut picked = None;
                egui::ScrollArea::vertical()
                    .id_salt("save_modal_playlists")
                    .max_height(236.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for pl in playlists.iter() {
                            if row(ui, &elide(&pl.nombre, 38), Icon::Queue).clicked() {
                                picked = Some(pl.id);
                            }
                        }
                    });
                for pl in playlists.iter() {
                    if picked == Some(pl.id) {
                        match self.db.add_song_to_playlist(pl.id, &track) {
                            Ok(added) => {
                                let msg = if added {
                                    format!("Guardada en '{}'", pl.nombre)
                                } else {
                                    format!("Ya estaba en '{}'", pl.nombre)
                                };
                                self.notify(&msg, theme().success);
                                saved_to = Some(Some(pl.id));
                                close = true;
                            }
                            Err(e) => {
                                self.save_modal_error = Some(format!("No se pudo guardar: {e}"))
                            }
                        }
                    }
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add(
                        text_field(&mut self.save_modal_new_pl, "Nueva playlist")
                            .desired_width(200.0),
                    );
                    if primary_button(ui, "Crear y guardar").clicked()
                        && !self.save_modal_new_pl.trim().is_empty()
                    {
                        let name = self.save_modal_new_pl.trim().to_string();
                        match self.db.create_playlist(&name) {
                            Ok(pl) => match self.db.add_song_to_playlist(pl.id, &track) {
                                Ok(_) => {
                                    self.notify(
                                        &format!("Guardada en '{}'", pl.nombre),
                                        theme().success,
                                    );
                                    saved_to = Some(Some(pl.id));
                                    close = true;
                                }
                                Err(e) => {
                                    self.save_modal_error = Some(format!(
                                        "Playlist creada, pero no se pudo guardar la canción: {e}"
                                    ))
                                }
                            },
                            Err(e) => self.save_modal_error = Some(playlist_name_error(&e, &name)),
                        }
                        self.refresh_playlists();
                    }
                });
                if let Some(err) = &self.save_modal_error {
                    ui.label(RichText::new(err).color(theme().danger).size(12.0));
                }
                if ui
                    .add(TactileButton::new("Cancelar", ButtonKind::Ghost))
                    .clicked()
                {
                    close = true;
                }
            });
            if let Some(target) = saved_to {
                self.apply_feedback(&track.youtube_id, ListenEvent::LikeOrReplay);
                self.refresh_playlists();
                self.refresh_visible_collection(target);
            }
            if close {
                self.save_modal_track = None;
                self.save_modal_error = None;
            }
        }
    }

    pub(super) fn render_toast(&self, ctx: &egui::Context) {
        let Some((msg, col, _)) = &self.status_banner else {
            return;
        };
        egui::Area::new(egui::Id::new("status_toast"))
            .anchor(
                Align2::RIGHT_BOTTOM,
                vec2(-24.0, -(PLAYER_BAR_H + GUTTER * 2.0)),
            )
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme().bg_overlay)
                    .corner_radius(CornerRadius::same(R_CARD))
                    .inner_margin(egui::Margin::symmetric(16, 12))
                    .stroke(Stroke::new(1.0_f32, theme().border_subtle))
                    .shadow(theme().popup_shadow())
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                            ui.painter().circle_filled(r.center(), 4.0, *col);
                            ui.label(RichText::new(msg).color(theme().text_primary).size(13.0));
                        });
                    });
            });
    }
}

/// Ventana modal centrada con titulo propio.
fn modal_window(ctx: &egui::Context, title: &str, content: impl FnOnce(&mut egui::Ui)) {
    egui::Window::new(title)
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(bold(title, 18.0));
            ui.add_space(8.0);
            content(ui);
        });
}

/// Recorta un nombre largo a `max` caracteres.
fn elide(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max - 1).collect();
    format!("{}…", cut.trim_end())
}

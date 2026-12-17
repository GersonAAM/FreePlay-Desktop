use super::*;

impl FreePlayGui {
    pub(super) fn render_modals(&mut self, ctx: &egui::Context) {
        if let Some(mut modal) = self.import_modal.take() {
            let mut keep = true;
            let mut submit = false;
            egui::Window::new("Importar playlist")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.set_width(440.0);
                    ui.label(
                        RichText::new(
                            "Trae tus playlists de Spotify, YouTube Music o Apple Music sin iniciar sesión, \
                             o pega un código de FreePlay que te hayan compartido.",
                        )
                            .color(TEXT_SECONDARY)
                            .size(13.0),
                    );
                    ui.add_space(10.0);
                    import_step(ui, 1, "Abre la playlist en su aplicación", &[]);
                    import_step(
                        ui,
                        2,
                        "Hazla pública",
                        &[
                            "Spotify: menú ⋯ de la playlist → «Hacer pública» (o «Añadir al perfil»).",
                            "YouTube Music: Editar playlist → Privacidad: «Pública» o «No listada».",
                            "Apple Music: menú ⋯ → «Mostrar en mi perfil y en búsquedas».",
                        ],
                    );
                    import_step(ui, 3, "Copia el enlace", &["Toca Compartir → «Copiar enlace»."]);
                    import_step(
                        ui,
                        4,
                        "Pega el enlace aquí",
                        &["¿Te compartieron un código «freeplay:…»? Pégalo aquí; no necesita conexión."],
                    );
                    ui.add_space(4.0);
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut modal.url)
                            .hint_text("https://open.spotify.com/playlist/... o freeplay:...")
                            .desired_width(f32::INFINITY),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        submit = true;
                    }
                    let source = importer::detect_source(&modal.url);
                    let (hint, hint_col) = match source {
                        Some(src) => (format!("Detectado: {}", src.label()), ACCENT_GREEN),
                        None if modal.url.trim().is_empty() => (String::new(), TEXT_MUTED),
                        None => ("Enlace no reconocido".to_string(), ACCENT_RED),
                    };
                    if !hint.is_empty() {
                        ui.label(RichText::new(hint).color(hint_col).size(12.0));
                    }
                    ui.add_space(6.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut modal.name)
                            .hint_text("Nombre (opcional, se usa el original)")
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "Las canciones de Spotify y Apple Music se buscan en YouTube en segundo plano. \
                             Spotify solo comparte las primeras 100 canciones sin iniciar sesión.",
                        )
                        .color(TEXT_MUTED)
                        .size(11.5),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let btn = egui::Button::new(RichText::new("Importar").color(Color32::WHITE).strong())
                            .fill(ACCENT_PRIMARY)
                            .corner_radius(CornerRadius::same(14));
                        if ui.add_enabled(source.is_some(), btn).clicked() {
                            submit = true;
                        }
                        if ui.button("Cancelar").clicked() {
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
            egui::Window::new("Nueva playlist")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut modal.name)
                            .hint_text("Nombre de la playlist")
                            .desired_width(260.0),
                    );
                    if modal.focus_pending {
                        resp.request_focus();
                        modal.focus_pending = false;
                    }
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if (ui.button("Crear").clicked() || enter) && !modal.name.trim().is_empty()
                        {
                            match self.db.create_playlist(&modal.name) {
                                Ok(pl) => {
                                    self.refresh_playlists();
                                    self.notify(
                                        &format!("Playlist '{}' creada", pl.nombre),
                                        ACCENT_GREEN,
                                    );
                                    keep = false;
                                }
                                Err(e) => self.notify(
                                    &playlist_name_error(&e, modal.name.trim()),
                                    ACCENT_RED,
                                ),
                            }
                        }
                        if ui.button("Cancelar").clicked() {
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
            egui::Window::new("Editar playlist")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut modal.name)
                            .hint_text("Nombre de la playlist")
                            .desired_width(260.0),
                    );
                    if modal.focus_pending {
                        resp.request_focus();
                        modal.focus_pending = false;
                    }
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if (ui.button("Guardar").clicked() || enter)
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
                                        ACCENT_GREEN,
                                    );
                                    keep = false;
                                }
                                Err(e) => self.notify(
                                    &playlist_name_error(&e, modal.name.trim()),
                                    ACCENT_RED,
                                ),
                            }
                        }
                        if ui.button("Cancelar").clicked() {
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
            egui::Window::new("Eliminar de la biblioteca")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new(format!("¿Eliminar «{}» de tu biblioteca?", track.titulo))
                            .strong(),
                    );
                    ui.label(
                        RichText::new(
                            "También se quitará de todas tus playlists y se borrará su descarga.",
                        )
                        .size(12.0)
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(RichText::new("Eliminar").color(ACCENT_RED))
                            .clicked()
                        {
                            self.delete_song_from_library(&track);
                            keep = false;
                        }
                        if ui.button("Cancelar").clicked() {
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
            egui::Window::new("Eliminar playlist")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new(format!("¿Eliminar la playlist «{}»?", pl.nombre)).strong(),
                    );
                    ui.label(
                        RichText::new("Las canciones seguirán disponibles en tu Biblioteca.")
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(RichText::new("Eliminar").color(ACCENT_RED))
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
                                        ACCENT_CYAN,
                                    );
                                }
                                Err(e) => {
                                    self.notify(&format!("No se pudo eliminar: {e}"), ACCENT_RED)
                                }
                            }
                            keep = false;
                        }
                        if ui.button("Cancelar").clicked() {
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
            egui::Window::new("Guardar canción")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(RichText::new(&track.titulo).strong());
                    ui.separator();
                    if ui.button("Solo en Biblioteca").clicked() {
                        match self.db.upsert_song(&track) {
                            Ok(_) => {
                                self.notify("Guardada en Biblioteca", ACCENT_GREEN);
                                saved_to = Some(None);
                                close = true;
                            }
                            Err(e) => {
                                self.save_modal_error = Some(format!("No se pudo guardar: {e}"))
                            }
                        }
                    }
                    let playlists = self.playlists.clone();
                    for pl in playlists.iter() {
                        if ui.button(&pl.nombre).clicked() {
                            match self.db.add_song_to_playlist(pl.id, &track) {
                                Ok(added) => {
                                    let msg = if added {
                                        format!("Guardada en '{}'", pl.nombre)
                                    } else {
                                        format!("Ya estaba en '{}'", pl.nombre)
                                    };
                                    self.notify(&msg, ACCENT_GREEN);
                                    saved_to = Some(Some(pl.id));
                                    close = true;
                                }
                                Err(e) => {
                                    self.save_modal_error = Some(format!("No se pudo guardar: {e}"))
                                }
                            }
                        }
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.text_edit_singleline(&mut self.save_modal_new_pl);
                        if ui.button("Crear y Guardar").clicked()
                            && !self.save_modal_new_pl.trim().is_empty()
                        {
                            let name = self.save_modal_new_pl.trim().to_string();
                            match self.db.create_playlist(&name) {
                                Ok(pl) => match self.db.add_song_to_playlist(pl.id, &track) {
                                    Ok(_) => {
                                        self.notify(
                                            &format!("Guardada en '{}'", pl.nombre),
                                            ACCENT_GREEN,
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
                                Err(e) => {
                                    self.save_modal_error = Some(playlist_name_error(&e, &name))
                                }
                            }
                            self.refresh_playlists();
                        }
                    });
                    if let Some(err) = &self.save_modal_error {
                        ui.label(RichText::new(err).color(ACCENT_RED).size(12.0));
                    }
                    if ui.button("Cancelar").clicked() {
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
            .anchor(Align2::RIGHT_BOTTOM, vec2(-24.0, -108.0))
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(BG_ELEVATED)
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(14, 10))
                    .stroke(Stroke::new(1.0_f32, col.gamma_multiply(0.6)))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 6],
                        blur: 18,
                        spread: 0,
                        color: Color32::from_black_alpha(140),
                    })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                            ui.painter().circle_filled(r.center(), 4.0, *col);
                            ui.label(RichText::new(msg).color(TEXT_PRIMARY).size(13.0));
                        });
                    });
            });
    }
}

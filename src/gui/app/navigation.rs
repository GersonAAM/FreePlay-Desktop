use super::*;

impl FreePlayGui {
    pub(super) fn open_settings(&mut self) {
        if self.active_view == ViewKind::Lyrics {
            self.view_before_immersive = ViewKind::Settings;
        }
        self.active_view = ViewKind::Settings;
        self.reload_settings_lists();
    }

    pub(super) fn open_now_playing(&mut self) {
        if self.active_view != ViewKind::Lyrics {
            self.view_before_immersive = self.active_view;
        }
        self.active_view = ViewKind::Lyrics;
    }

    pub(super) fn close_now_playing(&mut self) {
        let back = match self.view_before_immersive {
            ViewKind::Lyrics => ViewKind::Explore,
            v => v,
        };
        self.active_view = back;
        if back == ViewKind::Queue {
            self.load_queue();
        }
    }

    /// Prepara una cola fija en segundo plano y la reproduce al terminar, salvo
    /// que entretanto empiece otra cancion.
    fn load_queue_and_play(
        &mut self,
        load: impl FnOnce(&MusicDatabase) -> Option<(Vec<Track>, usize)> + Send + 'static,
    ) {
        self.queue_token += 1;
        let token = self.queue_token;
        let (db, tx) = (self.db.clone(), self.tx.clone());
        self.rt.spawn_blocking(move || {
            let Some((mut tracks, index)) = load(&db) else {
                return;
            };
            if index >= tracks.len() {
                return;
            }
            let _ = db.hydrate_local_paths(&mut tracks);
            let _ = tx.send(GuiEvent::QueueLoaded {
                token,
                tracks,
                index,
            });
        });
    }

    /// Reproduce `tracks` empezando por `index`, como cola fija.
    pub(super) fn play_tracks_at(&mut self, tracks: Vec<Track>, index: usize) {
        self.load_queue_and_play(move |_| Some((tracks, index)));
    }

    pub(super) fn play_playlist(&mut self, playlist_id: i64) {
        self.load_queue_and_play(move |db| Some((db.get_playlist_songs(playlist_id, "").ok()?, 0)));
    }

    /// Reproduce la biblioteca completa empezando por la cancion indicada.
    pub(super) fn play_library_from(&mut self, youtube_id: String) {
        self.load_queue_and_play(move |db| {
            let tracks = db.get_all_songs("").ok()?;
            let index = tracks.iter().position(|t| t.youtube_id == youtube_id)?;
            Some((tracks, index))
        });
    }

    /// Pide en segundo plano lo nuevo de tus artistas. Sin `force` solo se
    /// consulta YouTube si lo guardado es viejo o tus artistas cambiaron.
    pub(super) fn refresh_home(&mut self, force: bool) {
        if self.home_loading || net::is_offline() {
            return;
        }
        if !force
            && self
                .home_checked_at
                .is_some_and(|t| t.elapsed() < HOME_RECHECK)
        {
            return;
        }
        self.home_checked_at = Some(Instant::now());
        self.home_loading = true;
        let (yt, db, tx) = (self.yt.clone(), self.db.clone(), self.tx.clone());
        let prev = self.home_feed.clone();
        self.rt.spawn(async move {
            let keys = db_task(&db, |db| {
                let stats = db.listening_stats(5000).unwrap_or_default();
                let library = db.get_all_songs("").unwrap_or_default();
                home::top_artists(&stats, &library, home::HOME_ARTISTS)
            })
            .await
            .unwrap_or_default();
            let now = unix_now();
            if keys.is_empty() || (!force && !prev.is_stale(&keys, now)) {
                let _ = tx.send(GuiEvent::HomeFeedDone(None));
                return;
            }
            let feed = home::build_feed(&yt, keys, prev.channels.clone(), now).await;
            // Sin resultados suele ser un fallo de red: se conserva lo anterior.
            if feed.is_empty() && !prev.is_empty() {
                let _ = tx.send(GuiEvent::HomeFeedDone(None));
                return;
            }
            let saved = db_task(&db, move |db| {
                feed.save(&db.home_feed_path());
                Box::new(feed)
            })
            .await;
            let _ = tx.send(GuiEvent::HomeFeedDone(saved));
        });
    }

    pub(super) fn open_album(&mut self, album: HomeAlbum) {
        let tracks = album.tracks.clone();
        self.set_displayed_tracks(tracks.clone());
        // Se muestra ya; las descargas disponibles se marcan al terminar.
        self.load_tracks(true, move |_| tracks);
        self.active_album = Some(album);
        self.active_view = ViewKind::Album;
        self.active_playlist_id = None;
        self.active_playlist_name.clear();
    }

    /// Guarda el album abierto como playlist. Si ya existe una con su nombre,
    /// la abre en lugar de duplicarla.
    pub(super) fn save_album_as_playlist(&mut self) {
        let Some(album) = self.active_album.clone() else {
            return;
        };
        let name = album.title.trim().to_string();
        if let Some(pl) = self
            .playlists
            .iter()
            .find(|p| p.nombre.eq_ignore_ascii_case(&name))
            .cloned()
        {
            self.notify(
                &format!("Ya tienes una playlist llamada '{}'", pl.nombre),
                ACCENT_CYAN,
            );
            self.load_playlist(&pl, "");
            return;
        }
        let pl = match self.db.create_playlist(&name) {
            Ok(pl) => pl,
            Err(e) => {
                self.notify(&playlist_name_error(&e, &name), ACCENT_RED);
                return;
            }
        };
        let added = match self.db.add_songs_to_playlist(pl.id, &album.tracks) {
            Ok(added) => added,
            Err(e) => {
                self.refresh_playlists();
                self.notify(
                    &format!("No se pudieron guardar las canciones: {e}"),
                    ACCENT_RED,
                );
                return;
            }
        };
        self.refresh_playlists();
        self.notify(
            &format!("'{}' guardado como playlist · {added} canciones", pl.nombre),
            ACCENT_GREEN,
        );
    }

    pub(super) fn play_tracks_from_start(&mut self, tracks: Vec<Track>) {
        if tracks.is_empty() {
            return;
        }
        self.begin_radio_session(false);
        if let Some(chosen) = self.player.set_queue_and_select(tracks, 0) {
            self.start_playback(chosen, 0.0);
        }
    }

    pub(super) fn run_search(&mut self) {
        let q = self.search_input.clone();
        match self.search_mode {
            SearchMode::Youtube => self.trigger_youtube_search(q),
            SearchMode::Local => {
                if let Some(pl_id) = self
                    .active_playlist_id
                    .filter(|_| self.active_view == ViewKind::Playlist)
                {
                    if let Some(pl) = self.db.get_playlist(pl_id).ok().flatten() {
                        self.load_playlist(&pl, &q);
                    }
                } else {
                    self.load_library(&q);
                }
            }
        }
    }

    pub(super) fn apply_row_action(&mut self, action: RowAction) {
        match action {
            RowAction::Play(i) => self.play_track_at_row(i),
            RowAction::Enqueue(tr) => {
                let (ahead, started) = self.player.enqueue_user(tr.clone());
                if started {
                    self.start_playback(tr, 0.0);
                } else {
                    self.notify(&format!("Encolada (#{ahead}): {}", tr.titulo), ACCENT_CYAN);
                }
                if self.active_view == ViewKind::Queue {
                    self.load_queue();
                }
            }
            RowAction::Dislike(tr) => {
                self.apply_feedback(&tr.youtube_id, ListenEvent::Dislike);
                self.rec_scores.remove(&tr.youtube_id);
                let is_current = self
                    .player
                    .current_track()
                    .is_some_and(|c| c.youtube_id == tr.youtube_id);
                if is_current {
                    // Se quita de la cola para que no vuelva a sonar con "repetir cola".
                    self.close_listening();
                    let removed = self
                        .player
                        .current_index()
                        .map(|idx| self.player.remove_from_queue(idx));
                    match removed {
                        Some((_, Some(next))) => {
                            self.start_playback(next, 0.0);
                            self.maybe_replenish_radio();
                        }
                        Some((_, None)) => self.continue_with_radio(),
                        None => self.next_track(),
                    }
                    if self.active_view == ViewKind::Queue {
                        self.load_queue();
                    }
                } else {
                    let after = self.player.current_index().map(|i| i + 1).unwrap_or(0);
                    if let Some(idx) = self
                        .player
                        .queue()
                        .iter()
                        .enumerate()
                        .skip(after)
                        .find(|(_, t)| t.youtube_id == tr.youtube_id)
                        .map(|(i, _)| i)
                    {
                        self.player.remove_from_queue(idx);
                    }
                    if self.active_view == ViewKind::Queue {
                        self.load_queue();
                    }
                }
                self.notify("No volveremos a priorizar canciones así", ACCENT_CYAN);
            }
            RowAction::Save(tr) => self.open_save_modal(tr),
            RowAction::DeleteFromLibrary(tr) => {
                self.delete_song_modal = Some(tr);
            }
            RowAction::ChangeCover(tr) => self.pick_cover(CoverTarget::Song(tr)),
            RowAction::ResetCover(tr) => self.reset_cover(CoverTarget::Song(tr)),
            RowAction::RemoveFromPlaylist(song_id) => {
                if let Some(pl_id) = self.active_playlist_id {
                    if self.db.remove_song_from_playlist(pl_id, song_id).is_ok() {
                        self.refresh_playlists();
                        if let Some(pl) = self.db.get_playlist(pl_id).ok().flatten() {
                            self.load_playlist(&pl, "");
                        }
                        self.notify("Quitada de la playlist", ACCENT_CYAN);
                    }
                }
            }
        }
    }

    /// Abre el dialogo para guardar una cancion en la biblioteca o una playlist.
    pub(super) fn open_save_modal(&mut self, tr: Track) {
        self.save_modal_track = Some(tr);
        self.save_modal_new_pl.clear();
        self.save_modal_error = None;
    }

    pub(super) fn show_playlist_context_menu(
        &self,
        resp: &egui::Response,
        pl: &Playlist,
        actions: &mut Vec<PlaylistAction>,
    ) {
        let has_custom = self.has_custom_cover(&CoverTarget::Playlist(pl.id));
        resp.context_menu(|ui| {
            if ui.button("Reproducir").clicked() {
                actions.push(PlaylistAction::Play(pl.id));
                ui.close();
            }
            ui.separator();
            if ui.button("Cambiar portada…").clicked() {
                actions.push(PlaylistAction::ChangeCover(pl.id));
                ui.close();
            }
            if has_custom && ui.button("Restaurar portada").clicked() {
                actions.push(PlaylistAction::ResetCover(pl.id));
                ui.close();
            }
            ui.separator();
            let pin_label = if pl.pinned { "Desfijar" } else { "Fijar" };
            if ui.button(pin_label).clicked() {
                actions.push(PlaylistAction::TogglePin(pl.id, !pl.pinned));
                ui.close();
            }
            if ui.button("Editar nombre…").clicked() {
                actions.push(PlaylistAction::Rename(pl.id, pl.nombre.clone()));
                ui.close();
            }
            if ui
                .button("Compartir (copiar código)")
                .on_hover_text(
                    "Copia un código con las canciones para pegarlo en «Importar playlist»",
                )
                .clicked()
            {
                actions.push(PlaylistAction::Share(pl.id));
                ui.close();
            }
            ui.separator();
            if ui
                .button(RichText::new("Eliminar playlist…").color(ACCENT_RED))
                .clicked()
            {
                actions.push(PlaylistAction::Delete(pl.clone()));
                ui.close();
            }
        });
    }

    /// Copia al portapapeles el codigo para compartir la playlist.
    pub(super) fn share_playlist(&mut self, playlist_id: i64) {
        let Some(pl) = self.db.get_playlist(playlist_id).ok().flatten() else {
            return;
        };
        let tracks = self
            .db
            .get_playlist_songs(playlist_id, "")
            .unwrap_or_default();
        match share::encode(&pl.nombre, &tracks) {
            Ok(code) => {
                if let Some(ctx) = self.ui_ctx.get() {
                    ctx.copy_text(code);
                }
                self.notify(
                    &format!(
                        "Código de «{}» copiado: pégalo en «Importar playlist»",
                        pl.nombre
                    ),
                    ACCENT_GREEN,
                );
            }
            Err(e) => self.notify(&format!("No se pudo compartir: {e}"), ACCENT_RED),
        }
    }

    pub(super) fn apply_playlist_actions(&mut self, actions: Vec<PlaylistAction>) {
        for action in actions {
            match action {
                PlaylistAction::Play(id) => self.play_playlist(id),
                PlaylistAction::ChangeCover(id) => self.pick_cover(CoverTarget::Playlist(id)),
                PlaylistAction::ResetCover(id) => self.reset_cover(CoverTarget::Playlist(id)),
                PlaylistAction::TogglePin(id, pinned) => {
                    match self.db.set_playlist_pinned(id, pinned) {
                        Ok(()) => {
                            self.refresh_playlists();
                            self.notify(
                                if pinned {
                                    "Playlist fijada"
                                } else {
                                    "Playlist desfijada"
                                },
                                ACCENT_CYAN,
                            );
                        }
                        Err(e) => self.notify(&format!("No se pudo fijar: {e}"), ACCENT_RED),
                    }
                }
                PlaylistAction::Rename(id, name) => {
                    self.rename_playlist_modal = Some(NameModal {
                        playlist_id: Some(id),
                        name,
                        focus_pending: true,
                    });
                }
                PlaylistAction::Share(id) => self.share_playlist(id),
                PlaylistAction::Delete(pl) => {
                    self.delete_playlist_modal = Some(pl);
                }
            }
        }
    }
}

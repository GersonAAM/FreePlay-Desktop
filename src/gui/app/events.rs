use super::*;

impl FreePlayGui {
    pub(super) fn process_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                GuiEvent::MediaControl(cmd) => self.handle_media_control(cmd),
                #[cfg(unix)]
                GuiEvent::Ipc { req, reply } => self.handle_ipc(req, reply),
                #[cfg(unix)]
                GuiEvent::IpcFound {
                    tracks,
                    enqueue,
                    mode,
                    query,
                    source,
                    reply,
                } => self.ipc_found(tracks, enqueue, mode, query, source, reply),
                GuiEvent::Tray(cmd) => self.handle_tray_command(cmd),
                GuiEvent::MemoryCleaned { before, after } => self.memory_cleaned(before, after),
                GuiEvent::PaletteSongs { token, tracks } => {
                    self.palette_songs_loaded(token, tracks)
                }
                GuiEvent::TracksLoaded { token, tracks } => {
                    // La vista cambio mientras se leia: ese resultado ya no aplica.
                    if token == self.tracks_token {
                        self.tracks_loading = false;
                        self.displayed_tracks = tracks;
                    }
                }
                GuiEvent::QueueLoaded {
                    token,
                    tracks,
                    index,
                } => {
                    if token == self.queue_token {
                        self.begin_radio_session(false);
                        if let Some(chosen) = self.player.set_queue_and_select(tracks, index) {
                            self.start_playback(chosen, 0.0);
                        }
                        if self.active_view == ViewKind::Queue {
                            self.load_queue();
                        }
                    }
                }
                GuiEvent::OfflineSongsLoaded(songs) => self.settings_offline_songs = songs,
                GuiEvent::HomeFeedDone(feed) => {
                    self.home_loading = false;
                    if let Some(feed) = feed {
                        self.home_feed = Arc::new(*feed);
                    }
                }
                GuiEvent::PlaybackFailed { track, message } => {
                    self.handle_playback_failure(track, message);
                    if self.active_view == ViewKind::Queue {
                        self.load_queue();
                    }
                }
                GuiEvent::EngineLost { resume } => {
                    if resume && self.player.has_pending_resume() {
                        self.notify(
                            "El motor de audio se cerró: reanudando la canción",
                            ACCENT_CYAN,
                        );
                        self.toggle_pause_or_resume();
                    } else {
                        self.notify(
                            "El motor de audio se cerró: pulsa reproducir para continuar",
                            ACCENT_RED,
                        );
                    }
                }
                GuiEvent::TrackFinished => {
                    self.close_listening();
                    if let Some(nxt) = self.player.step_next(false) {
                        self.start_playback(nxt, 0.0);
                        self.maybe_replenish_radio();
                    } else {
                        self.continue_with_radio();
                    }
                    if self.active_view == ViewKind::Queue {
                        self.load_queue();
                    }
                }
                GuiEvent::SearchDone {
                    token,
                    label,
                    tracks,
                    is_playlist,
                    query,
                } => {
                    // Una busqueda anterior que llega tarde no pisa la actual.
                    if token != self.search_token {
                        continue;
                    }
                    self.searching = false;
                    let count = tracks.len();
                    self.search_has_more = query.is_some() && count >= SEARCH_BLOCK;
                    self.search_query = query.unwrap_or_default();
                    self.search_loading_more = false;
                    self.last_search_label = label;
                    self.last_search_tracks = tracks.clone();
                    self.search_is_playlist = is_playlist;
                    self.set_displayed_tracks(tracks);
                    self.active_view = ViewKind::SearchResults;
                    self.notify(&format!("{count} resultados encontrados"), ACCENT_GREEN);
                }
                GuiEvent::SearchError { token, err } => {
                    if token == self.search_token {
                        self.searching = false;
                        self.notify(&format!("Error de busqueda: {err}"), ACCENT_RED);
                    }
                }
                GuiEvent::SearchMore { token, tracks } => {
                    if token == self.search_token {
                        self.search_loading_more = false;
                        self.search_has_more = tracks.len() >= SEARCH_BLOCK;
                        let seen: HashSet<String> = self
                            .last_search_tracks
                            .iter()
                            .map(|t| t.youtube_id.clone())
                            .collect();
                        let fresh: Vec<Track> = tracks
                            .into_iter()
                            .filter(|t| !seen.contains(&t.youtube_id))
                            .collect();
                        if fresh.is_empty() {
                            self.search_has_more = false;
                        }
                        self.last_search_tracks.extend(fresh.iter().cloned());
                        if self.active_view == ViewKind::SearchResults {
                            self.displayed_tracks.extend(fresh);
                        }
                    }
                }
                GuiEvent::SearchMoreError { token, err } => {
                    if token == self.search_token {
                        self.search_loading_more = false;
                        self.search_has_more = false;
                        self.notify(
                            &format!("No se pudieron cargar mas resultados: {err}"),
                            ACCENT_RED,
                        );
                    }
                }
                GuiEvent::ImportProgress { done, total } => {
                    self.notify(
                        &format!("Buscando canciones en YouTube: {done}/{total}"),
                        ACCENT_CYAN,
                    );
                }
                GuiEvent::ImportDone {
                    playlist_id,
                    name,
                    added,
                    missing,
                } => {
                    self.import_busy = false;
                    self.refresh_playlists();
                    let immersive =
                        matches!(self.active_view, ViewKind::Lyrics | ViewKind::Visualizer);
                    if !immersive {
                        if let Some(pl) = self.db.get_playlist(playlist_id).ok().flatten() {
                            self.load_playlist(&pl, "");
                        }
                    }
                    let msg = if missing > 0 {
                        format!("'{name}' importada: {added} canciones ({missing} no encontradas)")
                    } else {
                        format!("'{name}' importada: {added} canciones")
                    };
                    self.notify(&msg, ACCENT_GREEN);
                }
                GuiEvent::ImportError(e) => {
                    self.import_busy = false;
                    self.notify(&format!("No se pudo importar: {e}"), ACCENT_RED);
                }
                GuiEvent::StreamStarted { token, track } => {
                    if token == self.play_token {
                        self.consecutive_errors = 0;
                        self.open_listening(&track);
                        self.maybe_replenish_radio();
                    }
                }
                GuiEvent::StreamError {
                    token,
                    track_title,
                    err,
                } => {
                    if token == self.play_token {
                        self.consecutive_errors += 1;
                        self.notify(&format!("Error '{track_title}': {err}"), ACCENT_RED);
                        if self.consecutive_errors < 3 {
                            self.next_track();
                        }
                    }
                }
                GuiEvent::RadioDone {
                    token,
                    recs,
                    scores,
                } => {
                    // De una cola anterior: no toca la busqueda de la actual.
                    if token != self.radio_token {
                        continue;
                    }
                    self.radio_task = None;
                    let auto_play = std::mem::take(&mut self.radio_autoplay);
                    if self.auto_radio_enabled {
                        if self.rec_scores.len() > 500 {
                            self.rec_scores.clear();
                        }
                        self.rec_scores.extend(scores);
                        let added = self.player.enqueue_radio(&recs);
                        if auto_play && added > 0 {
                            if let Some(nxt) = self.player.step_next(false) {
                                self.start_playback(nxt, 0.0);
                            }
                        }
                        if self.active_view == ViewKind::Queue {
                            self.load_queue();
                        }
                    }
                }
                GuiEvent::LyricsDone { token, doc } => {
                    if token == self.lyrics_token {
                        self.lyrics_loading = false;
                        self.current_lyrics = doc;
                    }
                }
                GuiEvent::OfflineProgress { done, total } => {
                    self.notify(&format!("Offline: {done}/{total}"), ACCENT_CYAN);
                }
                GuiEvent::OfflineComplete {
                    playlist_id,
                    ok_count,
                    total,
                } => {
                    // Sin entrada: la playlist se elimino y la descarga se cancelo.
                    if self.downloading_playlists.remove(&playlist_id).is_none() {
                        continue;
                    }
                    self.refresh_playlists();
                    if self.active_view == ViewKind::Playlist
                        && self.active_playlist_id == Some(playlist_id)
                    {
                        if let Some(pl) = self.db.get_playlist(playlist_id).ok().flatten() {
                            self.load_playlist(&pl, "");
                        }
                    }
                    self.notify(
                        &format!("Offline completado: {ok_count}/{total}"),
                        ACCENT_GREEN,
                    );
                    if self.active_view == ViewKind::Settings {
                        self.reload_settings_lists();
                    }
                }
                GuiEvent::CoverPicked { target, result } => {
                    self.cover_dialog_open = false;
                    match result {
                        None => {}
                        Some(Ok(path)) => self.apply_custom_cover(target, &path),
                        Some(Err(e)) => {
                            self.notify(&format!("No se pudo usar la imagen: {e}"), ACCENT_RED)
                        }
                    }
                }
            }
        }

        if let Some((_, _, exp)) = &self.status_banner {
            if Instant::now() >= *exp {
                self.status_banner = None;
            }
        }

        let status = self.player.get_status();
        if status.is_playing && self.last_session_save.elapsed() >= Duration::from_secs(15) {
            self.save_session();
        }
        if status.is_playing && status.time_pos >= PRELOAD_AFTER_SECS {
            self.preload_next();
        }
        self.cached_status = status;
        self.sync_media_controls();
        self.sync_tray();
        self.notify_track_change();
    }
}

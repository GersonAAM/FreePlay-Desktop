use super::*;

impl FreePlayGui {
    pub(super) fn start_playback(&mut self, mut track: Track, start_at_sec: f64) {
        // Descarta una cola que aun se estuviera preparando.
        self.queue_token += 1;
        if track.ruta_local.is_none() {
            if let Ok(Some(db_track)) = self.db.get_song_by_youtube_id(&track.youtube_id) {
                if db_track.tiene_archivo_local() {
                    track.ruta_local = db_track.ruta_local;
                }
            }
            if track.ruta_local.is_none() {
                if let Some(hit) = self.yt.find_existing_offline_file(&track.youtube_id) {
                    let p = hit.to_string_lossy().to_string();
                    let _ = self.db.set_song_local_path(&track.youtube_id, Some(&p));
                    track.ruta_local = Some(p);
                }
            }
        }
        track.refresh_local_ok();
        if net::is_offline() && !track.local_ok {
            self.skip_unavailable_offline(&track);
            return;
        }
        self.offline_skips = 0;

        let resuming = start_at_sec > 0.0
            && self.listening_now.as_ref().is_some_and(|l| l.track.youtube_id == track.youtube_id);
        if resuming {
            let played = self.player.played_seconds();
            if let Some(l) = self.listening_now.as_mut() {
                l.base_secs += played;
            }
        } else {
            let replay = start_at_sec <= 0.0
                && self.player.loop_mode() != LoopMode::One
                && self.listening_now.as_ref().is_some_and(|l| l.track.youtube_id == track.youtube_id);
            if replay {
                self.listening_now = None;
                self.apply_feedback(&track.youtube_id, ListenEvent::LikeOrReplay);
            } else {
                self.close_listening();
            }
        }
        if self.stream_retry_id.as_deref() != Some(track.youtube_id.as_str()) {
            self.stream_retry_id = None;
        }
        self.play_token += 1;
        let token = self.play_token;
        self.preloaded_target_id = None;
        let seq = self.player.prepare_track_switch(&track, start_at_sec);
        self.load_lyrics_for_track(&track, false);
        self.covers.ensure_youtube(&track.youtube_id, PLAYER_COVER);

        if self.player.play_local_if_available(&track, start_at_sec, seq) {
            self.consecutive_errors = 0;
            self.open_listening(&track);
            self.maybe_replenish_radio();
            self.save_session();
            return;
        }

        self.resolve_and_play(track, start_at_sec, token, seq, false);
        self.save_session();
    }

    /// En modo sin conexion salta a la siguiente cancion descargada de la cola;
    /// si no hay ninguna, detiene la reproduccion.
    pub(super) fn skip_unavailable_offline(&mut self, track: &Track) {
        self.offline_skips += 1;
        if self.offline_skips <= self.player.queue_len() {
            if let Some(next) = self.player.step_next(true) {
                self.notify(&format!("Sin conexión: «{}» no está descargada", track.titulo), ACCENT_CYAN);
                self.start_playback(next, 0.0);
                return;
            }
        }
        self.offline_skips = 0;
        self.close_listening();
        self.play_token += 1;
        self.player.stop_with_resume(0.0);
        self.notify("Sin conexión: no hay canciones descargadas en la cola", ACCENT_CYAN);
    }

    /// Activa o desactiva el modo sin conexion: con el activado la app no usa
    /// la red (busquedas, streaming, radio, letras, portadas ni descargas).
    pub(super) fn set_offline_mode(&mut self, on: bool) {
        if on == net::is_offline() {
            return;
        }
        net::set_offline(on);
        self.preloaded_target_id = None;
        if on {
            // Lo que suena por streaming seguiria descargando: se pasa a una
            // cancion descargada.
            let streaming = self.player.current_track().filter(|t| {
                !t.local_ok && !self.player.has_pending_resume()
            });
            if let Some(track) = streaming {
                self.start_playback(track, 0.0);
            }
            self.notify("Modo sin conexión: solo canciones descargadas, sin uso de red", ACCENT_GREEN);
        } else {
            self.covers.retry_failed_youtube();
            self.notify("Conexión reactivada", ACCENT_CYAN);
        }
        self.save_session();
    }

    /// Resuelve el stream de la pista en segundo plano y lo reproduce al llegar.
    pub(super) fn resolve_and_play(&mut self, track: Track, start_at_sec: f64, token: u64, seq: u64, force_refresh: bool) {
        let yt = self.yt.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            match yt.resolve_audio_stream(&track, force_refresh).await {
                Ok(resolved) => {
                    let _ = tx.send(GuiEvent::StreamResolved {
                        token,
                        seq,
                        track,
                        resolved,
                        start_at_sec,
                    });
                }
                Err(e) => {
                    let _ = tx.send(GuiEvent::StreamError {
                        token,
                        track_title: track.titulo,
                        err: e.to_string(),
                    });
                }
            }
        });
    }

    /// mpv no pudo reproducir la pista actual: se reintenta una vez con un
    /// stream recien resuelto (la URL pudo caducar o el archivo local estar
    /// danado); si vuelve a fallar se avisa y se pasa a la siguiente.
    pub(super) fn handle_playback_failure(&mut self, track: Track, message: String) {
        let is_current = self
            .player
            .current_track()
            .is_some_and(|c| c.youtube_id == track.youtube_id);
        if !is_current {
            return;
        }
        if self.stream_retry_id.as_deref() != Some(track.youtube_id.as_str()) && !net::is_offline() {
            self.stream_retry_id = Some(track.youtube_id.clone());
            self.notify(&format!("Reintentando '{}'…", track.titulo), ACCENT_CYAN);
            let (_, pos, _, _) = self.player.get_smooth_playback_state();
            let played = self.player.played_seconds();
            if let Some(l) = self.listening_now.as_mut() {
                l.base_secs += played;
            }
            self.play_token += 1;
            let token = self.play_token;
            let seq = self.player.prepare_track_switch(&track, pos);
            let mut streamed = track;
            // Si fallo el archivo local, se intenta por streaming.
            streamed.ruta_local = None;
            streamed.local_ok = false;
            self.resolve_and_play(streamed, pos, token, seq, true);
            return;
        }
        self.consecutive_errors += 1;
        self.notify(&format!("No se pudo reproducir '{}': {message}", track.titulo), ACCENT_RED);
        if self.consecutive_errors < 3 {
            self.next_track();
        }
    }

    pub(super) fn maybe_replenish_radio(&mut self) {
        if !self.auto_radio_enabled || self.radio_fetching {
            return;
        }
        if self.player.non_radio_remaining() > 0 {
            return;
        }
        if self.player.radio_remaining() <= 2 {
            if let Some(seed) = self
                .player
                .current_track()
                .or_else(|| self.player.queue().last().cloned())
            {
                self.trigger_radio(seed, self.radio_token, false);
            }
        }
    }

    /// Se acabo la cola (busqueda suelta o fin de una playlist): sigue con
    /// recomendaciones a partir de la ultima cancion.
    pub(super) fn continue_with_radio(&mut self) {
        let Some(seed) = self.player.queue().last().cloned() else {
            return;
        };
        if !self.auto_radio_enabled {
            self.auto_radio_enabled = true;
            self.radio_token += 1;
            self.notify("Fin de la cola: continuando con recomendaciones", ACCENT_CYAN);
        }
        self.trigger_radio(seed, self.radio_token, true);
    }

    pub(super) fn open_listening(&mut self, track: &Track) {
        let same = self
            .listening_now
            .as_ref()
            .is_some_and(|l| l.track.youtube_id == track.youtube_id);
        if !same {
            self.listening_now = Some(ActiveListen {
                track: track.clone(),
                started_at: unix_now(),
                base_secs: 0.0,
            });
        }
    }

    /// Cierra la escucha en curso: la guarda en el historial y, si la cancion
    /// vino de la radio, ajusta los pesos segun cuanto se escucho. Cuenta el
    /// tiempo realmente reproducido, no la posicion de la barra: adelantar
    /// hasta el final no registra una escucha completa.
    pub(super) fn close_listening(&mut self) {
        let Some(listen) = self.listening_now.take() else {
            return;
        };
        let (_, _, dur, _) = self.player.get_smooth_playback_state();
        let dur = if dur > 0.0 { dur } else { listen.track.duracion as f64 };
        let mut seconds = listen.base_secs + self.player.played_seconds();
        if dur > 0.0 {
            seconds = seconds.min(dur);
        }
        let fraction = if dur > 0.0 { (seconds / dur).clamp(0.0, 1.0) } else { 0.0 };
        let artist = artist_key(&listen.track);
        let _ = self
            .db
            .record_listen(&listen.track.youtube_id, &artist, listen.started_at, fraction, seconds);
        self.apply_feedback(&listen.track.youtube_id, ListenEvent::Listened { fraction, seconds });
    }

    pub(super) fn apply_feedback(&mut self, youtube_id: &str, event: ListenEvent) {
        let Some(scores) = self.rec_scores.get(youtube_id).copied() else {
            return;
        };
        if self.rec_settings.learn(&scores, reward_for(event)) {
            self.rec_settings.save(&self.db.recommender_settings_path());
        }
    }

    pub(super) fn trigger_radio(&mut self, seed: Track, session_token: u64, auto_play: bool) {
        if !self.auto_radio_enabled || self.radio_fetching || net::is_offline() {
            return;
        }
        self.radio_fetching = true;
        let yt = self.yt.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        let cur = self.player.current_track();
        let hist = self.player.recent_history();
        let cola = self.player.queue();
        let settings = self.rec_settings.clone();
        self.rt.spawn(async move {
            let candidates = yt
                .obtener_recomendaciones(&seed.youtube_id, cur.as_ref(), &hist, &cola, 40, 0.72)
                .await;
            let stats = db_task(&db, |db| db.listening_stats(5000).unwrap_or_default())
                .await
                .unwrap_or_default();
            let ctx = RankContext {
                seed: &seed,
                session: &hist,
                stats: &stats,
                settings: &settings,
                now: unix_now(),
            };
            let ranked = rank_recommendations(candidates, &ctx);
            let scores = ranked.iter().map(|s| (s.track.youtube_id.clone(), s.scores)).collect();
            let recs: Vec<Track> = ranked.into_iter().map(|s| s.track).collect();
            let recs = hydrate_task(&db, recs).await;
            let _ = tx.send(GuiEvent::RadioDone {
                token: session_token,
                recs,
                scores,
                auto_play,
            });
        });
    }

    pub(super) fn load_lyrics_for_track(&mut self, track: &Track, force_refresh: bool) {
        self.lyrics_token += 1;
        let token = self.lyrics_token;
        self.lyrics_offset_sec = 0.0;

        if !force_refresh {
            if let Ok(Some(raw)) = self.db.get_song_lyrics(&track.youtube_id) {
                if is_verified_lyrics_payload(Some(&raw)) {
                    self.current_lyrics = Some(parse_lyrics_payload(
                        &track.youtube_id,
                        &raw,
                        track.duracion as f64,
                        "Offline",
                    ));
                    self.lyrics_loading = false;
                    return;
                }
            }
        }

        self.current_lyrics = None;
        if net::is_offline() {
            self.lyrics_loading = false;
            return;
        }
        self.lyrics_loading = true;
        let ls = self.lyrics_service.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        let tr = track.clone();
        self.rt.spawn(async move {
            let doc = ls
                .fetch_lyrics(&tr, tr.duracion as f64, force_refresh)
                .await;
            if doc.network_verified && !doc.raw_text.is_empty() {
                let tagged = tag_verified_lyrics(&doc.raw_text);
                db_task(&db, move |db| db.save_song_lyrics_if_exists(&tr.youtube_id, &tagged)).await;
            }
            let _ = tx.send(GuiEvent::LyricsDone { token, doc });
        });
    }

    pub(super) fn play_track_at_row(&mut self, row: usize) {
        let Some(track) = self.displayed_tracks.get(row).cloned() else {
            return;
        };
        match self.active_view {
            ViewKind::Queue => {
                if let Some(chosen) = self.player.select_queue_index(row) {
                    self.start_playback(chosen, 0.0);
                }
            }
            ViewKind::SearchResults => {
                if self.search_is_playlist {
                    self.auto_radio_enabled = false;
                    self.radio_token += 1;
                    let tracks = self.displayed_tracks.clone();
                    if let Some(chosen) = self.player.set_queue_and_select(tracks, row) {
                        self.start_playback(chosen, 0.0);
                    }
                } else {
                    self.auto_radio_enabled = true;
                    self.radio_token += 1;
                    let rtok = self.radio_token;
                    let chosen = self.player.start_single_track(track);
                    self.start_playback(chosen.clone(), 0.0);
                    self.trigger_radio(chosen, rtok, false);
                }
            }
            ViewKind::Explore | ViewKind::Library | ViewKind::Playlist | ViewKind::Album => {
                self.auto_radio_enabled = false;
                self.radio_token += 1;
                let tracks = self.displayed_tracks.clone();
                if let Some(chosen) = self.player.set_queue_and_select(tracks, row) {
                    self.start_playback(chosen, 0.0);
                }
            }
            _ => {}
        }
    }

    pub(super) fn next_track(&mut self) {
        if let Some(nxt) = self.player.step_next(true) {
            self.start_playback(nxt, 0.0);
            self.maybe_replenish_radio();
        } else {
            self.continue_with_radio();
        }
        if self.active_view == ViewKind::Queue {
            self.load_queue();
        }
    }

    pub(super) fn prev_track(&mut self) {
        if let Some(prev) = self.player.step_previous() {
            self.start_playback(prev, 0.0);
        }
        if self.active_view == ViewKind::Queue {
            self.load_queue();
        }
    }

    pub(super) fn toggle_pause_or_resume(&mut self) {
        if self.player.has_pending_resume() {
            let pos = self.player.consume_pending_resume();
            if let Some(tr) = self.player.current_track() {
                self.start_playback(tr, pos);
            }
            return;
        }
        if self.player.current_track().is_some() {
            self.player.toggle_pause();
        }
    }

    pub(super) fn download_active_playlist_offline(&mut self) {
        let Some(pl_id) = self.active_playlist_id else {
            return;
        };
        if self.downloading_playlists.contains(&pl_id) {
            return;
        }
        if net::is_offline() {
            self.notify("Desactiva el modo sin conexión para descargar", ACCENT_CYAN);
            return;
        }
        let tracks = self.db.get_playlist_songs(pl_id, "").unwrap_or_default();
        if tracks.is_empty() {
            return;
        }
        self.downloading_playlists.insert(pl_id);
        let total = tracks.len();
        self.notify(&format!("Descargando {total} pistas offline..."), ACCENT_CYAN);
        let yt = self.yt.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let http = build_http_client();
            let mut ok_count = 0usize;
            for (idx, tr) in tracks.iter().enumerate() {
                if net::is_offline() {
                    break;
                }
                // La portada se guarda en cache para que este disponible sin conexion.
                if upgrade_youtube_cover(&http, &tr.youtube_id, None).await.is_err() {
                    let _ = fetch_youtube_cover(&http, &tr.youtube_id, None).await;
                }
                if let Ok(path) = yt.download_track_offline(tr).await {
                    let p = path.to_string_lossy().to_string();
                    let vid = tr.youtube_id.clone();
                    db_task(&db, move |db| db.set_song_local_path(&vid, Some(&p))).await;
                    ok_count += 1;
                }
                let _ = tx.send(GuiEvent::OfflineProgress {
                    done: idx + 1,
                    total,
                });
            }
            db_task(&db, move |db| db.set_playlist_offline(pl_id, ok_count == total)).await;
            let _ = tx.send(GuiEvent::OfflineComplete {
                playlist_id: pl_id,
                ok_count,
                total,
            });
        });
    }
}

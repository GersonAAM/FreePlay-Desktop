use super::*;

/// Archivo descargado de una cancion, segun la biblioteca o la carpeta de
/// descargas. Si solo estaba en la carpeta, lo anota en la biblioteca.
fn locate_local_file(db: &MusicDatabase, yt: &YouTubeService, youtube_id: &str) -> Option<String> {
    if let Ok(Some(song)) = db.get_song_by_youtube_id(youtube_id) {
        if song.tiene_archivo_local() {
            return song.ruta_local;
        }
    }
    let path = yt
        .find_existing_offline_file(youtube_id)?
        .to_string_lossy()
        .into_owned();
    let _ = db.set_song_local_path(youtube_id, Some(&path));
    Some(path)
}

/// Guarda los ajustes pendientes del recomendador, si los hay.
pub(super) fn save_pending_settings(
    pending: &Mutex<Option<RecommenderSettings>>,
    path: &std::path::Path,
) {
    let mut slot = pending.lock_safe();
    if let Some(settings) = slot.take() {
        settings.save(path);
    }
}

/// Letra guardada y verificada; vacia si se sabe que la cancion no tiene.
fn stored_lyrics(db: &MusicDatabase, youtube_id: &str) -> Option<String> {
    let saved = db.get_song_lyrics(youtube_id).ok().flatten();
    if let Some(raw) = saved.filter(|raw| is_verified_lyrics_payload(Some(raw))) {
        return Some(raw);
    }
    db.lyrics_known_missing(youtube_id)
        .unwrap_or(false)
        .then(String::new)
}

impl FreePlayGui {
    pub(super) fn start_playback(&mut self, mut track: Track, start_at_sec: f64) {
        // Descarta una cola que aun se estuviera preparando.
        self.queue_token += 1;
        self.radio_autoplay = false;
        // Con red, la busqueda del archivo local va en `resolve_and_play`; sin
        // ella hay que saber ya si la cancion se puede reproducir.
        if net::is_offline() && track.ruta_local.is_none() {
            track.ruta_local = locate_local_file(&self.db, &self.yt, &track.youtube_id);
        }
        track.refresh_local_ok();
        if net::is_offline() && !track.local_ok {
            self.skip_unavailable_offline(&track);
            return;
        }
        self.offline_skips = 0;

        let resuming = start_at_sec > 0.0
            && self
                .listening_now
                .as_ref()
                .is_some_and(|l| l.track.youtube_id == track.youtube_id);
        if resuming {
            let played = self.player.played_seconds();
            if let Some(l) = self.listening_now.as_mut() {
                l.base_secs += played;
            }
        } else {
            let replay = start_at_sec <= 0.0
                && self.player.loop_mode() != LoopMode::One
                && self
                    .listening_now
                    .as_ref()
                    .is_some_and(|l| l.track.youtube_id == track.youtube_id);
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
        self.cancel_track_tasks();
        self.play_token += 1;
        let token = self.play_token;
        self.preloaded_target_id = None;
        let seq = self.player.prepare_track_switch(&track, start_at_sec);
        self.load_lyrics_for_track(&track, false);
        self.covers.ensure_youtube(&track.youtube_id, PLAYER_COVER);

        if self
            .player
            .play_local_if_available(&track, start_at_sec, seq)
        {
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
                self.notify(
                    &format!("Sin conexión: «{}» no está descargada", track.titulo),
                    theme().info,
                );
                self.start_playback(next, 0.0);
                return;
            }
        }
        self.offline_skips = 0;
        self.close_listening();
        self.cancel_track_tasks();
        self.play_token += 1;
        self.player.stop_with_resume(0.0);
        self.notify(
            "Sin conexión: no hay canciones descargadas en la cola",
            theme().info,
        );
    }

    /// Activa o desactiva el modo sin conexion: con el activado la app no usa
    /// la red (busquedas, streaming, radio, letras, portadas ni descargas).
    pub(super) fn set_offline_mode(&mut self, on: bool) {
        if on == net::is_offline() {
            return;
        }
        net::set_offline(on);
        self.preloaded_target_id = None;
        self.unlink_next();
        if on {
            // Lo que suena por streaming seguiria descargando: se pasa a una
            // cancion descargada.
            let streaming = self
                .player
                .current_track()
                .filter(|t| !t.local_ok && !self.player.has_pending_resume());
            if let Some(track) = streaming {
                self.start_playback(track, 0.0);
            }
            self.notify(
                "Modo sin conexión: solo canciones descargadas, sin uso de red",
                theme().success,
            );
        } else {
            self.covers.retry_failed_youtube();
            self.notify("Conexión reactivada", theme().info);
        }
        self.save_session();
    }

    /// Busca en segundo plano el archivo descargado o, si no hay, resuelve el
    /// stream, y lo reproduce al llegar. `force_refresh` pide siempre un stream
    /// nuevo.
    pub(super) fn resolve_and_play(
        &mut self,
        track: Track,
        start_at_sec: f64,
        token: u64,
        seq: u64,
        force_refresh: bool,
    ) {
        let (yt, db) = (self.yt.clone(), self.db.clone());
        let tx = self.tx.clone();
        let player = self.player.clone();
        // Se toma aqui y no en la tarea, para que la radio o las letras que se
        // piden a continuacion ya esperen.
        let priority = self.yt.prioritize_playback();
        let mut track = track;
        let task = self.rt.spawn(async move {
            if !force_refresh && !track.local_ok {
                let (svc, id) = (yt.clone(), track.youtube_id.clone());
                let path = db_task(&db, move |db| locate_local_file(db, &svc, &id))
                    .await
                    .flatten();
                if path.is_some() {
                    let mut local = track.clone();
                    local.ruta_local = path;
                    local.refresh_local_ok();
                    if player.play_local_if_available(&local, start_at_sec, seq) {
                        let _ = tx.send(GuiEvent::StreamStarted {
                            token,
                            track: local,
                        });
                        return;
                    }
                }
            }
            let resolved = yt.resolve_audio_stream(&track, force_refresh).await;
            match resolved {
                Ok(resolved) => {
                    // Directo a mpv, sin esperar al siguiente frame. `seq`
                    // descarta la carga si ya se eligio otra cancion.
                    if player.start_resolved_stream(&mut track, &resolved, start_at_sec, seq) {
                        let _ = tx.send(GuiEvent::StreamStarted { token, track });
                        // Radio, letras y precarga siguen esperando hasta que
                        // suene: la red y la CPU son para el primer segundo.
                        player.wait_until_started(seq, START_PRIORITY_LIMIT).await;
                        drop(priority);
                    }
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
        self.resolve_task = Some(task.abort_handle());
    }

    /// Cancela lo pendiente de la pista anterior, con su proceso de yt-dlp.
    fn cancel_track_tasks(&mut self) {
        for task in [self.resolve_task.take(), self.lyrics_task.take()]
            .into_iter()
            .flatten()
        {
            task.abort();
        }
    }

    /// Resuelve por adelantado la siguiente cancion de la cola si se va a
    /// reproducir por streaming, para que «Siguiente» suene al instante.
    pub(super) fn preload_next(&mut self) {
        if net::is_offline() || self.next_checked_at.elapsed() < NEXT_CHECK_EVERY {
            return;
        }
        self.next_checked_at = Instant::now();
        let Some(next) = self.player.peek_next_track(true) else {
            return;
        };
        if next.local_ok || self.preloaded_target_id.as_deref() == Some(&next.youtube_id) {
            return;
        }
        self.preloaded_target_id = Some(next.youtube_id.clone());
        let (yt, db) = (self.yt.clone(), self.db.clone());
        // Si la siguiente cambio, la precarga anterior ya no hace falta.
        if let Some(task) = self.preload_task.take() {
            task.abort();
        }
        let task = self.rt.spawn(async move {
            // La cola puede no saber aun que la cancion esta descargada.
            let (svc, id) = (yt.clone(), next.youtube_id.clone());
            let local = db_task(&db, move |db| locate_local_file(db, &svc, &id))
                .await
                .flatten();
            if local.is_none() {
                let _ = yt.preload_stream(&next).await;
            }
        });
        self.preload_task = Some(task.abort_handle());
    }

    /// Prepara la siguiente cancion para enlazarla con la que suena (fundido o
    /// sin pausas) cuando a esta le quedan `left` segundos. Si la cola cambia
    /// despues, se vuelve a preparar.
    pub(super) fn link_next(&mut self, left: f64) {
        let fade = f64::from(self.prefs.crossfade_secs);
        if (fade == 0.0 && !self.prefs.gapless)
            || left > LINK_BEFORE_SECS + fade
            || self.link_checked_at.elapsed() < NEXT_CHECK_EVERY
        {
            return;
        }
        self.link_checked_at = Instant::now();
        let next = self.player.upcoming_track();
        let target = next
            .as_ref()
            .map(|t| (self.play_token, t.youtube_id.clone()));
        if self.linked_target == target {
            return;
        }
        self.unlink_next();
        self.linked_target = target;
        let Some(mut next) = next else {
            return;
        };
        let (yt, db, player) = (self.yt.clone(), self.db.clone(), self.player.clone());
        let task = self.rt.spawn(async move {
            let (svc, id) = (yt.clone(), next.youtube_id.clone());
            if !next.local_ok {
                next.ruta_local = db_task(&db, move |db| locate_local_file(db, &svc, &id))
                    .await
                    .flatten();
                next.refresh_local_ok();
            }
            let source = match next.ruta_local.clone().filter(|_| next.local_ok) {
                Some(url) => NextSource {
                    url,
                    ..Default::default()
                },
                None if net::is_offline() => return,
                None => {
                    let Ok(stream) = yt.preload_stream(&next).await else {
                        return;
                    };
                    if next.duracion == 0 {
                        next.duracion = stream.duration;
                    }
                    NextSource {
                        url: stream.stream_url,
                        headers: stream.http_headers,
                    }
                }
            };
            // Si no se logra, la cancion cambia como siempre al acabar esta.
            let _ = tokio::task::spawn_blocking(move || player.prepare_next(&next, &source)).await;
        });
        self.link_task = Some(task.abort_handle());
    }

    /// Descarta el enlace preparado; se rehara si sigue haciendo falta.
    pub(super) fn unlink_next(&mut self) {
        if let Some(task) = self.link_task.take() {
            task.abort();
        }
        self.linked_target = None;
        self.player.cancel_next();
    }

    /// El reproductor ya paso a `track`, la siguiente de la cola: pone al dia el
    /// historial, la letra, la radio y la sesion.
    pub(super) fn track_advanced(&mut self, track: Track, played: f64, duration: f64) {
        let is_current = self
            .player
            .current_track()
            .is_some_and(|c| c.youtube_id == track.youtube_id);
        if !is_current {
            return;
        }
        if let Some(record) = self.take_listening_of(played, duration) {
            let db = self.db.clone();
            self.rt.spawn_blocking(move || record(&db));
        }
        self.cancel_track_tasks();
        self.play_token += 1;
        self.radio_autoplay = false;
        self.stream_retry_id = None;
        self.preloaded_target_id = None;
        self.consecutive_errors = 0;
        self.offline_skips = 0;
        self.load_lyrics_for_track(&track, false);
        self.covers.ensure_youtube(&track.youtube_id, PLAYER_COVER);
        self.open_listening(&track);
        self.maybe_replenish_radio();
        self.save_session();
        if self.active_view == ViewKind::Queue {
            self.load_queue();
        }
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
        record_error("Reproducción", &format!("{}: {message}", track.titulo));
        if self.stream_retry_id.as_deref() != Some(track.youtube_id.as_str()) && !net::is_offline()
        {
            self.stream_retry_id = Some(track.youtube_id.clone());
            self.notify(&format!("Reintentando '{}'…", track.titulo), theme().info);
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
        self.notify(
            &format!("No se pudo reproducir '{}': {message}", track.titulo),
            theme().danger,
        );
        if self.consecutive_errors < 3 {
            self.next_track();
        }
    }

    pub(super) fn maybe_replenish_radio(&mut self) {
        if !self.auto_radio_enabled || self.radio_task.is_some() {
            return;
        }
        if self.player.non_radio_remaining() > 0 {
            return;
        }
        if self.player.radio_remaining() <= 2 {
            if let Some(seed) = self
                .player
                .current_track()
                .or_else(|| self.player.last_in_queue())
            {
                self.trigger_radio(seed, false);
            }
        }
    }

    /// Se acabo la cola (busqueda suelta o fin de una playlist): sigue con
    /// recomendaciones a partir de la ultima cancion.
    pub(super) fn continue_with_radio(&mut self) {
        let Some(seed) = self.player.last_in_queue() else {
            return;
        };
        if !self.auto_radio_enabled {
            self.begin_radio_session(true);
            self.notify(
                "Fin de la cola: continuando con recomendaciones",
                theme().info,
            );
        }
        self.trigger_radio(seed, true);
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
        if let Some(record) = self.take_listening() {
            let db = self.db.clone();
            self.rt.spawn_blocking(move || record(&db));
        }
    }

    /// Mide la escucha en curso y devuelve su escritura en el historial, para
    /// hacerla sin retrasar la siguiente cancion.
    pub(super) fn take_listening(
        &mut self,
    ) -> Option<impl FnOnce(&MusicDatabase) + Send + 'static> {
        let (_, _, dur, _) = self.player.get_smooth_playback_state();
        self.take_listening_of(self.player.played_seconds(), dur)
    }

    /// Como `take_listening`, con lo escuchado y la duracion ya medidos.
    fn take_listening_of(
        &mut self,
        played: f64,
        dur: f64,
    ) -> Option<impl FnOnce(&MusicDatabase) + Send + 'static> {
        let listen = self.listening_now.take()?;
        let dur = if dur > 0.0 {
            dur
        } else {
            listen.track.duracion as f64
        };
        let mut seconds = listen.base_secs + played;
        if dur > 0.0 {
            seconds = seconds.min(dur);
        }
        let fraction = if dur > 0.0 {
            (seconds / dur).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.apply_feedback(
            &listen.track.youtube_id,
            ListenEvent::Listened { fraction, seconds },
        );
        Some(move |db: &MusicDatabase| {
            let artist = artist_key(&listen.track);
            let _ = db.record_listen(
                &listen.track.youtube_id,
                &artist,
                listen.started_at,
                fraction,
                seconds,
            );
        })
    }

    pub(super) fn apply_feedback(&mut self, youtube_id: &str, event: ListenEvent) {
        let Some(scores) = self.rec_scores.get(youtube_id).copied() else {
            return;
        };
        if self.rec_settings.learn(&scores, reward_for(event)) {
            // Se escribe siempre lo ultimo: la tarea toma lo que haya al llegar.
            *self.rec_to_save.lock_safe() = Some(self.rec_settings.clone());
            let (pending, path) = (
                self.rec_to_save.clone(),
                self.db.recommender_settings_path(),
            );
            self.rt
                .spawn_blocking(move || save_pending_settings(&pending, &path));
        }
    }

    /// Empieza una cola nueva: lo que la radio estuviera buscando para la
    /// anterior se cancela, con su proceso de yt-dlp.
    pub(super) fn begin_radio_session(&mut self, enabled: bool) {
        self.auto_radio_enabled = enabled;
        self.radio_token += 1;
        self.radio_autoplay = false;
        if let Some(task) = self.radio_task.take() {
            task.abort();
        }
    }

    /// Busca recomendaciones a partir de `seed`. Con `auto_play` empieza a
    /// reproducirlas al llegar, aunque la busqueda ya estuviera en curso.
    pub(super) fn trigger_radio(&mut self, seed: Track, auto_play: bool) {
        if !self.auto_radio_enabled || net::is_offline() {
            return;
        }
        self.radio_autoplay |= auto_play;
        if self.radio_task.is_some() {
            return;
        }
        let token = self.radio_token;
        let yt = self.yt.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        let cur = self.player.current_track();
        let hist = self.player.recent_history();
        let cola = self.player.queue();
        let settings = self.rec_settings.clone();
        let task = self.rt.spawn(async move {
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
            let scores = ranked
                .iter()
                .map(|s| (s.track.youtube_id.clone(), s.scores))
                .collect();
            let recs: Vec<Track> = ranked.into_iter().map(|s| s.track).collect();
            let recs = hydrate_task(&db, recs).await;
            let _ = tx.send(GuiEvent::RadioDone {
                token,
                recs,
                scores,
            });
        });
        self.radio_task = Some(task.abort_handle());
    }

    pub(super) fn load_lyrics_for_track(&mut self, track: &Track, force_refresh: bool) {
        self.lyrics_token += 1;
        let token = self.lyrics_token;
        self.lyrics_offset_sec = 0.0;

        // Una busqueda anterior no debe guardar su resultado sobre esta.
        if let Some(task) = self.lyrics_task.take() {
            task.abort();
        }
        self.current_lyrics = None;
        self.lyrics_loading = true;
        let ls = self.lyrics_service.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        let tr = track.clone();
        let task = self.rt.spawn(async move {
            if !force_refresh {
                let id = tr.youtube_id.clone();
                let stored = db_task(&db, move |db| stored_lyrics(db, &id))
                    .await
                    .flatten();
                if let Some(raw) = stored {
                    let doc =
                        parse_lyrics_payload(&tr.youtube_id, &raw, tr.duracion as f64, "Offline");
                    let _ = tx.send(GuiEvent::LyricsDone {
                        token,
                        doc: Some(doc),
                    });
                    return;
                }
            }
            if net::is_offline() {
                let _ = tx.send(GuiEvent::LyricsDone { token, doc: None });
                return;
            }
            let doc = ls
                .fetch_lyrics(&tr, tr.duracion as f64, force_refresh)
                .await;
            let has_text = !doc.raw_text.is_empty();
            if (doc.network_verified && has_text) || (doc.conclusive && !has_text) {
                let tagged = tag_verified_lyrics(&doc.raw_text);
                db_task(&db, move |db| db.save_song_lyrics(&tr.youtube_id, &tagged)).await;
            }
            let _ = tx.send(GuiEvent::LyricsDone {
                token,
                doc: Some(doc),
            });
        });
        self.lyrics_task = Some(task.abort_handle());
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
                    self.begin_radio_session(false);
                    let tracks = self.displayed_tracks.clone();
                    if let Some(chosen) = self.player.set_queue_and_select(tracks, row) {
                        self.start_playback(chosen, 0.0);
                    }
                } else {
                    self.begin_radio_session(true);
                    let chosen = self.player.start_single_track(track);
                    self.start_playback(chosen.clone(), 0.0);
                    self.trigger_radio(chosen, false);
                }
            }
            ViewKind::Explore | ViewKind::Library | ViewKind::Playlist | ViewKind::Album => {
                self.begin_radio_session(false);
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
        if self.downloading_playlists.contains_key(&pl_id) {
            return;
        }
        if net::is_offline() {
            self.notify(
                "Desactiva el modo sin conexión para descargar",
                theme().info,
            );
            return;
        }
        let tracks = self.db.get_playlist_songs(pl_id, "").unwrap_or_default();
        if tracks.is_empty() {
            return;
        }
        let total = tracks.len();
        self.notify(
            &format!("Descargando {total} pistas offline..."),
            theme().info,
        );
        let yt = self.yt.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        let task = self.rt.spawn(async move {
            let mut ok_count = 0usize;
            for (idx, tr) in tracks.iter().enumerate() {
                if net::is_offline() {
                    break;
                }
                // La portada se guarda en cache para que este disponible sin conexion.
                if upgrade_youtube_cover(&tr.youtube_id, None).await.is_err() {
                    let _ = fetch_youtube_cover(&tr.youtube_id, None).await;
                }
                if let Ok(path) = yt.download_track_offline(tr).await {
                    let p = path.to_string_lossy().to_string();
                    let vid = tr.youtube_id.clone();
                    let svc = yt.clone();
                    let saved = db_task(&db, move |db| {
                        let saved = db.set_song_local_path(&vid, Some(&p)).unwrap_or(false);
                        if !saved {
                            // La cancion se borro mientras se descargaba.
                            svc.delete_offline_file(&vid);
                        }
                        saved
                    });
                    ok_count += usize::from(saved.await.unwrap_or(false));
                }
                let _ = tx.send(GuiEvent::OfflineProgress {
                    done: idx + 1,
                    total,
                });
            }
            db_task(&db, move |db| {
                db.set_playlist_offline(pl_id, ok_count == total)
            })
            .await;
            let _ = tx.send(GuiEvent::OfflineComplete {
                playlist_id: pl_id,
                ok_count,
                total,
            });
        });
        self.downloading_playlists
            .insert(pl_id, task.abort_handle());
    }
}

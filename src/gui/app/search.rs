use super::*;

impl FreePlayGui {
    pub(super) fn trigger_youtube_search(&mut self, query: String) {
        let q = query.trim().to_string();
        if q.is_empty() {
            return;
        }
        if net::is_offline() {
            self.notify("Sin conexión: buscando en tu biblioteca", theme().info);
            self.load_library(&q);
            return;
        }
        self.notify(&format!("Buscando en YouTube: {q}..."), theme().info);
        self.search_token += 1;
        let token = self.search_token;
        self.search_loading_more = false;
        self.searching = true;
        if let Some(task) = self.search_task.take() {
            task.abort();
        }
        let yt = self.yt.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        let task = self.rt.spawn(async move {
            let result = if is_youtube_url(&q) {
                yt.search_or_extract(&q, SEARCH_BLOCK)
                    .await
                    .map(|(label, tracks)| (label, tracks, None))
            } else {
                match yt.search_candidates(&q, 0, SEARCH_BLOCK).await {
                    Ok(cands) => {
                        let tracks = rank_task(&db, &q, cands).await;
                        Ok((format!("YouTube: '{q}'"), tracks, Some(q.clone())))
                    }
                    Err(e) => Err(e),
                }
            };
            match result {
                Ok((label, tracks, query)) => {
                    let tracks = hydrate_task(&db, tracks).await;
                    let is_pl = label.starts_with("Playlist YT:");
                    let _ = tx.send(GuiEvent::SearchDone {
                        token,
                        label,
                        tracks,
                        is_playlist: is_pl,
                        query,
                    });
                }
                Err(e) => {
                    let _ = tx.send(GuiEvent::SearchError {
                        token,
                        err: e.to_string(),
                    });
                }
            }
        });
        self.search_task = Some(task.abort_handle());
    }

    /// Pide el siguiente bloque de resultados en segundo plano.
    pub(super) fn load_more_search_results(&mut self) {
        if !self.search_has_more
            || self.search_loading_more
            // Los resultados visibles son de la busqueda anterior.
            || self.searching
            || self.search_query.is_empty()
            || net::is_offline()
        {
            return;
        }
        self.search_loading_more = true;
        let token = self.search_token;
        let q = self.search_query.clone();
        let offset = self.last_search_tracks.len();
        let yt = self.yt.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        let task = self.rt.spawn(async move {
            match yt.search_candidates(&q, offset, SEARCH_BLOCK).await {
                Ok(cands) => {
                    let tracks = rank_task(&db, &q, cands).await;
                    let tracks = hydrate_task(&db, tracks).await;
                    let _ = tx.send(GuiEvent::SearchMore { token, tracks });
                }
                Err(e) => {
                    let _ = tx.send(GuiEvent::SearchMoreError {
                        token,
                        err: e.to_string(),
                    });
                }
            }
        });
        self.search_task = Some(task.abort_handle());
    }

    pub(super) fn start_playlist_import(&mut self, url: String, custom_name: String) {
        let url = url.trim().to_string();
        if url.is_empty() || self.import_busy {
            return;
        }
        let Some(source) = importer::detect_source(&url) else {
            self.notify("Enlace no reconocido: usa Spotify, YouTube Music, Apple Music o un código de FreePlay", theme().danger);
            return;
        };
        // Un codigo de FreePlay se lee sin conexion; los enlaces necesitan red.
        if net::is_offline() && source != ImportSource::FreePlay {
            self.notify(
                "Desactiva el modo sin conexión para importar enlaces",
                theme().info,
            );
            return;
        }
        self.import_busy = true;
        self.import_modal = None;
        self.notify("Leyendo playlist...", theme().info);
        let yt = self.yt.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let imported = match importer::fetch_playlist(&yt, &url).await {
                Ok(pl) => pl,
                Err(e) => {
                    let _ = tx.send(GuiEvent::ImportError(format!("{e:#}")));
                    return;
                }
            };

            let tracks: Vec<Option<Track>> = match imported.tracks {
                ImportedTracks::Resolved(list) => list.into_iter().map(Some).collect(),
                ImportedTracks::External(list) => {
                    let total = list.len();
                    let _ = tx.send(GuiEvent::ImportProgress { done: 0, total });
                    let sem = Arc::new(tokio::sync::Semaphore::new(IMPORT_CONCURRENCY));
                    let mut set = tokio::task::JoinSet::new();
                    for (idx, ext) in list.into_iter().enumerate() {
                        let yt = yt.clone();
                        let sem = sem.clone();
                        set.spawn(async move {
                            let _permit = sem.acquire_owned().await.ok();
                            (
                                idx,
                                yt.find_best_match(&ext.artist, &ext.title, ext.duration_secs)
                                    .await,
                            )
                        });
                    }
                    let mut out = vec![None; total];
                    let mut done = 0;
                    while let Some(res) = set.join_next().await {
                        if let Ok((idx, tr)) = res {
                            out[idx] = tr;
                        }
                        done += 1;
                        if done % 5 == 0 || done == total {
                            let _ = tx.send(GuiEvent::ImportProgress { done, total });
                        }
                    }
                    out
                }
            };

            let total = tracks.len();
            let found: Vec<Track> = tracks.into_iter().flatten().collect();
            if found.is_empty() {
                let _ = tx.send(GuiEvent::ImportError(
                    "No se encontro ninguna cancion de la playlist en YouTube.".to_string(),
                ));
                return;
            }

            let base = if custom_name.trim().is_empty() {
                imported.name.clone()
            } else {
                custom_name.trim().to_string()
            };
            let base = if base.is_empty() {
                format!("Importada de {}", imported.source.label())
            } else {
                base
            };
            let missing = total - found.len();
            let saved = db_task(&db, move |db| save_imported_playlist(db, &base, &found))
                .await
                .unwrap_or_else(|| Err(anyhow::anyhow!("la tarea se interrumpio")));
            let (pl, added) = match saved {
                Ok(saved) => saved,
                Err(e) => {
                    let _ = tx.send(GuiEvent::ImportError(format!(
                        "No se pudo crear la playlist: {e}"
                    )));
                    return;
                }
            };
            let _ = tx.send(GuiEvent::ImportDone {
                playlist_id: pl.id,
                name: pl.nombre,
                added,
                missing,
            });
        });
    }
}

/// Crea la playlist importada con sus canciones y devuelve cuantas se agregaron.
fn save_imported_playlist(
    db: &MusicDatabase,
    base: &str,
    tracks: &[Track],
) -> Result<(Playlist, usize)> {
    // El nombre de playlist es unico: si ya existe, se numera.
    let existing: HashSet<String> = db
        .list_playlists()
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.nombre.to_lowercase())
        .collect();
    let mut name = base.to_string();
    let mut n = 2;
    while existing.contains(&name.to_lowercase()) {
        name = format!("{base} ({n})");
        n += 1;
    }
    let pl = db.create_playlist(&name)?;
    let added = db.add_songs_to_playlist(pl.id, tracks)?;
    Ok((pl, added))
}

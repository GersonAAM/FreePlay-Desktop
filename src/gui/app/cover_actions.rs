use super::*;

impl FreePlayGui {
    pub(super) fn reload_custom_covers(&mut self) {
        self.custom_song_covers = self.db.custom_song_covers().unwrap_or_default();
    }

    pub(super) fn reload_settings_lists(&mut self) {
        let (db, tx) = (self.db.clone(), self.tx.clone());
        self.rt.spawn_blocking(move || {
            let _ = tx.send(GuiEvent::OfflineSongsLoaded(
                db.offline_songs().unwrap_or_default(),
            ));
        });
        self.refresh_playlists();
    }

    /// Portada de una cancion para pintarla a `side` puntos por lado.
    pub(super) fn cover_for(&mut self, track: &Track, side: f32) -> Option<CoverArt> {
        let custom = self
            .custom_song_covers
            .get(&track.youtube_id)
            .map(String::as_str);
        self.covers.for_track(track, custom, side)
    }

    pub(super) fn playlist_art(&mut self, playlist_id: i64, side: f32) -> Option<CoverArt> {
        let custom = self
            .playlists
            .iter()
            .find(|p| p.id == playlist_id)
            .and_then(|p| p.cover_path.as_deref());
        if let Some(art) = custom.and_then(|path| self.covers.from_path(path, side)) {
            return Some(art);
        }
        let first = self.playlist_first_track.get(&playlist_id)?;
        let custom = self
            .custom_song_covers
            .get(&first.youtube_id)
            .map(String::as_str);
        self.covers.for_track(first, custom, side)
    }

    pub(super) fn has_custom_cover(&self, target: &CoverTarget) -> bool {
        match target {
            CoverTarget::Song(t) => self.custom_song_covers.contains_key(&t.youtube_id),
            CoverTarget::Playlist(id) => self
                .playlists
                .iter()
                .any(|p| p.id == *id && p.cover_path.is_some()),
        }
    }

    pub(super) fn pick_cover(&mut self, target: CoverTarget) {
        if self.cover_dialog_open {
            return;
        }
        self.cover_dialog_open = true;
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let picked = rfd::AsyncFileDialog::new()
                .set_title("Elegir portada")
                .add_filter("Imagenes", &["jpg", "jpeg", "png", "webp"])
                .pick_file()
                .await;
            let result = match picked {
                None => None,
                Some(handle) => {
                    let src = handle.path().to_path_buf();
                    let key = target.file_key();
                    let res = tokio::task::spawn_blocking(move || import_custom_cover(&src, &key))
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r.map_err(|e| e.to_string()));
                    Some(res)
                }
            };
            let _ = tx.send(GuiEvent::CoverPicked { target, result });
        });
    }

    pub(super) fn apply_custom_cover(&mut self, target: CoverTarget, path: &std::path::Path) {
        let new_path = path.to_string_lossy().to_string();
        let result = match &target {
            CoverTarget::Song(track) => {
                self.forget_custom_cover(&target);
                self.db
                    .upsert_song(track)
                    .and_then(|_| self.db.set_song_cover(&track.youtube_id, Some(&new_path)))
            }
            CoverTarget::Playlist(id) => {
                self.forget_custom_cover(&target);
                self.db.set_playlist_cover(*id, Some(&new_path))
            }
        };
        match result {
            Ok(()) => self.notify("Portada actualizada", theme().success),
            Err(e) => {
                remove_custom_cover_file(&new_path);
                self.notify(
                    &format!("No se pudo guardar la portada: {e}"),
                    theme().danger,
                );
            }
        }
        self.reload_custom_covers();
        self.refresh_playlists();
    }

    /// Borra del disco y de la cache la portada personalizada anterior.
    pub(super) fn forget_custom_cover(&mut self, target: &CoverTarget) {
        let old = match target {
            CoverTarget::Song(t) => self.custom_song_covers.get(&t.youtube_id).cloned(),
            CoverTarget::Playlist(id) => self
                .playlists
                .iter()
                .find(|p| p.id == *id)
                .and_then(|p| p.cover_path.clone()),
        };
        if let Some(old) = old {
            self.covers.invalidate(&old);
            remove_custom_cover_file(&old);
        }
    }

    pub(super) fn delete_song_from_library(&mut self, track: &Track) {
        let Some(song_id) = track.id else {
            return;
        };
        match self.db.delete_song(song_id) {
            Ok(cover) => {
                if let Some(path) =
                    cover.or_else(|| self.custom_song_covers.get(&track.youtube_id).cloned())
                {
                    self.covers.invalidate(&path);
                    remove_custom_cover_file(&path);
                }
                let (yt, id) = (self.yt.clone(), track.youtube_id.clone());
                self.rt.spawn_blocking(move || yt.delete_offline_file(&id));
                self.reload_custom_covers();
                self.refresh_playlists();
                self.refresh_visible_collection(None);
                self.notify(
                    &format!("'{}' eliminada de la biblioteca", track.titulo),
                    theme().info,
                );
            }
            Err(e) => self.notify(&format!("No se pudo eliminar: {e}"), theme().danger),
        }
    }

    pub(super) fn reset_cover(&mut self, target: CoverTarget) {
        self.forget_custom_cover(&target);
        let res = match &target {
            CoverTarget::Song(t) => self.db.set_song_cover(&t.youtube_id, None),
            CoverTarget::Playlist(id) => self.db.set_playlist_cover(*id, None),
        };
        self.reload_custom_covers();
        self.refresh_playlists();
        match res {
            Ok(()) => self.notify("Portada restaurada", theme().success),
            Err(e) => self.notify(&format!("Error al restaurar: {e}"), theme().danger),
        }
    }
}

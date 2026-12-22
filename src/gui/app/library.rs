use super::*;

/// Alto de la franja junto a los bordes que activa el desplazamiento al arrastrar.
const EDGE_ZONE: f32 = 56.0;
/// Velocidad inicial del desplazamiento automatico (px/s).
const SCROLL_MIN_SPEED: f32 = 360.0;
/// Velocidad maxima del desplazamiento automatico (px/s).
const SCROLL_MAX_SPEED: f32 = 3200.0;
/// Segundos en el borde hasta alcanzar la velocidad maxima.
const SCROLL_RAMP_SECS: f32 = 1.6;

impl FreePlayGui {
    pub(super) fn render_collection_header(&mut self, ui: &mut egui::Ui, playlist_id: Option<i64>) {
        let (kind_label, title) = match playlist_id {
            Some(_) => ("Playlist", self.active_playlist_name.clone()),
            None => ("Colección", "Biblioteca".to_string()),
        };
        let editing = playlist_id.is_some()
            && self.playlist_edit.as_ref().map(|e| Some(e.playlist_id)) == Some(playlist_id);
        let (count, total_secs) = match (&self.playlist_edit, editing) {
            (Some(e), true) => (
                e.tracks.len(),
                e.tracks.iter().map(|t| t.duracion).sum::<u64>(),
            ),
            _ => (
                self.displayed_tracks.len(),
                self.displayed_tracks.iter().map(|t| t.duracion).sum(),
            ),
        };
        let playlist =
            playlist_id.and_then(|id| self.playlists.iter().find(|p| p.id == id).cloned());
        let art = playlist_id.and_then(|id| self.playlist_art(id, HEADER_COVER));

        let mut play_all = false;
        let mut download = false;
        let mut change_cover = false;
        let mut reset_cover = false;
        let mut start_edit = false;
        let mut save_edit = false;
        let mut cancel_edit = false;
        let mut new_sort: Option<PlaylistSort> = None;
        let mut pl_actions = Vec::new();
        ui.horizontal(|ui| {
            let side = HEADER_COVER;
            let (rect, cover_resp) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
            soft_shadow(ui.painter(), rect, 16, 36, 160);
            if playlist_id.is_some() {
                paint_cover(ui, rect, art.as_ref(), 16, &title);
                if cover_resp.hovered() {
                    ui.painter().rect_filled(rect, CornerRadius::same(16), Color32::from_black_alpha(140));
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        "Cambiar portada",
                        FontId::proportional(13.0),
                        Color32::WHITE,
                    );
                }
                if let Some(pl) = &playlist {
                    self.show_playlist_context_menu(&cover_resp, pl, &mut pl_actions);
                }
                if cover_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    change_cover = true;
                }
            } else {
                self.paint_library_mosaic(ui, rect);
            }

            ui.add_space(22.0);
            ui.vertical(|ui| {
                ui.add_space(18.0);
                ui.label(
                    bold(if editing { "Editando playlist" } else { kind_label }, 12.0)
                        .color(if editing { theme().accent_text } else { theme().text_secondary }),
                );
                if let (true, Some(edit)) = (editing, self.playlist_edit.as_mut()) {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut edit.name)
                            .font(semibold(26.0))
                            .margin(egui::Margin::symmetric(12, 6))
                            .text_color(theme().text_on_control)
                            .hint_text("Nombre de la playlist")
                            .desired_width((ui.available_width() - 20.0).min(520.0)),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        save_edit = true;
                    }
                } else {
                    ui.add(
                        egui::Label::new(bold(&title, 34.0))
                            .truncate(),
                    );
                }
                let mut sub = format!("{count} canciones · {}", human_duration(total_secs));
                if editing {
                    sub.push_str(" · Arrastra el asa o usa las flechas para reordenar");
                } else if playlist.as_ref().map(|p| p.offline).unwrap_or(false) {
                    sub.push_str(" · Disponible offline");
                }
                ui.label(RichText::new(sub).size(13.0).color(theme().text_secondary));
                ui.add_space(12.0);
                if editing {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(9.0, 8.0);
                        if ui
                            .add(TactileButton::new("Guardar", ButtonKind::Primary).icon(Icon::Check))
                            .clicked()
                        {
                            save_edit = true;
                        }
                        if ui.add(TactileButton::new("Cancelar", ButtonKind::Ghost)).clicked() {
                            cancel_edit = true;
                        }
                        if secondary_icon_button(ui, Icon::Image, "Cambiar portada…").clicked() {
                            change_cover = true;
                        }
                        if playlist.as_ref().is_some_and(|p| p.cover_path.is_some())
                            && secondary_button(ui, "Restaurar portada").clicked()
                        {
                            reset_cover = true;
                        }
                    });
                    return;
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(9.0, 8.0);
                    if round_fill_button(ui, Icon::Play, 50.0, theme().accent, theme().on_accent)
                        .on_hover_text("Reproducir")
                        .clicked()
                    {
                        play_all = true;
                    }
                    if let Some(pl) = &playlist {
                        let downloading = self.downloading_playlists.contains_key(&pl.id);
                        let label = if downloading {
                            "Descargando…"
                        } else if pl.offline {
                            "Descargada · Actualizar"
                        } else {
                            "Descargar Offline"
                        };
                        if secondary_icon_button(ui, if pl.offline && !downloading { Icon::Check } else { Icon::Download }, label).clicked() && !downloading {
                            download = true;
                        }
                        if secondary_icon_button(ui, Icon::Edit, "Editar").on_hover_text("Cambiar nombre, portada y orden").clicked() {
                            start_edit = true;
                        }
                        if secondary_icon_button(ui, Icon::Share, "Compartir")
                            .on_hover_text("Copia un código con las canciones para pegarlo en «Importar playlist»")
                            .clicked()
                        {
                            pl_actions.push(PlaylistAction::Share(pl.id));
                        }
                        let sort_resp = secondary_icon_button(ui, Icon::Sort, &format!("Ordenar: {}", pl.orden.label()))
                            .on_hover_text("Cambiar el orden de las canciones");
                        egui::Popup::menu(&sort_resp).show(|ui| {
                            ui.set_min_width(210.0);
                            for sort in PlaylistSort::ALL {
                                if ui.selectable_label(pl.orden == sort, sort.label()).clicked() && pl.orden != sort {
                                    new_sort = Some(sort);
                                }
                            }
                        });
                    }
                });
            });
        });

        if start_edit {
            if let Some(pl) = &playlist {
                let tracks = self.db.get_playlist_songs(pl.id, "").unwrap_or_default();
                self.playlist_edit = Some(PlaylistEdit {
                    playlist_id: pl.id,
                    name: pl.nombre.clone(),
                    original_ids: tracks.iter().filter_map(|t| t.id).collect(),
                    tracks,
                    drag_from: None,
                    drop_at: None,
                    edge_since: None,
                });
            }
        }
        if save_edit {
            self.save_playlist_edit();
        }
        if let (Some(sort), Some(id)) = (new_sort, playlist_id) {
            match self.db.set_playlist_sort(id, sort) {
                Ok(()) => {
                    self.refresh_playlists();
                    self.refresh_visible_collection(Some(id));
                }
                Err(e) => self.notify(&format!("No se pudo cambiar el orden: {e}"), theme().danger),
            }
        }
        if cancel_edit {
            self.playlist_edit = None;
        }
        if reset_cover {
            if let Some(id) = playlist_id {
                self.reset_cover(CoverTarget::Playlist(id));
            }
        }

        if play_all {
            let tracks = self.displayed_tracks.clone();
            self.play_tracks_from_start(tracks);
        }
        if download {
            self.download_active_playlist_offline();
        }
        if change_cover {
            if let Some(id) = playlist_id {
                self.pick_cover(CoverTarget::Playlist(id));
            }
        }
        self.apply_playlist_actions(pl_actions);
    }

    pub(super) fn paint_library_mosaic(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let firsts: Vec<Track> = self.displayed_tracks.iter().take(4).cloned().collect();
        let arts: Vec<Option<CoverArt>> = firsts
            .iter()
            .map(|t| self.cover_for(t, rect.width() / 2.0))
            .collect();
        if arts.len() == 4 && arts.iter().all(Option::is_some) {
            let half = rect.width() / 2.0;
            let r = 16u8;
            let radii = [
                CornerRadius {
                    nw: r,
                    ne: 0,
                    sw: 0,
                    se: 0,
                },
                CornerRadius {
                    nw: 0,
                    ne: r,
                    sw: 0,
                    se: 0,
                },
                CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: r,
                    se: 0,
                },
                CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: 0,
                    se: r,
                },
            ];
            for (i, art) in arts.iter().enumerate() {
                let Some(art) = art else { continue };
                let q = Rect::from_min_size(
                    rect.min + vec2((i % 2) as f32 * half, (i / 2) as f32 * half),
                    Vec2::splat(half),
                );
                egui::Image::from_texture(egui::load::SizedTexture::from_handle(&art.texture))
                    .corner_radius(radii[i])
                    .paint_at(ui, q);
            }
        } else {
            let first = arts.into_iter().next().flatten();
            paint_cover(ui, rect, first.as_ref(), 16, "Biblioteca");
        }
    }

    pub(super) fn render_simple_header(
        &mut self,
        ui: &mut egui::Ui,
        title: &str,
        subtitle: &str,
        show_play: bool,
    ) {
        let mut play = false;
        ui.horizontal(|ui| {
            let text_w = (ui.available_width() - 70.0).max(120.0);
            ui.vertical(|ui| {
                ui.set_max_width(text_w);
                ui.add(egui::Label::new(bold(title, 28.0)).truncate());
                ui.label(
                    RichText::new(subtitle)
                        .size(13.0)
                        .color(theme().text_secondary),
                );
            });
            if show_play && !self.displayed_tracks.is_empty() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if round_fill_button(ui, Icon::Play, 46.0, theme().accent, theme().on_accent)
                        .on_hover_text("Reproducir")
                        .clicked()
                    {
                        play = true;
                    }
                });
            }
        });
        if play {
            if self.search_is_playlist {
                let tracks = self.displayed_tracks.clone();
                self.play_tracks_from_start(tracks);
            } else {
                self.play_track_at_row(0);
            }
        }
    }

    // ------------------------------------------------------------------
    // Lista de canciones
    // ------------------------------------------------------------------

    /// Campo para buscar por titulo en una playlist descargada. Si deja de
    /// estarlo con una busqueda activa, sigue visible para poder quitarla.
    pub(super) fn render_playlist_search(&mut self, ui: &mut egui::Ui) {
        let offline = self
            .playlists
            .iter()
            .any(|p| Some(p.id) == self.active_playlist_id && p.offline);
        if !offline && self.playlist_search.is_empty() {
            return;
        }
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let input_w = (ui.available_width() - 130.0).clamp(160.0, 360.0);
            field_frame().show(ui, |ui| {
                ui.set_width(input_w);
                search_glyph(ui);
                changed = ui
                    .add(
                        egui::TextEdit::singleline(&mut self.playlist_search)
                            .id(egui::Id::new("playlist_search_field"))
                            .frame(false)
                            .desired_width(f32::INFINITY)
                            .font(FontId::proportional(13.5))
                            .text_color(theme().text_on_control)
                            .hint_text("Buscar por título en esta playlist…"),
                    )
                    .changed();
            });
            if !self.playlist_search.is_empty() && secondary_button(ui, "Limpiar").clicked() {
                self.playlist_search.clear();
                changed = true;
            }
        });
        ui.add_space(10.0);
        if changed {
            self.refresh_visible_collection(self.active_playlist_id);
        }
    }

    pub(super) fn render_track_list(&mut self, ui: &mut egui::Ui) {
        if self.displayed_tracks.is_empty() {
            if self.tracks_loading {
                return;
            }
            if self.active_view == ViewKind::Playlist && !self.playlist_search.trim().is_empty() {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("Ningún título coincide con la búsqueda")
                            .color(theme().text_secondary)
                            .size(16.0),
                    );
                });
                return;
            }
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new("No hay canciones en esta vista todavía")
                        .color(theme().text_secondary)
                        .size(16.0),
                );
                ui.label(
                    RichText::new("Busca en YouTube y guarda tus favoritas para verlas aquí.")
                        .color(theme().text_muted)
                        .size(13.0),
                );
            });
            return;
        }
        let tracks = std::mem::take(&mut self.displayed_tracks);
        let cur_vid = self
            .cached_status
            .current_track
            .as_ref()
            .map(|t| t.youtube_id.clone())
            .unwrap_or_default();
        let playing = self.cached_status.is_playing;
        let in_queue = self.active_view == ViewKind::Queue;
        let in_playlist = (self.active_view == ViewKind::Playlist)
            .then_some(self.active_playlist_id)
            .flatten();
        let now_t = self.start_instant.elapsed().as_secs_f32();
        let mut actions: Vec<RowAction> = Vec::new();
        let mut near_end = false;

        // Cabecera de columnas
        let w = ui.available_width();
        let (hdr, _) = ui.allocate_exact_size(vec2(w, 26.0), Sense::hover());
        let p = ui.painter();
        p.text(
            pos2(hdr.left() + 22.0, hdr.center().y),
            Align2::CENTER_CENTER,
            "#",
            FontId::proportional(12.0),
            theme().text_muted,
        );
        p.text(
            pos2(hdr.left() + 44.0, hdr.center().y),
            Align2::LEFT_CENTER,
            "Título",
            FontId::proportional(12.0),
            theme().text_muted,
        );
        p.text(
            pos2(hdr.right() - 14.0, hdr.center().y),
            Align2::RIGHT_CENTER,
            "Duración",
            FontId::proportional(12.0),
            theme().text_muted,
        );
        p.hline(
            hdr.x_range(),
            hdr.bottom(),
            Stroke::new(1.0_f32, theme().border_subtle),
        );
        ui.add_space(4.0);

        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .id_salt("track_list")
                .auto_shrink([false, false])
                .show_rows(ui, ROW_H, tracks.len(), |ui, range| {
                    near_end = range.end + 5 >= tracks.len();
                    // Solo el origen de las filas visibles.
                    let sources = if in_queue {
                        self.player.queue_sources(range.clone())
                    } else {
                        Vec::new()
                    };
                    for (row, i) in range.enumerate() {
                        let tr = &tracks[i];
                        let source = sources.get(row).copied();
                        self.track_row(
                            ui,
                            i,
                            tr,
                            tr.youtube_id == cur_vid,
                            playing,
                            now_t,
                            source,
                            in_playlist,
                            &mut actions,
                        );
                    }
                });
        });

        self.displayed_tracks = tracks;
        for a in actions {
            self.apply_row_action(a);
        }
        if near_end && self.active_view == ViewKind::SearchResults {
            self.load_more_search_results();
        }
    }

    pub(super) fn save_playlist_edit(&mut self) {
        let Some(edit) = self.playlist_edit.take() else {
            return;
        };
        let pl_id = edit.playlist_id;
        let new_name = edit.name.trim().to_string();
        if new_name.is_empty() {
            self.notify(
                "El nombre de la playlist no puede estar vacío",
                theme().danger,
            );
            self.playlist_edit = Some(edit);
            return;
        }
        if new_name != self.active_playlist_name {
            if let Err(e) = self.db.rename_playlist(pl_id, &new_name) {
                let msg = if e.to_string().contains("UNIQUE") {
                    format!("Ya existe una playlist llamada '{new_name}'")
                } else {
                    format!("No se pudo renombrar: {e}")
                };
                self.notify(&msg, theme().danger);
                self.playlist_edit = Some(edit);
                return;
            }
        }
        let ids: Vec<i64> = edit.tracks.iter().filter_map(|t| t.id).collect();
        let kept: HashSet<i64> = ids.iter().copied().collect();
        let original_kept: Vec<i64> = edit
            .original_ids
            .iter()
            .copied()
            .filter(|id| kept.contains(id))
            .collect();
        // Reordenar a mano fija el orden personalizado; si solo se quitaron
        // canciones se respeta el orden que ya tenia la playlist.
        let reordered = ids != original_kept;
        let was_custom = self
            .playlists
            .iter()
            .find(|p| p.id == pl_id)
            .is_some_and(|p| p.orden == PlaylistSort::Custom);
        let result = if reordered {
            self.db
                .set_playlist_order(pl_id, &ids)
                .and_then(|_| self.db.set_playlist_sort(pl_id, PlaylistSort::Custom))
        } else {
            edit.original_ids
                .iter()
                .filter(|id| !kept.contains(id))
                .try_for_each(|id| self.db.remove_song_from_playlist(pl_id, *id))
        };
        if let Err(e) = result {
            self.notify(&format!("No se pudo guardar el orden: {e}"), theme().danger);
            self.playlist_edit = Some(edit);
            return;
        }
        self.refresh_playlists();
        if let Some(pl) = self.db.get_playlist(pl_id).ok().flatten() {
            self.load_playlist(&pl, "");
        }
        let removed = edit.original_ids.len().saturating_sub(ids.len());
        let mut msg = "Playlist guardada".to_string();
        if removed > 0 {
            msg.push_str(&format!(" · {removed} canciones quitadas"));
        }
        if reordered && !was_custom {
            msg.push_str(" · Orden personalizado");
        }
        self.notify(&msg, theme().success);
    }

    pub(super) fn render_playlist_edit_list(&mut self, ui: &mut egui::Ui) {
        let Some(mut edit) = self.playlist_edit.take() else {
            return;
        };
        if edit.tracks.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new("Esta playlist quedó vacía")
                        .color(theme().text_secondary)
                        .size(16.0),
                );
            });
            self.playlist_edit = Some(edit);
            return;
        }

        let w = ui.available_width();
        let (hdr, _) = ui.allocate_exact_size(vec2(w, 26.0), Sense::hover());
        let p = ui.painter();
        p.text(
            pos2(hdr.left() + 52.0, hdr.center().y),
            Align2::CENTER_CENTER,
            "#",
            FontId::proportional(12.0),
            theme().text_muted,
        );
        p.text(
            pos2(hdr.left() + 74.0, hdr.center().y),
            Align2::LEFT_CENTER,
            "Título",
            FontId::proportional(12.0),
            theme().text_muted,
        );
        p.hline(
            hdr.x_range(),
            hdr.bottom(),
            Stroke::new(1.0_f32, theme().border_subtle),
        );
        ui.add_space(4.0);

        let (pointer, released) = ui.input(|i| {
            (
                i.pointer.interact_pos(),
                i.pointer.any_released() || !i.pointer.primary_down(),
            )
        });
        let n = edit.tracks.len();
        let mut actions = Vec::new();
        let mut drop_at = None;
        let mut drop_line: Option<(f32, std::ops::RangeInclusive<f32>)> = None;

        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .id_salt("playlist_edit_list")
                .auto_shrink([false, false])
                .show_rows(ui, ROW_H, n, |ui, range| {
                    let clip = ui.clip_rect();
                    for i in range {
                        let tr = &edit.tracks[i];
                        let w = ui.available_width();
                        let (rect, _) = ui.allocate_exact_size(vec2(w, ROW_H), Sense::hover());
                        let row = rect.shrink2(vec2(0.0, 2.0));
                        let painter = ui.painter().clone();
                        let dragged = edit.drag_from == Some(i);
                        if dragged {
                            painter.rect_filled(
                                row,
                                CornerRadius::same(R_CONTROL),
                                theme().accent_text.gamma_multiply(0.18),
                            );
                        } else if ui.rect_contains_pointer(rect) && edit.drag_from.is_none() {
                            painter.rect_filled(
                                row,
                                CornerRadius::same(R_CONTROL),
                                theme().wash(0.06),
                            );
                        }

                        // Asa para arrastrar
                        let handle = Rect::from_center_size(
                            pos2(row.left() + 18.0, row.center().y),
                            vec2(30.0, ROW_H - 8.0),
                        );
                        let h_resp = ui
                            .interact(
                                handle,
                                ui.id().with(("edit_drag", tr.youtube_id.as_str())),
                                Sense::drag(),
                            )
                            .on_hover_cursor(egui::CursorIcon::Grab);
                        if h_resp.drag_started() {
                            edit.drag_from = Some(i);
                        }
                        let h_col = if h_resp.hovered() || dragged {
                            theme().text_primary
                        } else {
                            theme().text_muted
                        };
                        for k in -1..=1 {
                            let y = handle.center().y + k as f32 * 5.0;
                            painter.hline(
                                handle.center().x - 7.0..=handle.center().x + 7.0,
                                y,
                                Stroke::new(1.6_f32, h_col),
                            );
                        }

                        painter.text(
                            pos2(row.left() + 52.0, row.center().y),
                            Align2::CENTER_CENTER,
                            format!("{}", i + 1),
                            FontId::proportional(13.0),
                            theme().text_muted,
                        );
                        let thumb = Rect::from_min_size(
                            pos2(row.left() + 74.0, row.center().y - 20.0),
                            Vec2::splat(40.0),
                        );
                        let art = self.cover_for(tr, thumb.width());
                        paint_cover(ui, thumb, art.as_ref(), 8, &tr.titulo);

                        // Controles a la derecha
                        let btn = vec2(30.0, 26.0);
                        let y0 = row.center().y - btn.y / 2.0;
                        let r_remove = Rect::from_min_size(
                            pos2(row.right() - 14.0 - 64.0, y0),
                            vec2(66.0, btn.y),
                        );
                        let r_down =
                            Rect::from_min_size(pos2(r_remove.left() - 8.0 - btn.x, y0), btn);
                        let r_up = Rect::from_min_size(pos2(r_down.left() - 6.0 - btn.x, y0), btn);
                        if i > 0
                            && arrow_button(ui, r_up, ("up", i), true)
                                .on_hover_text("Subir")
                                .clicked()
                        {
                            actions.push(EditRowAction::MoveUp(i));
                        }
                        if i + 1 < n
                            && arrow_button(ui, r_down, ("down", i), false)
                                .on_hover_text("Bajar")
                                .clicked()
                        {
                            actions.push(EditRowAction::MoveDown(i));
                        }
                        if overlay_button(ui, r_remove, ("rm", i), "Quitar").clicked() {
                            actions.push(EditRowAction::Remove(i));
                        }

                        let tx = thumb.right() + 12.0;
                        let max_w = (r_up.left() - 16.0 - tx).max(60.0);
                        painter.galley(
                            pos2(tx, row.center().y - 18.0),
                            trunc_galley_font(
                                ui,
                                &tr.titulo,
                                semibold(13.5),
                                theme().text_primary,
                                max_w,
                            ),
                            theme().text_primary,
                        );
                        painter.galley(
                            pos2(tx, row.center().y + 3.0),
                            trunc_galley(ui, &tr.canal, 12.5, theme().text_secondary, max_w),
                            theme().text_secondary,
                        );

                        // Destino de la cancion arrastrada
                        if let (Some(_), Some(pos)) = (edit.drag_from, pointer) {
                            if pos.y >= rect.top()
                                && pos.y < rect.bottom()
                                && clip.y_range().contains(pos.y)
                            {
                                let before = pos.y < rect.center().y;
                                drop_at = Some(if before { i } else { i + 1 });
                                let y = if before { rect.top() } else { rect.bottom() };
                                drop_line = Some((y, rect.left()..=rect.right()));
                            }
                        }
                    }

                    if edit.drag_from.is_some() {
                        if let Some((y, xr)) = drop_line.clone() {
                            ui.painter()
                                .hline(xr, y, Stroke::new(2.5_f32, theme().accent_text));
                        }
                        // Desplazamiento automatico al arrastrar cerca de los bordes.
                        // La velocidad crece mientras el puntero sigue en el borde.
                        let dir = pointer.and_then(|pos| {
                            if pos.y < clip.top() + EDGE_ZONE {
                                Some((1.0, clip.top() + EDGE_ZONE - pos.y))
                            } else if pos.y > clip.bottom() - EDGE_ZONE {
                                Some((-1.0, pos.y - (clip.bottom() - EDGE_ZONE)))
                            } else {
                                None
                            }
                        });
                        if let Some((sign, depth)) = dir {
                            let (now, dt) = ui.input(|i| (i.time, i.stable_dt.min(0.1)));
                            let since = *edit.edge_since.get_or_insert(now);
                            let t = ((now - since) as f32 / SCROLL_RAMP_SECS).clamp(0.0, 1.0);
                            let ramp = t * t * (3.0 - 2.0 * t);
                            let speed =
                                SCROLL_MIN_SPEED + (SCROLL_MAX_SPEED - SCROLL_MIN_SPEED) * ramp;
                            let depth = (depth / EDGE_ZONE).clamp(0.35, 1.0);
                            ui.scroll_with_delta(vec2(0.0, sign * speed * depth * dt));
                            ui.ctx().request_repaint();
                        } else {
                            edit.edge_since = None;
                        }
                    }
                });
        });

        if edit.drag_from.is_some() {
            if drop_at.is_some() {
                edit.drop_at = drop_at;
            }
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            if released {
                if let (Some(from), Some(to)) = (edit.drag_from, edit.drop_at) {
                    let item = edit.tracks.remove(from);
                    let to = if to > from { to - 1 } else { to };
                    edit.tracks.insert(to.min(edit.tracks.len()), item);
                }
                edit.drag_from = None;
                edit.drop_at = None;
                edit.edge_since = None;
            }
        }

        for a in actions {
            match a {
                EditRowAction::MoveUp(i) if i > 0 => edit.tracks.swap(i, i - 1),
                EditRowAction::MoveDown(i) if i + 1 < edit.tracks.len() => {
                    edit.tracks.swap(i, i + 1)
                }
                EditRowAction::Remove(i) if i < edit.tracks.len() => {
                    edit.tracks.remove(i);
                }
                _ => {}
            }
        }
        self.playlist_edit = Some(edit);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn track_row(
        &mut self,
        ui: &mut egui::Ui,
        i: usize,
        tr: &Track,
        is_cur: bool,
        playing: bool,
        now_t: f32,
        source: Option<QueueSource>,
        in_playlist: Option<i64>,
        actions: &mut Vec<RowAction>,
    ) {
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, ROW_H), Sense::click());
        let hovered = ui.rect_contains_pointer(rect);
        let painter = ui.painter().clone();
        let row = rect.shrink2(vec2(0.0, 2.0));
        if is_cur {
            painter.rect_filled(row, CornerRadius::same(R_CONTROL), theme().wash(0.10));
        } else if hovered {
            painter.rect_filled(row, CornerRadius::same(R_CONTROL), theme().wash(0.06));
        }

        // Indice / indicador animado
        let idx_c = pos2(row.left() + 22.0, row.center().y);
        if is_cur {
            paint_playing_bars(
                &painter,
                Rect::from_center_size(idx_c, vec2(14.0, 14.0)),
                now_t,
                playing,
                theme().accent_text,
            );
        } else if hovered {
            paint_icon(
                &painter,
                Rect::from_center_size(idx_c, Vec2::splat(18.0)),
                Icon::Play,
                theme().text_primary,
            );
        } else {
            painter.text(
                idx_c,
                Align2::CENTER_CENTER,
                format!("{}", i + 1),
                FontId::proportional(13.0),
                theme().text_muted,
            );
        }

        // Miniatura
        let thumb = Rect::from_min_size(
            pos2(row.left() + 44.0, row.center().y - 20.0),
            Vec2::splat(40.0),
        );
        let art = self.cover_for(tr, thumb.width());
        paint_cover(ui, thumb, art.as_ref(), 8, &tr.titulo);

        // Duracion + badge
        let dur_right = row.right() - 14.0;
        painter.text(
            pos2(dur_right, row.center().y),
            Align2::RIGHT_CENTER,
            tr.duracion_formateada(),
            FontId::proportional(12.5),
            theme().text_muted,
        );
        let wide = w > 620.0;
        let mut right_edge = dur_right - 60.0;
        if wide {
            let (badge_txt, badge_fg) = match source {
                Some(QueueSource::User) => ("Cola", theme().info),
                Some(QueueSource::Radio) => ("Radio", theme().accent_text),
                _ if tr.local_ok => ("Offline", theme().success),
                _ => ("Stream", theme().text_muted),
            };
            let badge = pill(
                &painter,
                pos2(right_edge, row.center().y),
                badge_txt,
                badge_fg,
                badge_fg.gamma_multiply(0.11),
            );
            right_edge = badge.left() - 10.0;
        }

        // Botones al pasar el raton
        let btn_h = 26.0;
        let btn_w = [64.0, 70.0];
        let reserved = btn_w[0] + btn_w[1] + 12.0;
        if hovered {
            let r_save = Rect::from_min_size(
                pos2(right_edge - btn_w[1], row.center().y - btn_h / 2.0),
                vec2(btn_w[1], btn_h),
            );
            let r_queue = Rect::from_min_size(
                pos2(r_save.left() - 6.0 - btn_w[0], r_save.top()),
                vec2(btn_w[0], btn_h),
            );
            if overlay_button(ui, r_queue, ("q", i), "+ Cola").clicked() {
                actions.push(RowAction::Enqueue(tr.clone()));
            }
            if overlay_button(ui, r_save, ("s", i), "Guardar").clicked() {
                actions.push(RowAction::Save(tr.clone()));
            }
        }

        // Titulo + artista
        let tx = thumb.right() + 12.0;
        let max_w = (right_edge - reserved - tx).max(60.0);
        let title_col = if is_cur {
            theme().accent_text
        } else {
            theme().text_primary
        };
        painter.galley(
            pos2(tx, row.center().y - 18.0),
            trunc_galley_font(ui, &tr.titulo, semibold(13.5), title_col, max_w),
            title_col,
        );
        painter.galley(
            pos2(tx, row.center().y + 3.0),
            trunc_galley(ui, &tr.canal, 12.5, theme().text_secondary, max_w),
            theme().text_secondary,
        );

        if resp.clicked() {
            actions.push(RowAction::Play(i));
        }
        let has_custom = self.custom_song_covers.contains_key(&tr.youtube_id);
        let is_radio_pick = self.rec_scores.contains_key(&tr.youtube_id);
        let in_library =
            matches!(self.active_view, ViewKind::Library | ViewKind::Explore) && tr.id.is_some();
        resp.context_menu(|ui| {
            if ui.button("Reproducir").clicked() {
                actions.push(RowAction::Play(i));
                ui.close();
            }
            if ui.button("Agregar a la cola").clicked() {
                actions.push(RowAction::Enqueue(tr.clone()));
                ui.close();
            }
            if ui.button("Guardar en playlist…").clicked() {
                actions.push(RowAction::Save(tr.clone()));
                ui.close();
            }
            if is_radio_pick && ui.button("No me gusta").clicked() {
                actions.push(RowAction::Dislike(tr.clone()));
                ui.close();
            }
            ui.separator();
            if ui.button("Cambiar portada…").clicked() {
                actions.push(RowAction::ChangeCover(tr.clone()));
                ui.close();
            }
            if has_custom && ui.button("Restaurar portada").clicked() {
                actions.push(RowAction::ResetCover(tr.clone()));
                ui.close();
            }
            if let (Some(_), Some(song_id)) = (in_playlist, tr.id) {
                ui.separator();
                if ui.button("Quitar de esta playlist").clicked() {
                    actions.push(RowAction::RemoveFromPlaylist(song_id));
                    ui.close();
                }
            }
            if in_library {
                ui.separator();
                if ui
                    .button(RichText::new("Eliminar de la biblioteca…").color(theme().danger))
                    .clicked()
                {
                    actions.push(RowAction::DeleteFromLibrary(tr.clone()));
                    ui.close();
                }
            }
        });
    }
}

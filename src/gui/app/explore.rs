use super::*;

impl FreePlayGui {
    pub(super) fn render_explore(&mut self, ui: &mut egui::Ui) {
        self.refresh_home(false);
        let feed = self.home_feed.clone();
        let loading = self.home_loading;
        let recent: Vec<Track> = self
            .displayed_tracks
            .iter()
            .take(HOME_RECENT)
            .cloned()
            .collect();

        let mut refresh = false;
        let mut see_library = false;
        let mut play: Option<(Vec<Track>, usize)> = None;
        let mut play_recent: Option<String> = None;
        let mut open_album: Option<HomeAlbum> = None;
        let mut row_actions: Vec<RowAction> = Vec::new();
        let mut open_pl: Option<Playlist> = None;
        let mut play_pl: Option<i64> = None;
        let mut pl_actions = Vec::new();

        egui::ScrollArea::vertical()
            .id_salt("home_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Inicio").size(34.0).color(TEXT_PRIMARY).strong());
                        ui.label(
                            RichText::new("Lo nuevo de los artistas que escuchas, sus álbumes y tus playlists.")
                                .color(TEXT_SECONDARY)
                                .size(13.5),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let label = if loading { "Actualizando…" } else { "Actualizar" };
                        let resp = outline_button(ui, label).on_hover_text("Buscar lanzamientos nuevos de tus artistas");
                        if resp.clicked() && !loading {
                            refresh = true;
                        }
                    });
                });
                ui.add_space(22.0);

                // Lo nuevo de tus artistas
                home_section(ui, "Lo nuevo de tus artistas", "Canciones de sus lanzamientos más recientes");
                if feed.new_tracks.is_empty() {
                    self.home_placeholder(ui, loading);
                } else {
                    let tracks = &feed.new_tracks;
                    card_row(ui, "home_new", |ui| {
                        for (i, t) in tracks.iter().enumerate() {
                            let art = || self.cover_for(t, CARD_COVER);
                            let (resp, play_hit) =
                                media_card(ui, ("home_new", i), art, &t.titulo, &t.canal);
                            track_card_menu(&resp, t, &mut row_actions);
                            if play_hit || resp.clicked() {
                                play = Some((tracks.clone(), i));
                            }
                        }
                    });
                }
                ui.add_space(22.0);

                // Albumes y sencillos
                if !feed.albums.is_empty() || (loading && feed.is_empty()) {
                    home_section(ui, "Álbumes y sencillos", "Ábrelos como una playlist o guárdalos en tu biblioteca");
                    if feed.albums.is_empty() {
                        self.home_placeholder(ui, loading);
                    } else {
                        card_row(ui, "home_albums", |ui| {
                            for (i, album) in feed.albums.iter().enumerate() {
                                let art = || album.tracks.first().and_then(|t| self.cover_for(t, CARD_COVER));
                                let sub = format!("{} · {}", album.kind_label(), album.artist);
                                let (resp, play_hit) =
                                    media_card(ui, ("home_album", i), art, &album.title, &sub);
                                if play_hit {
                                    play = Some((album.tracks.clone(), 0));
                                } else if resp.clicked() {
                                    open_album = Some(album.clone());
                                }
                            }
                        });
                    }
                    ui.add_space(22.0);
                }

                // Tus playlists
                if !self.playlists.is_empty() {
                    home_section(ui, "Tus playlists", "");
                    let playlists = self.playlists.clone();
                    card_row(ui, "home_playlists", |ui| {
                        for pl in playlists.iter() {
                            let art = || self.playlist_art(pl.id, CARD_COVER);
                            let sub = format!("{} canciones", pl.total_canciones);
                            let (resp, play_hit) =
                                media_card(ui, ("home_pl", pl.id), art, &pl.nombre, &sub);
                            if pl.pinned && ui.is_rect_visible(resp.rect) {
                                let cover = Rect::from_min_size(resp.rect.min + vec2(9.0, 9.0), Vec2::splat(CARD_COVER));
                                let badge = Rect::from_center_size(cover.right_top() + vec2(-14.0, 14.0), Vec2::splat(22.0));
                                ui.painter().circle_filled(badge.center(), 11.0, Color32::from_black_alpha(170));
                                paint_icon(ui.painter(), badge.shrink(4.0), Icon::Pin, ACCENT_PRIMARY);
                            }
                            self.show_playlist_context_menu(&resp, pl, &mut pl_actions);
                            if play_hit {
                                play_pl = Some(pl.id);
                            } else if resp.clicked() {
                                open_pl = Some(pl.clone());
                            }
                        }
                    });
                    ui.add_space(22.0);
                }

                // Agregadas recientemente
                if !recent.is_empty() {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| home_section(ui, "Agregadas recientemente", "Lo último que guardaste"));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if outline_button(ui, "Ver biblioteca").clicked() {
                                see_library = true;
                            }
                        });
                    });
                    card_row(ui, "home_recent", |ui| {
                        for (i, t) in recent.iter().enumerate() {
                            let art = || self.cover_for(t, CARD_COVER);
                            let (resp, play_hit) =
                                media_card(ui, ("home_recent", i), art, &t.titulo, &t.canal);
                            track_card_menu(&resp, t, &mut row_actions);
                            if play_hit || resp.clicked() {
                                play_recent = Some(t.youtube_id.clone());
                            }
                        }
                    });
                } else if feed.is_empty() && !loading && !self.tracks_loading {
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("Busca en YouTube y guarda tus canciones favoritas: tu Inicio se irá llenando con lo que escuchas.")
                            .color(TEXT_MUTED)
                            .size(13.0),
                    );
                }
                ui.add_space(12.0);
            });

        if refresh {
            self.refresh_home(true);
        }
        for a in row_actions {
            self.apply_row_action(a);
        }
        self.apply_playlist_actions(pl_actions);
        if let Some((tracks, i)) = play {
            self.play_tracks_at(tracks, i);
        }
        if let Some(vid) = play_recent {
            self.play_library_from(vid);
        }
        if let Some(id) = play_pl {
            self.play_playlist(id);
        }
        if see_library {
            self.load_library("");
        } else if let Some(pl) = open_pl {
            self.load_playlist(&pl, "");
        } else if let Some(album) = open_album {
            self.open_album(album);
        }
    }

    /// Hueco de una seccion del Inicio: tarjetas en carga o un aviso.
    pub(super) fn home_placeholder(&self, ui: &mut egui::Ui, loading: bool) {
        if loading {
            let t = self.start_instant.elapsed().as_secs_f32();
            let alpha = (10.0 + 8.0 * (t * 3.0).sin()) as u8;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                for _ in 0..6 {
                    let (rect, _) = ui.allocate_exact_size(vec2(150.0, 196.0), Sense::hover());
                    let cover =
                        Rect::from_min_size(rect.min + vec2(9.0, 9.0), Vec2::splat(CARD_COVER));
                    let p = ui.painter();
                    p.rect_filled(
                        cover,
                        CornerRadius::same(10),
                        Color32::from_white_alpha(alpha),
                    );
                    let line = |y: f32, w: f32| {
                        Rect::from_min_size(pos2(cover.left(), cover.bottom() + y), vec2(w, 9.0))
                    };
                    p.rect_filled(
                        line(11.0, 110.0),
                        CornerRadius::same(4),
                        Color32::from_white_alpha(alpha),
                    );
                    p.rect_filled(
                        line(30.0, 70.0),
                        CornerRadius::same(4),
                        Color32::from_white_alpha(alpha / 2),
                    );
                }
            });
            if !self.window_invisible(ui.ctx()) {
                ui.ctx().request_repaint_after(Duration::from_millis(60));
            }
        } else {
            let msg = if net::is_offline() {
                "Sin conexión: conéctate para ver lo nuevo de tus artistas."
            } else {
                "Escucha y guarda música: aquí aparecerán los lanzamientos de los artistas que más escuchas."
            };
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(msg).color(TEXT_SECONDARY).size(13.0));
            });
        }
    }

    pub(super) fn render_album_header(&mut self, ui: &mut egui::Ui) {
        let Some(album) = self.active_album.clone() else {
            return;
        };
        let art = album
            .tracks
            .first()
            .and_then(|t| self.cover_for(t, HEADER_COVER));
        let mut play_all = false;
        let mut save = false;
        let saved = self
            .playlists
            .iter()
            .any(|p| p.nombre.eq_ignore_ascii_case(album.title.trim()));
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(HEADER_COVER), Sense::hover());
            soft_shadow(ui.painter(), rect, 12, 36, 160);
            paint_cover(ui, rect, art.as_ref(), 12, &album.title);
            ui.add_space(22.0);
            ui.vertical(|ui| {
                ui.add_space(18.0);
                ui.label(
                    RichText::new(album.kind_label().to_uppercase())
                        .size(11.5)
                        .color(TEXT_SECONDARY)
                        .strong(),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(&album.title)
                            .size(38.0)
                            .color(TEXT_PRIMARY)
                            .strong(),
                    )
                    .truncate(),
                );
                ui.label(
                    RichText::new(format!(
                        "{} · {} canciones · {}",
                        album.artist,
                        album.tracks.len(),
                        human_duration(album.total_secs())
                    ))
                    .size(13.0)
                    .color(TEXT_SECONDARY),
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    if round_fill_button(ui, Icon::Play, 50.0, ACCENT_PRIMARY, Color32::WHITE)
                        .on_hover_text("Reproducir")
                        .clicked()
                    {
                        play_all = true;
                    }
                    let label = if saved {
                        "Abrir playlist guardada"
                    } else {
                        "Guardar como playlist"
                    };
                    if outline_button(ui, label).clicked() {
                        save = true;
                    }
                });
            });
        });
        if play_all {
            let tracks = self.displayed_tracks.clone();
            self.play_tracks_from_start(tracks);
        }
        if save {
            self.save_album_as_playlist();
        }
    }
}

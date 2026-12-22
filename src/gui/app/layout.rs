use super::*;

impl FreePlayGui {
    pub(super) fn view_tint(&mut self) -> Color32 {
        // Mismo tamano que pinta la cabecera, para compartir su textura.
        let side = if self.active_view == ViewKind::Library {
            HEADER_COVER / 2.0
        } else {
            HEADER_COVER
        };
        let art = match self.active_view {
            ViewKind::Playlist => self
                .active_playlist_id
                .and_then(|id| self.playlist_art(id, side)),
            ViewKind::Library | ViewKind::Album => self.displayed_tracks.first().and_then(|t| {
                let custom = self
                    .custom_song_covers
                    .get(&t.youtube_id)
                    .map(String::as_str);
                self.covers.for_track(t, custom, side)
            }),
            _ => None,
        };
        match (self.active_view, art) {
            (_, Some(a)) => darken(a.primary, 0.55),
            (ViewKind::Explore, None) => darken(PAL_MAGENTA, 0.55),
            (ViewKind::Library, None) => darken(ACCENT_PRIMARY, 0.40),
            (ViewKind::Playlist, None) => darken(seed_color(&self.active_playlist_name), 0.55),
            _ => PAL_PLUM,
        }
    }

    pub(super) fn render_central(
        &mut self,
        ctx: &egui::Context,
        now_t: f32,
        smooth_track: Option<&Track>,
        smooth_pos: f64,
    ) {
        let immersive = self.active_view == ViewKind::Lyrics;
        let margin = if immersive {
            egui::Margin::same(0)
        } else {
            egui::Margin::symmetric(26, 18)
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG_BASE).inner_margin(margin))
            .show(ctx, |ui| {
                if immersive {
                    self.render_now_playing(ui, now_t, smooth_track, smooth_pos);
                    return;
                }

                let target = self.view_tint();
                self.header_tint = approach_color(self.header_tint, target, 0.10);
                self.tint_animating = self.header_tint != target;
                let panel = ui.max_rect().expand2(vec2(26.0, 18.0));
                let grad_h = 380.0_f32.min(panel.height());
                let tint_r = if self.active_view == ViewKind::Explore {
                    lerp_color(self.header_tint, darken(PAL_VIOLET, 0.45), 0.8)
                } else {
                    lerp_color(self.header_tint, PAL_BASE, 0.45)
                };
                paint_gradient(
                    ui.painter(),
                    Rect::from_min_size(panel.min, vec2(panel.width(), grad_h)),
                    self.header_tint,
                    tint_r,
                    BG_BASE,
                    BG_BASE,
                );

                // Salir de la playlist descarta la edicion sin guardar.
                if let Some(edit) = &self.playlist_edit {
                    if self.active_view != ViewKind::Playlist
                        || self.active_playlist_id != Some(edit.playlist_id)
                    {
                        self.playlist_edit = None;
                    }
                }

                self.render_top_bar(ui);
                ui.add_space(20.0);

                match self.active_view {
                    ViewKind::Explore => self.render_explore(ui),
                    ViewKind::Album => {
                        self.render_album_header(ui);
                        ui.add_space(18.0);
                        self.render_track_list(ui);
                    }
                    ViewKind::Library => {
                        self.render_collection_header(ui, None);
                        ui.add_space(18.0);
                        self.render_track_list(ui);
                    }
                    ViewKind::Playlist => {
                        self.render_collection_header(ui, self.active_playlist_id);
                        ui.add_space(18.0);
                        if self.playlist_edit.is_some() {
                            self.render_playlist_edit_list(ui);
                        } else {
                            self.render_playlist_search(ui);
                            self.render_track_list(ui);
                        }
                    }
                    ViewKind::SearchResults => {
                        let title = self.last_search_label.clone();
                        let count = self.displayed_tracks.len();
                        let sub = if self.search_loading_more {
                            format!("{count} resultados de YouTube · cargando 20 más...")
                        } else if self.search_has_more {
                            format!("{count} resultados de YouTube · desplázate para ver más")
                        } else {
                            format!("{count} resultados de YouTube")
                        };
                        self.render_simple_header(ui, &title, &sub, true);
                        ui.add_space(12.0);
                        self.render_track_list(ui);
                    }
                    ViewKind::Queue => {
                        let sub = if self.auto_radio_enabled {
                            format!(
                                "{} pistas · Radio Anti-Clones activa",
                                self.displayed_tracks.len()
                            )
                        } else {
                            format!("{} pistas", self.displayed_tracks.len())
                        };
                        self.render_simple_header(ui, "Cola de reproducción", &sub, false);
                        ui.add_space(12.0);
                        self.render_track_list(ui);
                    }
                    ViewKind::Visualizer => {
                        self.render_visualizer_view(ui, now_t, smooth_track, smooth_pos)
                    }
                    ViewKind::Settings => self.render_settings(ui),
                    ViewKind::Lyrics => {}
                }
            });
    }

    pub(super) fn render_top_bar(&mut self, ui: &mut egui::Ui) {
        let mut toggle_offline = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let input_w = (ui.available_width() - 420.0).clamp(180.0, 560.0);
            let mut enter = false;
            egui::Frame::new()
                .fill(Color32::from_white_alpha(16))
                .corner_radius(CornerRadius::same(20))
                .inner_margin(egui::Margin::symmetric(16, 8))
                .show(ui, |ui| {
                    ui.set_width(input_w);
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.search_input)
                            .id(egui::Id::new(SEARCH_FIELD_ID))
                            .frame(false)
                            .desired_width(input_w)
                            .font(FontId::proportional(14.0))
                            .text_color(TEXT_PRIMARY)
                            .hint_text("Buscar en YouTube, tu biblioteca o pegar un enlace…"),
                    );
                    enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                });

            egui::Frame::new()
                .fill(Color32::from_white_alpha(12))
                .corner_radius(CornerRadius::same(18))
                .inner_margin(egui::Margin::same(3))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for (mode, label) in [(SearchMode::Youtube, "Online"), (SearchMode::Local, "Local")] {
                        let active = self.search_mode == mode;
                        let btn = egui::Button::new(
                            RichText::new(label)
                                .size(12.5)
                                .color(if active { Color32::BLACK } else { TEXT_SECONDARY }),
                        )
                        .fill(if active { Color32::WHITE } else { Color32::TRANSPARENT })
                        .corner_radius(CornerRadius::same(15))
                        .min_size(vec2(64.0, 28.0));
                        if ui.add(btn).clicked() {
                            self.search_mode = mode;
                        }
                    }
                });

            let search = egui::Button::new(RichText::new("Buscar").color(Color32::WHITE).size(13.0).strong())
                .fill(lerp_color(PAL_ROSE, PAL_VIOLET, 0.4))
                .corner_radius(CornerRadius::same(18))
                .min_size(vec2(84.0, 34.0));
            if ui.add(search).clicked() || enter {
                self.run_search();
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let offline = net::is_offline();
                let (label, fill, text_col, hint) = if offline {
                    (
                        "●  Sin conexión",
                        ACCENT_GREEN,
                        Color32::BLACK,
                        "Modo sin conexión activo: no se usa la red. Solo suenan canciones descargadas. \
                         Clic para volver a conectarte.",
                    )
                } else {
                    (
                        "○  Modo sin conexión",
                        Color32::from_white_alpha(12),
                        TEXT_SECONDARY,
                        "No consumir nada de red (ideal para juegos en línea): solo canciones descargadas, \
                         sin búsquedas, radio, letras ni portadas nuevas.",
                    )
                };
                let btn = egui::Button::new(RichText::new(label).size(12.5).color(text_col).strong())
                    .fill(fill)
                    .corner_radius(CornerRadius::same(18))
                    .min_size(vec2(140.0, 34.0));
                if ui.add(btn).on_hover_text(hint).clicked() {
                    toggle_offline = Some(!offline);
                }
            });
        });
        if let Some(on) = toggle_offline {
            self.set_offline_mode(on);
        }
    }
}

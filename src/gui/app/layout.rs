use super::*;

impl FreePlayGui {
    /// Color de la luz ambiental de la vista: el de su portada o el del tema.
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
        let tk = theme();
        match (self.active_view, art) {
            (_, Some(a)) => a.primary,
            (ViewKind::Playlist, None) => seed_color(&self.active_playlist_name),
            (ViewKind::Explore | ViewKind::Library, None) => tk.glow,
            _ => lerp_color(tk.bg_base, tk.glow, 0.35),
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
            egui::Margin {
                left: 24,
                right: 24,
                top: 16,
                bottom: 12,
            }
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::new().inner_margin(margin))
            .show(ctx, |ui| {
                if immersive {
                    self.render_now_playing(ui, now_t, smooth_track, smooth_pos);
                    return;
                }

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
            let tk = theme();
            let input_w = (ui.available_width() - 470.0).clamp(150.0, 560.0);
            let mut enter = false;
            field_frame().show(ui, |ui| {
                ui.set_width(input_w);
                search_glyph(ui);
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.search_input)
                        .id(egui::Id::new(SEARCH_FIELD_ID))
                        .frame(false)
                        .desired_width(f32::INFINITY)
                        .font(FontId::proportional(13.5))
                        .text_color(tk.text_on_control)
                        .hint_text("Buscar en YouTube, tu biblioteca o pegar un enlace…"),
                );
                enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            });

            // Selector segmentado: la opcion activa sobresale del carril.
            egui::Frame::new()
                .fill(tk.wash(0.08))
                .corner_radius(CornerRadius::same(R_CONTROL + 1))
                .inner_margin(egui::Margin::same(3))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for (mode, label) in
                        [(SearchMode::Youtube, "Online"), (SearchMode::Local, "Local")]
                    {
                        let kind = if self.search_mode == mode {
                            ButtonKind::Selected
                        } else {
                            ButtonKind::Ghost
                        };
                        let btn = TactileButton::new(label, kind)
                            .text_size(12.5)
                            .min_size(vec2(62.0, 28.0));
                        if ui.add(btn).clicked() {
                            self.search_mode = mode;
                        }
                    }
                });

            if primary_button(ui, "Buscar").clicked() || enter {
                self.run_search();
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let offline = net::is_offline();
                let (btn, hint) = if offline {
                    (
                        TactileButton::new("Sin conexión", ButtonKind::Secondary)
                            .icon(Icon::WifiOff)
                            .fill(tk.success),
                        "Modo sin conexión activo: no se usa la red. Solo suenan canciones descargadas. \
                         Clic para volver a conectarte.",
                    )
                } else {
                    (
                        TactileButton::new("Modo sin conexión", ButtonKind::Secondary)
                            .icon(Icon::Wifi),
                        "No consumir nada de red (ideal para juegos en línea): solo canciones descargadas, \
                         sin búsquedas, radio, letras ni portadas nuevas.",
                    )
                };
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

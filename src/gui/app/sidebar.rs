use super::*;

impl FreePlayGui {
    pub(super) fn render_sidebar(&mut self, ctx: &egui::Context) {
        // Margen interior del panel, sumado a la separacion con la ventana.
        const PAD: i8 = 12;
        let edge = PAD + GUTTER as i8;
        egui::SidePanel::left("sidebar")
            .exact_width(262.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().inner_margin(egui::Margin {
                left: edge,
                right: PAD,
                top: edge,
                bottom: edge,
            }))
            .show(ctx, |ui| {
                let tk = theme();
                paint_panel(
                    ui.painter(),
                    ui.max_rect().expand(f32::from(PAD)),
                    tk.bg_surface,
                    tk.bg_surface,
                );
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::hover());
                    paint_soft_shadow(ui.painter(), r, 9.0, 0.0);
                    if let Some(logo) = &self.logo {
                        egui::Image::from_texture(egui::load::SizedTexture::from_handle(logo))
                            .corner_radius(CornerRadius::same(9))
                            .paint_at(ui, r);
                    } else {
                        paint_raised(ui.painter(), r, 9.0, tk.accent, 0.0);
                        paint_icon(ui.painter(), r.shrink(7.0), Icon::Play, tk.on_accent);
                    }
                    ui.add_space(4.0);
                    ui.label(bold("FreePlay", 18.0));
                });
                ui.add_space(18.0);

                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    if nav_item(
                        ui,
                        Icon::Settings,
                        "Configuración",
                        None,
                        self.active_view == ViewKind::Settings,
                    ) {
                        self.open_settings();
                    }
                    if self.prefs.memory_monitor {
                        self.render_memory_indicator(ui);
                    }
                    ui.add_space(4.0);
                    ui.separator();

                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        let view = self.active_view;
                        if nav_item(ui, Icon::Home, "Inicio", None, view == ViewKind::Explore) {
                            self.load_home();
                        }
                        if nav_item(
                            ui,
                            Icon::Library,
                            "Biblioteca",
                            None,
                            view == ViewKind::Library,
                        ) {
                            self.load_library("");
                        }
                        let queued = self.player.queue_len();
                        if nav_item(
                            ui,
                            Icon::Queue,
                            "Cola",
                            Some(queued),
                            view == ViewKind::Queue,
                        ) {
                            self.load_queue();
                        }
                        if nav_item(
                            ui,
                            Icon::Mic,
                            "Ahora suena / Letras",
                            None,
                            view == ViewKind::Lyrics,
                        ) {
                            self.open_now_playing();
                        }
                        if nav_item(
                            ui,
                            Icon::Bars,
                            "Visualizador",
                            None,
                            view == ViewKind::Visualizer,
                        ) {
                            self.active_view = ViewKind::Visualizer;
                        }

                        ui.add_space(16.0);
                        ui.horizontal(|ui| {
                            ui.add_space(6.0);
                            row_label(ui, "Playlists", 28.0);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 2.0;
                                let ghost = |text| {
                                    TactileButton::new(text, ButtonKind::Ghost)
                                        .text_size(12.0)
                                        .padding(8.0)
                                        .min_size(vec2(0.0, 28.0))
                                };
                                let add = ghost("Nueva").icon(Icon::Plus);
                                if ui.add(add).on_hover_text("Crear playlist").clicked() {
                                    self.new_playlist_modal = Some(NameModal {
                                        playlist_id: None,
                                        name: String::new(),
                                        focus_pending: true,
                                    });
                                }
                                let import_lbl = if self.import_busy {
                                    "Importando..."
                                } else {
                                    "Importar"
                                };
                                let import = ghost(import_lbl);
                                if ui
                                    .add_enabled(!self.import_busy, import)
                                    .on_hover_text(
                                        "Importar playlist de Spotify, YouTube Music o Apple Music",
                                    )
                                    .clicked()
                                {
                                    self.import_modal = Some(ImportModal::default());
                                }
                            });
                        });
                        ui.add_space(4.0);

                        let mut pl_actions = Vec::new();
                        let mut open_pl = None;
                        egui::ScrollArea::vertical()
                            .id_salt("sidebar_playlists")
                            .min_scrolled_height(0.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                if self.playlists.is_empty() {
                                    ui.label(
                                        RichText::new("Crea tu primera playlist con «Nueva».")
                                            .color(theme().text_muted)
                                            .size(12.0),
                                    );
                                }
                                let playlists = self.playlists.clone();
                                for pl in playlists.iter() {
                                    if self.sidebar_playlist_row(ui, pl, &mut pl_actions) {
                                        open_pl = Some(pl.clone());
                                    }
                                }
                            });
                        self.apply_playlist_actions(pl_actions);
                        if let Some(pl) = open_pl {
                            self.load_playlist(&pl, "");
                        }
                    });
                });
            });
    }

    pub(super) fn sidebar_playlist_row(
        &mut self,
        ui: &mut egui::Ui,
        pl: &Playlist,
        actions: &mut Vec<PlaylistAction>,
    ) -> bool {
        let active =
            self.active_view == ViewKind::Playlist && self.active_playlist_id == Some(pl.id);
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 50.0), Sense::click());
        if !ui.is_rect_visible(rect) {
            return false;
        }
        let painter = ui.painter().clone();
        let tk = theme();
        let (hover, _) = motion(ui, &resp);
        if active {
            paint_raised(&painter, rect, f32::from(R_CONTROL), tk.nav_active, 0.0);
        } else if hover > 0.0 {
            painter.rect_filled(rect, CornerRadius::same(R_CONTROL), tk.wash(0.08 * hover));
        }
        if resp.has_focus() {
            paint_focus_ring(&painter, rect.shrink(2.0), f32::from(R_CONTROL));
        }
        let (name_col, sub_col, pin_col) = if active {
            (tk.on_nav_active, tk.on_nav_active, tk.nav_active_icon)
        } else {
            (tk.text_primary, tk.text_muted, tk.accent_text)
        };
        let cover = Rect::from_min_size(rect.min + vec2(6.0, 7.0), Vec2::splat(36.0));
        let art = self.playlist_art(pl.id, cover.width());
        paint_cover(ui, cover, art.as_ref(), 8, &pl.nombre);

        let tx = cover.right() + 10.0;
        let max_w = rect.right() - tx - if pl.pinned { 22.0 } else { 6.0 };
        painter.galley(
            pos2(tx, rect.top() + 8.0),
            trunc_galley_font(ui, &pl.nombre, semibold(13.0), name_col, max_w),
            name_col,
        );
        if pl.pinned {
            let pin_rect = Rect::from_center_size(
                pos2(rect.right() - 12.0, rect.top() + 16.0),
                Vec2::splat(12.0),
            );
            paint_icon(&painter, pin_rect, Icon::Pin, pin_col);
        }
        let sub = if self.downloading_playlists.contains_key(&pl.id) {
            "Descargando…".to_string()
        } else {
            format!(
                "Playlist · {}{}",
                pl.total_canciones,
                if pl.offline { " · Offline" } else { "" }
            )
        };
        painter.galley(
            pos2(tx, rect.top() + 28.0),
            trunc_galley(ui, &sub, 11.5, sub_col, max_w),
            sub_col,
        );
        self.show_playlist_context_menu(&resp, pl, actions);
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    }
}

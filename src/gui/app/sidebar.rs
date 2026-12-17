use super::*;

impl FreePlayGui {
    pub(super) fn render_sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("sidebar")
            .exact_width(244.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(BG_SIDEBAR)
                    .inner_margin(egui::Margin::symmetric(12, 16)),
            )
            .show(ctx, |ui| {
                paint_vertical_gradient(
                    ui.painter(),
                    ui.max_rect().expand2(vec2(12.0, 16.0)),
                    PAL_BASE,
                    BG_SIDEBAR,
                );
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
                    if let Some(logo) = &self.logo {
                        egui::Image::from_texture(egui::load::SizedTexture::from_handle(logo))
                            .paint_at(ui, r);
                    } else {
                        ui.painter()
                            .rect_filled(r, CornerRadius::same(8), ACCENT_PRIMARY);
                        crate::gui::widgets::paint_icon(
                            ui.painter(),
                            r.shrink(7.0),
                            Icon::Play,
                            Color32::WHITE,
                        );
                    }
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("FreePlay")
                            .color(TEXT_PRIMARY)
                            .size(20.0)
                            .strong(),
                    );
                });
                ui.add_space(18.0);

                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    if nav_item(ui, "Configuración", self.active_view == ViewKind::Settings) {
                        self.open_settings();
                    }
                    if self.prefs.memory_monitor {
                        self.render_memory_indicator(ui);
                    }
                    ui.add_space(4.0);
                    ui.separator();

                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        section_label(ui, "MENÚ");
                        if nav_item(ui, "Inicio", self.active_view == ViewKind::Explore) {
                            self.load_home();
                        }
                        if nav_item(ui, "Biblioteca", self.active_view == ViewKind::Library) {
                            self.load_library("");
                        }
                        let q_lbl = format!("Cola  ·  {}", self.player.queue_len());
                        if nav_item(ui, &q_lbl, self.active_view == ViewKind::Queue) {
                            self.load_queue();
                        }
                        if nav_item(
                            ui,
                            "Ahora suena / Letras",
                            self.active_view == ViewKind::Lyrics,
                        ) {
                            self.open_now_playing();
                        }
                        if nav_item(ui, "Visualizador", self.active_view == ViewKind::Visualizer) {
                            self.active_view = ViewKind::Visualizer;
                        }

                        ui.add_space(16.0);
                        ui.horizontal(|ui| {
                            section_label(ui, "PLAYLISTS");
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let add = egui::Button::new(
                                    RichText::new("+ Nueva").size(12.0).color(TEXT_SECONDARY),
                                )
                                .fill(Color32::TRANSPARENT)
                                .corner_radius(CornerRadius::same(12));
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
                                let import = egui::Button::new(
                                    RichText::new(import_lbl).size(12.0).color(TEXT_SECONDARY),
                                )
                                .fill(Color32::TRANSPARENT)
                                .corner_radius(CornerRadius::same(12));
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
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                if self.playlists.is_empty() {
                                    ui.label(
                                        RichText::new("Crea tu primera playlist con «+ Nueva».")
                                            .color(TEXT_MUTED)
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
        if active || resp.hovered() {
            painter.rect_filled(
                rect,
                CornerRadius::same(8),
                if active { BG_ELEVATED } else { BG_HOVER },
            );
        }
        let cover = Rect::from_min_size(rect.min + vec2(6.0, 7.0), Vec2::splat(36.0));
        let art = self.playlist_art(pl.id, cover.width());
        paint_cover(ui, cover, art.as_ref(), 6, &pl.nombre);

        let tx = cover.right() + 10.0;
        let max_w = rect.right() - tx - if pl.pinned { 22.0 } else { 6.0 };
        let name_col = if active { ACCENT_PRIMARY } else { TEXT_PRIMARY };
        painter.galley(
            pos2(tx, rect.top() + 8.0),
            trunc_galley(ui, &pl.nombre, 13.5, name_col, max_w),
            name_col,
        );
        if pl.pinned {
            let pin_rect = Rect::from_center_size(
                pos2(rect.right() - 12.0, rect.top() + 16.0),
                Vec2::splat(12.0),
            );
            paint_icon(&painter, pin_rect, Icon::Pin, ACCENT_PRIMARY);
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
            trunc_galley(ui, &sub, 11.5, TEXT_MUTED, max_w),
            TEXT_MUTED,
        );
        self.show_playlist_context_menu(&resp, pl, actions);
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    }
}

use super::*;

impl FreePlayGui {
    pub(super) fn render_now_playing(
        &mut self,
        ui: &mut egui::Ui,
        now_t: f32,
        smooth_track: Option<&Track>,
        smooth_pos: f64,
    ) {
        let full = ui.max_rect();
        let cur = self.cached_status.current_track.clone();
        // Siempre la version grande: aqui la portada es la protagonista.
        let art = cur.as_ref().and_then(|t| self.cover_for(t, 512.0));
        let (tp, ts) = match &art {
            Some(a) => (a.primary, a.secondary),
            None => (PAL_PLUM, PAL_BASE),
        };
        self.ambient[0] = approach_color(self.ambient[0], tp, 0.06);
        self.ambient[1] = approach_color(self.ambient[1], ts, 0.06);
        self.tint_animating = self.ambient != [tp, ts];
        let [a0, a1] = self.ambient;

        // Fondo ambiental
        {
            let p = ui.painter();
            paint_gradient(
                p,
                full,
                darken(a0, 0.78),
                darken(a1, 0.55),
                darken(a1, 0.38),
                darken(a0, 0.28),
            );
            paint_vertical_gradient(
                p,
                Rect::from_min_max(pos2(full.left(), full.center().y), full.max),
                Color32::TRANSPARENT,
                Color32::from_black_alpha(120),
            );
        }

        // Barra superior
        let top = Rect::from_min_size(full.min + vec2(20.0, 14.0), vec2(full.width() - 40.0, 36.0));
        let mut close = false;
        let mut resync = false;
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(top)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                if icon_button(
                    ui,
                    Icon::Back,
                    32.0,
                    Color32::from_white_alpha(200),
                    Color32::WHITE,
                )
                .on_hover_text("Volver")
                .clicked()
                {
                    close = true;
                }
                ui.label(
                    RichText::new("Ahora suena")
                        .color(Color32::from_white_alpha(200))
                        .size(13.5),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if soft_button(ui, "Re-sincronizar", false, Color32::WHITE).clicked() {
                        resync = true;
                    }
                    if soft_button(ui, "+0.5 s", false, Color32::WHITE).clicked() {
                        self.lyrics_offset_sec += 0.5;
                    }
                    ui.label(
                        RichText::new(format!("Desfase {:+.1} s", self.lyrics_offset_sec))
                            .color(Color32::from_white_alpha(150))
                            .size(12.0),
                    );
                    if soft_button(ui, "-0.5 s", false, Color32::WHITE).clicked() {
                        self.lyrics_offset_sec -= 0.5;
                    }
                    let source = self
                        .current_lyrics
                        .as_ref()
                        .filter(|d| !d.lines.is_empty())
                        .map(|d| d.source.clone());
                    if let Some(source) = source {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!("Fuente: {source}"))
                                .color(Color32::from_white_alpha(110))
                                .size(12.0),
                        );
                    }
                });
            },
        );
        if close {
            self.close_now_playing();
            return;
        }
        if resync && net::is_offline() {
            self.notify("Sin conexión: no se pueden buscar letras", ACCENT_CYAN);
        } else if resync {
            if let Some(tr) = self.player.current_track() {
                let _ = self.db.clear_song_lyrics(&tr.youtube_id);
                self.load_lyrics_for_track(&tr, true);
            }
        }

        // Dos columnas
        let body = Rect::from_min_max(
            pos2(full.left() + 36.0, top.bottom() + 8.0),
            pos2(full.right() - 36.0, full.bottom() - 20.0),
        );
        let gap = 40.0;
        let body = if body.is_positive() {
            body
        } else {
            Rect::from_min_size(body.min, Vec2::ZERO)
        };
        // Si no caben dos columnas, la letra va debajo de la portada.
        let (left, right) = if body.width() >= 300.0 * 2.0 + gap {
            let left_w = (body.width() - gap) * 0.5;
            let left = Rect::from_min_size(body.min, vec2(left_w, body.height()));
            (
                left,
                Rect::from_min_max(pos2(left.right() + gap, body.top()), body.max),
            )
        } else {
            let left_h = (body.height() * 0.55).max(0.0);
            let left = Rect::from_min_size(body.min, vec2(body.width(), left_h));
            let right_top = (left.bottom() + 12.0).min(body.bottom());
            (
                left,
                Rect::from_min_max(pos2(body.left(), right_top), body.max),
            )
        };

        let side = 280.0_f32
            .min(left.width() - 20.0)
            .min(left.height() - 230.0)
            .max(80.0);
        let block_h = side + 220.0;
        let y0 = (left.center().y - block_h / 2.0).max(left.top());
        let cover_rect =
            Rect::from_center_size(pos2(left.center().x, y0 + side / 2.0), Vec2::splat(side));
        {
            let p = ui.painter();
            // Halo suave que "respira" detras de la portada.
            let pulse = 0.5 + 0.5 * (now_t * 0.6).sin();
            for k in 0..10 {
                let r = side * (0.55 + k as f32 * 0.07) + pulse * 6.0;
                p.circle_filled(cover_rect.center(), r, a0.gamma_multiply(0.035));
            }
            soft_shadow(p, cover_rect, 14, 56, 180);
        }
        let seed = cur
            .as_ref()
            .map(|t| t.titulo.clone())
            .unwrap_or_else(|| "FreePlay".into());
        paint_cover(ui, cover_rect, art.as_ref(), 14, &seed);

        let ctrl_w = side.max(320.0).min(left.width()).max(1.0);
        let ctrl = Rect::from_min_size(
            pos2(left.center().x - ctrl_w / 2.0, cover_rect.bottom() + 22.0),
            vec2(ctrl_w, 210.0),
        );
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(ctrl)
                .layout(Layout::top_down(Align::Center)),
            |ui| {
                let (title, artist) = match &cur {
                    Some(t) => (t.titulo.clone(), t.canal.clone()),
                    None => (
                        "Nada reproduciéndose".to_string(),
                        "Elige una canción para empezar".to_string(),
                    ),
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(title)
                            .size(22.0)
                            .color(Color32::WHITE)
                            .strong(),
                    )
                    .truncate(),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(artist)
                            .size(15.0)
                            .color(Color32::from_white_alpha(170)),
                    )
                    .truncate(),
                );
                ui.add_space(14.0);
                self.progress_row(ui, ctrl_w, true);
                ui.add_space(10.0);
                ui.allocate_ui_with_layout(
                    vec2(ctrl_w, 56.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        let gap = 18.0;
                        let total = 34.0 * 4.0 + 56.0 + gap * 4.0;
                        ui.add_space(((ctrl_w - total) / 2.0).max(0.0));
                        ui.spacing_mut().item_spacing.x = gap;
                        self.transport_buttons(
                            ui,
                            34.0,
                            56.0,
                            Color32::WHITE,
                            Color32::from_rgb(0x10, 0x10, 0x14),
                            Color32::from_white_alpha(150),
                        );
                    },
                );
                if let Some(tr) = cur.clone() {
                    ui.add_space(8.0);
                    if soft_button(ui, "+  Guardar en playlist", false, Color32::WHITE)
                        .on_hover_text("Guardar en biblioteca o playlist")
                        .clicked()
                    {
                        self.open_save_modal((*tr).clone());
                    }
                }
            },
        );

        let lyrics_time = smooth_pos + self.lyrics_offset_sec;
        if !right.is_positive() {
            return;
        }
        if let Some(seek_to) = self.paint_immersive_lyrics(ui, right, smooth_track, lyrics_time) {
            self.player
                .seek_to_seconds((seek_to - self.lyrics_offset_sec).max(0.0));
        }
    }

    /// Letras sincronizadas estilo Apple Music. Devuelve un instante al que
    /// saltar si el usuario hizo clic en una linea.
    pub(super) fn paint_immersive_lyrics(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        track: Option<&Track>,
        t: f64,
    ) -> Option<f64> {
        let painter = ui.painter_at(rect);
        let msg = |text: &str| {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                text,
                FontId::proportional(18.0),
                Color32::from_white_alpha(150),
            );
        };
        let Some(track) = track else {
            msg("Reproduce una canción para ver la letra");
            return None;
        };
        let doc = self
            .current_lyrics
            .as_ref()
            .filter(|d| d.youtube_id == track.youtube_id);
        if self.lyrics_loading || (self.current_lyrics.is_some() && doc.is_none()) {
            msg("Buscando letra…");
            return None;
        }
        let Some(doc) = doc.filter(|d| !d.lines.is_empty()) else {
            msg("Letra no disponible para esta canción");
            return None;
        };

        let font_size = if rect.width() < 440.0 { 22.0 } else { 28.0 };
        let wrap_w = (rect.width() - 24.0).max(100.0);

        if !doc.synced {
            ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("plain_lyrics")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(rect.height() * 0.15);
                        for line in &doc.lines {
                            ui.label(
                                RichText::new(&line.text)
                                    .size(font_size * 0.8)
                                    .color(Color32::from_white_alpha(215)),
                            );
                            ui.add_space(6.0);
                        }
                        ui.add_space(rect.height() * 0.3);
                    });
            });
            return None;
        }

        let active = find_active_line_index(doc, t);
        let gap = font_size * 0.6;
        let font = FontId::proportional(font_size);

        // Las lineas solo se vuelven a maquetar cuando cambia la cancion, el
        // ancho, el tamano de letra o el verso activo.
        let cache_valid = self.lyrics_layout.as_ref().is_some_and(|c| {
            c.youtube_id == doc.youtube_id
                && c.line_count == doc.lines.len()
                && c.wrap_w == wrap_w
                && c.font_size == font_size
                && c.active == active
        });
        if !cache_valid {
            let galleys = doc
                .lines
                .iter()
                .enumerate()
                .map(|(i, line)| {
                    let dist = (i as isize - active).unsigned_abs();
                    let alpha = match dist {
                        0 => 255,
                        1 => 110,
                        2 => 80,
                        _ => 58,
                    };
                    let text = if line.text.trim().is_empty() {
                        "• • •"
                    } else {
                        line.text.as_str()
                    };
                    let mut job = egui::text::LayoutJob::default();
                    job.wrap.max_width = wrap_w;
                    job.append(
                        text,
                        0.0,
                        egui::TextFormat::simple(font.clone(), Color32::from_white_alpha(alpha)),
                    );
                    ui.fonts_mut(|f| f.layout_job(job))
                })
                .collect();
            self.lyrics_layout = Some(LyricsLayoutCache {
                youtube_id: doc.youtube_id.clone(),
                line_count: doc.lines.len(),
                wrap_w,
                font_size,
                active,
                galleys,
            });
        }
        let Some(layout) = &self.lyrics_layout else {
            return None;
        };

        // El verso activo con palabras se colorea segun el avance: se rehace
        // en cada frame, pero es una sola linea.
        let mut active_galley = None;
        if active >= 0 {
            let line = &doc.lines[active as usize];
            if !line.words.is_empty() {
                let mut job = egui::text::LayoutJob::default();
                job.wrap.max_width = wrap_w;
                for (wi, w) in line.words.iter().enumerate() {
                    let sung = t >= w.start_sec;
                    let col = if sung {
                        Color32::WHITE
                    } else {
                        Color32::from_white_alpha(140)
                    };
                    let txt = if wi + 1 < line.words.len() {
                        format!("{} ", w.text.trim())
                    } else {
                        w.text.trim().to_string()
                    };
                    job.append(&txt, 0.0, egui::TextFormat::simple(font.clone(), col));
                }
                active_galley = Some(ui.fonts_mut(|f| f.layout_job(job)));
            }
        }
        let galley_at = |i: usize| match &active_galley {
            Some(galley) if i as isize == active => galley,
            _ => &layout.galleys[i],
        };
        let count = layout.galleys.len();

        let mut ys = Vec::with_capacity(count);
        let mut y = 0.0;
        for i in 0..count {
            ys.push(y);
            y += galley_at(i).size().y + gap;
        }

        let target = if active >= 0 {
            let a = active as usize;
            ys[a] + galley_at(a).size().y / 2.0
        } else {
            0.0
        };
        let anim = ui.ctx().animate_value_with_time(
            egui::Id::new("immersive_lyrics_scroll"),
            target,
            0.45,
        );
        let anchor = rect.top() + rect.height() * 0.40;

        let mut seek = None;
        for (i, y) in ys.into_iter().enumerate() {
            let galley = galley_at(i);
            let size = galley.size();
            let top = anchor - anim + y;
            if top + size.y < rect.top() - 40.0 || top > rect.bottom() + 40.0 {
                continue;
            }
            let mid = top + size.y / 2.0;
            let edge = ((mid - rect.top()) / 90.0)
                .min((rect.bottom() - mid) / 90.0)
                .clamp(0.0, 1.0);
            let pos = pos2(rect.left() + 12.0, top);
            let line_rect = Rect::from_min_size(pos, size).expand(6.0);
            let hit = line_rect.intersect(rect);
            if hit.is_positive() {
                let resp = ui.interact(hit, egui::Id::new(("lyric_line", i)), Sense::click());
                if resp.hovered() {
                    painter.rect_filled(
                        line_rect,
                        CornerRadius::same(8),
                        Color32::from_white_alpha(10),
                    );
                }
                if resp
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    seek = Some(doc.lines[i].start_sec);
                }
            }
            painter.add(
                egui::epaint::TextShape::new(pos, galley.clone(), Color32::WHITE)
                    .with_opacity_factor(edge),
            );
        }
        seek
    }

    // ------------------------------------------------------------------
    // Visualizador
    // ------------------------------------------------------------------

    pub(super) fn render_visualizer_view(
        &mut self,
        ui: &mut egui::Ui,
        now_t: f32,
        smooth_track: Option<&Track>,
        smooth_pos: f64,
    ) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Visualizador")
                    .size(30.0)
                    .color(TEXT_PRIMARY)
                    .strong(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.viz_state.color_mode == ColorMode::Solido
                    && outline_button(
                        ui,
                        &format!("Tono: {}", self.viz_state.solid_preset.as_str()),
                    )
                    .clicked()
                {
                    self.viz_state.solid_preset = self.viz_state.solid_preset.cycle();
                }
                if outline_button(
                    ui,
                    &format!("Color: {}", self.viz_state.color_mode.as_str()),
                )
                .clicked()
                {
                    self.viz_state.color_mode = self.viz_state.color_mode.cycle();
                }
                if outline_button(
                    ui,
                    &format!("Forma: {}", self.viz_state.shape_mode.as_str()),
                )
                .clicked()
                {
                    self.viz_state.shape_mode = self.viz_state.shape_mode.cycle();
                }
            });
        });
        ui.add_space(12.0);
        let rect = ui.available_rect_before_wrap();
        // La fisica del espectro solo avanza mientras esta vista se dibuja.
        let snap = self.audio_engine.get_snapshot();
        self.viz_state.advance(&snap);
        paint_visualizer(
            ui,
            rect,
            &self.viz_state,
            &snap,
            now_t,
            smooth_track,
            self.current_lyrics.as_ref(),
            self.lyrics_loading,
            smooth_pos + self.lyrics_offset_sec,
        );
    }
}

use super::*;

// ----------------------------------------------------------------------
// Helpers de UI
// ----------------------------------------------------------------------

/// Ordena un bloque de resultados por niveles. Una pista cuenta "con letra" si su
/// titulo lo indica o si ya hay letra guardada para ella en la biblioteca.
fn rank_candidates(db: &MusicDatabase, query: &str, cands: Vec<SearchCandidate>) -> Vec<Track> {
    let with_lyrics = db
        .ids_with_lyrics(cands.iter().map(|c| c.track.youtube_id.as_str()))
        .unwrap_or_default();
    rank_search_results(query, cands, |t| {
        titulo_indica_letra(&t.titulo) || with_lyrics.contains(&t.youtube_id)
    })
}

/// Ejecuta trabajo de SQLite o disco en el grupo de hilos bloqueantes, para no
/// ocupar los hilos de las tareas de red. `None` si la tarea fallo.
pub(super) async fn db_task<T: Send + 'static>(
    db: &MusicDatabase,
    task: impl FnOnce(&MusicDatabase) -> T + Send + 'static,
) -> Option<T> {
    let db = db.clone();
    tokio::task::spawn_blocking(move || task(&db)).await.ok()
}

pub(super) async fn hydrate_task(db: &MusicDatabase, mut tracks: Vec<Track>) -> Vec<Track> {
    db_task(db, move |db| {
        let _ = db.hydrate_local_paths(&mut tracks);
        tracks
    })
    .await
    .unwrap_or_default()
}

pub(super) async fn rank_task(
    db: &MusicDatabase,
    query: &str,
    cands: Vec<SearchCandidate>,
) -> Vec<Track> {
    let query = query.to_string();
    db_task(db, move |db| rank_candidates(db, &query, cands))
        .await
        .unwrap_or_default()
}

/// Mensaje legible para errores al crear o renombrar playlists.
pub(super) fn playlist_name_error(e: &anyhow::Error, name: &str) -> String {
    if e.to_string().contains("UNIQUE") {
        format!("Ya existe una playlist llamada '{name}'")
    } else {
        format!("No se pudo guardar la playlist: {e}")
    }
}

pub(super) fn import_step(ui: &mut egui::Ui, n: usize, title: &str, details: &[&str]) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
        ui.painter().circle_filled(r.center(), 10.0, ACCENT_PRIMARY);
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            n.to_string(),
            FontId::proportional(11.5),
            Color32::WHITE,
        );
        ui.label(RichText::new(title).color(TEXT_PRIMARY).size(13.5).strong());
    });
    for d in details {
        ui.horizontal(|ui| {
            ui.add_space(28.0);
            ui.label(RichText::new(*d).color(TEXT_SECONDARY).size(12.0));
        });
    }
    ui.add_space(4.0);
}

pub(super) fn nav_item(ui: &mut egui::Ui, label: &str, active: bool) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 36.0), Sense::click());
    let painter = ui.painter();
    if active || resp.hovered() {
        painter.rect_filled(
            rect,
            CornerRadius::same(8),
            if active { BG_ELEVATED } else { BG_HOVER },
        );
    }
    if active {
        painter.rect_filled(
            Rect::from_min_size(rect.min + vec2(0.0, 9.0), vec2(3.0, 18.0)),
            CornerRadius::same(2),
            ACCENT_PRIMARY,
        );
    }
    painter.text(
        rect.left_center() + vec2(14.0, 0.0),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(14.0),
        if active { TEXT_PRIMARY } else { TEXT_SECONDARY },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

/// Titulo de una seccion del Inicio.
pub(super) fn home_section(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(RichText::new(title).size(20.0).color(TEXT_PRIMARY).strong());
    if !subtitle.is_empty() {
        ui.label(RichText::new(subtitle).size(12.5).color(TEXT_SECONDARY));
    }
    ui.add_space(8.0);
}

/// Fila horizontal desplazable de tarjetas.
pub(super) fn card_row(ui: &mut egui::Ui, salt: &str, add_cards: impl FnOnce(&mut egui::Ui)) {
    egui::ScrollArea::horizontal()
        .id_salt(salt)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                add_cards(ui);
            });
        });
}

/// Tarjeta con portada, titulo y subtitulo. Devuelve la respuesta de la
/// tarjeta y si se pulso su boton de reproducir. `art` solo se pide si la
/// tarjeta esta a la vista, para no cargar las que quedan fuera del carrusel.
pub(super) fn media_card(
    ui: &mut egui::Ui,
    salt: impl std::hash::Hash,
    art: impl FnOnce() -> Option<CoverArt>,
    title: &str,
    subtitle: &str,
) -> (egui::Response, bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(150.0, 196.0), Sense::click());
    if !ui.is_rect_visible(rect) {
        return (resp, false);
    }
    let hovered = resp.hovered();
    if hovered {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(10), Color32::from_white_alpha(12));
    }
    let cover = Rect::from_min_size(rect.min + vec2(9.0, 9.0), Vec2::splat(CARD_COVER));
    soft_shadow(ui.painter(), cover, 10, 20, 120);
    paint_cover(ui, cover, art().as_ref(), 10, title);
    let painter = ui.painter();
    painter.galley(
        pos2(cover.left(), cover.bottom() + 9.0),
        trunc_galley(ui, title, 13.5, TEXT_PRIMARY, cover.width()),
        TEXT_PRIMARY,
    );
    painter.galley(
        pos2(cover.left(), cover.bottom() + 28.0),
        trunc_galley(ui, subtitle, 11.5, TEXT_MUTED, cover.width()),
        TEXT_MUTED,
    );
    let mut play_hit = false;
    if hovered {
        let btn =
            Rect::from_center_size(cover.right_bottom() - vec2(26.0, 26.0), Vec2::splat(40.0));
        let mut child = ui.new_child(UiBuilder::new().max_rect(btn).id_salt(salt));
        play_hit = round_fill_button(&mut child, Icon::Play, 40.0, ACCENT_PRIMARY, Color32::WHITE)
            .clicked();
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    (resp, play_hit)
}

/// Menu contextual de una tarjeta de cancion.
pub(super) fn track_card_menu(resp: &egui::Response, track: &Track, actions: &mut Vec<RowAction>) {
    resp.context_menu(|ui| {
        if ui.button("Agregar a la cola").clicked() {
            actions.push(RowAction::Enqueue(track.clone()));
            ui.close();
        }
        if ui.button("Guardar en playlist…").clicked() {
            actions.push(RowAction::Save(track.clone()));
            ui.close();
        }
    });
}

pub(super) fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).color(TEXT_MUTED).size(11.0).strong());
}

pub(super) fn section_title(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(RichText::new(title).size(20.0).color(TEXT_PRIMARY).strong());
    ui.label(RichText::new(subtitle).size(12.5).color(TEXT_SECONDARY));
}

pub(super) fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_CARD)
        .corner_radius(CornerRadius::same(16))
        .inner_margin(egui::Margin::same(22))
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
}

pub(super) fn outline_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(TEXT_PRIMARY).size(13.0))
            .fill(Color32::from_white_alpha(8))
            .stroke(Stroke::new(1.0_f32, Color32::from_white_alpha(55)))
            .corner_radius(CornerRadius::same(17))
            .min_size(vec2(0.0, 34.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(super) fn chip(ui: &mut egui::Ui, text: &str, active: bool) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).size(12.5).color(if active {
            Color32::BLACK
        } else {
            TEXT_PRIMARY
        }))
        .fill(if active {
            Color32::WHITE
        } else {
            Color32::from_white_alpha(14)
        })
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(15))
        .min_size(vec2(0.0, 30.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Boton pequeno superpuesto que no altera el cursor de layout del padre.
pub(super) fn overlay_button(
    ui: &mut egui::Ui,
    rect: Rect,
    salt: impl std::hash::Hash,
    text: &str,
) -> egui::Response {
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(salt));
    child.add_sized(
        rect.size(),
        egui::Button::new(RichText::new(text).size(12.0).color(TEXT_PRIMARY))
            .fill(Color32::from_white_alpha(18))
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(13)),
    )
}

pub(super) fn arrow_button(
    ui: &mut egui::Ui,
    rect: Rect,
    salt: impl std::hash::Hash,
    up: bool,
) -> egui::Response {
    let resp = ui
        .interact(rect, ui.id().with(salt), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let p = ui.painter();
    let bg = if resp.hovered() {
        Color32::from_white_alpha(34)
    } else {
        Color32::from_white_alpha(18)
    };
    p.rect_filled(rect, CornerRadius::same(13), bg);
    let c = rect.center();
    let (dy, s) = (if up { -1.0 } else { 1.0 }, 4.5);
    let pts = vec![
        pos2(c.x - s, c.y - dy * s * 0.5),
        pos2(c.x + s, c.y - dy * s * 0.5),
        pos2(c.x, c.y + dy * s * 0.7),
    ];
    p.add(egui::Shape::convex_polygon(pts, TEXT_PRIMARY, Stroke::NONE));
    resp
}

pub(super) fn tone_card(ui: &mut egui::Ui, title: &str, range: &str, value: i32) -> Option<i32> {
    let mut out = None;
    egui::Frame::new()
        .fill(BG_ELEVATED)
        .corner_radius(CornerRadius::same(14))
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(title).size(15.0).color(TEXT_PRIMARY).strong());
                    ui.label(RichText::new(range).size(11.5).color(TEXT_MUTED));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(db_label(value))
                            .size(24.0)
                            .color(if value == 0 {
                                TEXT_SECONDARY
                            } else {
                                ACCENT_PRIMARY
                            })
                            .strong(),
                    );
                });
            });
            ui.add_space(10.0);
            let mut v = value;
            ui.spacing_mut().slider_width = ui.available_width();
            ui.spacing_mut().slider_rail_height = 6.0;
            ui.spacing_mut().interact_size.y = 22.0;
            let resp = ui.add(
                egui::Slider::new(&mut v, EQ_MIN_DB..=EQ_MAX_DB)
                    .show_value(false)
                    .trailing_fill(true),
            );
            if resp.changed() {
                out = Some(v);
            }
            if resp.double_clicked() {
                out = Some(0);
            }
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{EQ_MIN_DB} dB"))
                        .size(10.5)
                        .color(TEXT_MUTED),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("+{EQ_MAX_DB} dB"))
                            .size(10.5)
                            .color(TEXT_MUTED),
                    );
                });
            });
        });
    out
}

pub(super) fn db_label(v: i32) -> String {
    if v == 0 {
        "0 dB".to_string()
    } else {
        format!("{v:+} dB")
    }
}

pub(super) fn human_duration(total_secs: u64) -> String {
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    if h > 0 {
        format!("{h} h {m} min")
    } else {
        format!("{m} min")
    }
}

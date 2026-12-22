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

/// Texto con peso real. `RichText::strong` en egui solo cambia el color.
pub(super) fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text)
        .font(semibold(size))
        .color(theme().text_primary)
}

pub(super) fn import_step(ui: &mut egui::Ui, n: usize, title: &str, details: &[&str]) {
    let tk = theme();
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
        ui.painter().circle_filled(r.center(), 11.0, tk.accent);
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            n.to_string(),
            semibold(11.5),
            tk.on_accent,
        );
        ui.label(bold(title, 13.5));
    });
    for d in details {
        ui.horizontal(|ui| {
            ui.add_space(30.0);
            ui.label(RichText::new(*d).color(tk.text_secondary).size(12.0));
        });
    }
    ui.add_space(4.0);
}

/// Panel flotante de la ventana (barra lateral, reproductor). `left` y
/// `right` son los colores de sus extremos.
pub(super) fn paint_panel(painter: &egui::Painter, rect: Rect, left: Color32, right: Color32) {
    let tk = theme();
    let r = f32::from(R_PANEL);
    paint_soft_shadow(painter, rect, r, 1.0);
    paint_rounded_gradient(painter, rect, r, |p| {
        lerp_color(left, right, (p.x - rect.left()) / rect.width())
    });
    painter.rect_stroke(
        rect,
        CornerRadius::same(R_PANEL),
        Stroke::new(1.0_f32, tk.border_subtle.gamma_multiply(0.75)),
        egui::StrokeKind::Inside,
    );
}

/// Entrada de la barra lateral, con un contador opcional a la derecha.
pub(super) fn nav_item(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    count: Option<usize>,
    active: bool,
) -> bool {
    let tk = theme();
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 38.0), Sense::click());
    let enabled = ui.is_enabled();
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, enabled, active, label)
    });
    let (hover, _) = motion(ui, &resp);
    let painter = ui.painter();
    if active {
        paint_raised(painter, rect, f32::from(R_CONTROL), tk.nav_active, 0.0);
    } else if hover > 0.0 {
        painter.rect_filled(rect, CornerRadius::same(R_CONTROL), tk.wash(0.08 * hover));
    }
    let (fg, icon_col) = if active {
        (tk.on_nav_active, tk.nav_active_icon)
    } else {
        (
            lerp_color(tk.text_secondary, tk.text_primary, hover),
            lerp_color(tk.icon_idle, tk.text_primary, hover),
        )
    };
    let icon_rect = Rect::from_center_size(rect.left_center() + vec2(21.0, 0.0), Vec2::splat(18.0));
    paint_icon(painter, icon_rect, icon, icon_col);
    painter.text(
        rect.left_center() + vec2(41.0, 0.0),
        Align2::LEFT_CENTER,
        label,
        if active {
            semibold(13.5)
        } else {
            FontId::proportional(13.5)
        },
        fg,
    );
    if let Some(n) = count.filter(|n| *n > 0) {
        painter.text(
            rect.right_center() - vec2(12.0, 0.0),
            Align2::RIGHT_CENTER,
            n.to_string(),
            FontId::proportional(12.0),
            fg,
        );
    }
    if resp.has_focus() {
        paint_focus_ring(painter, rect.shrink(2.0), f32::from(R_CONTROL));
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

/// Titulo grande de una vista con su descripcion.
pub(super) fn page_title(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(bold(title, 30.0));
    ui.label(
        RichText::new(subtitle)
            .color(theme().text_secondary)
            .size(13.5),
    );
}

/// Titulo de una seccion del Inicio.
pub(super) fn home_section(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(bold(title, 18.0));
    if !subtitle.is_empty() {
        ui.label(
            RichText::new(subtitle)
                .size(12.5)
                .color(theme().text_secondary),
        );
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
    let tk = theme();
    let (rect, resp) = ui.allocate_exact_size(CARD_SIZE, Sense::click());
    if !ui.is_rect_visible(rect) {
        return (resp, false);
    }
    // El boton de reproducir queda encima de la tarjeta y le quitaria el hover.
    let hovered = ui.rect_contains_pointer(rect) && ui.is_enabled();
    let hover = ui.ctx().animate_bool_with_time_and_easing(
        resp.id.with("card"),
        hovered,
        theme::MOTION,
        theme::ease,
    );
    if hover > 0.0 {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(R_CARD), tk.wash(0.07 * hover));
    }
    if resp.has_focus() {
        paint_focus_ring(ui.painter(), rect.shrink(3.0), f32::from(R_CARD));
    }
    let cover = Rect::from_min_size(
        rect.min + vec2(CARD_PAD, CARD_PAD - hover),
        Vec2::splat(CARD_COVER),
    );
    paint_soft_shadow(ui.painter(), cover, 12.0, hover);
    paint_cover(ui, cover, art().as_ref(), 12, title);
    let painter = ui.painter();
    let text_y = rect.top() + CARD_PAD + CARD_COVER;
    painter.galley(
        pos2(cover.left(), text_y + 9.0),
        trunc_galley_font(ui, title, semibold(13.0), tk.text_primary, cover.width()),
        tk.text_primary,
    );
    painter.galley(
        pos2(cover.left(), text_y + 28.0),
        trunc_galley(ui, subtitle, 12.0, tk.text_secondary, cover.width()),
        tk.text_secondary,
    );
    let mut play_hit = false;
    if hovered {
        let btn =
            Rect::from_center_size(cover.right_bottom() - vec2(27.0, 27.0), Vec2::splat(40.0));
        let mut child = ui.new_child(UiBuilder::new().max_rect(btn).id_salt(salt));
        play_hit =
            round_fill_button(&mut child, Icon::Play, 40.0, tk.accent, tk.on_accent).clicked();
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
    ui.label(
        RichText::new(text)
            .color(theme().text_muted)
            .font(semibold(11.0)),
    );
}

pub(super) fn section_title(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(bold(title, 17.0));
    ui.label(
        RichText::new(subtitle)
            .size(12.5)
            .color(theme().text_secondary),
    );
}

/// Etiqueta centrada en una fila de alto `height`: egui solo centra lo que se
/// coloca despues del elemento mas alto.
pub(super) fn row_label(ui: &mut egui::Ui, text: &str, height: f32) {
    let tk = theme();
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), semibold(12.0), tk.text_secondary);
    let (rect, _) = ui.allocate_exact_size(vec2(galley.size().x, height), Sense::hover());
    let pos = pos2(rect.left(), rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(pos, galley, tk.text_secondary);
}

/// Lupa de los campos de busqueda.
pub(super) fn search_glyph(ui: &mut egui::Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(16.0, 20.0), Sense::hover());
    let glyph = Rect::from_center_size(r.center(), Vec2::splat(15.0));
    paint_icon(ui.painter(), glyph, Icon::Search, theme().text_placeholder);
}

/// Aclaracion bajo un ajuste.
pub(super) fn hint(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).color(theme().text_muted).size(12.0));
}

pub(super) fn card_frame() -> egui::Frame {
    let tk = theme();
    egui::Frame::new()
        .fill(tk.bg_elevated)
        .corner_radius(CornerRadius::same(R_PANEL))
        .inner_margin(egui::Margin::same(22))
        .stroke(Stroke::new(1.0_f32, tk.border_subtle.gamma_multiply(0.75)))
        .shadow(egui::epaint::Shadow {
            offset: [0, 3],
            blur: 14,
            spread: 0,
            color: tk.shadow_soft.gamma_multiply(0.4),
        })
}

/// Bloque hundido dentro de una tarjeta, para agrupar controles.
pub(super) fn well_frame() -> egui::Frame {
    let tk = theme();
    egui::Frame::new()
        .fill(tk.bg_base)
        .corner_radius(CornerRadius::same(R_CARD))
        .inner_margin(egui::Margin::same(16))
        .stroke(Stroke::new(1.0_f32, tk.border_subtle.gamma_multiply(0.6)))
}

/// Contenedor de un campo de texto sin marco propio.
pub(super) fn field_frame() -> egui::Frame {
    let tk = theme();
    egui::Frame::new()
        .fill(tk.bg_input)
        .corner_radius(CornerRadius::same(R_CONTROL + 1))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .stroke(Stroke::new(1.0_f32, tk.border_subtle))
}

/// Campo de texto de los modales.
pub(super) fn text_field<'a>(value: &'a mut String, placeholder: &str) -> egui::TextEdit<'a> {
    egui::TextEdit::singleline(value)
        .hint_text(placeholder)
        .text_color(theme().text_on_control)
        .margin(egui::Margin::symmetric(12, 9))
        .desired_width(f32::INFINITY)
}

pub(super) fn primary_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(TactileButton::new(text, ButtonKind::Primary))
}

pub(super) fn secondary_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(TactileButton::new(text, ButtonKind::Secondary))
}

pub(super) fn secondary_icon_button(ui: &mut egui::Ui, icon: Icon, text: &str) -> egui::Response {
    ui.add(TactileButton::new(text, ButtonKind::Secondary).icon(icon))
}

pub(super) fn chip(ui: &mut egui::Ui, text: &str, active: bool) -> egui::Response {
    let kind = if active {
        ButtonKind::Selected
    } else {
        ButtonKind::Secondary
    };
    ui.add(
        TactileButton::new(text, kind)
            .round()
            .text_size(12.5)
            .padding(14.0)
            .min_size(vec2(0.0, 30.0)),
    )
}

/// Ajuste con interruptor: etiqueta, aclaracion y el control a la izquierda.
pub(super) fn switch_row(
    ui: &mut egui::Ui,
    on: &mut bool,
    label: &str,
    note: &str,
) -> egui::Response {
    let tk = theme();
    // Deshabilitado se atenua entero: se parte del texto de mas contraste.
    let (label_col, note_col) = if ui.is_enabled() {
        (tk.text_primary, tk.text_muted)
    } else {
        (tk.text_on_control, tk.text_on_control)
    };
    ui.horizontal_top(|ui| {
        let resp = switch(ui, on, label);
        ui.add_space(6.0);
        ui.vertical(|ui| {
            ui.add_space(3.0);
            ui.label(RichText::new(label).color(label_col).size(13.5));
            if !note.is_empty() {
                ui.label(RichText::new(note).color(note_col).size(12.0));
            }
        });
        resp
    })
    .inner
}

/// Deslizador de egui con los colores del tema: carril discreto, relleno de
/// acento y un pomo con borde.
pub(super) fn themed_slider(ui: &mut egui::Ui, slider: egui::Slider<'_>) -> egui::Response {
    let tk = theme();
    ui.scope(|ui| {
        let v = ui.visuals_mut();
        v.widgets.inactive.bg_fill = tk.bg_control;
        v.selection.bg_fill = tk.accent;
        for w in [
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
        ] {
            w.fg_stroke = Stroke::new(2.5_f32, tk.accent);
        }
        v.widgets.hovered.expansion = 1.0;
        v.widgets.active.expansion = 1.0;
        ui.add(slider)
    })
    .inner
}

/// Boton pequeno superpuesto que no altera el cursor de layout del padre.
pub(super) fn overlay_button(
    ui: &mut egui::Ui,
    rect: Rect,
    salt: impl std::hash::Hash,
    text: &str,
) -> egui::Response {
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(salt));
    child.add(
        TactileButton::new(text, ButtonKind::Secondary)
            .text_size(12.0)
            .padding(6.0)
            .min_size(rect.size()),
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
    let tk = theme();
    let (hover, press) = motion(ui, &resp);
    let p = ui.painter();
    let fill = lerp_color(tk.bg_control, tk.bg_control_hover, hover);
    paint_raised(p, rect, f32::from(R_CONTROL), fill, hover - press * 2.0);
    let c = rect.center();
    let (dy, s) = (if up { -1.0 } else { 1.0 }, 4.5);
    let pts = vec![
        pos2(c.x - s, c.y - dy * s * 0.5),
        pos2(c.x + s, c.y - dy * s * 0.5),
        pos2(c.x, c.y + dy * s * 0.7),
    ];
    p.add(egui::Shape::convex_polygon(
        pts,
        tk.text_on_control,
        Stroke::NONE,
    ));
    resp
}

pub(super) fn tone_card(ui: &mut egui::Ui, title: &str, range: &str, value: i32) -> Option<i32> {
    let mut out = None;
    well_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(bold(title, 14.5));
                ui.label(RichText::new(range).size(11.5).color(theme().text_muted));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(db_label(value)).font(semibold(22.0)).color(
                    if value == 0 {
                        theme().text_secondary
                    } else {
                        theme().accent_text
                    },
                ));
            });
        });
        ui.add_space(10.0);
        let mut v = value;
        ui.spacing_mut().slider_width = ui.available_width();
        ui.spacing_mut().slider_rail_height = 6.0;
        ui.spacing_mut().interact_size.y = 22.0;
        let resp = themed_slider(
            ui,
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
                    .color(theme().text_muted),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("+{EQ_MAX_DB} dB"))
                        .size(10.5)
                        .color(theme().text_muted),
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

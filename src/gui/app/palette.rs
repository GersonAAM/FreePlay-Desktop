//! Paleta de comandos (Ctrl+K): un buscador rapido para saltar a cualquier
//! cancion de la biblioteca, playlist, preset de ecualizador, vista o accion
//! sin soltar el teclado.

use crate::core::text::fold;

use super::*;

/// Canciones de la biblioteca que se muestran como maximo.
const SONG_LIMIT: usize = 30;
const ROW_HEIGHT: f32 = 44.0;
const PALETTE_WIDTH: f32 = 560.0;
const LIST_MAX_HEIGHT: f32 = 380.0;

/// Accion que la paleta no comparte con los atajos de teclado.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaletteNav {
    Home,
    Library,
    Queue,
    ToggleOffline,
}

#[derive(Clone, Debug)]
enum PaletteTarget {
    Action(ShortcutAction),
    Nav(PaletteNav),
    Playlist(i64),
    EqPreset(&'static str),
    Song(Box<Track>),
}

#[derive(Clone, Debug)]
struct PaletteEntry {
    target: PaletteTarget,
    title: String,
    subtitle: String,
    /// Etiqueta a la derecha: tipo de resultado o atajo.
    tag: String,
    /// Texto sin tildes ni mayusculas con el que se compara la busqueda.
    haystack: String,
}

impl PaletteEntry {
    fn new(
        target: PaletteTarget,
        title: impl Into<String>,
        subtitle: impl Into<String>,
        tag: impl Into<String>,
    ) -> Self {
        let (title, subtitle) = (title.into(), subtitle.into());
        let haystack = fold(&format!("{title} {subtitle}"));
        Self {
            target,
            title,
            subtitle,
            tag: tag.into(),
            haystack,
        }
    }
}

pub(super) struct CommandPalette {
    query: String,
    selected: usize,
    focus_pending: bool,
    /// Canciones de la biblioteca que coinciden con `songs_query`.
    songs: Vec<Track>,
    songs_query: String,
    songs_token: u64,
}

/// Puntuacion de una entrada para la busqueda (menor es mejor), o `None` si
/// no contiene todas las palabras buscadas.
fn match_score(haystack: &str, title_folded: &str, words: &[String]) -> Option<u8> {
    if !words.iter().all(|w| haystack.contains(w.as_str())) {
        return None;
    }
    let Some(first) = words.first() else {
        return Some(0);
    };
    Some(if title_folded.starts_with(first.as_str()) {
        0
    } else if title_folded
        .split_whitespace()
        .any(|w| w.starts_with(first.as_str()))
    {
        1
    } else {
        2
    })
}

fn query_words(query: &str) -> Vec<String> {
    fold(query).split_whitespace().map(str::to_string).collect()
}

impl FreePlayGui {
    pub(super) fn toggle_palette(&mut self) {
        if self.palette.take().is_some() {
            return;
        }
        // La paleta necesita la ventana completa.
        self.leave_mini_player();
        if self.window_hidden {
            self.show_window();
        }
        self.palette = Some(CommandPalette {
            query: String::new(),
            selected: 0,
            focus_pending: true,
            songs: Vec::new(),
            songs_query: String::new(),
            songs_token: 0,
        });
        self.refresh_palette_songs();
    }

    /// Pide en segundo plano las canciones de la biblioteca que coinciden con
    /// la busqueda actual. SQLite filtra por la palabra mas larga y aqui se
    /// exigen todas.
    fn refresh_palette_songs(&mut self) {
        let Some(pal) = self.palette.as_mut() else {
            return;
        };
        pal.songs_token += 1;
        pal.songs_query = pal.query.clone();
        let token = pal.songs_token;
        let words = query_words(&pal.query);
        let longest = words
            .iter()
            .max_by_key(|w| w.chars().count())
            .cloned()
            .unwrap_or_default();
        let db = self.db.clone();
        let tx = self.tx.clone();
        self.rt.spawn_blocking(move || {
            let tracks = db
                .get_all_songs(&longest)
                .unwrap_or_default()
                .into_iter()
                .filter(|t| {
                    let hay = fold(&format!("{} {}", t.titulo, t.canal));
                    words.iter().all(|w| hay.contains(w.as_str()))
                })
                .take(SONG_LIMIT)
                .collect();
            let _ = tx.send(GuiEvent::PaletteSongs { token, tracks });
        });
    }

    pub(super) fn palette_songs_loaded(&mut self, token: u64, tracks: Vec<Track>) {
        if let Some(pal) = self.palette.as_mut().filter(|p| p.songs_token == token) {
            pal.songs = tracks;
        }
    }

    /// Todas las entradas posibles, sin filtrar, en orden de presentacion.
    fn palette_entries(&self, pal: &CommandPalette) -> Vec<PaletteEntry> {
        let mut out = Vec::new();
        let playing = self.cached_status.is_playing;
        for action in ShortcutAction::ALL {
            if action == ShortcutAction::CommandPalette {
                continue;
            }
            let title = match action {
                ShortcutAction::PlayPause if playing => "Pausar".to_string(),
                ShortcutAction::PlayPause => "Reproducir".to_string(),
                ShortcutAction::MiniPlayer => "Abrir mini-reproductor flotante".to_string(),
                ShortcutAction::NowPlaying => "Modo inmersivo: Ahora suena y letras".to_string(),
                ShortcutAction::Visualizer => "Abrir visualizador".to_string(),
                ShortcutAction::Search => "Buscar en YouTube o la biblioteca".to_string(),
                ShortcutAction::Settings => "Abrir configuración".to_string(),
                a => a.label().to_string(),
            };
            let tag = self
                .binding(action)
                .map(|c| c.display())
                .unwrap_or_default();
            out.push(PaletteEntry::new(
                PaletteTarget::Action(action),
                title,
                "Acción",
                tag,
            ));
        }
        let offline = if net::is_offline() {
            "Volver a conectarse"
        } else {
            "Activar modo sin conexión"
        };
        for (nav, title) in [
            (PaletteNav::Home, "Ir al Inicio"),
            (PaletteNav::Library, "Ir a la biblioteca"),
            (PaletteNav::Queue, "Ver la cola de reproducción"),
            (PaletteNav::ToggleOffline, offline),
        ] {
            out.push(PaletteEntry::new(
                PaletteTarget::Nav(nav),
                title,
                "Navegación",
                "",
            ));
        }
        for pl in self.playlists.iter() {
            out.push(PaletteEntry::new(
                PaletteTarget::Playlist(pl.id),
                pl.nombre.clone(),
                format!("Playlist · {} canciones", pl.total_canciones),
                "Playlist",
            ));
        }
        let current = self.player.eq_preset_name();
        for (name, _) in EQ_PRESETS {
            let sub = if current == name {
                "Ecualizador · activo"
            } else {
                "Ecualizador"
            };
            out.push(PaletteEntry::new(
                PaletteTarget::EqPreset(name),
                format!("EQ: {name}"),
                sub,
                "Preset",
            ));
        }
        for t in &pal.songs {
            out.push(PaletteEntry::new(
                PaletteTarget::Song(Box::new(t.clone())),
                t.titulo.clone(),
                t.canal.clone(),
                "Canción",
            ));
        }
        out
    }

    /// Entradas que coinciden con la busqueda, ordenadas por relevancia y,
    /// a igualdad, por su orden natural.
    fn palette_results(&self, pal: &CommandPalette) -> Vec<PaletteEntry> {
        let words = query_words(&pal.query);
        let mut scored: Vec<(u8, usize, PaletteEntry)> = self
            .palette_entries(pal)
            .into_iter()
            .enumerate()
            .filter_map(|(i, e)| {
                // Las canciones ya llegan filtradas por la base de datos.
                let score = if matches!(e.target, PaletteTarget::Song(_)) {
                    let title = fold(&e.title);
                    match_score(&e.haystack, &title, &words).unwrap_or(2)
                } else {
                    match_score(&e.haystack, &fold(&e.title), &words)?
                };
                Some((score, i, e))
            })
            .collect();
        if !words.is_empty() {
            scored.sort_by_key(|(score, i, _)| (*score, *i));
        }
        scored.into_iter().map(|(_, _, e)| e).collect()
    }

    fn run_palette_entry(&mut self, target: PaletteTarget) {
        self.palette = None;
        match target {
            PaletteTarget::Action(action) => self.run_shortcut(action),
            PaletteTarget::Nav(nav) => {
                if self.active_view == ViewKind::Lyrics {
                    self.close_now_playing();
                }
                match nav {
                    PaletteNav::Home => self.load_home(),
                    PaletteNav::Library => self.load_library(""),
                    PaletteNav::Queue => self.load_queue(),
                    PaletteNav::ToggleOffline => self.set_offline_mode(!net::is_offline()),
                }
            }
            PaletteTarget::Playlist(id) => {
                if self.active_view == ViewKind::Lyrics {
                    self.close_now_playing();
                }
                if let Some(pl) = self.playlists.iter().find(|p| p.id == id).cloned() {
                    self.load_playlist(&pl, "");
                }
            }
            PaletteTarget::EqPreset(name) => {
                self.player.apply_eq_preset(name);
                self.save_session();
                self.notify(&format!("Ecualizador: {name}"), theme().accent_text);
            }
            PaletteTarget::Song(track) => self.play_library_from(track.youtube_id),
        }
    }

    pub(super) fn render_palette(&mut self, ctx: &egui::Context) {
        let Some(mut pal) = self.palette.take() else {
            return;
        };
        let results = self.palette_results(&pal);
        if pal.selected >= results.len() {
            pal.selected = results.len().saturating_sub(1);
        }

        let (up, down, enter, escape) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                i.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
            )
        });
        if escape {
            return;
        }
        if up {
            pal.selected = pal
                .selected
                .checked_sub(1)
                .unwrap_or(results.len().saturating_sub(1));
        }
        if down && !results.is_empty() {
            pal.selected = (pal.selected + 1) % results.len();
        }
        let mut chosen = enter
            .then(|| results.get(pal.selected).map(|e| e.target.clone()))
            .flatten();
        let mut close = false;
        let accent = self.accent();

        // Velo que oscurece la app; un clic fuera de la paleta la cierra.
        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::new("palette_backdrop"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter()
                    .rect_filled(rect, 0.0, Color32::from_black_alpha(130));
                close |= resp.clicked();
            });

        let top = screen.top() + (screen.height() * 0.14).max(40.0);
        egui::Area::new(egui::Id::new("command_palette"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_TOP, vec2(0.0, top - screen.top()))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme().bg_overlay)
                    .stroke(Stroke::new(1.0_f32, theme().border_subtle))
                    .corner_radius(CornerRadius::same(R_PANEL))
                    .inner_margin(egui::Margin::same(10))
                    .shadow(theme().popup_shadow())
                    .show(ui, |ui| {
                        ui.set_width(PALETTE_WIDTH);
                        let edit = ui.add(
                            egui::TextEdit::singleline(&mut pal.query)
                                .id(egui::Id::new("command_palette_input"))
                                .frame(false)
                                .desired_width(f32::INFINITY)
                                .font(FontId::proportional(17.0))
                                .text_color(theme().text_primary)
                                .hint_text("Busca una canción, playlist, preset de EQ o acción…")
                                .margin(egui::Margin::symmetric(8, 8)),
                        );
                        if pal.focus_pending {
                            edit.request_focus();
                            pal.focus_pending = false;
                        }
                        if edit.changed() {
                            pal.selected = 0;
                        }
                        ui.add(egui::Separator::default().spacing(8.0));

                        if results.is_empty() {
                            ui.add_space(16.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("Sin resultados")
                                        .color(theme().text_muted)
                                        .size(13.0),
                                );
                            });
                            ui.add_space(16.0);
                            return;
                        }
                        egui::ScrollArea::vertical()
                            .id_salt("palette_scroll")
                            .max_height(LIST_MAX_HEIGHT)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for (i, entry) in results.iter().enumerate() {
                                    let selected = i == pal.selected;
                                    let (rect, resp) = ui.allocate_exact_size(
                                        vec2(ui.available_width(), ROW_HEIGHT),
                                        Sense::click(),
                                    );
                                    if selected && (up || down) {
                                        ui.scroll_to_rect(rect, None);
                                    }
                                    if resp.hovered()
                                        && ui.input(|i| i.pointer.delta() != Vec2::ZERO)
                                    {
                                        pal.selected = i;
                                    }
                                    if resp.clicked() {
                                        chosen = Some(entry.target.clone());
                                    }
                                    self.paint_palette_row(ui, rect, entry, selected, accent);
                                }
                            });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("↑↓ moverse   ·   Enter abrir   ·   Esc cerrar")
                                    .color(theme().text_muted)
                                    .size(11.0),
                            );
                        });
                    });
            });

        if let Some(target) = chosen {
            self.run_palette_entry(target);
            return;
        }
        if close {
            return;
        }
        let query_changed = pal.query != pal.songs_query;
        self.palette = Some(pal);
        if query_changed {
            self.refresh_palette_songs();
        }
    }

    fn paint_palette_row(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        entry: &PaletteEntry,
        selected: bool,
        accent: Color32,
    ) {
        let p = ui.painter();
        if selected {
            p.rect_filled(
                rect,
                CornerRadius::same(R_CONTROL),
                accent.gamma_multiply(0.14),
            );
            p.rect_filled(
                Rect::from_min_size(rect.min + vec2(0.0, 8.0), vec2(3.0, rect.height() - 16.0)),
                CornerRadius::same(2),
                accent,
            );
        }
        let icon = Rect::from_min_size(
            rect.min + vec2(10.0, 6.0),
            Vec2::splat(rect.height() - 12.0),
        );
        match &entry.target {
            PaletteTarget::Song(t) => {
                let art = self.cover_for(t, icon.width());
                paint_cover(ui, icon, art.as_ref(), 8, &t.titulo);
            }
            PaletteTarget::Playlist(id) => {
                let art = self.playlist_art(*id, icon.width());
                paint_cover(ui, icon, art.as_ref(), 8, &entry.title);
            }
            target => {
                let glyph = match target {
                    PaletteTarget::Action(ShortcutAction::PlayPause)
                        if self.cached_status.is_playing =>
                    {
                        Icon::Pause
                    }
                    PaletteTarget::Action(ShortcutAction::PlayPause) => Icon::Play,
                    PaletteTarget::Action(ShortcutAction::Next) => Icon::Next,
                    PaletteTarget::Action(ShortcutAction::Previous) => Icon::Prev,
                    PaletteTarget::Action(ShortcutAction::Shuffle) => Icon::Shuffle,
                    PaletteTarget::Action(ShortcutAction::Repeat) => Icon::Repeat,
                    PaletteTarget::Action(ShortcutAction::Mute) => Icon::Mute,
                    PaletteTarget::Action(
                        ShortcutAction::VolumeUp | ShortcutAction::VolumeDown,
                    ) => Icon::Volume,
                    PaletteTarget::Action(ShortcutAction::MiniPlayer) => Icon::Mini,
                    PaletteTarget::Action(ShortcutAction::NowPlaying) => Icon::Mic,
                    PaletteTarget::Action(ShortcutAction::Visualizer) => Icon::Bars,
                    PaletteTarget::Action(ShortcutAction::Search) => Icon::Search,
                    PaletteTarget::Action(ShortcutAction::Settings) => Icon::Settings,
                    PaletteTarget::EqPreset(_) => Icon::Bars,
                    PaletteTarget::Nav(PaletteNav::Home) => Icon::Home,
                    PaletteTarget::Nav(PaletteNav::Library) => Icon::Library,
                    PaletteTarget::Nav(PaletteNav::Queue) => Icon::Queue,
                    PaletteTarget::Nav(PaletteNav::ToggleOffline) => Icon::WifiOff,
                    _ => Icon::Add,
                };
                let p = ui.painter();
                p.rect_filled(icon, CornerRadius::same(8), theme().wash(0.08));
                paint_icon(
                    p,
                    icon.shrink(icon.width() * 0.24),
                    glyph,
                    if selected {
                        accent
                    } else {
                        theme().text_secondary
                    },
                );
            }
        }

        let tag_w = if entry.tag.is_empty() { 0.0 } else { 110.0 };
        let text_left = icon.right() + 12.0;
        let text_w = (rect.right() - 12.0 - tag_w - text_left).max(20.0);
        let title = trunc_galley_font(
            ui,
            &entry.title,
            semibold(13.5),
            theme().text_primary,
            text_w,
        );
        let sub = trunc_galley(ui, &entry.subtitle, 11.5, theme().text_muted, text_w);
        let total_h = title.size().y + sub.size().y + 2.0;
        let y = rect.center().y - total_h / 2.0;
        let title_h = title.size().y;
        let p = ui.painter();
        p.galley(pos2(text_left, y), title, theme().text_primary);
        p.galley(pos2(text_left, y + title_h + 2.0), sub, theme().text_muted);
        if !entry.tag.is_empty() {
            pill(
                p,
                pos2(rect.right() - 12.0, rect.center().y),
                &entry.tag,
                theme().text_secondary,
                theme().wash(0.05),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_busqueda_exige_todas_las_palabras_y_premia_el_inicio() {
        let words = query_words("bad bun");
        let hay = fold("Bad Bunny - Tití Me Preguntó Bad Bunny");
        assert_eq!(
            match_score(&hay, &fold("Bad Bunny - Tití Me Preguntó"), &words),
            Some(0)
        );
        assert_eq!(
            match_score(
                &fold("Otra canción Bad Bunny"),
                &fold("Otra canción"),
                &words
            ),
            Some(2)
        );
        assert_eq!(
            match_score(&fold("Shakira"), &fold("Shakira"), &words),
            None
        );
        // Sin tildes ni mayusculas.
        let words = query_words("TITI");
        assert_eq!(
            match_score(&hay, &fold("Tití Me Preguntó"), &words),
            Some(0)
        );
    }

    #[test]
    fn sin_busqueda_todo_coincide() {
        assert_eq!(match_score("lo que sea", "lo que sea", &[]), Some(0));
    }
}

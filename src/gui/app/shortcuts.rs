//! Atajos de teclado configurables. Cada accion tiene una combinacion por
//! defecto que el usuario puede cambiar o quitar desde Configuracion; los
//! cambios se guardan en las preferencias como texto ("Ctrl+K").

use eframe::egui::{Event, Key, Modifiers};

use super::*;

/// Id del campo de busqueda de la barra superior, para darle el foco.
pub(super) const SEARCH_FIELD_ID: &str = "top_search_field";

/// Segundos que avanzan o retroceden los atajos de busqueda en la pista.
const SEEK_STEP_SECS: f64 = 10.0;
/// Puntos de volumen que suben o bajan los atajos.
const VOLUME_STEP: i32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShortcutAction {
    CommandPalette,
    PlayPause,
    Next,
    Previous,
    SeekForward,
    SeekBackward,
    VolumeUp,
    VolumeDown,
    Mute,
    Shuffle,
    Repeat,
    MiniPlayer,
    NowPlaying,
    Visualizer,
    Search,
    Settings,
}

impl ShortcutAction {
    pub(super) const ALL: [ShortcutAction; 16] = [
        ShortcutAction::CommandPalette,
        ShortcutAction::PlayPause,
        ShortcutAction::Next,
        ShortcutAction::Previous,
        ShortcutAction::SeekForward,
        ShortcutAction::SeekBackward,
        ShortcutAction::VolumeUp,
        ShortcutAction::VolumeDown,
        ShortcutAction::Mute,
        ShortcutAction::Shuffle,
        ShortcutAction::Repeat,
        ShortcutAction::MiniPlayer,
        ShortcutAction::NowPlaying,
        ShortcutAction::Visualizer,
        ShortcutAction::Search,
        ShortcutAction::Settings,
    ];

    /// Clave estable con la que se guarda en las preferencias.
    pub(super) fn id(self) -> &'static str {
        match self {
            ShortcutAction::CommandPalette => "command_palette",
            ShortcutAction::PlayPause => "play_pause",
            ShortcutAction::Next => "next",
            ShortcutAction::Previous => "previous",
            ShortcutAction::SeekForward => "seek_forward",
            ShortcutAction::SeekBackward => "seek_backward",
            ShortcutAction::VolumeUp => "volume_up",
            ShortcutAction::VolumeDown => "volume_down",
            ShortcutAction::Mute => "mute",
            ShortcutAction::Shuffle => "shuffle",
            ShortcutAction::Repeat => "repeat",
            ShortcutAction::MiniPlayer => "mini_player",
            ShortcutAction::NowPlaying => "now_playing",
            ShortcutAction::Visualizer => "visualizer",
            ShortcutAction::Search => "search",
            ShortcutAction::Settings => "settings",
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            ShortcutAction::CommandPalette => "Paleta de comandos",
            ShortcutAction::PlayPause => "Reproducir / pausar",
            ShortcutAction::Next => "Siguiente canción",
            ShortcutAction::Previous => "Canción anterior",
            ShortcutAction::SeekForward => "Adelantar 10 s",
            ShortcutAction::SeekBackward => "Retroceder 10 s",
            ShortcutAction::VolumeUp => "Subir volumen",
            ShortcutAction::VolumeDown => "Bajar volumen",
            ShortcutAction::Mute => "Silenciar",
            ShortcutAction::Shuffle => "Aleatorio",
            ShortcutAction::Repeat => "Cambiar modo de repetición",
            ShortcutAction::MiniPlayer => "Mini-reproductor flotante",
            ShortcutAction::NowPlaying => "Modo inmersivo (Ahora suena)",
            ShortcutAction::Visualizer => "Visualizador",
            ShortcutAction::Search => "Buscar",
            ShortcutAction::Settings => "Configuración",
        }
    }

    pub(super) fn default_combo(self) -> &'static str {
        match self {
            ShortcutAction::CommandPalette => "Ctrl+K",
            ShortcutAction::PlayPause => "Space",
            ShortcutAction::Next => "Ctrl+Right",
            ShortcutAction::Previous => "Ctrl+Left",
            ShortcutAction::SeekForward => "Right",
            ShortcutAction::SeekBackward => "Left",
            ShortcutAction::VolumeUp => "Ctrl+Up",
            ShortcutAction::VolumeDown => "Ctrl+Down",
            ShortcutAction::Mute => "M",
            ShortcutAction::Shuffle => "S",
            ShortcutAction::Repeat => "R",
            ShortcutAction::MiniPlayer => "Ctrl+M",
            ShortcutAction::NowPlaying => "L",
            ShortcutAction::Visualizer => "V",
            ShortcutAction::Search => "Ctrl+F",
            ShortcutAction::Settings => "Ctrl+Comma",
        }
    }
}

/// Combinacion de teclas: modificadores exactos mas una tecla.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct KeyCombo {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: Key,
}

impl KeyCombo {
    /// Lee "Ctrl+Shift+K". Devuelve `None` si esta vacio o no se reconoce.
    pub(super) fn parse(text: &str) -> Option<Self> {
        let mut combo = KeyCombo {
            ctrl: false,
            shift: false,
            alt: false,
            key: Key::Space,
        };
        let mut key = None;
        for part in text.split('+').map(str::trim).filter(|p| !p.is_empty()) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "cmd" => combo.ctrl = true,
                "shift" => combo.shift = true,
                "alt" => combo.alt = true,
                _ => {
                    if key.is_some() {
                        return None;
                    }
                    key = Some(Key::from_name(part)?);
                }
            }
        }
        combo.key = key?;
        Some(combo)
    }

    fn from_event(key: Key, modifiers: Modifiers) -> Self {
        KeyCombo {
            ctrl: modifiers.ctrl || modifiers.mac_cmd || modifiers.command,
            shift: modifiers.shift,
            alt: modifiers.alt,
            key,
        }
    }

    /// Texto con el que se guarda, reversible con `parse`.
    pub(super) fn encode(self) -> String {
        let mut out = String::new();
        for (on, name) in [
            (self.ctrl, "Ctrl+"),
            (self.shift, "Shift+"),
            (self.alt, "Alt+"),
        ] {
            if on {
                out.push_str(name);
            }
        }
        out.push_str(self.key.name());
        out
    }

    /// Texto para mostrar: flechas y simbolos en vez de nombres.
    pub(super) fn display(self) -> String {
        let mut out = String::new();
        for (on, name) in [
            (self.ctrl, "Ctrl + "),
            (self.shift, "Mayús + "),
            (self.alt, "Alt + "),
        ] {
            if on {
                out.push_str(name);
            }
        }
        out.push_str(match self.key {
            Key::Space => "Espacio",
            k => k.symbol_or_name(),
        });
        out
    }

    /// Con un campo de texto enfocado solo cuentan los atajos que no chocan
    /// con escribir ni con editar el texto.
    fn allowed_while_typing(self) -> bool {
        let editing = matches!(
            self.key,
            Key::ArrowLeft
                | Key::ArrowRight
                | Key::ArrowUp
                | Key::ArrowDown
                | Key::Home
                | Key::End
                | Key::Backspace
                | Key::Delete
                | Key::A
                | Key::C
                | Key::V
                | Key::X
                | Key::Z
                | Key::Y
        );
        (self.ctrl || self.alt) && !editing
    }

    /// Teclas que no pueden quedar como atajo: sirven para cerrar o navegar.
    fn is_reserved(self) -> bool {
        !self.ctrl && !self.alt && matches!(self.key, Key::Escape | Key::Tab | Key::Enter)
    }
}

/// Atajos efectivos: los por defecto con los cambios del usuario encima.
pub(super) fn resolve_bindings(
    overrides: &std::collections::BTreeMap<String, String>,
) -> Vec<(ShortcutAction, Option<KeyCombo>)> {
    ShortcutAction::ALL
        .iter()
        .map(|&a| {
            let text = overrides
                .get(a.id())
                .map(String::as_str)
                .unwrap_or(a.default_combo());
            (a, KeyCombo::parse(text))
        })
        .collect()
}

impl FreePlayGui {
    pub(super) fn binding(&self, action: ShortcutAction) -> Option<KeyCombo> {
        let text = self
            .prefs
            .shortcuts
            .get(action.id())
            .map(String::as_str)
            .unwrap_or(action.default_combo());
        KeyCombo::parse(text)
    }

    /// Sufijo para tooltips: " (Ctrl + K)" o nada si la accion no tiene atajo.
    pub(super) fn shortcut_hint(&self, action: ShortcutAction) -> String {
        self.binding(action)
            .map(|c| format!(" ({})", c.display()))
            .unwrap_or_default()
    }

    /// Lee las teclas del frame y ejecuta los atajos que coincidan. Las
    /// teclas usadas se retiran de la entrada para que ningun widget las
    /// vuelva a procesar (p. ej. Espacio sobre un boton con foco).
    pub(super) fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if self.shortcut_capture.is_some()
            && (self.active_view != ViewKind::Settings || self.mini.is_some())
        {
            self.shortcut_capture = None;
        }
        if self.shortcut_capture.is_some() {
            self.capture_shortcut(ctx);
            return;
        }
        // La paleta abierta maneja su propio teclado (flechas, Enter, Esc).
        let palette_open = self.palette.is_some();
        let typing = ctx.wants_keyboard_input();
        let bindings = resolve_bindings(&self.prefs.shortcuts);
        let mut fired = Vec::new();
        ctx.input_mut(|i| {
            i.events.retain(|ev| {
                let Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = ev
                else {
                    return true;
                };
                let combo = KeyCombo::from_event(*key, *modifiers);
                let hit = bindings
                    .iter()
                    .find(|(_, b)| *b == Some(combo))
                    .map(|(a, _)| *a)
                    .filter(|a| !palette_open || *a == ShortcutAction::CommandPalette)
                    .filter(|_| !typing || combo.allowed_while_typing());
                match hit {
                    Some(action) => {
                        fired.push(action);
                        false
                    }
                    None => true,
                }
            });
        });
        for action in fired {
            self.run_shortcut(action);
        }
    }

    /// Espera la siguiente tecla para asignarla a la accion en edicion.
    /// Esc cancela; Retroceso o Supr dejan la accion sin atajo.
    fn capture_shortcut(&mut self, ctx: &egui::Context) {
        let Some(action) = self.shortcut_capture else {
            return;
        };
        let mut pressed = None;
        ctx.input_mut(|i| {
            i.events.retain(|ev| match ev {
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } if pressed.is_none() => {
                    pressed = Some(KeyCombo::from_event(*key, *modifiers));
                    false
                }
                _ => true,
            });
        });
        let Some(combo) = pressed else {
            return;
        };
        self.shortcut_capture = None;
        match combo.key {
            Key::Escape if !combo.ctrl && !combo.alt && !combo.shift => {}
            Key::Backspace | Key::Delete if !combo.ctrl && !combo.alt => {
                self.set_shortcut(action, None);
            }
            _ if combo.is_reserved() => {
                self.notify(
                    "Esa tecla está reservada; elige otra combinación.",
                    theme().danger,
                );
            }
            _ => self.set_shortcut(action, Some(combo)),
        }
    }

    /// Asigna (o quita) el atajo de una accion. Si otra accion lo usaba, la
    /// deja sin atajo para que no haya dos con la misma combinacion.
    pub(super) fn set_shortcut(&mut self, action: ShortcutAction, combo: Option<KeyCombo>) {
        if let Some(combo) = combo {
            let taken: Vec<ShortcutAction> = resolve_bindings(&self.prefs.shortcuts)
                .into_iter()
                .filter(|(a, b)| *a != action && *b == Some(combo))
                .map(|(a, _)| a)
                .collect();
            for other in taken {
                self.store_shortcut(other, None);
                self.notify(
                    &format!(
                        "{} quedó sin atajo: {} ahora es para «{}».",
                        other.label(),
                        combo.display(),
                        action.label()
                    ),
                    theme().accent_text,
                );
            }
        }
        self.store_shortcut(action, combo);
        self.prefs.save(&self.db.preferences_path());
    }

    fn store_shortcut(&mut self, action: ShortcutAction, combo: Option<KeyCombo>) {
        let text = combo.map(KeyCombo::encode).unwrap_or_default();
        if KeyCombo::parse(&text) == KeyCombo::parse(action.default_combo()) {
            self.prefs.shortcuts.remove(action.id());
        } else {
            self.prefs.shortcuts.insert(action.id().to_string(), text);
        }
    }

    pub(super) fn reset_shortcuts(&mut self) {
        self.prefs.shortcuts.clear();
        self.prefs.save(&self.db.preferences_path());
    }

    pub(super) fn run_shortcut(&mut self, action: ShortcutAction) {
        match action {
            ShortcutAction::CommandPalette => self.toggle_palette(),
            ShortcutAction::PlayPause => self.toggle_pause_or_resume(),
            ShortcutAction::Next => self.next_track(),
            ShortcutAction::Previous => self.prev_track(),
            ShortcutAction::SeekForward | ShortcutAction::SeekBackward => {
                let st = &self.cached_status;
                if st.current_track.is_some() && st.duration.is_finite() && st.duration > 0.0 {
                    let delta = if action == ShortcutAction::SeekForward {
                        SEEK_STEP_SECS
                    } else {
                        -SEEK_STEP_SECS
                    };
                    let target = (st.time_pos + delta).clamp(0.0, (st.duration - 1.0).max(0.0));
                    self.player.seek_to_seconds(target);
                }
            }
            ShortcutAction::VolumeUp | ShortcutAction::VolumeDown => {
                let step = if action == ShortcutAction::VolumeUp {
                    VOLUME_STEP
                } else {
                    -VOLUME_STEP
                };
                let vol = (self.cached_status.volume + step).clamp(0, 100);
                self.player.set_volume_and_mute(vol, false);
            }
            ShortcutAction::Mute => {
                self.player.toggle_mute();
            }
            ShortcutAction::Shuffle => self.toggle_shuffle(),
            ShortcutAction::Repeat => {
                self.player.cycle_loop();
            }
            ShortcutAction::MiniPlayer => self.toggle_mini_player(),
            ShortcutAction::NowPlaying => {
                self.leave_mini_player();
                if self.active_view == ViewKind::Lyrics {
                    self.close_now_playing();
                } else {
                    self.open_now_playing();
                }
            }
            ShortcutAction::Visualizer => {
                self.leave_mini_player();
                self.active_view = ViewKind::Visualizer;
            }
            ShortcutAction::Search => self.focus_search(),
            ShortcutAction::Settings => {
                self.leave_mini_player();
                self.open_settings();
            }
        }
        self.cached_status = self.player.get_status();
    }

    /// Lleva el foco al buscador de la barra superior.
    pub(super) fn focus_search(&mut self) {
        self.leave_mini_player();
        if self.active_view == ViewKind::Lyrics {
            self.close_now_playing();
        }
        if let Some(ctx) = self.ui_ctx.get() {
            ctx.memory_mut(|m| m.request_focus(egui::Id::new(SEARCH_FIELD_ID)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn las_combinaciones_se_leen_y_escriben_igual() {
        for text in [
            "Ctrl+K",
            "Space",
            "Ctrl+Shift+Right",
            "Alt+F5",
            "Ctrl+Comma",
        ] {
            let combo = KeyCombo::parse(text).unwrap_or_else(|| panic!("no se leyó {text}"));
            assert_eq!(KeyCombo::parse(&combo.encode()), Some(combo));
        }
        assert_eq!(KeyCombo::parse(""), None);
        assert_eq!(KeyCombo::parse("Ctrl+"), None);
        assert_eq!(KeyCombo::parse("Ctrl+K+J"), None);
        assert_eq!(KeyCombo::parse("Hyper+K"), None);
    }

    #[test]
    fn los_atajos_por_defecto_son_validos_y_distintos() {
        let bindings = resolve_bindings(&Default::default());
        let combos: Vec<KeyCombo> = bindings
            .iter()
            .map(|(a, c)| c.unwrap_or_else(|| panic!("{a:?}")))
            .collect();
        for (i, a) in combos.iter().enumerate() {
            assert!(
                !combos[i + 1..].contains(a),
                "atajo repetido: {}",
                a.encode()
            );
        }
    }

    #[test]
    fn cadena_vacia_quita_el_atajo() {
        let overrides = std::collections::BTreeMap::from([("mute".to_string(), String::new())]);
        let bindings = resolve_bindings(&overrides);
        let mute = bindings
            .iter()
            .find(|(a, _)| *a == ShortcutAction::Mute)
            .unwrap();
        assert_eq!(mute.1, None);
    }

    #[test]
    fn escribir_no_dispara_atajos_sin_modificador() {
        assert!(!KeyCombo::parse("M").unwrap().allowed_while_typing());
        assert!(!KeyCombo::parse("Ctrl+Right")
            .unwrap()
            .allowed_while_typing());
        assert!(KeyCombo::parse("Ctrl+K").unwrap().allowed_while_typing());
    }
}

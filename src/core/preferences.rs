use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::core::player::AudioDevice;

/// Preferencias de integracion con el escritorio y monitoreo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopPreferences {
    /// Tema de color de la interfaz.
    pub theme: ThemeId,
    /// Al cerrar la ventana la app sigue sonando en la bandeja del sistema.
    pub close_to_tray: bool,
    /// Muestra una notificacion al cambiar de cancion con la ventana en segundo plano.
    pub notify_track_change: bool,
    /// Muestra el consumo de RAM y el boton para liberarla.
    pub memory_monitor: bool,
    /// Tine acentos, barra del reproductor y visualizador con la portada.
    pub cover_accents: bool,
    /// Salida de audio elegida; `None` es la predeterminada del sistema.
    pub audio_device: Option<AudioDevice>,
    /// Iguala el volumen de todas las canciones.
    pub normalize_volume: bool,
    /// Segundos de fundido cruzado entre canciones; 0 lo desactiva.
    pub crossfade_secs: u8,
    /// Enlaza las canciones sin silencio entre ellas. Con fundido no aplica.
    pub gapless: bool,
    /// Sin foco: sin animaciones ni captura de audio.
    pub background_saver: bool,
    /// Forma del mini-reproductor flotante.
    pub mini_style: MiniStyle,
    /// Esquina de la pantalla en la que se acopla el mini-reproductor.
    pub mini_corner: ScreenCorner,
    /// Atajos de teclado cambiados por el usuario: id de la accion -> combinacion
    /// ("Ctrl+K"). Las acciones ausentes usan su atajo por defecto; una cadena
    /// vacia deja la accion sin atajo.
    pub shortcuts: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeId {
    #[default]
    Dark,
    MinimalDark,
    MinimalLight,
    Light,
    SlateGrey,
}

impl ThemeId {
    pub const ALL: [ThemeId; 5] = [
        ThemeId::Dark,
        ThemeId::MinimalDark,
        ThemeId::MinimalLight,
        ThemeId::Light,
        ThemeId::SlateGrey,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ThemeId::Dark => "Oscuro",
            ThemeId::MinimalDark => "Minimalista oscuro",
            ThemeId::MinimalLight => "Minimalista claro",
            ThemeId::Light => "Claro",
            ThemeId::SlateGrey => "Grises",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            ThemeId::Dark => "Profundo, para OLED",
            ThemeId::MinimalDark => "Sereno, tono pizarra",
            ThemeId::MinimalLight => "Orgánico y editorial",
            ThemeId::Light => "Cálido y luminoso",
            ThemeId::SlateGrey => "Frío y técnico",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiniStyle {
    /// Barra horizontal con portada, titulo, controles y progreso.
    #[default]
    Bar,
    /// Cuadrado con la portada y los controles al pasar el raton.
    Square,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

impl ScreenCorner {
    pub const ALL: [ScreenCorner; 4] = [
        ScreenCorner::TopLeft,
        ScreenCorner::TopRight,
        ScreenCorner::BottomLeft,
        ScreenCorner::BottomRight,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ScreenCorner::TopLeft => "Arriba a la izquierda",
            ScreenCorner::TopRight => "Arriba a la derecha",
            ScreenCorner::BottomLeft => "Abajo a la izquierda",
            ScreenCorner::BottomRight => "Abajo a la derecha",
        }
    }

    pub fn is_left(self) -> bool {
        matches!(self, ScreenCorner::TopLeft | ScreenCorner::BottomLeft)
    }

    pub fn is_top(self) -> bool {
        matches!(self, ScreenCorner::TopLeft | ScreenCorner::TopRight)
    }
}

impl Default for DesktopPreferences {
    fn default() -> Self {
        Self {
            theme: ThemeId::default(),
            close_to_tray: true,
            notify_track_change: true,
            memory_monitor: false,
            cover_accents: true,
            audio_device: None,
            normalize_volume: false,
            crossfade_secs: 0,
            gapless: false,
            background_saver: true,
            mini_style: MiniStyle::default(),
            mini_corner: ScreenCorner::default(),
            shortcuts: BTreeMap::new(),
        }
    }
}

impl DesktopPreferences {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(encoded) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, encoded).is_ok() {
                let _ = fs::rename(&tmp, path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn campos_ausentes_toman_el_valor_por_defecto() {
        let prefs: DesktopPreferences =
            serde_json::from_str(r#"{"close_to_tray": false}"#).unwrap();
        assert!(!prefs.close_to_tray);
        assert!(prefs.notify_track_change);
        assert!(!prefs.memory_monitor);
        assert!(prefs.cover_accents && prefs.background_saver);
        assert!(!prefs.normalize_volume && !prefs.gapless);
        assert_eq!(prefs.crossfade_secs, 0);
        assert_eq!(prefs.theme, ThemeId::Dark);
        assert_eq!(prefs.mini_corner, ScreenCorner::BottomRight);
        assert!(prefs.shortcuts.is_empty());
    }

    #[test]
    fn los_temas_se_guardan_con_su_identificador() {
        let ids = ThemeId::ALL.map(|t| serde_json::to_string(&t).unwrap());
        assert_eq!(
            ids,
            [
                r#""dark""#,
                r#""minimal-dark""#,
                r#""minimal-light""#,
                r#""light""#,
                r#""slate-grey""#
            ]
        );
    }

    #[test]
    fn guardar_y_cargar() {
        let path = std::env::temp_dir().join(format!("fp_prefs_{}.json", std::process::id()));
        let prefs = DesktopPreferences {
            theme: ThemeId::MinimalLight,
            close_to_tray: false,
            notify_track_change: false,
            memory_monitor: true,
            cover_accents: false,
            audio_device: Some(AudioDevice {
                name: "pipewire/bt".to_string(),
                label: "Audífonos".to_string(),
            }),
            normalize_volume: true,
            crossfade_secs: 5,
            gapless: true,
            background_saver: false,
            mini_style: MiniStyle::Square,
            mini_corner: ScreenCorner::TopLeft,
            shortcuts: BTreeMap::from([("play_pause".to_string(), "Ctrl+P".to_string())]),
        };
        prefs.save(&path);
        assert_eq!(DesktopPreferences::load(&path), prefs);
        let _ = fs::remove_file(&path);
    }
}

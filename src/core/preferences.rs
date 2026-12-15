use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Preferencias de integracion con el escritorio y monitoreo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopPreferences {
    /// Al cerrar la ventana la app sigue sonando en la bandeja del sistema.
    pub close_to_tray: bool,
    /// Muestra una notificacion al cambiar de cancion con la ventana en segundo plano.
    pub notify_track_change: bool,
    /// Muestra el consumo de RAM y el boton para liberarla.
    pub memory_monitor: bool,
}

impl Default for DesktopPreferences {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            notify_track_change: true,
            memory_monitor: false,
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
        let prefs: DesktopPreferences = serde_json::from_str(r#"{"close_to_tray": false}"#).unwrap();
        assert!(!prefs.close_to_tray);
        assert!(prefs.notify_track_change);
        assert!(!prefs.memory_monitor);
    }

    #[test]
    fn guardar_y_cargar() {
        let path = std::env::temp_dir().join(format!("fp_prefs_{}.json", std::process::id()));
        let prefs = DesktopPreferences {
            close_to_tray: false,
            notify_track_change: false,
            memory_monitor: true,
        };
        prefs.save(&path);
        assert_eq!(DesktopPreferences::load(&path), prefs);
        let _ = fs::remove_file(&path);
    }
}

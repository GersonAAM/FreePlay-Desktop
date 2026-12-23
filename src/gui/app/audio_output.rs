use super::*;

use crate::core::player::AudioDevice;

const MENU_WIDTH: f32 = 270.0;

impl FreePlayGui {
    /// Nombre de la salida de audio en uso.
    fn audio_output_label(&self) -> String {
        match &self.prefs.audio_device {
            Some(device) => device.label.clone(),
            None => "Predeterminada del sistema".to_string(),
        }
    }

    fn select_audio_device(&mut self, device: Option<AudioDevice>) {
        if self.prefs.audio_device == device {
            return;
        }
        self.player
            .set_audio_device(device.as_ref().map(|d| d.name.as_str()));
        self.prefs.audio_device = device;
        self.prefs.save(&self.db.preferences_path());
    }

    /// Lista de salidas para elegir, al pulsar `button`.
    fn audio_output_menu(&mut self, button: &egui::Response) {
        let mut chosen = None;
        egui::Popup::menu(button).show(|ui| {
            ui.set_min_width(MENU_WIDTH);
            ui.label(
                RichText::new("Salida de audio")
                    .color(theme().text_secondary)
                    .font(semibold(12.0)),
            );
            ui.add_space(2.0);
            let current = self.prefs.audio_device.as_ref();
            if ui
                .selectable_label(current.is_none(), "Predeterminada del sistema")
                .clicked()
            {
                chosen = Some(None);
            }
            let devices = self.player.audio_devices();
            for device in &devices {
                let active = current.is_some_and(|c| c.name == device.name);
                if ui.selectable_label(active, &device.label).clicked() {
                    chosen = Some(Some(device.clone()));
                }
            }
            // La elegida sigue en la lista aunque se haya desconectado.
            if let Some(missing) = current.filter(|c| devices.iter().all(|d| d.name != c.name)) {
                ui.add_enabled_ui(false, |ui| {
                    let _ = ui.selectable_label(true, format!("{} (desconectada)", missing.label));
                });
            }
        });
        if let Some(device) = chosen {
            self.select_audio_device(device);
        }
    }

    /// Acceso rapido desde la barra del reproductor.
    pub(super) fn audio_output_button(&mut self, ui: &mut egui::Ui) {
        let custom = self.prefs.audio_device.is_some();
        let resp = icon_button(
            ui,
            Icon::Headphones,
            30.0,
            theme().text_secondary,
            theme().text_primary,
        );
        self.audio_output_menu(&resp);
        if custom {
            // Marca de que no suena por la predeterminada.
            let dot = resp.rect.right_top() + vec2(-6.0, 7.0);
            ui.painter().circle_filled(dot, 2.6, self.accent());
        }
        resp.on_hover_text(format!("Salida de audio: {}", self.audio_output_label()));
    }

    /// Selector dentro de Configuracion.
    pub(super) fn settings_audio_output(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            row_label(ui, "Salida de audio", 32.0);
            ui.add_space(6.0);
            let label = self.audio_output_label();
            let resp = secondary_icon_button(ui, Icon::Headphones, &label);
            self.audio_output_menu(&resp);
        });
        let missing = self.prefs.audio_device.as_ref().is_some_and(|c| {
            let devices = self.player.audio_devices();
            !devices.is_empty() && devices.iter().all(|d| d.name != c.name)
        });
        hint(
            ui,
            if missing {
                "No está conectada: suena por la predeterminada y volverá a esta al reconectarla."
            } else {
                "Solo cambia dónde suena FreePlay, no el resto del sistema."
            },
        );
    }
}

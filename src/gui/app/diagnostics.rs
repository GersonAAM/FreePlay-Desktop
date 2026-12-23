use super::*;

use crate::core::diagnostics::{
    advice, check_services, clear_errors, detect_tools, recent_errors, Check, ErrorEntry,
    ToolReport,
};
use crate::core::ytdlp_update::{self, is_newer};

/// Estado del panel de diagnostico.
#[derive(Default)]
pub(super) struct Diagnostics {
    tools: Option<ToolReport>,
    checks: Vec<Check>,
    /// Ultima version publicada de yt-dlp, o por que no se pudo saber.
    latest: Option<Result<String, String>>,
    checking: bool,
    updating: bool,
}

pub(super) enum DiagnosticsEvent {
    Tools(ToolReport),
    Checked {
        checks: Vec<Check>,
        latest: Result<String, String>,
    },
    Updated(Result<String, String>),
}

impl Diagnostics {
    /// Version a la que se puede actualizar yt-dlp.
    fn update_available(&self) -> Option<&str> {
        let latest = self.latest.as_ref()?.as_deref().ok()?;
        match self.tools.as_ref()?.version("yt-dlp") {
            Some(current) => is_newer(latest, current).then_some(latest),
            None => Some(latest),
        }
    }

    /// Resumen en texto para pegar en un informe de error.
    fn report(&self, errors: &[ErrorEntry]) -> String {
        let mut out = format!(
            "FreePlay Desktop {} ({} {})\n",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        for tool in self.tools.iter().flat_map(|t| &t.tools) {
            let version = tool.version.as_deref().unwrap_or("no disponible");
            out += &format!("{}: {version} ({})\n", tool.name, tool.path.display());
        }
        if let Some(latest) = &self.latest {
            let latest = latest.as_ref().unwrap_or_else(|e| e);
            out += &format!("Última versión de yt-dlp: {latest}\n");
        }
        for check in &self.checks {
            let result = match &check.result {
                Ok(took) => format!("bien ({} ms)", took.as_millis()),
                Err(e) => format!("falla: {e}"),
            };
            out += &format!("{}: {result}\n", check.name);
        }
        if !errors.is_empty() {
            out += "Errores recientes:\n";
        }
        for e in errors {
            out += &format!(
                "- {} [{}] {} (x{})\n",
                time_ago(e.at),
                e.source,
                e.message,
                e.count
            );
        }
        // El informe se comparte: sin el nombre de usuario de las rutas.
        match dirs::home_dir() {
            Some(home) => out.replace(&*home.to_string_lossy(), "~"),
            None => out,
        }
    }
}

fn time_ago(at: f64) -> String {
    let secs = (unix_now() - at).max(0.0) as u64;
    match secs {
        0..=59 => "hace un momento".to_string(),
        60..=3599 => format!("hace {} min", secs / 60),
        _ => format!("hace {} h", secs / 3600),
    }
}

impl FreePlayGui {
    /// Lee las versiones instaladas. No usa la red.
    pub(super) fn detect_tools(&mut self) {
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let report = detect_tools().await;
            let _ = tx.send(GuiEvent::Diagnostics(DiagnosticsEvent::Tools(report)));
        });
    }

    fn run_diagnostics(&mut self) {
        if self.diagnostics.checking {
            return;
        }
        self.diagnostics.checking = true;
        self.detect_tools();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let (checks, latest) = tokio::join!(check_services(), ytdlp_update::latest_version());
            let latest = latest.map_err(|e| format!("{e:#}"));
            let _ = tx.send(GuiEvent::Diagnostics(DiagnosticsEvent::Checked {
                checks,
                latest,
            }));
        });
    }

    fn update_ytdlp(&mut self, version: String) {
        if self.diagnostics.updating {
            return;
        }
        self.diagnostics.updating = true;
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let result = ytdlp_update::install(&version)
                .await
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(GuiEvent::Diagnostics(DiagnosticsEvent::Updated(result)));
        });
    }

    pub(super) fn diagnostics_event(&mut self, event: DiagnosticsEvent) {
        match event {
            DiagnosticsEvent::Tools(report) => self.diagnostics.tools = Some(report),
            DiagnosticsEvent::Checked { checks, latest } => {
                self.diagnostics.checking = false;
                self.diagnostics.checks = checks;
                self.diagnostics.latest = Some(latest);
            }
            DiagnosticsEvent::Updated(result) => {
                self.diagnostics.updating = false;
                match result {
                    Ok(version) => {
                        self.notify(&format!("yt-dlp actualizado a {version}"), theme().success);
                        self.detect_tools();
                    }
                    Err(e) => {
                        record_error("Actualización", &e);
                        self.notify(
                            &format!("No se pudo actualizar yt-dlp: {e}"),
                            theme().danger,
                        );
                    }
                }
            }
        }
    }

    pub(super) fn settings_diagnostics(&mut self, ui: &mut egui::Ui) {
        section_title(
            ui,
            "Diagnóstico",
            "Herramientas que usa FreePlay y estado de los servicios.",
        );
        ui.add_space(14.0);
        self.diagnostics_tools(ui);
        ui.add_space(14.0);

        let errors = recent_errors();
        let offline = net::is_offline();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(9.0, 8.0);
            let update = self.diagnostics.update_available().map(str::to_string);
            if let Some(version) = update {
                let label = if self.diagnostics.updating {
                    "Actualizando…".to_string()
                } else {
                    format!("Actualizar yt-dlp a {version}")
                };
                let button = TactileButton::new(&label, ButtonKind::Primary).icon(Icon::Download);
                if ui
                    .add_enabled(!self.diagnostics.updating && !offline, button)
                    .on_hover_text("Descarga la versión oficial solo para FreePlay. La del sistema no se modifica.")
                    .clicked()
                {
                    self.update_ytdlp(version);
                }
            }
            let label = if self.diagnostics.checking {
                "Comprobando…"
            } else {
                "Comprobar ahora"
            };
            let button = TactileButton::new(label, ButtonKind::Secondary).icon(Icon::Refresh);
            if ui
                .add_enabled(!self.diagnostics.checking && !offline, button)
                .on_hover_text("Prueba la conexión y busca una versión nueva de yt-dlp")
                .clicked()
            {
                self.run_diagnostics();
            }
            if secondary_icon_button(ui, Icon::Share, "Copiar informe")
                .on_hover_text("Copia versiones, pruebas y errores para pegarlos en un reporte")
                .clicked()
            {
                ui.ctx().copy_text(self.diagnostics.report(&errors));
                self.notify("Informe copiado", theme().success);
            }
        });
        if offline {
            ui.add_space(4.0);
            hint(
                ui,
                "Desactiva el modo sin conexión para comprobar y actualizar.",
            );
        }

        if !self.diagnostics.checks.is_empty() {
            ui.add_space(16.0);
            row_label(ui, "Servicios", 20.0);
            ui.add_space(6.0);
            for check in &self.diagnostics.checks {
                service_row(ui, check);
            }
        }

        ui.add_space(16.0);
        ui.horizontal(|ui| {
            ui.set_min_height(26.0);
            row_label(ui, "Errores recientes", 26.0);
            if !errors.is_empty() {
                let clear = TactileButton::new("Borrar", ButtonKind::Ghost)
                    .text_size(12.0)
                    .min_size(vec2(0.0, 26.0));
                if ui.add(clear).clicked() {
                    clear_errors();
                }
            }
        });
        ui.add_space(4.0);
        if errors.is_empty() {
            hint(ui, "Sin errores desde que abriste la app.");
        }
        for entry in errors.iter().take(8) {
            error_row(ui, entry);
        }
    }

    /// Versiones detectadas y cual yt-dlp se usa.
    fn diagnostics_tools(&mut self, ui: &mut egui::Ui) {
        let Some(report) = self.diagnostics.tools.clone() else {
            hint(ui, "Leyendo las versiones instaladas…");
            return;
        };
        let latest = self.diagnostics.latest.clone();
        egui::Grid::new("tool_versions")
            .num_columns(3)
            .spacing(vec2(24.0, 8.0))
            .show(ui, |ui| {
                for tool in &report.tools {
                    ui.label(
                        RichText::new(tool.name)
                            .color(theme().text_secondary)
                            .size(13.0),
                    );
                    match &tool.version {
                        Some(version) => ui
                            .label(bold(version, 13.0))
                            .on_hover_text(tool.path.display().to_string()),
                        None => ui.label(bold("No encontrada", 13.0).color(theme().danger)),
                    };
                    let (note, color) = tool_note(tool.name, &report, latest.as_ref());
                    ui.label(RichText::new(note).color(color).size(12.0));
                    ui.end_row();
                }
            });
        // Sin otra version instalada, quitar la copia dejaria la app sin yt-dlp.
        if let Some(system) = report.system_ytdlp.filter(|_| report.managed_ytdlp) {
            ui.add_space(6.0);
            let label = format!("Volver a la del sistema ({system})");
            let back = TactileButton::new(&label, ButtonKind::Ghost)
                .text_size(12.0)
                .min_size(vec2(0.0, 28.0));
            if ui.add_enabled(!self.diagnostics.updating, back).clicked() {
                match ytdlp_update::remove_managed() {
                    Ok(()) => self.notify("Se usará el yt-dlp del sistema", theme().info),
                    Err(e) => self.notify(&format!("No se pudo quitar: {e}"), theme().danger),
                }
                self.detect_tools();
            }
        }
    }
}

fn tool_note(
    name: &str,
    report: &ToolReport,
    latest: Option<&Result<String, String>>,
) -> (String, Color32) {
    let tk = theme();
    let missing = report.version(name).is_none();
    match name {
        "ffmpeg" if missing => (
            "Opcional: sin ella las descargas no se convierten".into(),
            tk.text_muted,
        ),
        "yt-dlp" => {
            let origin = if report.managed_ytdlp {
                "Copia de FreePlay"
            } else {
                "Del sistema"
            };
            match (latest, report.version(name)) {
                (Some(Ok(latest)), Some(current)) if is_newer(latest, current) => (
                    format!("{origin} · hay una nueva: {latest}"),
                    tk.accent_text,
                ),
                (Some(Ok(_)), Some(_)) => (format!("{origin} · al día"), tk.success),
                (Some(Err(e)), _) => (
                    format!("{origin} · no se pudo buscar la última: {e}"),
                    tk.text_muted,
                ),
                (_, None) => ("Necesaria para buscar y reproducir".into(), tk.text_muted),
                (None, _) => (origin.into(), tk.text_muted),
            }
        }
        "mpv" if missing => ("Necesaria para reproducir".into(), tk.text_muted),
        _ => (String::new(), tk.text_muted),
    }
}

fn service_row(ui: &mut egui::Ui, check: &Check) {
    let tk = theme();
    let (icon, color, detail) = match &check.result {
        Ok(took) => {
            let secs = took.as_secs_f64();
            (Icon::Check, tk.success, format!("Bien · {secs:.1} s"))
        }
        Err(e) => (Icon::Close, tk.danger, e.clone()),
    };
    ui.horizontal_top(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
        let glyph = Rect::from_center_size(r.center(), Vec2::splat(14.0));
        paint_icon(ui.painter(), glyph, icon, color);
        ui.vertical(|ui| {
            ui.label(
                RichText::new(format!("{}  ·  {detail}", check.name))
                    .color(tk.text_primary)
                    .size(13.0),
            );
            if let Some(tip) = check.result.as_ref().err().and_then(|e| advice(e)) {
                hint(ui, tip);
            }
        });
    });
}

fn error_row(ui: &mut egui::Ui, entry: &ErrorEntry) {
    let tk = theme();
    ui.add_space(6.0);
    let times = if entry.count > 1 {
        format!(" · {} veces", entry.count)
    } else {
        String::new()
    };
    ui.label(
        RichText::new(format!("{} · {}{times}", entry.source, time_ago(entry.at)))
            .color(tk.text_secondary)
            .size(12.0),
    );
    ui.label(
        RichText::new(&entry.message)
            .color(tk.text_primary)
            .size(13.0),
    );
    if let Some(tip) = advice(&entry.message) {
        hint(ui, tip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::diagnostics::ToolInfo;

    fn with_versions(current: Option<&str>, latest: Option<Result<String, String>>) -> Diagnostics {
        let home = dirs::home_dir().unwrap_or_default();
        Diagnostics {
            tools: Some(ToolReport {
                tools: vec![ToolInfo {
                    name: "yt-dlp",
                    path: home.join("bin/yt-dlp"),
                    version: current.map(str::to_string),
                }],
                managed_ytdlp: false,
                system_ytdlp: None,
            }),
            latest,
            ..Default::default()
        }
    }

    #[test]
    fn solo_se_ofrece_actualizar_a_una_version_posterior() {
        let latest = || Some(Ok("2026.12.12".to_string()));
        let offer = |d: &Diagnostics| d.update_available().map(str::to_string);
        assert!(offer(&with_versions(Some("2026.10.21"), latest())).is_some());
        assert!(offer(&with_versions(Some("2026.12.12"), latest())).is_none());
        // Sin yt-dlp instalado tambien se puede conseguir desde aqui.
        assert!(offer(&with_versions(None, latest())).is_some());
        assert!(offer(&with_versions(Some("2026.10.21"), Some(Err("x".into())))).is_none());
        assert!(offer(&with_versions(Some("2026.10.21"), None)).is_none());
    }

    #[test]
    fn el_informe_no_revela_la_carpeta_del_usuario() {
        let report = with_versions(Some("2026.10.21"), None).report(&[]);
        assert!(report.contains("yt-dlp: 2026.10.21 (~"));
        if let Some(home) = dirs::home_dir() {
            assert!(!report.contains(&*home.to_string_lossy()));
        }
    }
}

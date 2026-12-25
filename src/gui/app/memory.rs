use super::*;

/// Cada cuanto se mide la RAM con el monitor activado.
const SAMPLE_EVERY: Duration = Duration::from_secs(2);
/// Margen para que la interfaz pinte un frame y suelte las texturas
/// descartadas antes de devolver la memoria al sistema.
const RELEASE_DELAY: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct MemoryMonitor {
    pub(super) usage: MemoryUsage,
    sampled_at: Option<Instant>,
    pub(super) cleaning: bool,
    /// Ya se solto memoria desde que se oculto la ventana.
    released_hidden: bool,
}

impl MemoryMonitor {
    pub(super) fn set(&mut self, usage: MemoryUsage) {
        self.usage = usage;
        self.sampled_at = Some(Instant::now());
    }
}

impl FreePlayGui {
    /// Actualiza la medicion si toca. Sin el monitor activado no hace nada.
    pub(super) fn sample_memory(&mut self, ctx: &egui::Context) {
        if !self.prefs.memory_monitor || self.window_invisible(ctx) || self.saving_power() {
            return;
        }
        if self
            .memory
            .sampled_at
            .is_none_or(|at| at.elapsed() >= SAMPLE_EVERY)
        {
            self.memory
                .set(MemoryUsage::measure(&self.player.engine_pids()));
        }
        ctx.request_repaint_after(SAMPLE_EVERY);
    }

    /// Al ocultar la ventana suelta, una sola vez, las portadas que no estaban
    /// en pantalla. Va tras pintar: las visibles se conservan y no parpadean al
    /// volver.
    pub(super) fn release_when_hidden(&mut self, ctx: &egui::Context) {
        let hidden = self.window_invisible(ctx);
        if hidden && !self.memory.released_hidden {
            self.covers.release_unused();
            self.trim_memory();
        }
        self.memory.released_hidden = hidden;
    }

    /// Devuelve al sistema, en segundo plano, lo que quedo libre tras una tarea
    /// pesada.
    pub(super) fn trim_memory(&self) {
        let db = self.db.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(RELEASE_DELAY).await;
            let _ = tokio::task::spawn_blocking(move || {
                db.release_memory();
                release_free_memory();
            })
            .await;
        });
    }

    /// Suelta lo que se puede volver a generar (portadas fuera de pantalla,
    /// texto maquetado y paginas de SQLite) sin tocar la reproduccion.
    pub(super) fn clean_memory(&mut self) {
        if self.memory.cleaning {
            return;
        }
        self.memory.cleaning = true;
        let engine_pids = self.player.engine_pids();
        let before = MemoryUsage::measure(&engine_pids);
        self.covers.release_unused();
        self.lyrics_layout = None;

        let db = self.db.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(RELEASE_DELAY).await;
            let after = tokio::task::spawn_blocking(move || {
                db.release_memory();
                release_free_memory();
                MemoryUsage::measure(&engine_pids)
            })
            .await
            .unwrap_or(before);
            let _ = tx.send(GuiEvent::MemoryCleaned { before, after });
        });
    }

    pub(super) fn memory_cleaned(&mut self, before: MemoryUsage, after: MemoryUsage) {
        self.memory.cleaning = false;
        self.memory.set(after);
        let freed = match (before.app, after.app) {
            (Some(b), Some(a)) => b.saturating_sub(a),
            _ => 0,
        };
        if freed >= 1024 * 1024 {
            self.notify(
                &format!("Memoria liberada: {}", format_bytes(freed)),
                theme().success,
            );
        } else {
            self.notify("No había memoria que liberar", theme().text_secondary);
        }
    }

    /// Indicador compacto de la barra lateral.
    pub(super) fn render_memory_indicator(&mut self, ui: &mut egui::Ui) {
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 30.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.add_space(12.0);
                let total = memory_label(self.memory.usage.total());
                ui.label(
                    RichText::new(format!("RAM  ·  {total}"))
                        .color(theme().text_secondary)
                        .size(12.5),
                )
                .on_hover_text(self.memory_breakdown());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if self.memory.cleaning {
                        "Limpiando…"
                    } else {
                        "Limpiar"
                    };
                    let button = TactileButton::new(label, ButtonKind::Secondary)
                        .text_size(12.0)
                        .padding(10.0)
                        .min_size(vec2(0.0, 26.0));
                    if ui
                        .add_enabled(!self.memory.cleaning, button)
                        .on_hover_text(
                            "Liberar la memoria que no se está usando, sin parar la música",
                        )
                        .clicked()
                    {
                        self.clean_memory();
                    }
                });
            },
        );
    }

    fn memory_breakdown(&self) -> String {
        format!(
            "Aplicación: {}\nMotor de audio (mpv): {}",
            memory_label(self.memory.usage.app),
            memory_label(self.memory.usage.engine),
        )
    }

    pub(super) fn settings_memory(&mut self, ui: &mut egui::Ui) {
        section_title(
            ui,
            "Memoria",
            "Cuánta RAM consume FreePlay y cómo reducirla.",
        );
        ui.add_space(14.0);

        if switch_row(
            ui,
            &mut self.prefs.memory_monitor,
            "Activar el control y monitoreo de memoria RAM",
            "Muestra el consumo en la barra lateral, junto a un botón para limpiar la memoria.",
        )
        .changed()
        {
            self.prefs.save(&self.db.preferences_path());
            self.sample_memory(ui.ctx());
        }
        if !self.prefs.memory_monitor {
            return;
        }

        ui.add_space(14.0);
        let usage = self.memory.usage;
        egui::Grid::new("memory_usage")
            .num_columns(2)
            .spacing(vec2(28.0, 8.0))
            .show(ui, |ui| {
                for (name, bytes, color) in [
                    ("Aplicación", usage.app, theme().text_primary),
                    ("Motor de audio (mpv)", usage.engine, theme().text_primary),
                    ("Total", usage.total(), theme().accent_text),
                ] {
                    ui.label(RichText::new(name).color(theme().text_secondary).size(13.0));
                    ui.label(
                        RichText::new(memory_label(bytes))
                            .color(color)
                            .font(semibold(13.5)),
                    );
                    ui.end_row();
                }
            });
        ui.add_space(14.0);
        let label = if self.memory.cleaning {
            "Limpiando…"
        } else {
            "Limpiar memoria"
        };
        ui.add_enabled_ui(!self.memory.cleaning, |ui| {
            if secondary_button(ui, label).clicked() {
                self.clean_memory();
            }
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new("Descarta las portadas que no están en pantalla y otros datos temporales. La música no se detiene y las portadas se recargan solas al volver a verlas.")
                .color(theme().text_muted)
                .size(11.5),
        );
    }
}

fn memory_label(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "—".to_string(), format_bytes)
}

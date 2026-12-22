//! Colores que siguen a la portada que suena: el visualizador, la barra del
//! reproductor, el fondo de la ventana y los acentos de la interfaz.

use crate::core::audio_fft::vivid_rgb;

use super::*;

/// Fraccion del camino hacia el color nuevo que se recorre en cada frame.
const PALETTE_STEP: f32 = 0.06;
/// Alto de la luz ambiental que baja desde el borde superior.
const GLOW_HEIGHT: f32 = 420.0;

fn vivid(c: Color32) -> Color32 {
    let (r, g, b) = vivid_rgb((c.r(), c.g(), c.b()));
    Color32::from_rgb(r, g, b)
}

impl FreePlayGui {
    /// Acerca la paleta mostrada a la de la portada actual. Se llama una vez
    /// por frame, antes de pintar.
    pub(super) fn sync_cover_palette(&mut self) {
        let target = self
            .cached_status
            .current_track
            .clone()
            .and_then(|t| self.cover_for(&t, PLAYER_COVER))
            .map(|a| [a.primary, a.secondary])
            .unwrap_or(theme().stage);
        let cur = self.viz_state.cover;
        let next = [
            approach_color(cur[0], target[0], PALETTE_STEP),
            approach_color(cur[1], target[1], PALETTE_STEP),
        ];
        self.viz_state.cover = next;
        self.palette_animating = next != target;
    }

    fn follows_cover(&self) -> bool {
        self.prefs.cover_accents && self.cached_status.current_track.is_some()
    }

    /// Color de acento de la interfaz: el de la portada si esta activado y
    /// hay algo sonando; si no, el del tema. Siempre se lee sobre la barra y
    /// los paneles.
    pub(super) fn accent(&self) -> Color32 {
        let tk = theme();
        if !self.follows_cover() {
            return tk.accent_text;
        }
        let mut c = vivid(self.viz_state.cover[0]);
        for bg in self.bar_tint().into_iter().chain([tk.bg_overlay]) {
            c = ensure_contrast(c, bg, 4.5);
        }
        c
    }

    /// Acento para las superficies que siempre son oscuras: el modo inmersivo
    /// y el mini-reproductor.
    pub(super) fn stage_accent(&self) -> Color32 {
        if self.follows_cover() {
            vivid(self.viz_state.cover[0])
        } else {
            vivid(theme().glow)
        }
    }

    /// Extremos izquierdo y derecho del fondo de la barra del reproductor,
    /// ligeramente teñido por la portada.
    pub(super) fn bar_tint(&self) -> [Color32; 2] {
        let tk = theme();
        if !self.follows_cover() {
            return [tk.bg_surface; 2];
        }
        self.viz_state.cover.map(|c| tk.tinted(tk.bg_surface, c))
    }

    /// Elige el tema, lo guarda y arranca la transicion desde el actual.
    pub(super) fn set_theme(&mut self, id: ThemeId) {
        if self.prefs.theme == id {
            return;
        }
        self.prefs.theme = id;
        self.prefs.save(&self.db.preferences_path());
        self.theme_fade = Some((theme(), Instant::now()));
    }

    /// Avanza la transicion entre temas.
    pub(super) fn sync_theme(&mut self, ctx: &egui::Context) {
        let Some((from, since)) = self.theme_fade else {
            return;
        };
        let to = theme::palette(self.prefs.theme);
        let t = since.elapsed().as_secs_f32() / 0.22;
        if t >= 1.0 {
            self.theme_fade = None;
            activate(ctx, to);
            sync_title_bar(ctx);
        } else {
            activate(ctx, from.lerp(&to, theme::ease(t)));
        }
        ctx.request_repaint();
    }

    /// Fondo de toda la ventana, por debajo de los paneles flotantes: el color
    /// base con una luz de la portada visible o, en el modo inmersivo, el
    /// degradado ambiental de la cancion.
    pub(super) fn paint_backdrop(&mut self, ctx: &egui::Context) {
        let full = ctx.content_rect();
        let painter = ctx.layer_painter(egui::LayerId::background());
        let tk = theme();
        painter.rect_filled(full, 0.0, tk.bg_base);

        if self.active_view == ViewKind::Lyrics {
            let cur = self.cached_status.current_track.clone();
            let [tp, ts] = cur
                .and_then(|t| self.cover_for(&t, NOW_PLAYING_COVER))
                .map(|a| [a.primary, a.secondary])
                .unwrap_or(tk.stage);
            self.ambient[0] = approach_color(self.ambient[0], tp, PALETTE_STEP);
            self.ambient[1] = approach_color(self.ambient[1], ts, PALETTE_STEP);
            self.tint_animating = self.ambient != [tp, ts];
            // El texto va en blanco: las portadas claras se oscurecen mas.
            let [a0, a1] = self.ambient.map(stage_tone);
            paint_gradient(
                &painter,
                full,
                a0,
                lerp_color(a1, a0, 0.3),
                darken(a1, 0.62),
                darken(a0, 0.45),
            );
            return;
        }

        let target = self.view_tint();
        self.header_tint = approach_color(self.header_tint, target, 0.10);
        self.tint_animating = self.header_tint != target;
        let left = tk.tinted(tk.bg_base, self.header_tint);
        let right = tk.tinted(tk.bg_base, lerp_color(self.header_tint, tk.bg_base, 0.5));
        let height = GLOW_HEIGHT.min(full.height());
        paint_gradient(
            &painter,
            Rect::from_min_size(full.min, vec2(full.width(), height)),
            left,
            right,
            tk.bg_base,
            tk.bg_base,
        );
    }
}

/// Oscurece un color de portada hasta que el texto blanco se lea encima.
pub(super) fn stage_tone(c: Color32) -> Color32 {
    (0..=10)
        .map(|k| darken(c, 0.78 - k as f32 * 0.06))
        .find(|c| theme::contrast(Color32::WHITE, *c) >= 7.0)
        .unwrap_or(Color32::BLACK)
}

/// La barra de titulo la dibuja el sistema: se le pide que siga al tema.
pub(super) fn sync_title_bar(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if theme().dark {
        egui::SystemTheme::Dark
    } else {
        egui::SystemTheme::Light
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_fondo_inmersivo_admite_texto_blanco_con_cualquier_portada() {
        for c in [
            Color32::WHITE,
            Color32::BLACK,
            Color32::YELLOW,
            Color32::from_rgb(0x40, 0xe0, 0xd0),
        ] {
            assert!(theme::contrast(Color32::WHITE, stage_tone(c)) >= 7.0);
        }
    }
}

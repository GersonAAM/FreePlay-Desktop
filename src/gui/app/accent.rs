//! Colores que siguen a la portada que suena: el visualizador, la barra del
//! reproductor y los acentos de la interfaz.

use crate::core::audio_fft::vivid_rgb;

use super::*;

/// Fraccion del camino hacia el color nuevo que se recorre en cada frame.
const PALETTE_STEP: f32 = 0.06;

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
            .unwrap_or([PAL_PLUM, PAL_BASE]);
        let cur = self.viz_state.cover;
        let next = [
            approach_color(cur[0], target[0], PALETTE_STEP),
            approach_color(cur[1], target[1], PALETTE_STEP),
        ];
        self.viz_state.cover = next;
        self.palette_animating = next != target;
    }

    /// Color de acento de la interfaz: el de la portada si esta activado y
    /// hay algo sonando; si no, el de la paleta de la app.
    pub(super) fn accent(&self) -> Color32 {
        if !self.prefs.cover_accents || self.cached_status.current_track.is_none() {
            return ACCENT_PRIMARY;
        }
        let c = self.viz_state.cover[0];
        let (r, g, b) = vivid_rgb((c.r(), c.g(), c.b()));
        Color32::from_rgb(r, g, b)
    }

    /// Tono de fondo de la barra del reproductor, ligeramente teñido por la
    /// portada cuando los acentos dinamicos estan activos.
    pub(super) fn bar_tint(&self) -> [Color32; 2] {
        if !self.prefs.cover_accents || self.cached_status.current_track.is_none() {
            return [PAL_PLUM, PAL_BASE];
        }
        let [a, b] = self.viz_state.cover;
        [
            lerp_color(PAL_PLUM, darken(a, 0.55), 0.55),
            lerp_color(PAL_BASE, darken(b, 0.35), 0.45),
        ]
    }
}

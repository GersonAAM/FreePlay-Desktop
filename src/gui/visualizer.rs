use std::f32::consts::PI;
use std::sync::Arc;
use std::time::Instant;

use eframe::egui::epaint::{PathShape, PathStroke};
use eframe::egui::{Align2, Color32, CornerRadius, FontId, Galley, Painter, Pos2, Rect, Stroke, Ui, Vec2};

use crate::core::audio_fft::{
    hsv_to_rgb, resolve_spectrum_rgb, vivid_rgb, ColorMode, SpectrumColors, ShapeMode, SolidColorPreset, SpectrumPhysics,
    SpectrumSnapshot, NUM_BANDS,
};
use crate::core::database::Track;
use crate::core::lyrics::{find_active_line_index, LyricWord, LyricsDocument};

pub struct GuiVisualizerState {
    pub shape_mode: ShapeMode,
    pub color_mode: ColorMode,
    pub solid_preset: SolidColorPreset,
    pub physics: SpectrumPhysics,
    /// Colores dominantes de la portada que suena, ya en transicion suave.
    pub cover: [Color32; 2],
    last_step: Option<Instant>,
}

impl Default for GuiVisualizerState {
    fn default() -> Self {
        Self {
            shape_mode: ShapeMode::Bars,
            color_mode: ColorMode::Portada,
            solid_preset: SolidColorPreset::Lavanda,
            physics: SpectrumPhysics::default(),
            cover: [Color32::from_rgb(0x4a, 0x14, 0x60), Color32::from_rgb(0x20, 0x06, 0x2d)],
            last_step: None,
        }
    }
}

impl GuiVisualizerState {
    /// Mueve el espectro el tiempo real pasado desde la ultima vez, con un tope
    /// para que no salte al volver a la vista.
    pub fn advance(&mut self, snap: &SpectrumSnapshot) {
        let now = Instant::now();
        let dt = self.last_step.map_or(1.0 / 60.0, |at| (now - at).as_secs_f32().min(0.1));
        self.last_step = Some(now);
        self.physics.step(snap, dt);
    }

    fn colors(&self) -> SpectrumColors {
        SpectrumColors {
            mode: self.color_mode,
            solid: self.solid_preset,
            cover: self.cover.map(|c| (c.r(), c.g(), c.b())),
        }
    }
}

fn rgb32((r, g, b): (u8, u8, u8)) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// Fondo del lienzo: liso o, en modo portada, un velo con sus colores.
fn paint_background(painter: &Painter, rect: Rect, state: &GuiVisualizerState) {
    let base = Color32::from_rgb(0x20, 0x06, 0x2d);
    painter.rect_filled(rect, 0.0, base);
    if state.color_mode != ColorMode::Portada {
        return;
    }
    let [a, b] = state.cover;
    let glow = |c: Color32, alpha: f32| {
        Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (alpha * 255.0) as u8)
    };
    // Mas luminoso cuanto mas pegan los graves.
    let pulse = 0.18 + 0.22 * state.physics.smooth_bass.clamp(0.0, 1.0);
    let mut mesh = eframe::egui::Mesh::default();
    let corners = [
        (rect.left_top(), glow(a, pulse)),
        (rect.right_top(), glow(b, pulse * 0.7)),
        (rect.right_bottom(), glow(b, pulse * 0.35)),
        (rect.left_bottom(), glow(a, pulse * 0.25)),
    ];
    for (pos, col) in corners {
        mesh.colored_vertex(pos, col);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(mesh);
}

fn lerp_band(arr: &[f32; NUM_BANDS], t: f32) -> f32 {
    let pos = t.clamp(0.0, 1.0) * ((NUM_BANDS - 1) as f32);
    let lo = (pos.floor() as usize).min(NUM_BANDS - 1);
    let hi = (lo + 1).min(NUM_BANDS - 1);
    let frac = pos - (lo as f32);
    arr[lo] * (1.0 - frac) + arr[hi] * frac
}

pub fn paint_visualizer(
    ui: &mut Ui,
    rect: Rect,
    state: &GuiVisualizerState,
    snap: &SpectrumSnapshot,
    now_t: f32,
    track: Option<&Track>,
    lyrics_doc: Option<&LyricsDocument>,
    lyrics_loading: bool,
    time_pos: f64,
) {
    let painter = ui.painter_at(rect);
    paint_background(&painter, rect, state);

    match state.shape_mode {
        ShapeMode::Bars => paint_symmetric_bars(&painter, rect, state, snap, now_t),
        ShapeMode::Circle => paint_circle_wave(&painter, rect, state, snap, now_t),
        ShapeMode::Karaoke => paint_karaoke_lyrics(
            &painter,
            rect,
            track,
            lyrics_doc,
            lyrics_loading,
            time_pos,
            state.colors(),
            now_t,
        ),
    }
}

fn paint_symmetric_bars(
    painter: &Painter,
    rect: Rect,
    state: &GuiVisualizerState,
    snap: &SpectrumSnapshot,
    now_t: f32,
) {
    let half_count = NUM_BANDS;
    let total_bars = half_count * 2;
    let avail_w = (rect.width() - 32.0).max(40.0);
    let avail_h = (rect.height() - 32.0).max(24.0);
    let step = avail_w / (total_bars as f32);
    let bar_w = (step * 0.72).max(2.0);
    let start_x = rect.center().x - (total_bars as f32 * step) * 0.5;
    let base_y = rect.bottom() - 16.0;

    for b_idx in 0..total_bars {
        let u = if b_idx < half_count {
            let rev = half_count - 1 - b_idx;
            (rev as f32) / ((half_count - 1) as f32)
        } else {
            let fwd = b_idx - half_count;
            (fwd as f32) / ((half_count - 1) as f32)
        };
        let val = lerp_band(&state.physics.smooth_bands, u);
        let peak = lerp_band(&state.physics.peak_caps, u);
        let pos_ratio = (b_idx as f32) / ((total_bars - 1) as f32);

        let (r, g, b) = resolve_spectrum_rgb(
            state.colors(),
            u,
            val,
            pos_ratio,
            now_t,
            snap,
        );
        let color = Color32::from_rgb(r, g, b);
        let dim_color = Color32::from_rgba_unmultiplied(r, g, b, 130);

        let x = start_x + (b_idx as f32) * step;
        let bar_h = (val * avail_h).max(2.0);
        let bar_rect = Rect::from_min_max(
            Pos2::new(x, base_y - bar_h),
            Pos2::new(x + bar_w, base_y),
        );
        painter.rect_filled(bar_rect, CornerRadius::same(2), color);

        let peak_y = base_y - (peak * avail_h).max(2.0) - 3.0;
        if val > 0.02 {
            painter.line_segment(
                [Pos2::new(x, peak_y), Pos2::new(x + bar_w, peak_y)],
                Stroke::new(2.0_f32, dim_color),
            );
        }
    }
}

fn paint_circle_wave(
    painter: &Painter,
    rect: Rect,
    state: &GuiVisualizerState,
    snap: &SpectrumSnapshot,
    now_t: f32,
) {
    let center = rect.center();
    let max_r = rect.width().min(rect.height()) * 0.44;
    if max_r < 12.0 {
        return;
    }

    let base_r = max_r * (0.56 + 0.10 * state.physics.smooth_bass);
    let max_disp = max_r * 0.28;
    const STEPS: usize = 240;

    let mut outer_pts = Vec::with_capacity(STEPS);
    let mut inner_pts = Vec::with_capacity(STEPS);
    let mut colors = [Color32::TRANSPARENT; STEPS];

    for (i, color) in colors.iter_mut().enumerate() {
        let theta = -PI + (2.0 * PI * (i as f32)) / (STEPS as f32);
        let quad_phase = (theta * 2.0 + PI).rem_euclid(2.0 * PI) - PI;
        let u_sym = quad_phase.abs() / PI;
        let radial_e = lerp_band(&state.physics.smooth_bands, u_sym);
        let angle_norm = (theta + PI) / (2.0 * PI);

        let harmonic = 0.045 * (theta * 6.0 + now_t * 4.5).sin() * (0.25 + radial_e)
            + 0.030 * (theta * 12.0 - now_t * 6.2).cos() * radial_e;
        let r_outer = base_r + max_disp * (radial_e + harmonic);
        let r_inner = base_r * (0.66 - 0.14 * radial_e);

        let (cos_t, sin_t) = (theta.cos(), theta.sin());
        let p_out = center + Vec2::new(r_outer * cos_t, r_outer * sin_t);
        let p_in = center + Vec2::new(r_inner * cos_t, r_inner * sin_t);

        let (r, g, b) = resolve_spectrum_rgb(
            state.colors(),
            u_sym,
            radial_e,
            angle_norm,
            now_t,
            snap,
        );
        let col = Color32::from_rgb(r, g, b);

        outer_pts.push(p_out);
        inner_pts.push(p_in);
        *color = col;

        if i % 4 == 0 && radial_e >= 0.24 {
            painter.line_segment([p_in, p_out], Stroke::new(1.5_f32, col));
        }
    }

    // Cada onda es una sola linea cerrada; el color sale del angulo del vertice.
    let by_angle = move |pos: Pos2, fade: f32| {
        let turn = ((pos - center).angle() + PI) / (2.0 * PI);
        colors[(turn * STEPS as f32).round() as usize % STEPS].gamma_multiply(fade)
    };
    painter.add(PathShape::closed_line(
        outer_pts,
        PathStroke::new_uv(2.5_f32, move |_, pos| by_angle(pos, 1.0)),
    ));
    painter.add(PathShape::closed_line(
        inner_pts,
        PathStroke::new_uv(1.5_f32, move |_, pos| by_angle(pos, 0.65)),
    ));
}

/// Renglon de karaoke: ancho ocupado y sus palabras ya maquetadas.
type KaraokeRow<'a> = (f32, Vec<(&'a LyricWord, Arc<Galley>)>);

const KARAOKE_WORD_GAP: f32 = 8.0;
const KARAOKE_ROW_H: f32 = 28.0;

/// Texto sin color propio: se elige al pintar, asi que cambiar de color no
/// obliga a maquetarlo de nuevo.
fn plain_galley(painter: &Painter, text: &str, size: f32) -> Arc<Galley> {
    painter.layout_no_wrap(text.to_string(), FontId::proportional(size), Color32::PLACEHOLDER)
}

/// Reparte las palabras en renglones que quepan en `max_w`.
fn karaoke_rows<'a>(painter: &Painter, words: &'a [LyricWord], max_w: f32) -> Vec<KaraokeRow<'a>> {
    let mut rows: Vec<KaraokeRow> = Vec::new();
    for w in words {
        let g = plain_galley(painter, &w.text, 22.0);
        let gw = g.size().x;
        match rows.last_mut() {
            Some(row) if row.0 + KARAOKE_WORD_GAP + gw <= max_w => {
                row.0 += KARAOKE_WORD_GAP + gw;
                row.1.push((w, g));
            }
            _ => rows.push((gw, vec![(w, g)])),
        }
    }
    rows
}

pub fn paint_karaoke_lyrics(
    painter: &Painter,
    rect: Rect,
    track: Option<&Track>,
    doc: Option<&LyricsDocument>,
    loading: bool,
    time_pos: f64,
    colors: SpectrumColors,
    now_t: f32,
) {
    let SpectrumColors { mode: color_mode, solid: solid_preset, cover } = colors;
    let center = rect.center();
    let Some(track) = track else {
        painter.text(
            center,
            Align2::CENTER_CENTER,
            ":: Reproduce una cancion para ver su letra en vivo ::",
            FontId::proportional(16.0),
            Color32::from_rgb(0x6c, 0x70, 0x86),
        );
        return;
    };

    let effective_doc = doc.filter(|d| d.youtube_id == track.youtube_id);
    if loading || (doc.is_some() && effective_doc.is_none()) {
        painter.text(
            center,
            Align2::CENTER_CENTER,
            format!(":: Sincronizando letra: {} ::", track.titulo),
            FontId::proportional(16.0),
            Color32::from_rgb(0x89, 0xdc, 0xeb),
        );
        return;
    }

    let Some(doc) = effective_doc.filter(|d| !d.lines.is_empty()) else {
        painter.text(
            center,
            Align2::CENTER_CENTER,
            format!(":: Sin letra disponible para '{}' ::", track.titulo),
            FontId::proportional(16.0),
            Color32::from_rgb(0x6c, 0x70, 0x86),
        );
        return;
    };

    let (sung_col, pill_bg, upcoming_col) = match color_mode {
        ColorMode::Portada => (
            rgb32(vivid_rgb(cover[0])),
            rgb32(vivid_rgb(cover[1])),
            Color32::from_rgb(0x93, 0x99, 0xb2),
        ),
        ColorMode::Solido => {
            let (r, g, b) = solid_preset.rgb();
            let c = Color32::from_rgb(r, g, b);
            (c, c, Color32::from_rgb(0x93, 0x99, 0xb2))
        }
        ColorMode::Rgb => {
            let (r1, g1, b1) = hsv_to_rgb((now_t * 0.14).rem_euclid(1.0), 0.72, 1.0);
            let (r2, g2, b2) = hsv_to_rgb((now_t * 0.14 + 0.18).rem_euclid(1.0), 0.85, 1.0);
            (
                Color32::from_rgb(r1, g1, b1),
                Color32::from_rgb(r2, g2, b2),
                Color32::from_rgb(0x93, 0x99, 0xb2),
            )
        }
        ColorMode::Frecuencias => (
            Color32::WHITE,
            Color32::from_rgb(0xcb, 0xa6, 0xf7),
            Color32::from_rgb(0x93, 0x99, 0xb2),
        ),
    };

    let active_idx = find_active_line_index(doc, time_pos);
    let line_spacing = 34.0;
    let visible_neighbors = ((rect.height() / line_spacing) as isize / 2).max(3);

    let start_i = (active_idx - visible_neighbors).max(0) as usize;
    let end_i = ((active_idx + visible_neighbors + 1) as usize).min(doc.lines.len());

    // Si el verso activo ocupa varios renglones, los vecinos se separan.
    let max_w = (rect.width() - 32.0).max(40.0);
    let active_rows = usize::try_from(active_idx)
        .ok()
        .and_then(|i| doc.lines.get(i))
        .filter(|l| doc.synced && !l.words.is_empty())
        .map(|l| karaoke_rows(painter, &l.words, max_w))
        .unwrap_or_default();
    let active_extra = (active_rows.len().max(1) - 1) as f32 * KARAOKE_ROW_H * 0.5;

    for (idx, line) in doc.lines.iter().enumerate().take(end_i).skip(start_i) {
        let rel = (idx as isize) - active_idx;
        let y = center.y + (rel as f32) * line_spacing + (rel.signum() as f32) * active_extra;
        if y < rect.top() + 18.0 || y > rect.bottom() - 18.0 {
            continue;
        }
        if rel == 0 {
            if active_rows.is_empty() {
                let g = plain_galley(painter, &line.text, 22.0);
                painter.galley(Pos2::new(center.x, y) - g.size() * 0.5, g, sung_col);
                continue;
            }
            let block_h = KARAOKE_ROW_H * active_rows.len() as f32;
            for (ri, (row_w, words)) in active_rows.iter().enumerate() {
                let row_y = y - block_h * 0.5 + KARAOKE_ROW_H * (ri as f32 + 0.5);
                let mut cursor_x = center.x - row_w.min(max_w) * 0.5;
                for (w, g) in words {
                    let size = g.size();
                    let pos = Pos2::new(cursor_x, row_y - size.y * 0.5);
                    let col = if time_pos >= w.end_sec {
                        sung_col
                    } else if time_pos >= w.start_sec {
                        let pill = Rect::from_min_size(pos, size).expand2(Vec2::new(4.0, 2.0));
                        painter.rect_filled(pill, CornerRadius::same(4), pill_bg);
                        Color32::from_rgb(0x20, 0x06, 0x2d)
                    } else {
                        upcoming_col
                    };
                    painter.galley(pos, g.clone(), col);
                    cursor_x += size.x + KARAOKE_WORD_GAP;
                }
            }
        } else {
            let dist = rel.abs();
            let col = match dist {
                1 => Color32::from_rgb(0x93, 0x99, 0xb2),
                2 => Color32::from_rgb(0x6c, 0x70, 0x86),
                _ => Color32::from_rgb(0x45, 0x47, 0x5a),
            };
            painter.text(
                Pos2::new(center.x, y),
                Align2::CENTER_CENTER,
                &line.text,
                FontId::proportional(15.0),
                col,
            );
        }
    }
}

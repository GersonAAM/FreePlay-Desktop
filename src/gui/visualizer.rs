use std::f32::consts::PI;

use eframe::egui::{self, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, Vec2};

use crate::core::audio_fft::{
    hsv_to_rgb, resolve_spectrum_rgb, ColorMode, ShapeMode, SolidColorPreset, SpectrumPhysics,
    SpectrumSnapshot, NUM_BANDS,
};
use crate::core::database::Track;
use crate::core::lyrics::{find_active_line_index, LyricsDocument};

pub struct GuiVisualizerState {
    pub shape_mode: ShapeMode,
    pub color_mode: ColorMode,
    pub solid_preset: SolidColorPreset,
    pub physics: SpectrumPhysics,
}

impl Default for GuiVisualizerState {
    fn default() -> Self {
        Self {
            shape_mode: ShapeMode::Bars,
            color_mode: ColorMode::Frecuencias,
            solid_preset: SolidColorPreset::Lavanda,
            physics: SpectrumPhysics::default(),
        }
    }
}

fn lerp_band(arr: &[f32; NUM_BANDS], t: f32) -> f32 {
    let pos = t.clamp(0.0, 1.0) * ((NUM_BANDS - 1) as f32);
    let lo = (pos.floor() as usize).min(NUM_BANDS - 1);
    let hi = (lo + 1).min(NUM_BANDS - 1);
    let frac = pos - (lo as f32);
    arr[lo] * (1.0 - frac) + arr[hi] * frac
}

pub fn paint_visualizer(
    ui: &mut egui::Ui,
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
    painter.rect_filled(rect, 0.0, Color32::from_rgb(0x20, 0x06, 0x2d));

    match state.shape_mode {
        ShapeMode::Bars => paint_symmetric_bars(&painter, rect, state, snap, now_t),
        ShapeMode::Circle => paint_circle_wave(&painter, rect, state, snap, now_t),
        ShapeMode::Karaoke => paint_karaoke_lyrics(
            ui,
            &painter,
            rect,
            track,
            lyrics_doc,
            lyrics_loading,
            time_pos,
            state.color_mode,
            state.solid_preset,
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
            state.color_mode,
            state.solid_preset,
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
    let steps = 240usize;

    let mut outer_pts = Vec::with_capacity(steps + 1);
    let mut inner_pts = Vec::with_capacity(steps + 1);
    let mut colors = Vec::with_capacity(steps + 1);

    for i in 0..=steps {
        let theta = -PI + (2.0 * PI * ((i % steps) as f32)) / (steps as f32);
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
            state.color_mode,
            state.solid_preset,
            u_sym,
            radial_e,
            angle_norm,
            now_t,
            snap,
        );
        let col = Color32::from_rgb(r, g, b);

        outer_pts.push(p_out);
        inner_pts.push(p_in);
        colors.push(col);

        if i < steps && i % 4 == 0 && radial_e >= 0.24 {
            painter.line_segment([p_in, p_out], Stroke::new(1.5_f32, col));
        }
    }

    for i in 0..steps {
        painter.line_segment(
            [outer_pts[i], outer_pts[i + 1]],
            Stroke::new(2.5_f32, colors[i]),
        );
        painter.line_segment(
            [inner_pts[i], inner_pts[i + 1]],
            Stroke::new(1.5_f32, colors[i].gamma_multiply(0.65)),
        );
    }
}

pub fn paint_karaoke_lyrics(
    ui: &egui::Ui,
    painter: &Painter,
    rect: Rect,
    track: Option<&Track>,
    doc: Option<&LyricsDocument>,
    loading: bool,
    time_pos: f64,
    color_mode: ColorMode,
    solid_preset: SolidColorPreset,
    now_t: f32,
) {
    let center = rect.center();
    let Some(track) = track else {
        painter.text(
            center,
            egui::Align2::CENTER_CENTER,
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
            egui::Align2::CENTER_CENTER,
            format!(":: Sincronizando letra: {} ::", track.titulo),
            FontId::proportional(16.0),
            Color32::from_rgb(0x89, 0xdc, 0xeb),
        );
        return;
    }

    let Some(doc) = effective_doc.filter(|d| !d.lines.is_empty()) else {
        painter.text(
            center,
            egui::Align2::CENTER_CENTER,
            format!(":: Sin letra disponible para '{}' ::", track.titulo),
            FontId::proportional(16.0),
            Color32::from_rgb(0x6c, 0x70, 0x86),
        );
        return;
    };

    let (sung_col, pill_bg, upcoming_col) = match color_mode {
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
    let active_rows = usize::try_from(active_idx)
        .ok()
        .and_then(|i| doc.lines.get(i))
        .filter(|l| doc.synced && !l.words.is_empty())
        .map(|l| {
            let font = FontId::proportional(22.0);
            let max_w = (rect.width() - 32.0).max(40.0);
            let total: f32 = l
                .words
                .iter()
                .map(|w| ui.fonts_mut(|f| f.layout_no_wrap(w.text.clone(), font.clone(), Color32::WHITE)).size().x + 8.0)
                .sum();
            (total / max_w).ceil().max(1.0)
        })
        .unwrap_or(1.0);
    let active_extra = (active_rows - 1.0) * 28.0 * 0.5;

    for idx in start_i..end_i {
        let rel = (idx as isize) - active_idx;
        let y = center.y + (rel as f32) * line_spacing + (rel.signum() as f32) * active_extra;
        if y < rect.top() + 18.0 || y > rect.bottom() - 18.0 {
            continue;
        }
        let line = &doc.lines[idx];
        if rel == 0 {
            if doc.synced && !line.words.is_empty() {
                let font = FontId::proportional(22.0);
                let space_w = 8.0;
                let max_w = (rect.width() - 32.0).max(40.0);
                // Reparte las palabras en renglones que quepan en el ancho.
                type Row<'a> = (f32, Vec<(&'a crate::core::lyrics::LyricWord, std::sync::Arc<egui::Galley>)>);
                let mut rows: Vec<Row> = vec![(0.0, Vec::new())];
                for w in &line.words {
                    let g = ui.fonts_mut(|f| f.layout_no_wrap(w.text.clone(), font.clone(), Color32::WHITE));
                    let gw = g.size().x;
                    let row = rows.last_mut().expect("siempre hay un renglon");
                    let needed = if row.1.is_empty() { gw } else { row.0 + space_w + gw };
                    if needed > max_w && !row.1.is_empty() {
                        rows.push((gw, vec![(w, g)]));
                    } else {
                        row.0 = needed;
                        row.1.push((w, g));
                    }
                }
                let row_h = 28.0;
                let block_h = row_h * rows.len() as f32;
                for (ri, (row_w, words)) in rows.into_iter().enumerate() {
                    let row_y = y - block_h * 0.5 + row_h * (ri as f32 + 0.5);
                    let mut cursor_x = center.x - row_w.min(max_w) * 0.5;
                    for (w, g) in words {
                        let gw = g.size().x;
                        let gh = g.size().y;
                        let pos = Pos2::new(cursor_x, row_y - gh * 0.5);
                        if time_pos >= w.end_sec {
                            painter.text(
                                Pos2::new(cursor_x, row_y),
                                egui::Align2::LEFT_CENTER,
                                &w.text,
                                font.clone(),
                                sung_col,
                            );
                        } else if time_pos >= w.start_sec {
                            let pill = Rect::from_min_size(
                                Pos2::new(pos.x - 4.0, pos.y - 2.0),
                                Vec2::new(gw + 8.0, gh + 4.0),
                            );
                            painter.rect_filled(pill, CornerRadius::same(4), pill_bg);
                            painter.text(
                                Pos2::new(cursor_x, row_y),
                                egui::Align2::LEFT_CENTER,
                                &w.text,
                                font.clone(),
                                Color32::from_rgb(0x20, 0x06, 0x2d),
                            );
                        } else {
                            painter.text(
                                Pos2::new(cursor_x, row_y),
                                egui::Align2::LEFT_CENTER,
                                &w.text,
                                font.clone(),
                                upcoming_col,
                            );
                        }
                        cursor_x += gw + space_w;
                    }
                }
            } else {
                painter.text(
                    Pos2::new(center.x, y),
                    egui::Align2::CENTER_CENTER,
                    &line.text,
                    FontId::proportional(22.0),
                    sung_col,
                );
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
                egui::Align2::CENTER_CENTER,
                &line.text,
                FontId::proportional(15.0),
                col,
            );
        }
    }
}

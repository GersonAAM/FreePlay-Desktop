//! Motor de recomendaciones de la radio automatica.
//!
//! Cada candidata recibe cinco sub-puntajes normalizados a [0, 1]. El puntaje
//! final es el promedio ponderado sobre las dimensiones activas, multiplicado
//! por un factor de fatiga que castiga lo que sono hace poco:
//!
//! `Score(c) = (Σ w_i · S_i(c) / Σ w_i) · P_fatiga(c)`
//!
//! Despues se toma el top 30 y se arma la cola eligiendo una por una, con una
//! penalizacion temporal a candidatas del mismo artista que las ultimas pistas
//! elegidas. En modo automatico o hibrido los pesos se ajustan con cada escucha.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::core::database::Track;
use crate::core::text::variant_tags;
use crate::core::youtube::{limpiar_canal, limpiar_titulo, sim_ratio, split_artist_song};

pub const NUM_DIMS: usize = 5;
pub type DimScores = [f64; NUM_DIMS];

pub const DIM_SIMILITUD: usize = 0;
pub const DIM_CONTEXTO: usize = 1;
pub const DIM_AFINIDAD: usize = 2;
pub const DIM_NOVEDAD: usize = 3;
pub const DIM_CALIDAD: usize = 4;

pub const DIM_NAMES: [&str; NUM_DIMS] = ["Similitud", "Contexto", "Afinidad", "Novedad", "Calidad"];
pub const DIM_DESCRIPTIONS: [&str; NUM_DIMS] = [
    "Parecido con la canción que inició la radio",
    "Encaje con lo que suena en esta sesión",
    "Artistas que sueles escuchar completos",
    "Canciones y artistas que aún no has oído",
    "Versiones oficiales frente a covers, en vivo o remixes",
];

/// Constante de recuperacion de la fatiga (6 horas).
const FATIGA_TAU_SECS: f64 = 6.0 * 3600.0;
/// Candidatas que pasan al re-ranking de diversidad.
const TOP_DIVERSIDAD: usize = 30;
/// Cuantas pistas elegidas atras se miran para evitar repetir artista.
const VENTANA_DIVERSIDAD: usize = 3;
const PENALIZACION_DIVERSIDAD: f64 = 0.5;

const TASA_APRENDIZAJE: f64 = 0.05;
const PESO_MIN: f64 = 0.05;
const PESO_MAX: f64 = 0.90;

// ---------------------------------------------------------------------------
// Configuracion
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum WeightMode {
    /// Solo cuentan los valores que el usuario fija.
    Manual,
    /// Todas las dimensiones activas se ajustan solas.
    #[default]
    Automatico,
    /// Las dimensiones con candado quedan fijas y el resto se ajusta solo.
    Hibrido,
}

impl WeightMode {
    pub fn label(self) -> &'static str {
        match self {
            WeightMode::Manual => "Manual",
            WeightMode::Automatico => "Automático",
            WeightMode::Hibrido => "Híbrido",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DimSetting {
    pub active: bool,
    pub locked: bool,
    /// Valor actual del slider (0 a 100).
    pub weight: f64,
    /// Ultimo valor que fijo el usuario; se muestra como marca fantasma.
    pub configured: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecommenderSettings {
    pub mode: WeightMode,
    pub dims: [DimSetting; NUM_DIMS],
}

impl Default for RecommenderSettings {
    fn default() -> Self {
        let d = |w: f64| DimSetting {
            active: true,
            locked: false,
            weight: w,
            configured: w,
        };
        Self {
            mode: WeightMode::Automatico,
            dims: [d(30.0), d(20.0), d(20.0), d(15.0), d(15.0)],
        }
    }
}

impl RecommenderSettings {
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

    fn active_sum(&self) -> f64 {
        self.dims
            .iter()
            .filter(|d| d.active)
            .map(|d| d.weight.max(0.0))
            .sum()
    }

    /// Porcentaje real (0..1) con que pesa cada dimension: `w_i / Σ w_activos`.
    pub fn effective_share(&self, i: usize) -> f64 {
        let sum = self.active_sum();
        if !self.dims[i].active || sum <= 0.0 {
            return 0.0;
        }
        self.dims[i].weight.max(0.0) / sum
    }

    /// Porcentaje que tendria la dimension con los valores que fijo el usuario.
    pub fn configured_share(&self, i: usize) -> f64 {
        let sum: f64 = self
            .dims
            .iter()
            .filter(|d| d.active)
            .map(|d| d.configured.max(0.0))
            .sum();
        if !self.dims[i].active || sum <= 0.0 {
            return 0.0;
        }
        self.dims[i].configured.max(0.0) / sum
    }

    /// El usuario movio un slider: ese valor pasa a ser tambien el configurado.
    pub fn set_user_weight(&mut self, i: usize, value: f64) {
        let v = value.clamp(0.0, 100.0);
        self.dims[i].weight = v;
        self.dims[i].configured = v;
    }

    fn learns(&self, i: usize) -> bool {
        let d = &self.dims[i];
        match self.mode {
            WeightMode::Manual => false,
            WeightMode::Automatico => d.active,
            WeightMode::Hibrido => d.active && !d.locked,
        }
    }

    /// Ajusta los pesos tras una interaccion con una cancion recomendada:
    /// `w_i ← clip(w_i + η · r · (S_i − S̄), w_min, w_max)` y luego renormaliza
    /// para que las dimensiones activas sumen 100 %. Las bloqueadas conservan su
    /// porcentaje y el resto se reparte lo que queda.
    pub fn learn(&mut self, scores: &DimScores, reward: f64) -> bool {
        let active: Vec<usize> = (0..NUM_DIMS).filter(|&i| self.dims[i].active).collect();
        let learnable: Vec<usize> = active.iter().copied().filter(|&i| self.learns(i)).collect();
        let sum = self.active_sum();
        if learnable.is_empty() || sum <= 0.0 || reward == 0.0 {
            return false;
        }
        let reward = reward.clamp(-1.0, 1.0);

        let mut share = [0.0; NUM_DIMS];
        for &i in &active {
            share[i] = self.dims[i].weight.max(0.0) / sum;
        }
        let mean = active.iter().map(|&i| scores[i]).sum::<f64>() / active.len() as f64;
        for &i in &learnable {
            share[i] = (share[i] + TASA_APRENDIZAJE * reward * (scores[i] - mean))
                .clamp(PESO_MIN, PESO_MAX);
        }

        let fixed: f64 = active
            .iter()
            .filter(|i| !learnable.contains(i))
            .map(|&i| share[i])
            .sum();
        redistribute(&mut share, &learnable, (1.0 - fixed).max(0.0));
        for &i in &active {
            self.dims[i].weight = share[i] * 100.0;
        }
        true
    }
}

/// Escala `idx` para que sumen exactamente `budget`, manteniendo cada uno
/// entre un piso y un techo. Si el presupuesto no alcanza para dar `PESO_MIN`
/// a todos, el piso efectivo baja a `budget / n`; si sobra, el techo sube a
/// `budget / n`, de modo que la suma nunca excede ni queda corta.
fn redistribute(share: &mut [f64; NUM_DIMS], idx: &[usize], budget: f64) {
    if idx.is_empty() {
        return;
    }
    let budget = budget.max(0.0);
    let even = budget / idx.len() as f64;
    let floor = PESO_MIN.min(even);
    let ceil = PESO_MAX.max(even);

    let mut free: Vec<usize> = idx.to_vec();
    let mut budget = budget;
    while !free.is_empty() {
        let total: f64 = free.iter().map(|&i| share[i].max(0.0)).sum();
        if total <= 0.0 {
            let each = budget / free.len() as f64;
            for &i in &free {
                share[i] = each;
            }
            return;
        }
        let scale = budget / total;
        let low: Vec<usize> = free
            .iter()
            .copied()
            .filter(|&i| share[i].max(0.0) * scale < floor)
            .collect();
        let fixed = if !low.is_empty() {
            for &i in &low {
                share[i] = floor;
            }
            low
        } else {
            let high: Vec<usize> = free
                .iter()
                .copied()
                .filter(|&i| share[i] * scale > ceil)
                .collect();
            if high.is_empty() {
                for &i in &free {
                    share[i] *= scale;
                }
                return;
            }
            for &i in &high {
                share[i] = ceil;
            }
            high
        };
        budget -= fixed.len() as f64 * share[fixed[0]];
        free.retain(|i| !fixed.contains(i));
        if free.is_empty() && budget.abs() > 1e-12 {
            // Ajuste final por redondeo: se reparte el residuo entre los fijados.
            let each = budget / fixed.len() as f64;
            for &i in &fixed {
                share[i] += each;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Recompensas
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ListenEvent {
    /// Like explicito (guardar en biblioteca o playlist) o volver a reproducirla.
    LikeOrReplay,
    /// Rechazo explicito.
    Dislike,
    /// Termino de sonar o se cambio despues de cierto tiempo.
    Listened { fraction: f64, seconds: f64 },
}

/// Recompensa en [-1, 1] para el aprendizaje de pesos.
pub fn reward_for(event: ListenEvent) -> f64 {
    match event {
        ListenEvent::LikeOrReplay => 1.0,
        ListenEvent::Dislike => -1.0,
        ListenEvent::Listened { fraction, seconds } => {
            if fraction >= 0.8 {
                0.6
            } else if seconds < 15.0 {
                -0.8
            } else if fraction >= 0.3 {
                0.1
            } else {
                0.0
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Historial de escucha
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
pub struct SongStats {
    pub plays: u32,
    pub last_played: f64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ArtistStats {
    pub plays: u32,
    pub completes: u32,
    pub partials: u32,
    pub skips: u32,
}

#[derive(Debug, Clone, Default)]
pub struct ListeningStats {
    pub songs: HashMap<String, SongStats>,
    pub artists: HashMap<String, ArtistStats>,
}

impl ListeningStats {
    pub fn add(
        &mut self,
        youtube_id: &str,
        artist: &str,
        played_at: f64,
        fraction: f64,
        seconds: f64,
    ) {
        let s = self.songs.entry(youtube_id.to_string()).or_default();
        s.plays += 1;
        s.last_played = s.last_played.max(played_at);
        if artist.is_empty() {
            return;
        }
        let a = self.artists.entry(artist.to_string()).or_default();
        a.plays += 1;
        if fraction >= 0.8 {
            a.completes += 1;
        } else if seconds < 15.0 {
            a.skips += 1;
        } else if fraction >= 0.3 {
            a.partials += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// Sub-puntajes
// ---------------------------------------------------------------------------

/// Clave de artista: el canal, salvo que sea un canal ajeno (letras, fans) y el
/// titulo diga "Artista - Cancion", en cuyo caso se usa el artista del titulo.
pub fn artist_key(track: &Track) -> String {
    let chan = limpiar_canal(&track.canal);
    if let Some((left, _)) = split_artist_song(&track.titulo) {
        let matches_chan = !chan.is_empty()
            && (sim_ratio(&left, &chan) > 0.75 || left.contains(&chan) || chan.contains(&left));
        if !matches_chan {
            return left;
        }
    }
    if chan.is_empty() {
        limpiar_titulo(&track.titulo)
    } else {
        chan
    }
}

/// Mismo artista si coinciden o si las palabras de uno estan todas en el otro
/// ("bad bunny" frente a "bad bunny official").
fn same_artist(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    let ta: HashSet<&str> = a.split_whitespace().collect();
    let tb: HashSet<&str> = b.split_whitespace().collect();
    ta.is_subset(&tb) || tb.is_subset(&ta)
}

fn similitud(cand_artist: &str, seed_artist: &str, mix_pos: usize, mix_len: usize) -> f64 {
    let pos_score = if mix_len <= 1 {
        1.0
    } else {
        1.0 - mix_pos as f64 / (mix_len - 1) as f64
    };
    let artist = if same_artist(cand_artist, seed_artist) {
        1.0
    } else {
        0.0
    };
    0.6 * pos_score + 0.4 * artist
}

fn contexto(cand: &Track, cand_artist: &str, session: &[(String, u64)]) -> f64 {
    if session.is_empty() {
        return 0.5;
    }
    let shared = session
        .iter()
        .filter(|(a, _)| same_artist(a, cand_artist))
        .count();
    let artist_fit = (shared as f64 / 3.0).min(1.0);
    let durations: Vec<f64> = session
        .iter()
        .map(|(_, d)| *d as f64)
        .filter(|d| *d > 0.0)
        .collect();
    let dur_fit = if durations.is_empty() || cand.duracion == 0 {
        0.5
    } else {
        let mean = durations.iter().sum::<f64>() / durations.len() as f64;
        (1.0 - (cand.duracion as f64 - mean).abs() / mean).clamp(0.0, 1.0)
    };
    0.6 * artist_fit + 0.4 * dur_fit
}

fn afinidad(cand_artist: &str, stats: &ListeningStats) -> f64 {
    let Some(a) = stats.artists.get(cand_artist) else {
        return 0.0;
    };
    if a.plays == 0 {
        return 0.0;
    }
    let n = a.plays as f64;
    let ratio = (a.completes as f64 + 0.4 * a.partials as f64) / n;
    let confidence = n / (n + 3.0);
    (ratio * confidence).clamp(0.0, 1.0)
}

fn novedad(cand: &Track, cand_artist: &str, stats: &ListeningStats) -> f64 {
    match stats.songs.get(&cand.youtube_id) {
        Some(s) if s.plays > 0 => 0.5 / (1.0 + s.plays as f64),
        _ => {
            if stats.artists.get(cand_artist).is_some_and(|a| a.plays > 0) {
                0.7
            } else {
                1.0
            }
        }
    }
}

fn calidad(cand: &Track, cand_artist: &str, seed: &Track) -> f64 {
    let chan_lower = cand.canal.to_lowercase();
    let chan = limpiar_canal(&cand.canal);
    let official = chan_lower.trim_end().ends_with("- topic")
        || chan_lower.contains("vevo")
        || same_artist(&chan, cand_artist);
    let seed_variants = variant_tags(&seed.titulo);
    let extra = variant_tags(&cand.titulo)
        .into_iter()
        .filter(|v| !seed_variants.contains(v))
        .count();
    let clean = if extra == 0 { 1.0 } else { 0.0 };
    0.5 * if official { 1.0 } else { 0.0 } + 0.5 * clean
}

pub fn fatiga(last_played: Option<f64>, now: f64) -> f64 {
    match last_played {
        None => 1.0,
        Some(ts) => {
            let dt = (now - ts).max(0.0);
            1.0 - (-dt / FATIGA_TAU_SECS).exp()
        }
    }
}

// ---------------------------------------------------------------------------
// Ranking
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ScoredTrack {
    pub track: Track,
    pub scores: DimScores,
    pub score: f64,
}

pub struct RankContext<'a> {
    pub seed: &'a Track,
    /// Pistas recientes de la sesion, de la mas antigua a la mas nueva.
    pub session: &'a [Track],
    pub stats: &'a ListeningStats,
    pub settings: &'a RecommenderSettings,
    pub now: f64,
}

pub fn score_dimensions(
    cand: &Track,
    mix_pos: usize,
    mix_len: usize,
    seed_artist: &str,
    session: &[(String, u64)],
    ctx: &RankContext<'_>,
) -> DimScores {
    let artist = artist_key(cand);
    let mut s = [0.0; NUM_DIMS];
    s[DIM_SIMILITUD] = similitud(&artist, seed_artist, mix_pos, mix_len);
    s[DIM_CONTEXTO] = contexto(cand, &artist, session);
    s[DIM_AFINIDAD] = afinidad(&artist, ctx.stats);
    s[DIM_NOVEDAD] = novedad(cand, &artist, ctx.stats);
    s[DIM_CALIDAD] = calidad(cand, &artist, ctx.seed);
    s
}

pub fn combine(scores: &DimScores, settings: &RecommenderSettings) -> f64 {
    let sum = settings.active_sum();
    if sum <= 0.0 {
        return 0.0;
    }
    (0..NUM_DIMS)
        .filter(|&i| settings.dims[i].active)
        .map(|i| settings.dims[i].weight.max(0.0) * scores[i])
        .sum::<f64>()
        / sum
}

/// Ordena las candidatas (en el orden en que llegaron del mix de YouTube) y
/// devuelve la cola final tras el re-ranking de diversidad.
pub fn rank_recommendations(candidates: Vec<Track>, ctx: &RankContext<'_>) -> Vec<ScoredTrack> {
    let seed_artist = artist_key(ctx.seed);
    let session: Vec<(String, u64)> = ctx
        .session
        .iter()
        .rev()
        .take(10)
        .map(|t| (artist_key(t), t.duracion))
        .collect();
    let mix_len = candidates.len();

    let mut scored: Vec<ScoredTrack> = candidates
        .into_iter()
        .enumerate()
        .map(|(pos, track)| {
            let scores = score_dimensions(&track, pos, mix_len, &seed_artist, &session, ctx);
            let last = ctx
                .stats
                .songs
                .get(&track.youtube_id)
                .map(|s| s.last_played);
            let score = combine(&scores, ctx.settings) * fatiga(last, ctx.now);
            ScoredTrack {
                track,
                scores,
                score,
            }
        })
        .collect();
    scored.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    scored.truncate(TOP_DIVERSIDAD);
    diversify(scored, ctx.session)
}

/// Arma la cola eligiendo una por una; las candidatas del mismo artista que
/// alguna de las ultimas pistas elegidas compiten con la mitad de su puntaje.
fn diversify(mut pool: Vec<ScoredTrack>, session: &[Track]) -> Vec<ScoredTrack> {
    let mut recent: Vec<String> = session
        .iter()
        .rev()
        .take(VENTANA_DIVERSIDAD)
        .rev()
        .map(artist_key)
        .collect();
    let mut artists: Vec<String> = pool.iter().map(|s| artist_key(&s.track)).collect();
    let mut out = Vec::with_capacity(pool.len());

    while !pool.is_empty() {
        let window = &recent[recent.len().saturating_sub(VENTANA_DIVERSIDAD)..];
        let (best, _) = pool
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let penal = if window.iter().any(|r| same_artist(r, &artists[i])) {
                    PENALIZACION_DIVERSIDAD
                } else {
                    1.0
                };
                (i, s.score * penal)
            })
            .fold((0, f64::MIN), |acc, x| if x.1 > acc.1 { x } else { acc });
        let chosen = pool.remove(best);
        recent.push(artists.remove(best));
        out.push(chosen);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tr(id: &str, title: &str, channel: &str, dur: u64) -> Track {
        Track::new(
            id,
            title,
            channel,
            dur,
            format!("https://www.youtube.com/watch?v={id}"),
        )
    }

    #[test]
    fn pesos_efectivos_se_recalculan_al_apagar() {
        let mut s = RecommenderSettings::default();
        assert!((s.effective_share(0) - 0.30).abs() < 1e-9);
        s.dims[DIM_NOVEDAD].active = false;
        let total: f64 = (0..NUM_DIMS).map(|i| s.effective_share(i)).sum();
        assert!((total - 1.0).abs() < 1e-9);
        assert_eq!(s.effective_share(DIM_NOVEDAD), 0.0);
    }

    #[test]
    fn fatiga_se_recupera_con_el_tiempo() {
        assert_eq!(fatiga(None, 1000.0), 1.0);
        assert!(fatiga(Some(1000.0 - 60.0), 1000.0) < 0.01);
        let seis_horas = fatiga(Some(0.0), FATIGA_TAU_SECS);
        assert!((seis_horas - (1.0 - (-1.0f64).exp())).abs() < 1e-9);
    }

    #[test]
    fn recompensas_por_evento() {
        assert_eq!(
            reward_for(ListenEvent::Listened {
                fraction: 0.9,
                seconds: 200.0
            }),
            0.6
        );
        assert_eq!(
            reward_for(ListenEvent::Listened {
                fraction: 0.5,
                seconds: 100.0
            }),
            0.1
        );
        assert_eq!(
            reward_for(ListenEvent::Listened {
                fraction: 0.02,
                seconds: 5.0
            }),
            -0.8
        );
        assert_eq!(reward_for(ListenEvent::LikeOrReplay), 1.0);
        assert_eq!(reward_for(ListenEvent::Dislike), -1.0);
    }

    #[test]
    fn aprendizaje_respeta_candados_y_suma_100() {
        let mut s = RecommenderSettings {
            mode: WeightMode::Hibrido,
            ..Default::default()
        };
        s.dims[DIM_NOVEDAD].locked = true;
        let locked_before = s.effective_share(DIM_NOVEDAD);
        let scores = [1.0, 0.2, 0.2, 0.2, 0.2];
        for _ in 0..20 {
            s.learn(&scores, 1.0);
        }
        let total: f64 = s.dims.iter().map(|d| d.weight).sum();
        assert!((total - 100.0).abs() < 1e-6);
        assert!((s.effective_share(DIM_NOVEDAD) - locked_before).abs() < 1e-9);
        assert!(s.effective_share(DIM_SIMILITUD) > 0.30);
        for i in 0..NUM_DIMS {
            assert!(s.effective_share(i) >= PESO_MIN - 1e-9);
        }
    }

    #[test]
    fn candados_altos_no_superan_100() {
        let mut s = RecommenderSettings {
            mode: WeightMode::Hibrido,
            ..Default::default()
        };
        s.dims = [
            DimSetting {
                active: true,
                locked: true,
                weight: 95.0,
                configured: 95.0,
            },
            DimSetting {
                active: true,
                locked: false,
                weight: 2.0,
                configured: 2.0,
            },
            DimSetting {
                active: true,
                locked: false,
                weight: 1.0,
                configured: 1.0,
            },
            DimSetting {
                active: true,
                locked: false,
                weight: 1.0,
                configured: 1.0,
            },
            DimSetting {
                active: true,
                locked: false,
                weight: 1.0,
                configured: 1.0,
            },
        ];
        for _ in 0..10 {
            s.learn(&[0.1, 0.9, 0.5, 0.2, 0.4], 1.0);
        }
        let total: f64 = s.dims.iter().map(|d| d.weight).sum();
        assert!((total - 100.0).abs() < 1e-6, "{total}");
        assert!((s.effective_share(0) - 0.95).abs() < 1e-9);
        assert!(s.dims[1..].iter().all(|d| d.weight >= 0.0));
    }

    #[test]
    fn redistribuir_respeta_techo() {
        let mut share = [0.99, 0.003, 0.003, 0.002, 0.002];
        redistribute(&mut share, &[0, 1, 2, 3, 4], 1.0);
        let total: f64 = share.iter().sum();
        assert!((total - 1.0).abs() < 1e-9);
        assert!(share[0] <= PESO_MAX + 1e-9);
        assert!(share.iter().all(|&v| v >= PESO_MIN - 1e-9));
    }

    #[test]
    fn variantes_sin_falsos_positivos() {
        assert!(variant_tags("Alive").is_empty());
        assert!(variant_tags("Believe").is_empty());
        assert!(variant_tags("Song (Live)").contains("live"));
    }

    #[test]
    fn manual_no_aprende() {
        let mut s = RecommenderSettings {
            mode: WeightMode::Manual,
            ..Default::default()
        };
        let before = s.clone();
        assert!(!s.learn(&[1.0, 0.0, 0.0, 0.0, 0.0], 1.0));
        assert_eq!(s, before);
    }

    #[test]
    fn diversidad_evita_artista_repetido() {
        let st = |id: &str, title: &str, channel: &str, score: f64| ScoredTrack {
            track: tr(id, title, channel, 200),
            scores: [0.0; NUM_DIMS],
            score,
        };
        let pool = vec![
            st("aaaaaaaaaa1", "Artista A - Uno", "Artista A", 1.0),
            st("aaaaaaaaaa2", "Artista A - Dos", "Artista A", 0.9),
            st("bbbbbbbbbb1", "Artista B - Uno", "Artista B", 0.6),
        ];
        let ids: Vec<String> = diversify(pool, &[])
            .into_iter()
            .map(|s| s.track.youtube_id)
            .collect();
        assert_eq!(ids, vec!["aaaaaaaaaa1", "bbbbbbbbbb1", "aaaaaaaaaa2"]);
    }

    #[test]
    fn cancion_reciente_baja_por_fatiga() {
        let seed = tr("seed0000001", "Artista A - Semilla", "Artista A", 200);
        let cands = vec![
            tr("aaaaaaaaaa1", "Artista A - Uno", "Artista A", 200),
            tr("aaaaaaaaaa2", "Artista A - Dos", "Artista A", 200),
        ];
        let mut stats = ListeningStats::default();
        stats.add("aaaaaaaaaa1", "artista a", 10_000.0, 1.0, 200.0);
        let settings = RecommenderSettings::default();
        let ctx = RankContext {
            seed: &seed,
            session: &[],
            stats: &stats,
            settings: &settings,
            now: 10_060.0,
        };
        let ranked = rank_recommendations(cands, &ctx);
        assert_eq!(ranked[0].track.youtube_id, "aaaaaaaaaa2");
    }
}

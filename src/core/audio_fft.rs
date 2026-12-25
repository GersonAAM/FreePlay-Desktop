#[cfg(target_os = "linux")]
use std::f32::consts::PI;
#[cfg(target_os = "linux")]
use std::io::Read;
#[cfg(target_os = "linux")]
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use rustfft::num_complex::Complex;
#[cfg(target_os = "linux")]
use rustfft::FftPlanner;

use crate::core::sync::LockExt;

#[cfg(target_os = "linux")]
const SAMPLE_RATE: usize = 44_100;
#[cfg(target_os = "linux")]
const FFT_WINDOW_SIZE: usize = 2048;
#[cfg(target_os = "linux")]
const CHUNK_SAMPLES: usize = 735; // ~16.67 ms a 44.1 kHz (~60 FPS)
#[cfg(target_os = "linux")]
const CHUNK_BYTES: usize = CHUNK_SAMPLES * 2; // s16le mono
pub const NUM_BANDS: usize = 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeMode {
    Bars,
    Circle,
    Karaoke,
}

impl ShapeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ShapeMode::Bars => "Barras Simetricas",
            ShapeMode::Circle => "Circulo de Onda",
            ShapeMode::Karaoke => "Karaoke",
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            ShapeMode::Bars => ShapeMode::Circle,
            ShapeMode::Circle => ShapeMode::Karaoke,
            ShapeMode::Karaoke => ShapeMode::Bars,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    /// Degradado con los colores dominantes de la portada que suena.
    Portada,
    Frecuencias,
    Rgb,
    Solido,
}

impl ColorMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ColorMode::Portada => "Portada",
            ColorMode::Frecuencias => "Frecuencias",
            ColorMode::Rgb => "RGB",
            ColorMode::Solido => "Solido",
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            ColorMode::Portada => ColorMode::Frecuencias,
            ColorMode::Frecuencias => ColorMode::Rgb,
            ColorMode::Rgb => ColorMode::Solido,
            ColorMode::Solido => ColorMode::Portada,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SolidColorPreset {
    Lavanda,
    Cian,
    Esmeralda,
    Ambar,
}

impl SolidColorPreset {
    pub fn as_str(self) -> &'static str {
        match self {
            SolidColorPreset::Lavanda => "Lavanda",
            SolidColorPreset::Cian => "Cian",
            SolidColorPreset::Esmeralda => "Esmeralda",
            SolidColorPreset::Ambar => "Ambar",
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            SolidColorPreset::Lavanda => SolidColorPreset::Cian,
            SolidColorPreset::Cian => SolidColorPreset::Esmeralda,
            SolidColorPreset::Esmeralda => SolidColorPreset::Ambar,
            SolidColorPreset::Ambar => SolidColorPreset::Lavanda,
        }
    }

    pub fn rgb(self) -> (u8, u8, u8) {
        match self {
            SolidColorPreset::Lavanda => (0xcb, 0xa6, 0xf7),
            SolidColorPreset::Cian => (0x00, 0xe5, 0xff),
            SolidColorPreset::Esmeralda => (0x10, 0xb9, 0x81),
            SolidColorPreset::Ambar => (0xf5, 0x9e, 0x0b),
        }
    }
}

pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(1.0) * 6.0;
    let i = h.floor() as i32;
    let f = h - (i as f32);
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    let (r, g, b) = match i.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    (
        (r.clamp(0.0, 1.0) * 255.0) as u8,
        (g.clamp(0.0, 1.0) * 255.0) as u8,
        (b.clamp(0.0, 1.0) * 255.0) as u8,
    )
}

pub fn rgb_to_hsv((r, g, b): (u8, u8, u8)) -> (f32, f32, f32) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let h = if delta <= f32::EPSILON {
        0.0
    } else if max == r {
        ((g - b) / delta).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / delta + 2.0) / 6.0
    } else {
        ((r - g) / delta + 4.0) / 6.0
    };
    let s = if max <= f32::EPSILON {
        0.0
    } else {
        delta / max
    };
    (h, s, max)
}

/// Version luminosa de un color de portada, apta para pintar sobre fondo
/// oscuro: conserva el tono, sube el brillo y aviva la saturacion. Los grises
/// siguen siendo grises para no inventar un tono que la portada no tiene.
pub fn vivid_rgb(rgb: (u8, u8, u8)) -> (u8, u8, u8) {
    let (h, s, v) = rgb_to_hsv(rgb);
    let s = if s < 0.10 { s } else { s.clamp(0.55, 0.90) };
    hsv_to_rgb(h, s, v.max(0.88))
}

fn mix_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    (ch(a.0, b.0), ch(a.1, b.1), ch(a.2, b.2))
}

/// Como se colorea el espectro.
#[derive(Debug, Clone, Copy)]
pub struct SpectrumColors {
    pub mode: ColorMode,
    pub solid: SolidColorPreset,
    /// Colores dominantes de la portada (principal, secundario).
    pub cover: [(u8, u8, u8); 2],
}

pub fn resolve_spectrum_rgb(
    colors: SpectrumColors,
    freq_ratio: f32,
    energy: f32,
    pos_ratio: f32,
    now_t: f32,
    snap: &SpectrumSnapshot,
) -> (u8, u8, u8) {
    let SpectrumColors {
        mode: color_mode,
        solid: solid_preset,
        cover,
    } = colors;
    match color_mode {
        ColorMode::Portada => {
            // Graves con el color principal, agudos con el secundario; la
            // energia de cada banda la acerca al blanco.
            let base = mix_rgb(vivid_rgb(cover[0]), vivid_rgb(cover[1]), freq_ratio);
            mix_rgb(
                base,
                (255, 255, 255),
                energy.clamp(0.0, 1.0).powf(1.6) * 0.45,
            )
        }
        ColorMode::Solido => solid_preset.rgb(),
        ColorMode::Rgb => {
            let hue = (pos_ratio - now_t * 0.22).rem_euclid(1.0);
            let val = (0.72 + 0.28 * energy).min(1.0);
            hsv_to_rgb(hue, 0.82, val)
        }
        ColorMode::Frecuencias => {
            if freq_ratio < 0.30 {
                let boost = energy.max(snap.bass).min(1.0);
                (
                    255,
                    (20.0 + 45.0 * (1.0 - boost)) as u8,
                    (95.0 + 125.0 * boost) as u8,
                )
            } else if freq_ratio < 0.68 {
                let boost = energy.max(snap.mids).min(1.0);
                (
                    255,
                    (125.0 + 115.0 * boost) as u8,
                    (15.0 + 45.0 * boost) as u8,
                )
            } else {
                let boost = energy.max(snap.highs).min(1.0);
                (
                    (20.0 + 225.0 * boost.powf(1.5)) as u8,
                    (215.0 + 40.0 * boost) as u8,
                    255,
                )
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct SpectrumSnapshot {
    pub bands: [f32; NUM_BANDS],
    pub sub_bass: f32,
    pub bass: f32,
    pub mids: f32,
    pub highs: f32,
    pub rms: f32,
}

impl Default for SpectrumSnapshot {
    fn default() -> Self {
        Self {
            bands: [0.0; NUM_BANDS],
            sub_bass: 0.0,
            bass: 0.0,
            mids: 0.0,
            highs: 0.0,
            rms: 0.0,
        }
    }
}

pub struct SpectrumPhysics {
    pub smooth_bands: [f32; NUM_BANDS],
    pub fall_vel: [f32; NUM_BANDS],
    pub peak_caps: [f32; NUM_BANDS],
    pub smooth_bass: f32,
}

impl Default for SpectrumPhysics {
    fn default() -> Self {
        Self {
            smooth_bands: [0.0; NUM_BANDS],
            fall_vel: [0.0; NUM_BANDS],
            peak_caps: [0.0; NUM_BANDS],
            smooth_bass: 0.0,
        }
    }
}

impl SpectrumPhysics {
    /// Duracion de referencia con la que se ajustaron las constantes.
    const FRAME: f32 = 1.0 / 60.0;

    /// Avanza `dt` segundos. El movimiento depende del tiempo transcurrido y no
    /// de cuantas veces se repinte la ventana.
    pub fn step(&mut self, snap: &SpectrumSnapshot, dt: f32) {
        let mut left = dt.max(0.0) / Self::FRAME;
        while left > 0.0 {
            let k = left.min(1.0);
            self.advance(snap, k);
            left -= k;
        }
    }

    /// Avanza `k` fotogramas de referencia (0 < k <= 1).
    fn advance(&mut self, snap: &SpectrumSnapshot, k: f32) {
        let attack = 1.0 - 0.35_f32.powf(k);
        for i in 0..NUM_BANDS {
            let target = snap.bands[i];
            if target >= self.smooth_bands[i] {
                self.smooth_bands[i] += attack * (target - self.smooth_bands[i]);
                self.fall_vel[i] = 0.008;
            } else {
                self.fall_vel[i] = (self.fall_vel[i] + 0.0045 * k).min(0.09);
                self.smooth_bands[i] = (self.smooth_bands[i] - self.fall_vel[i] * k).max(target);
            }
            self.smooth_bands[i] = self.smooth_bands[i].clamp(0.0, 1.0);
            self.peak_caps[i] = self.smooth_bands[i].max((self.peak_caps[i] - 0.012 * k).max(0.0));
        }
        let bass = snap.sub_bass.max(snap.bass);
        self.smooth_bass = bass + (self.smooth_bass - bass) * 0.6_f32.powf(k);
        if self.smooth_bass < 1e-3 {
            self.smooth_bass = 0.0;
        }
    }

    /// Todo ha caido a cero: no queda nada que animar.
    pub fn is_settled(&self) -> bool {
        self.smooth_bass == 0.0 && self.peak_caps.iter().all(|p| *p == 0.0)
    }
}

/// Sin nadie leyendo el espectro durante este tiempo la captura se detiene
/// sola. Cubre las ventanas minimizadas en Wayland, donde el compositor deja de
/// pedir frames sin avisar a la aplicacion.
const IDLE_LIMIT: Duration = Duration::from_secs(2);

struct EngineState {
    running: bool,
    generation: u64,
    latest: SpectrumSnapshot,
    last_read: Instant,
    /// Proceso `parec` de la generacion indicada. Se guarda el `Child` (no un
    /// PID suelto) para terminarlo sin riesgo de reutilizacion de PID.
    #[cfg(target_os = "linux")]
    active_child: Option<(u64, Child)>,
}

pub struct AudioCaptureEngine {
    audio_state_fn: Arc<dyn Fn() -> (bool, f32) + Send + Sync>,
    state: Arc<Mutex<EngineState>>,
    start_instant: Instant,
}

impl AudioCaptureEngine {
    pub fn new(audio_state_fn: Arc<dyn Fn() -> (bool, f32) + Send + Sync>) -> Self {
        Self {
            audio_state_fn,
            state: Arc::new(Mutex::new(EngineState {
                running: false,
                generation: 0,
                latest: SpectrumSnapshot::default(),
                last_read: Instant::now(),
                #[cfg(target_os = "linux")]
                active_child: None,
            })),
            start_instant: Instant::now(),
        }
    }

    pub fn start(&self) {
        let gen = {
            let mut g = self.state.lock_safe();
            if g.running {
                return;
            }
            g.running = true;
            g.generation += 1;
            g.last_read = Instant::now();
            g.generation
        };
        // Una captura detenida por inactividad pudo dejar su proceso.
        #[cfg(target_os = "linux")]
        self.kill_child();

        let state = self.state.clone();
        let audio_state_fn = self.audio_state_fn.clone();
        let origin = self.start_instant;

        thread::spawn(move || {
            capture_loop(gen, state, audio_state_fn, origin);
        });
    }

    pub fn stop(&self) {
        {
            let mut g = self.state.lock_safe();
            if !g.running {
                return;
            }
            g.running = false;
            g.generation += 1;
            // En silencio, para que el espectro caiga en vez de congelarse.
            g.latest = SpectrumSnapshot::default();
        }
        #[cfg(target_os = "linux")]
        self.kill_child();
    }

    #[cfg(target_os = "linux")]
    fn kill_child(&self) {
        let child = self.state.lock_safe().active_child.take();
        if let Some((_, mut child)) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub fn get_snapshot(&self) -> SpectrumSnapshot {
        let mut g = self.state.lock_safe();
        g.last_read = Instant::now();
        g.latest.clone()
    }
}

impl Drop for AudioCaptureEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "linux")]
fn is_current(state: &Arc<Mutex<EngineState>>, generation: u64) -> bool {
    let g = state.lock_safe();
    g.running && g.generation == generation
}

fn publish(state: &Arc<Mutex<EngineState>>, generation: u64, snap: SpectrumSnapshot) -> bool {
    let mut g = state.lock_safe();
    if !g.running || g.generation != generation {
        return false;
    }
    if g.last_read.elapsed() > IDLE_LIMIT {
        g.running = false;
        g.latest = SpectrumSnapshot::default();
        return false;
    }
    g.latest = snap;
    true
}

/// Monitor de la salida de audio por defecto en este momento.
#[cfg(target_os = "linux")]
fn default_monitor_source() -> Option<String> {
    let out = Command::new("pactl")
        .arg("get-default-sink")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sink = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!sink.is_empty() && !sink.contains(' ')).then(|| format!("{sink}.monitor"))
}

#[cfg(target_os = "linux")]
fn discover_monitor_sources() -> Vec<String> {
    let mut candidates = Vec::new();
    if let Some(def) = default_monitor_source() {
        candidates.push(def);
    }
    if let Ok(out) = Command::new("pactl")
        .args(["list", "short", "sources"])
        .output()
    {
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout);
            for line in txt.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 2 && parts[1].ends_with(".monitor") {
                    let s = parts[1].to_string();
                    if !candidates.contains(&s) {
                        candidates.push(s);
                    }
                }
            }
        }
    }
    let def = "@DEFAULT_MONITOR@".to_string();
    if !candidates.contains(&def) {
        candidates.push(def);
    }
    candidates
}

#[cfg(target_os = "linux")]
fn spawn_parec(device: &str) -> Option<Child> {
    let mut cmd = Command::new("parec");
    crate::core::child::die_with_app(&mut cmd);
    let mut child = cmd
        .args([
            "--format=s16le",
            &format!("--rate={SAMPLE_RATE}"),
            "--channels=1",
            "--latency-msec=15",
            "--process-time-msec=10",
            &format!("--device={device}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    thread::sleep(Duration::from_millis(40));
    if let Ok(Some(_)) = child.try_wait() {
        return None;
    }
    Some(child)
}

fn synthetic_amplitude_snapshot(
    t: f32,
    audio_state_fn: &(dyn Fn() -> (bool, f32) + Send + Sync),
) -> SpectrumSnapshot {
    let (playing, gain) = audio_state_fn();
    if !playing || gain <= 0.001 {
        return SpectrumSnapshot::default();
    }
    let mut bands = [0.0f32; NUM_BANDS];
    let beat = (t * 4.4).sin().max(0.0).powi(3);
    let sub_pulse = (t * 2.2 + 0.4).sin().max(0.0).powi(2);

    for (i, slot) in bands.iter_mut().enumerate() {
        let idx = i as f32 / ((NUM_BANDS - 1) as f32);
        let wave_a = 0.5 + 0.5 * (idx * 9.0 - t * 3.8).sin();
        let wave_b = 0.5 + 0.5 * (idx * 17.0 + t * 5.3).cos();
        let shimmer = 0.5 + 0.5 * (idx * 29.0 - t * 8.1).sin();

        let bass_env = (-idx * 3.2).exp() * (0.45 + 0.55 * beat);
        let mid_env = (-((idx - 0.45).powi(2)) / 0.08).exp() * (0.35 + 0.55 * wave_a * wave_b);
        let high_env = idx.powf(1.3) * 0.48 * shimmer * (0.4 + 0.6 * sub_pulse);
        *slot = ((bass_env + mid_env + high_env) * (0.55 + 0.45 * gain)).clamp(0.0, 1.0);
    }

    let avg = |range: std::ops::Range<usize>| -> f32 {
        let len = range.len().max(1) as f32;
        bands[range].iter().sum::<f32>() / len
    };

    SpectrumSnapshot {
        bands,
        sub_bass: avg(0..6),
        bass: avg(6..15),
        mids: avg(15..34),
        highs: avg(34..NUM_BANDS),
        rms: 0.18 * gain,
    }
}

/// Bloques seguidos sin senal (~1.25 s) para darla por perdida.
#[cfg(target_os = "linux")]
const SILENCE_CHUNKS: usize = 75;
/// Espera maxima entre revisiones de la salida de audio (~20 s).
#[cfg(target_os = "linux")]
const MAX_RECHECK_CHUNKS: usize = 1200;

#[cfg(target_os = "linux")]
fn capture_loop(
    generation: u64,
    state: Arc<Mutex<EngineState>>,
    audio_state_fn: Arc<dyn Fn() -> (bool, f32) + Send + Sync>,
    origin: Instant,
) {
    let window: Vec<f32> = (0..FFT_WINDOW_SIZE)
        .map(|i| 0.5 * (1.0 - (2.0 * PI * (i as f32) / ((FFT_WINDOW_SIZE - 1) as f32)).cos()))
        .collect();

    let freq_bin_hz = (SAMPLE_RATE as f32) / (FFT_WINDOW_SIZE as f32);
    let max_bin = FFT_WINDOW_SIZE / 2;
    let mut band_slices = Vec::with_capacity(NUM_BANDS);
    let mut band_tilt = [1.0f32; NUM_BANDS];
    let f_min = 28.0_f32;
    let f_max = 15500.0_f32;
    let ratio = f_max / f_min;
    for (i, tilt) in band_tilt.iter_mut().enumerate() {
        let e0 = f_min * ratio.powf((i as f32) / (NUM_BANDS as f32));
        let e1 = f_min * ratio.powf(((i + 1) as f32) / (NUM_BANDS as f32));
        let lo = ((e0 / freq_bin_hz).floor() as usize).clamp(1, max_bin - 1);
        let hi = ((e1 / freq_bin_hz).ceil() as usize).clamp(lo + 1, max_bin);
        band_slices.push((lo, hi));
        let center_hz = (e0 * e1).sqrt();
        *tilt = (center_hz / 110.0).powf(0.36).clamp(0.72, 3.4);
    }

    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(FFT_WINDOW_SIZE);
    let mut fft_buf = vec![Complex::new(0.0f32, 0.0f32); FFT_WINDOW_SIZE];
    let mut scratch = vec![Complex::new(0.0f32, 0.0f32); fft.get_inplace_scratch_len()];
    let mut ring = vec![0.0f32; FFT_WINDOW_SIZE];
    let mut running_peak = 0.08_f32;

    // Cada vuelta conecta parec al monitor de la salida por defecto. Si el
    // usuario cambia de salida (audifonos Bluetooth/USB), se detecta silencio
    // mientras suena musica y se reconecta al nuevo monitor.
    loop {
        if !is_current(&state, generation) {
            return;
        }
        let sources = discover_monitor_sources();
        let mut spawned: Option<(String, Child)> = None;
        for src in &sources {
            if !is_current(&state, generation) {
                return;
            }
            if let Some(c) = spawn_parec(src) {
                spawned = Some((src.clone(), c));
                break;
            }
        }
        let Some((device, mut child)) = spawned else {
            break;
        };
        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            break;
        };
        {
            let mut g = state.lock_safe();
            if !g.running || g.generation != generation {
                drop(g);
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            g.active_child = Some((generation, child));
        }

        let mut raw = vec![0u8; CHUNK_BYTES];
        let mut silent_while_playing = 0usize;
        let mut recheck_at = SILENCE_CHUNKS;
        let mut switch_device = false;

        while is_current(&state, generation) {
            if stdout.read_exact(&mut raw).is_err() {
                break;
            }
            let samples_count = CHUNK_SAMPLES;
            ring.copy_within(samples_count.., 0);
            let tail_start = FFT_WINDOW_SIZE - samples_count;
            for (idx, pair) in raw.as_chunks::<2>().0.iter().enumerate() {
                let s = i16::from_le_bytes(*pair) as f32 / 32768.0;
                ring[tail_start + idx] = s;
            }

            let sum_sq: f32 = ring.iter().map(|x| x * x).sum();
            let rms = (sum_sq / (FFT_WINDOW_SIZE as f32)).sqrt();

            let mut snap = if rms < 1.5e-4 {
                running_peak = (running_peak * 0.995).max(0.05);
                SpectrumSnapshot::default()
            } else {
                for i in 0..FFT_WINDOW_SIZE {
                    fft_buf[i] = Complex::new(ring[i] * window[i], 0.0);
                }
                fft.process_with_scratch(&mut fft_buf, &mut scratch);

                let scale = 1.0 / (FFT_WINDOW_SIZE as f32 * 0.5);
                let mut compressed = [0.0f32; NUM_BANDS];
                let mut frame_max = 0.0f32;
                for (i, &(lo, hi)) in band_slices.iter().enumerate() {
                    let mut mx = 0.0f32;
                    let mut sum = 0.0f32;
                    for bin in &fft_buf[lo..hi] {
                        let mag = bin.norm() * scale;
                        if mag > mx {
                            mx = mag;
                        }
                        sum += mag;
                    }
                    let mean = sum / ((hi - lo) as f32);
                    let raw_band = (0.65 * mx + 0.35 * mean) * band_tilt[i];
                    let c = (1.0 + raw_band * 42.0).log10();
                    if c > frame_max {
                        frame_max = c;
                    }
                    compressed[i] = c;
                }
                running_peak = (running_peak * 0.992).max(0.12).max(frame_max);

                let mut bands = [0.0f32; NUM_BANDS];
                for i in 0..NUM_BANDS {
                    bands[i] = (compressed[i] / running_peak).clamp(0.0, 1.0);
                }

                let band_stat = |range: std::ops::Range<usize>| -> f32 {
                    let mut mx = 0.0f32;
                    let mut sum = 0.0f32;
                    for &v in &bands[range.clone()] {
                        if v > mx {
                            mx = v;
                        }
                        sum += v;
                    }
                    0.65 * mx + 0.35 * (sum / (range.len().max(1) as f32))
                };

                SpectrumSnapshot {
                    bands,
                    sub_bass: band_stat(0..6),
                    bass: band_stat(6..15),
                    mids: band_stat(15..34),
                    highs: band_stat(34..NUM_BANDS),
                    rms,
                }
            };

            if snap.rms < 1e-5 {
                let (playing, gain) = audio_state_fn();
                if playing && gain > 0.02 {
                    silent_while_playing += 1;
                    // Tras ~1.25 s de silencio se revisa si cambio la salida por
                    // defecto antes de usar la animacion. Si sigue igual, es un
                    // pasaje silencioso: cada revision espera el doble.
                    if silent_while_playing == recheck_at {
                        if default_monitor_source().is_some_and(|d| d != device) {
                            switch_device = true;
                            break;
                        }
                        recheck_at += recheck_at.min(MAX_RECHECK_CHUNKS);
                    }
                    if silent_while_playing > SILENCE_CHUNKS {
                        snap = synthetic_amplitude_snapshot(
                            origin.elapsed().as_secs_f32(),
                            &*audio_state_fn,
                        );
                    }
                } else {
                    silent_while_playing = 0;
                    recheck_at = SILENCE_CHUNKS;
                }
            } else {
                silent_while_playing = 0;
                recheck_at = SILENCE_CHUNKS;
            }

            if !publish(&state, generation, snap) {
                break;
            }
        }

        let own_child = {
            let mut g = state.lock_safe();
            if matches!(g.active_child, Some((gen, _)) if gen == generation) {
                g.active_child.take().map(|(_, c)| c)
            } else {
                None
            }
        };
        if let Some(mut child) = own_child {
            let _ = child.kill();
            let _ = child.wait();
        }
        if !switch_device {
            break;
        }
    }

    while is_current(&state, generation) {
        let snap = synthetic_amplitude_snapshot(origin.elapsed().as_secs_f32(), &*audio_state_fn);
        if !publish(&state, generation, snap) {
            break;
        }
        thread::sleep(Duration::from_millis(16));
    }
}

#[cfg(not(target_os = "linux"))]
fn capture_loop(
    generation: u64,
    state: Arc<Mutex<EngineState>>,
    audio_state_fn: Arc<dyn Fn() -> (bool, f32) + Send + Sync>,
    origin: Instant,
) {
    loop {
        let snap = synthetic_amplitude_snapshot(origin.elapsed().as_secs_f32(), &*audio_state_fn);
        if !publish(&state, generation, snap) {
            break;
        }
        thread::sleep(Duration::from_millis(16));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after_fall(fps: usize, secs: f32) -> SpectrumPhysics {
        let mut p = SpectrumPhysics {
            smooth_bands: [1.0; NUM_BANDS],
            fall_vel: [0.008; NUM_BANDS],
            peak_caps: [1.0; NUM_BANDS],
            smooth_bass: 1.0,
        };
        let silence = SpectrumSnapshot::default();
        for _ in 0..(fps as f32 * secs).round() as usize {
            p.step(&silence, 1.0 / fps as f32);
        }
        p
    }

    #[test]
    fn la_caida_no_depende_de_los_fps() {
        let base = after_fall(60, 0.2);
        assert!(base.smooth_bands[0] > 0.2 && base.smooth_bands[0] < 0.9);
        for fps in [30, 120, 240, 1000] {
            let p = after_fall(fps, 0.2);
            assert!(
                (p.smooth_bands[0] - base.smooth_bands[0]).abs() < 0.04,
                "{fps} FPS"
            );
            assert!(
                (p.peak_caps[0] - base.peak_caps[0]).abs() < 0.01,
                "{fps} FPS"
            );
            assert!((p.smooth_bass - base.smooth_bass).abs() < 0.01, "{fps} FPS");
        }
    }

    #[test]
    fn el_espectro_se_asienta_en_silencio() {
        assert!(!after_fall(60, 0.5).is_settled());
        assert!(after_fall(60, 2.0).is_settled());
    }

    #[test]
    fn la_captura_se_detiene_si_nadie_lee() {
        let state = Arc::new(Mutex::new(EngineState {
            running: true,
            generation: 1,
            latest: SpectrumSnapshot::default(),
            last_read: Instant::now(),
            #[cfg(target_os = "linux")]
            active_child: None,
        }));
        assert!(publish(&state, 1, SpectrumSnapshot::default()));
        state.lock_safe().last_read = Instant::now() - IDLE_LIMIT * 2;
        assert!(!publish(&state, 1, SpectrumSnapshot::default()));
        assert!(!state.lock_safe().running);
    }

    #[test]
    fn el_color_de_portada_se_aviva_sin_cambiar_de_tono() {
        let dark_red = (0x40, 0x08, 0x10);
        let (h0, _, _) = rgb_to_hsv(dark_red);
        let vivid = vivid_rgb(dark_red);
        let (h1, s1, v1) = rgb_to_hsv(vivid);
        assert!((h0 - h1).abs() < 0.02, "tono {h0} -> {h1}");
        assert!(v1 >= 0.87 && s1 >= 0.55);
        // Un gris sigue siendo gris.
        let (_, s_grey, _) = rgb_to_hsv(vivid_rgb((0x30, 0x30, 0x30)));
        assert!(s_grey < 0.05);
    }

    #[test]
    fn modo_portada_va_del_color_principal_al_secundario() {
        let snap = SpectrumSnapshot::default();
        let cover = [(200, 20, 20), (20, 20, 200)];
        let colors = SpectrumColors {
            mode: ColorMode::Portada,
            solid: SolidColorPreset::Lavanda,
            cover,
        };
        let lo = resolve_spectrum_rgb(colors, 0.0, 0.0, 0.0, 0.0, &snap);
        let hi = resolve_spectrum_rgb(colors, 1.0, 0.0, 1.0, 0.0, &snap);
        assert!(lo.0 > lo.2, "graves rojos: {lo:?}");
        assert!(hi.2 > hi.0, "agudos azules: {hi:?}");
    }
}

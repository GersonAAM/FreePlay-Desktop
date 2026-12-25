use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[cfg(any(target_os = "linux", windows))]
use crate::core::child;
use crate::core::database::{SessionState, SessionTrackEntry, Track};
use crate::core::sync::LockExt;
use crate::core::youtube::{is_safe_header, resolve_tool_bin, ResolvedStream};

/// Desvio admitido entre un salto y la posicion que informa mpv despues.
const SEEK_TOLERANCE: f64 = 1.0;
/// Tiempo tras el cual un salto se da por terminado.
const SEEK_SETTLE: Duration = Duration::from_secs(2);
/// Desfase del reloj a partir del cual se corrige de golpe.
const CLOCK_SNAP: f64 = 0.25;
/// Espera maxima a que mpv abra su canal al arrancar.
const ENGINE_START_TIMEOUT: Duration = Duration::from_secs(4);
/// Cierres inesperados de mpv por minuto a partir de los cuales se deja de
/// reanudar la cancion sola: probablemente sea ella la que lo tumba.
const ENGINE_MAX_CRASHES: usize = 3;
const ENGINE_RETRY_MAX: Duration = Duration::from_secs(30);
/// Fundido cruzado maximo, en segundos.
pub const CROSSFADE_MAX: u8 = 8;
/// Con menos tiempo por delante no hay fundido que valga la pena.
const CROSSFADE_MIN: f64 = 0.5;
/// Cada cuanto se ajustan los volumenes durante un fundido.
const FADE_STEP: Duration = Duration::from_millis(20);
/// Cada cuanto se mira si toca empezar un fundido ya preparado.
const FADE_WATCH: Duration = Duration::from_millis(50);
/// Tiempo que debe seguir conectada una salida que reaparece antes de volver a
/// ella: un USB que falla puede ir y venir varias veces por segundo.
const OUTPUT_SETTLE: Duration = Duration::from_millis(1500);
/// Normalizacion a -14 LUFS, el nivel de las plataformas de streaming.
/// `loudnorm` trabaja a 192 kHz: hay que volver a una frecuencia normal.
const NORMALIZE_AF: &str = "@norm:lavfi=[loudnorm=I=-14:TP=-1.5:LRA=11,aresample=48000]";

#[cfg(unix)]
struct IpcStream(UnixStream);

#[cfg(windows)]
struct IpcStream(std::fs::File);

impl IpcStream {
    fn connect(addr: &str) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let s = UnixStream::connect(addr)?;
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
            Ok(Self(s))
        }
        #[cfg(windows)]
        {
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(addr)?;
            Ok(Self(f))
        }
    }

    fn connect_event_listener(addr: &str) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let s = UnixStream::connect(addr)?;
            let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
            Ok(Self(s))
        }
        #[cfg(windows)]
        {
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(addr)?;
            Ok(Self(f))
        }
    }

    fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(Self)
    }
}

impl Read for IpcStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for IpcStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

pub const EQ_FREQS: [u32; 5] = [60, 230, 910, 3600, 14000];
pub const EQ_BAND_LABELS: [&str; 5] = ["60Hz", "230Hz", "910Hz", "3.6kHz", "14kHz"];
pub const EQ_MIN_DB: i32 = -12;
pub const EQ_MAX_DB: i32 = 12;

pub const EQ_PRESETS: [(&str, [i32; 5]); 4] = [
    ("Plano", [0, 0, 0, 0, 0]),
    ("Bass Boost", [7, 5, 0, 0, 1]),
    ("Vocal", [-2, 1, 5, 4, 1]),
    ("Agudos", [-1, 0, 1, 5, 8]),
];

/// Cadena de filtros del ecualizador. Cada banda lleva su etiqueta para poder
/// cambiar su ganancia sin recrear el filtro.
pub fn build_mpv_equalizer_af(gains: &[i32; 5]) -> String {
    if gains.iter().all(|&g| g == 0) {
        return String::new();
    }
    let filters: Vec<String> = EQ_FREQS
        .iter()
        .zip(gains.iter())
        .enumerate()
        .map(|(i, (f, g))| format!("@eq{i}:lavfi=[equalizer=f={f}:t=q:w=1:g={g}]"))
        .collect();
    filters.join(",")
}

/// Cadena completa de filtros. La normalizacion va primero: analiza unos tres
/// segundos por adelantado y, detras de ella, el ecualizador responde al vuelo.
fn build_mpv_af(gains: &[i32; 5], normalize: bool) -> String {
    let eq = build_mpv_equalizer_af(gains);
    match (normalize, eq.is_empty()) {
        (false, _) => eq,
        (true, true) => NORMALIZE_AF.to_string(),
        (true, false) => format!("{NORMALIZE_AF},{eq}"),
    }
}

/// Factores de la propiedad `volume` de mpv para la pista que sale y la que
/// entra, con `t` de 0 a 1. La suma de potencias es constante; mpv eleva el
/// volumen al cubo, de ahi la raiz.
fn fade_factors(t: f64) -> (f64, f64) {
    let (sin, cos) = (t.clamp(0.0, 1.0) * std::f64::consts::FRAC_PI_2).sin_cos();
    (cos.max(0.0).cbrt(), sin.max(0.0).cbrt())
}

/// Duracion del fundido entre dos pistas: como mucho un tercio de cada una.
fn fade_length(wanted: f64, current_dur: f64, next_dur: f64) -> f64 {
    [current_dur, next_dur]
        .into_iter()
        .filter(|d| *d > 0.0)
        .fold(wanted, |fade, dur| fade.min(dur / 3.0))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopMode {
    Off,
    Queue,
    One,
}

impl LoopMode {
    pub fn as_str(self) -> &'static str {
        match self {
            LoopMode::Off => "Off",
            LoopMode::Queue => "Cola",
            LoopMode::One => "1",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "Cola" | "Queue" => LoopMode::Queue,
            "1" | "One" => LoopMode::One,
            _ => LoopMode::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueSource {
    Context,
    User,
    Radio,
}

impl QueueSource {
    pub fn as_str(self) -> &'static str {
        match self {
            QueueSource::Context => "context",
            QueueSource::User => "user",
            QueueSource::Radio => "radio",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "user" => QueueSource::User,
            "radio" => QueueSource::Radio,
            _ => QueueSource::Context,
        }
    }
}

#[derive(Debug, Clone)]
pub struct QueueItem {
    pub track: Track,
    pub source: QueueSource,
}

#[derive(Debug, Clone)]
pub struct PlayerStatus {
    pub current_track: Option<Arc<Track>>,
    pub is_playing: bool,
    pub is_paused: bool,
    pub time_pos: f64,
    pub duration: f64,
    pub progress_ratio: f64,
    pub volume: i32,
    pub muted: bool,
    pub shuffle: bool,
    pub loop_mode: LoopMode,
}

/// Eventos del reproductor hacia la interfaz.
#[derive(Debug, Clone)]
pub enum PlayerEvent {
    /// La pista actual termino de sonar.
    TrackFinished,
    /// mpv no pudo reproducir la pista actual (archivo danado, formato no
    /// soportado, conexion caida o URL de stream caducada).
    PlaybackError { track: Box<Track>, message: String },
    /// La siguiente pista ya suena, enlazada con la anterior. De esta se da lo
    /// escuchado y su duracion.
    TrackAdvanced {
        track: Box<Track>,
        played: f64,
        duration: f64,
    },
    /// mpv se cerro inesperadamente. La pista quedo pendiente de reanudar; con
    /// `resume` conviene hacerlo ya.
    EngineLost { resume: bool },
}

/// Posicion que informo mpv y cuando llego, para interpolar entre avisos.
#[derive(Debug, Clone, Copy)]
struct TimeSample {
    pos: f64,
    at: Instant,
}

impl TimeSample {
    fn now(pos: f64) -> Self {
        Self {
            pos: pos.max(0.0),
            at: Instant::now(),
        }
    }
}

/// Estado de mpv que llega por `observe_property`; leerlo no hace E/S.
#[derive(Debug, Clone)]
struct MpvSnapshot {
    idle: bool,
    pause: bool,
    core_idle: bool,
    time_pos: Option<TimeSample>,
    duration: f64,
}

impl Default for MpvSnapshot {
    fn default() -> Self {
        Self {
            idle: true,
            pause: false,
            core_idle: true,
            time_pos: None,
            duration: 0.0,
        }
    }
}

/// Salida de audio que ofrece mpv.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDevice {
    /// Identificador para mpv: "pipewire/alsa_output…".
    pub name: String,
    pub label: String,
}

/// Salidas entre las que tiene sentido elegir. mpv repite cada una por cada
/// sistema de sonido que conoce: se deja el primero disponible.
fn parse_audio_devices(list: &Value) -> Vec<AudioDevice> {
    const SYSTEMS: [&str; 5] = ["pipewire/", "pulse/", "wasapi/", "coreaudio/", "alsa/"];
    let all: Vec<AudioDevice> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| {
            let name = d.get("name")?.as_str()?;
            let label = d.get("description").and_then(Value::as_str);
            Some(AudioDevice {
                name: name.to_string(),
                label: label
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .unwrap_or(name)
                    .to_string(),
            })
        })
        .collect();
    SYSTEMS
        .iter()
        .map(|system| -> Vec<AudioDevice> {
            all.iter()
                .filter(|d| d.name.starts_with(system))
                .cloned()
                .collect()
        })
        .find(|found| !found.is_empty())
        .unwrap_or_default()
}

/// Salida elegida y la que tiene mpv. Si la elegida no esta conectada se usa la
/// predeterminada hasta que vuelva.
#[derive(Default)]
struct OutputState {
    /// `None` hasta que mpv informa de lo que hay.
    available: Option<Vec<AudioDevice>>,
    wanted: Option<String>,
    /// `None`: la predeterminada, sin haber tocado la configuracion de mpv.
    applied: Option<String>,
    /// Cambia con cada aviso de mpv, para descartar esperas ya superadas.
    revision: u64,
}

impl OutputState {
    /// Anota las salidas que hay. Indica si la elegida acaba de reaparecer: en
    /// ese caso hay que esperar a que se mantenga conectada antes de `update`.
    fn devices_changed(&mut self, available: Option<Vec<AudioDevice>>) -> bool {
        let known = self.available.is_some();
        self.available = available;
        self.revision += 1;
        let wanted = self.wanted.as_deref();
        known
            && wanted.is_some()
            && self.applied.as_deref() != wanted
            && self
                .available
                .iter()
                .flatten()
                .any(|d| Some(d.name.as_str()) == wanted)
    }

    /// Orden que hay que dar a mpv para que use la salida que corresponde.
    fn update(&mut self) -> Option<Value> {
        let available = self.available.as_ref()?;
        let target = self
            .wanted
            .as_ref()
            .filter(|w| available.iter().any(|d| d.name == **w))
            .cloned();
        if target == self.applied {
            return None;
        }
        let name = target.as_deref().unwrap_or("auto");
        let command = json!(["set_property", "audio-device", name]);
        self.applied = target;
        Some(command)
    }
}

/// Siguiente pista lista para enlazarse con la que suena.
#[derive(Debug, Clone)]
struct Prepared {
    track: Track,
    /// Segundos de fundido, con la pista cargada en el otro motor. `None`: va
    /// a continuacion en la lista de este mismo motor (sin pausas).
    fade: Option<f64>,
    source: NextSource,
}

#[derive(Default)]
struct IpcShared {
    /// Audio de la transicion en curso.
    source: NextSource,
    /// Transicion cuyo archivo esta cargado (0 = ninguno).
    play_seq: u64,
    /// Transicion mas reciente que llego al backend.
    latest_seq: u64,
    /// La transicion mas reciente ya envio su `loadfile`.
    latest_played: bool,
    file_loaded: bool,
    snap: MpvSnapshot,
    /// Ultimo salto pedido, mientras puedan llegar posiciones anteriores a el.
    seeking: Option<TimeSample>,
    prepared: Option<Prepared>,
    /// mpv ya abrio la siguiente pista de su lista, pero aun se oye el final de
    /// la anterior: la normalizacion trabaja varios segundos por delante.
    linking: Option<Prepared>,
    /// Duracion de la pista que se esta enlazando.
    linking_duration: f64,
    /// Hay un archivo cargado en pausa, a la espera de un fundido.
    standby: bool,
    /// El archivo cargado ya tiene audio listo para sonar.
    primed: bool,
}

impl IpcShared {
    /// Tiempo que falta para acabar, si ya toca empezar el fundido preparado.
    /// La posicion se interpola: al normalizar, mpv deja de darla en los ultimos
    /// segundos, cuando el filtro ya leyo toda la pista.
    fn due_fade(&self) -> Option<f64> {
        let fade = self.prepared.as_ref()?.fade?;
        if self.snap.pause || self.seeking.is_some() || !self.file_loaded {
            return None;
        }
        if self.snap.core_idle || self.snap.duration <= 0.0 {
            return None;
        }
        let last = self.snap.time_pos?;
        let left = self.snap.duration - last.pos - last.at.elapsed().as_secs_f64();
        (CROSSFADE_MIN..=fade).contains(&left).then_some(left)
    }

    /// Olvida la posicion al cambiar de archivo.
    fn reset_time(&mut self) {
        self.linking = None;
        self.snap.time_pos = None;
        self.seeking = None;
    }

    /// Anota la posicion que informa mpv, salvo que sea anterior al salto que
    /// se acaba de pedir: la barra volveria atras un instante.
    fn time_changed(&mut self, pos: Option<f64>) {
        if let Some(seek) = self.seeking {
            let arrived = pos.is_some_and(|p| (p - seek.pos).abs() <= SEEK_TOLERANCE);
            if !arrived && seek.at.elapsed() < SEEK_SETTLE {
                return;
            }
            self.seeking = None;
        }
        self.snap.time_pos = pos.map(TimeSample::now);
    }
}

/// Ajustes de audio de mpv. Las ganancias del filtro en marcha se pierden al
/// saltar de posicion o cambiar de archivo; entonces valen las de la propiedad.
#[derive(Default, Clone, Copy)]
struct EngineAudio {
    property: [i32; 5],
    live: [i32; 5],
    normalize: bool,
    gapless: bool,
}

/// Propiedades que mpv notifica en el canal de eventos.
const OBSERVED_PROPS: [(u64, &str); 6] = [
    (1, "pause"),
    (2, "core-idle"),
    (3, "idle-active"),
    (4, "playback-time"),
    (5, "duration"),
    (6, "audio-device-list"),
];

type SeqCallback = Arc<dyn Fn(u64) + Send + Sync>;
type ErrorCallback = Arc<dyn Fn(u64, String) + Send + Sync>;
type AdvanceCallback = Arc<dyn Fn(u64, &Prepared) -> Option<u64> + Send + Sync>;
type EventCallback = Arc<dyn Fn(PlayerEvent) + Send + Sync>;

struct BackendCallbacks {
    on_eof: SeqCallback,
    on_playback_restart: SeqCallback,
    on_error: ErrorCallback,
    /// Acabo la pista y mpv sigue con la preparada. Devuelve la transicion que
    /// le corresponde, o `None` si ya no es la que toca.
    on_advance: AdvanceCallback,
    /// mpv se cerro; `true` si conviene reanudar sin preguntar.
    on_lost: Arc<dyn Fn(bool) + Send + Sync>,
    /// Volumen y silencio con los que arrancar mpv de nuevo.
    audio_settings: Arc<dyn Fn() -> (i32, bool) + Send + Sync>,
}

struct IpcMpvBackend {
    ipc_addr: String,
    /// Directorio privado del socket, si lo creamos nosotros.
    #[cfg(unix)]
    ipc_dir: Option<PathBuf>,
    proc: Arc<Mutex<Option<Child>>>,
    jobs: mpsc::Sender<Value>,
    running: Arc<AtomicBool>,
    shut_down: AtomicBool,
    shared: Arc<Mutex<IpcShared>>,
    eq: Arc<Mutex<EngineAudio>>,
    output: Arc<Mutex<OutputState>>,
}

/// Crea (o reutiliza) un directorio accesible solo por el usuario para el
/// socket de mpv: `$XDG_RUNTIME_DIR/freeplay` o uno nuevo en el temporal.
#[cfg(unix)]
fn private_ipc_dir() -> io::Result<(PathBuf, bool)> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    if let Some(base) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        if base.is_absolute() {
            if let Ok(base_meta) = std::fs::metadata(&base) {
                let dir = base.join("freeplay");
                let created = std::fs::DirBuilder::new().mode(0o700).create(&dir);
                if created.is_ok() || dir.is_dir() {
                    if let Ok(meta) = std::fs::symlink_metadata(&dir) {
                        let private = meta.file_type().is_dir()
                            && meta.uid() == base_meta.uid()
                            && meta.permissions().mode() & 0o077 == 0;
                        if private {
                            return Ok((dir, false));
                        }
                    }
                }
            }
        }
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let tmp = std::env::temp_dir();
    for attempt in 0..16u32 {
        let dir = tmp.join(format!(
            "freeplay-{}-{nanos:x}-{attempt}",
            std::process::id()
        ));
        // `create` falla si ya existe: el directorio es nuevo y nuestro.
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok((dir, true)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no se pudo crear un directorio privado para el socket de mpv",
    ))
}

impl IpcMpvBackend {
    /// `slot` distingue a los dos motores que puede haber a la vez.
    fn new(slot: usize, audio: EngineAudio, callbacks: BackendCallbacks) -> Result<Self> {
        #[cfg(unix)]
        let (ipc_addr, ipc_dir) = {
            let (dir, owned) =
                private_ipc_dir().context("No se pudo preparar el socket IPC de mpv")?;
            let sock = dir.join(format!("mpv-{}-{slot}.sock", std::process::id()));
            (sock.to_string_lossy().into_owned(), owned.then_some(dir))
        };
        #[cfg(windows)]
        let ipc_addr = {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            format!(
                r"\\.\pipe\freeplay-mpv-{}-{slot}-{nanos:x}",
                std::process::id()
            )
        };

        let running = Arc::new(AtomicBool::new(true));
        let shared = Arc::<Mutex<IpcShared>>::default();

        let (jobs_tx, jobs_rx) = mpsc::channel::<Value>();
        let cmd_addr = ipc_addr.clone();
        thread::Builder::new()
            .name("mpv-ipc-cmd".into())
            .spawn(move || Self::command_loop(&cmd_addr, jobs_rx))
            .context("No se pudo iniciar el hilo IPC de mpv")?;

        let proc = Arc::<Mutex<Option<Child>>>::default();
        let eq = Arc::new(Mutex::new(audio));
        let output = Arc::<Mutex<OutputState>>::default();
        let supervisor = Supervisor {
            ipc_addr: ipc_addr.clone(),
            proc: proc.clone(),
            running: running.clone(),
            shared: shared.clone(),
            eq: eq.clone(),
            output: output.clone(),
            jobs: jobs_tx.clone(),
            cb: callbacks,
        };
        // mpv se lanza desde el hilo que lo vigila: el sistema lo termina cuando
        // acaba el hilo que lo lanzo, y quien llama puede ser uno temporal.
        let (started_tx, started_rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("mpv-ipc-events".into())
            .spawn(move || match supervisor.start(&audio) {
                Ok(events) => {
                    let _ = started_tx.send(Ok(()));
                    supervisor.run(events);
                }
                Err(e) => {
                    let _ = started_tx.send(Err(e));
                }
            })
            .context("No se pudo iniciar el hilo de eventos de mpv")?;
        let started = started_rx
            .recv()
            .unwrap_or_else(|_| Err(anyhow!("No se pudo iniciar mpv")));
        if let Err(e) = started {
            #[cfg(unix)]
            if let Some(dir) = &ipc_dir {
                let _ = std::fs::remove_dir(dir);
            }
            return Err(e);
        }

        Ok(Self {
            ipc_addr,
            #[cfg(unix)]
            ipc_dir,
            proc,
            jobs: jobs_tx,
            running,
            shut_down: AtomicBool::new(false),
            shared,
            eq,
            output,
        })
    }

    /// Backend sin proceso mpv, para pruebas de la logica de cola.
    #[cfg(test)]
    fn detached_for_test(jobs: mpsc::Sender<Value>) -> Self {
        Self {
            ipc_addr: String::new(),
            #[cfg(unix)]
            ipc_dir: None,
            proc: Arc::default(),
            jobs,
            running: Arc::new(AtomicBool::new(false)),
            shut_down: AtomicBool::new(false),
            shared: Arc::default(),
            eq: Arc::default(),
            output: Arc::default(),
        }
    }

    /// Hilo dueno de la conexion de comandos: escribe cada comando y lee con un
    /// unico `BufReader` persistente hasta encontrar su respuesta, asi ninguna
    /// trama leida de mas se pierde entre comandos.
    fn command_loop(addr: &str, jobs: mpsc::Receiver<Value>) {
        let mut conn: Option<(IpcStream, BufReader<IpcStream>)> = None;
        let mut next_id = 0u64;
        while let Ok(payload) = jobs.recv() {
            next_id += 1;
            Self::exchange(addr, &mut conn, next_id, &payload);
        }
    }

    /// Envia un comando y espera a que mpv lo atienda. Si mpv no esta en marcha
    /// el comando se pierde: al relanzarlo se parte del estado actual.
    fn exchange(
        addr: &str,
        conn: &mut Option<(IpcStream, BufReader<IpcStream>)>,
        req_id: u64,
        payload: &Value,
    ) {
        let line = json!({ "command": payload, "request_id": req_id }).to_string() + "\n";
        for _attempt in 0..2 {
            if conn.is_none() {
                let Ok(mut writer) = IpcStream::connect(addr) else {
                    return;
                };
                let Ok(reader) = writer.try_clone().map(BufReader::new) else {
                    return;
                };
                // Este canal solo necesita respuestas; los eventos van por el otro.
                let _ = writer
                    .write_all(b"{\"command\":[\"disable_event\",\"all\"],\"request_id\":0}\n");
                *conn = Some((writer, reader));
            }
            let Some((writer, reader)) = conn.as_mut() else {
                return;
            };
            if writer.write_all(line.as_bytes()).is_err() {
                *conn = None;
                continue;
            }
            let mut buf = String::new();
            loop {
                buf.clear();
                match reader.read_line(&mut buf) {
                    Ok(0) | Err(_) => {
                        // La respuesta se perdio: se reabre la conexion para no
                        // emparejar respuestas viejas con comandos nuevos.
                        *conn = None;
                        return;
                    }
                    Ok(_) => {
                        let Ok(msg) = serde_json::from_str::<Value>(buf.trim()) else {
                            continue;
                        };
                        if msg.get("request_id").and_then(|v| v.as_u64()) == Some(req_id) {
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Encola un comando sin esperar respuesta (no bloquea a quien llama).
    fn send(&self, args: Value) {
        let _ = self.jobs.send(args);
    }

    /// Carga una URL o archivo para la transicion `play_seq`. Se ignora si ya
    /// llego una transicion mas nueva, de modo que una carga atrasada nunca
    /// reemplaza a la vigente.
    fn play_url(&self, source: &NextSource, play_seq: u64, start_sec: f64) {
        let mut s = self.shared.lock_safe();
        if play_seq < s.latest_seq {
            return;
        }
        s.latest_seq = play_seq;
        s.latest_played = true;
        s.play_seq = play_seq;
        s.file_loaded = false;
        self.drop_prepared(&mut s);
        if s.linking.is_some() {
            self.send_gapless_audio(false);
        }
        s.standby = false;
        s.reset_time();
        s.source = source.clone();
        s.snap.pause = false;
        self.fix_equalizer();

        // Los comandos se encolan con el bloqueo tomado para que su orden
        // coincida con el de las transiciones.
        self.send_headers(&source.headers);
        self.send(json!(["set_property", "pause", false]));
        if start_sec > 0.05 {
            // La posicion inicial va en el propio loadfile: mpv empieza a
            // decodificar ahi y no suena un fragmento desde 0.
            self.send(json!({
                "name": "loadfile",
                "url": source.url,
                "flags": "replace",
                "options": format!("start={start_sec:.3}"),
            }));
        } else {
            self.send(json!(["loadfile", source.url, "replace"]));
        }
    }

    fn send_headers(&self, headers: &HashMap<String, String>) {
        let list: Vec<String> = headers
            .iter()
            .filter(|(k, v)| is_safe_header(k, v))
            .map(|(k, v)| format!("{k}: {v}"))
            .collect();
        self.send(json!(["set_property", "http-header-fields", list]));
    }

    /// Carga la pista en pausa, lista para entrar con un fundido.
    fn load_standby(&self, source: &NextSource) {
        let mut s = self.shared.lock_safe();
        s.play_seq = 0;
        s.standby = true;
        s.primed = false;
        s.file_loaded = false;
        s.prepared = None;
        s.reset_time();
        s.source = source.clone();
        s.snap.pause = true;
        self.fix_equalizer();
        self.send_headers(&source.headers);
        self.send(json!(["set_property", "pause", true]));
        self.send(json!(["loadfile", source.url, "replace"]));
    }

    fn standby_ready(&self) -> bool {
        let s = self.shared.lock_safe();
        s.standby && s.primed && s.file_loaded
    }

    /// Hace sonar, en silencio, la pista que esperaba cargada.
    fn start_standby(&self, seq: u64) {
        let mut s = self.shared.lock_safe();
        s.standby = false;
        s.play_seq = seq;
        s.latest_seq = seq;
        s.latest_played = true;
        s.snap.pause = false;
        s.snap.core_idle = false;
        s.snap.time_pos = Some(TimeSample::now(0.0));
        self.set_volume(0.0);
        self.send(json!(["set_property", "pause", false]));
    }

    /// Deja de atender a la pista que suena: solo queda su final, bajo el
    /// fundido.
    fn release_tail(&self) {
        let mut s = self.shared.lock_safe();
        s.play_seq = 0;
        s.prepared = None;
    }

    /// Vacia el motor que no lleva la reproduccion.
    fn unload(&self) {
        let mut s = self.shared.lock_safe();
        if s.snap.idle && !s.standby && !s.file_loaded {
            return;
        }
        s.play_seq = 0;
        s.standby = false;
        s.primed = false;
        s.file_loaded = false;
        s.prepared = None;
        s.reset_time();
        self.send(json!(["stop"]));
    }

    /// Anota la pista que sigue a la transicion `seq`; sin fundido, tambien la
    /// pone a continuacion en mpv. `false` si ya suena otra cosa.
    fn set_prepared(&self, seq: u64, next: Prepared) -> bool {
        let mut s = self.shared.lock_safe();
        if s.play_seq != seq || s.latest_seq != seq || s.linking.is_some() {
            return false;
        }
        self.drop_prepared(&mut s);
        if next.fade.is_none() {
            self.send_headers(&next.source.headers);
            self.send_gapless_audio(true);
            self.send(json!(["loadfile", next.source.url, "append"]));
        }
        s.prepared = Some(next);
        true
    }

    fn clear_prepared(&self) {
        self.drop_prepared(&mut self.shared.lock_safe());
    }

    fn drop_prepared(&self, s: &mut IpcShared) {
        if s.prepared.take().is_some_and(|p| p.fade.is_none()) {
            // Quita todo de la lista menos lo que esta sonando.
            self.send(json!(["playlist-clear"]));
            self.send_gapless_audio(false);
        }
    }

    fn send_gapless_audio(&self, linked: bool) {
        let value = gapless_audio(linked, self.eq.lock_safe().normalize);
        self.send(json!(["set_property", "gapless-audio", value]));
    }

    /// Detiene la reproduccion para la transicion `seq`. No hace nada si la
    /// transicion ya es vieja o si su `loadfile` ya se envio.
    fn stop(&self, seq: u64) {
        let mut s = self.shared.lock_safe();
        if seq < s.latest_seq || (seq == s.latest_seq && s.latest_played) {
            return;
        }
        s.latest_seq = seq;
        s.latest_played = false;
        s.play_seq = 0;
        s.file_loaded = false;
        self.drop_prepared(&mut s);
        if s.linking.is_some() {
            self.send_gapless_audio(false);
        }
        s.standby = false;
        s.reset_time();
        self.send(json!(["stop"]));
    }

    fn set_normalize(&self, on: bool) {
        let linked = {
            let s = self.shared.lock_safe();
            s.linking.is_some() || s.prepared.as_ref().is_some_and(|p| p.fade.is_none())
        };
        {
            let mut eq = self.eq.lock_safe();
            if eq.normalize == on {
                return;
            }
            eq.normalize = on;
            self.send_filters(&mut eq);
        }
        self.send_gapless_audio(linked);
    }

    /// Abre la siguiente pista de la lista antes de que acabe la actual.
    fn set_gapless(&self, on: bool) {
        let mut eq = self.eq.lock_safe();
        if eq.gapless != on {
            eq.gapless = on;
            self.send(json!(["set_property", "prefetch-playlist", on]));
        }
    }

    /// Aplica las ganancias del ecualizador. Con el filtro ya en marcha solo
    /// ajusta las bandas que cambian: recrearlo produce un chasquido.
    fn set_equalizer(&self, gains: [i32; 5]) {
        let running = self.shared.lock_safe().file_loaded;
        {
            let mut eq = self.eq.lock_safe();
            let before = std::mem::replace(&mut eq.live, gains);
            if running && eq.property != [0; 5] {
                for (band, gain) in gains.iter().enumerate().filter(|(i, g)| before[*i] != **g) {
                    self.send(json!([
                        "af-command",
                        format!("eq{band}"),
                        "gain",
                        gain.to_string()
                    ]));
                }
                return;
            }
        }
        self.fix_equalizer();
    }

    /// Pasa a la propiedad `af` las ganancias cambiadas en marcha. Se llama
    /// cuando el audio se interrumpe de todos modos.
    fn fix_equalizer(&self) {
        let mut eq = self.eq.lock_safe();
        if eq.property != eq.live {
            self.send_filters(&mut eq);
        }
    }

    fn send_filters(&self, eq: &mut EngineAudio) {
        eq.property = eq.live;
        let af = build_mpv_af(&eq.live, eq.normalize);
        self.send(json!(["set_property", "af", af]));
    }

    fn set_output(&self, wanted: Option<String>) {
        let mut out = self.output.lock_safe();
        out.wanted = wanted;
        if let Some(command) = out.update() {
            self.send(command);
        }
    }

    fn set_pause(&self, paused: bool) {
        self.shared.lock_safe().snap.pause = paused;
        self.send(json!(["set_property", "pause", paused]));
    }

    fn get_pause(&self) -> bool {
        self.shared.lock_safe().snap.pause
    }

    fn get_time_pos(&self) -> f64 {
        self.shared.lock_safe().snap.time_pos.map_or(0.0, |t| t.pos)
    }

    fn get_duration(&self) -> f64 {
        self.shared.lock_safe().snap.duration
    }

    /// `(idle, pausado, core_idle, archivo_cargado, posicion, duracion)` sin E/S.
    fn get_playback_snapshot(&self) -> (bool, bool, bool, bool, Option<TimeSample>, f64) {
        let s = self.shared.lock_safe();
        if s.snap.idle {
            return (true, false, true, false, None, 0.0);
        }
        (
            false,
            s.snap.pause,
            s.snap.core_idle && s.linking.is_none(),
            s.file_loaded,
            s.snap.time_pos,
            s.snap.duration,
        )
    }

    fn set_volume(&self, volume: f64) {
        self.send(json!(["set_property", "volume", volume]));
    }

    fn set_mute(&self, muted: bool) {
        self.send(json!(["set_property", "mute", muted]));
    }

    fn seek_absolute(&self, seconds: f64) {
        let target = seconds.max(0.0);
        let linking = {
            let s = self.shared.lock_safe();
            s.linking
                .is_some()
                .then(|| (s.source.clone(), s.play_seq, s.snap.pause))
        };
        if let Some((source, seq, paused)) = linking {
            // mpv ya esta en la siguiente pista: se vuelve a cargar la actual.
            self.play_url(&source, seq, target);
            if paused {
                self.set_pause(true);
            }
            return;
        }
        {
            let mut s = self.shared.lock_safe();
            let sample = TimeSample::now(target);
            s.snap.time_pos = Some(sample);
            s.seeking = Some(sample);
        }
        self.fix_equalizer();
        self.send(json!(["seek", target, "absolute"]));
    }

    fn shutdown(&self) {
        if self.shut_down.swap(true, Ordering::SeqCst) {
            return;
        }
        self.running.store(false, Ordering::SeqCst);
        // mpv no guarda nada al salir: no hace falta pedirselo y esperar.
        kill_engine(&self.proc);
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(&self.ipc_addr);
            if let Some(dir) = &self.ipc_dir {
                let _ = std::fs::remove_dir(dir);
            }
        }
    }
}

/// Termina el proceso de mpv, si sigue en marcha, y lo recoge.
fn kill_engine(proc: &Mutex<Option<Child>>) {
    if let Some(mut child) = proc.lock_safe().take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Valor de `gapless-audio`. Salvo con una pista enlazada, si se normaliza hay
/// que desactivarlo: mpv daria la cancion por terminada en cuanto el filtro lee
/// su final, unos tres segundos antes de que se oiga.
fn gapless_audio(linked: bool, normalize: bool) -> &'static str {
    match (linked, normalize) {
        (true, _) => "yes",
        (false, true) => "no",
        (false, false) => "weak",
    }
}

/// Arranca mpv y abre su canal de eventos.
fn launch_mpv(
    ipc_addr: &str,
    (volume, muted): (i32, bool),
    audio: &EngineAudio,
) -> Result<(Child, IpcStream)> {
    // El directorio es privado: borrar un socket viejo aqui es seguro.
    #[cfg(unix)]
    let _ = std::fs::remove_file(ipc_addr);

    let mut cmd = Command::new(resolve_tool_bin("mpv"));
    // Sin video, los controles en pantalla de mpv solo gastarian memoria.
    cmd.args(["--no-video", "--no-terminal", "--idle=yes", "--ytdl=no"])
        .arg("--osc=no")
        .arg(format!("--volume={volume}"))
        .arg(format!("--mute={}", if muted { "yes" } else { "no" }))
        .arg(format!(
            "--af={}",
            build_mpv_af(&audio.live, audio.normalize)
        ))
        .arg(format!(
            "--gapless-audio={}",
            gapless_audio(false, audio.normalize)
        ))
        .arg(format!(
            "--prefetch-playlist={}",
            if audio.gapless { "yes" } else { "no" }
        ))
        .arg(format!("--input-ipc-server={ipc_addr}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "linux")]
    child::die_with_app(&mut cmd);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut proc = cmd
        .spawn()
        .context("No se encontro o no se pudo iniciar 'mpv'. Instalalo en tu sistema.")?;
    #[cfg(windows)]
    child::die_with_app(&proc);

    let deadline = Instant::now() + ENGINE_START_TIMEOUT;
    while Instant::now() < deadline {
        if let Ok(events) = IpcStream::connect_event_listener(ipc_addr) {
            return Ok((proc, events));
        }
        if let Ok(Some(_)) = proc.try_wait() {
            break;
        }
        thread::sleep(Duration::from_millis(40));
    }
    // Sin socket no hay forma de controlar mpv: no dejarlo huerfano.
    let _ = proc.kill();
    let _ = proc.wait();
    #[cfg(unix)]
    let _ = std::fs::remove_file(ipc_addr);
    bail!("No se pudo inicializar el socket/pipe IPC de mpv.")
}

/// Atiende los eventos de mpv y lo relanza si se cierra sin que se le pida.
struct Supervisor {
    ipc_addr: String,
    proc: Arc<Mutex<Option<Child>>>,
    running: Arc<AtomicBool>,
    shared: Arc<Mutex<IpcShared>>,
    eq: Arc<Mutex<EngineAudio>>,
    output: Arc<Mutex<OutputState>>,
    jobs: mpsc::Sender<Value>,
    cb: BackendCallbacks,
}

impl Supervisor {
    fn start(&self, audio: &EngineAudio) -> Result<IpcStream> {
        let settings = (self.cb.audio_settings)();
        let (child, events) = launch_mpv(&self.ipc_addr, settings, audio)?;
        *self.proc.lock_safe() = Some(child);
        Ok(events)
    }

    /// Vive en su propio hilo hasta el cierre de la aplicacion.
    fn run(self, mut events: IpcStream) {
        let mut crashes: Vec<Instant> = Vec::new();
        loop {
            self.listen(events);
            if !self.is_running() {
                return;
            }
            kill_engine(&self.proc);
            {
                let mut s = self.shared.lock_safe();
                s.file_loaded = false;
                s.prepared = None;
                s.standby = false;
                s.primed = false;
                s.reset_time();
            }
            crashes.retain(|at| at.elapsed() < Duration::from_secs(60));
            crashes.push(Instant::now());

            events = match self.relaunch() {
                Some(events) => events,
                None => return,
            };
            let paused = self.shared.lock_safe().snap.pause;
            (self.cb.on_lost)(!paused && crashes.len() < ENGINE_MAX_CRASHES);
        }
    }

    /// Lee los eventos de mpv hasta que se cierre su canal.
    fn listen(&self, stream: IpcStream) {
        let (shared, cb) = (&self.shared, &self.cb);
        if let Ok(mut writer) = stream.try_clone() {
            for (id, name) in OBSERVED_PROPS {
                let line = json!({ "command": ["observe_property", id, name] }).to_string() + "\n";
                if writer.write_all(line.as_bytes()).is_err() {
                    return;
                }
            }
        }
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        while self.running.load(Ordering::Relaxed) {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let Some(ev_name) = msg.get("event").and_then(|v| v.as_str()) else {
                continue;
            };
            match ev_name {
                "property-change" => {
                    let data = msg.get("data");
                    if msg.get("name").and_then(Value::as_str) == Some("playback-time")
                        && data.and_then(Value::as_f64).is_some_and(|t| t > 0.0)
                    {
                        // Ya se oye la pista enlazada.
                        self.finish_linking();
                    }
                    if msg.get("name").and_then(Value::as_str) == Some("audio-device-list") {
                        let mut out = self.output.lock_safe();
                        if out.devices_changed(data.map(parse_audio_devices)) {
                            self.reconnect_output_later(out.revision);
                        } else if let Some(command) = out.update() {
                            let _ = self.jobs.send(command);
                        }
                        continue;
                    }
                    let mut s = shared.lock_safe();
                    match msg.get("name").and_then(|v| v.as_str()) {
                        Some("pause") => {
                            s.snap.pause = data.and_then(Value::as_bool).unwrap_or(false)
                        }
                        Some("core-idle") => {
                            s.snap.core_idle = data.and_then(Value::as_bool).unwrap_or(true)
                        }
                        Some("idle-active") => {
                            s.snap.idle = data.and_then(Value::as_bool).unwrap_or(true)
                        }
                        Some("playback-time") if s.linking.is_some() => {}
                        Some("duration") if s.linking.is_some() => {
                            s.linking_duration = data.and_then(Value::as_f64).unwrap_or(0.0)
                        }
                        Some("playback-time") => s.time_changed(data.and_then(Value::as_f64)),
                        Some("duration") => {
                            s.snap.duration = data.and_then(Value::as_f64).unwrap_or(0.0)
                        }
                        _ => {}
                    }
                }
                "start-file" => {
                    let mut s = shared.lock_safe();
                    if s.linking.is_none() {
                        s.file_loaded = false;
                        s.primed = false;
                        s.reset_time();
                    }
                }
                "file-loaded" => {
                    shared.lock_safe().file_loaded = true;
                }
                "playback-restart" => {
                    let seq = {
                        let mut s = shared.lock_safe();
                        s.file_loaded = true;
                        s.primed = true;
                        if s.linking.is_some() {
                            0
                        } else {
                            s.play_seq
                        }
                    };
                    if seq > 0 {
                        (cb.on_playback_restart)(seq);
                    }
                }
                "end-file" => {
                    let reason = msg.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                    // La enlazada acabo antes de oirse: el aviso es para ella.
                    self.finish_linking();
                    let seq = {
                        let mut s = shared.lock_safe();
                        let ended = s.play_seq > 0 && matches!(reason, "eof" | "error");
                        let prepared = if ended { s.prepared.take() } else { None };
                        let appended = prepared.filter(|p| p.fade.is_none());
                        if reason == "eof" && appended.is_some() {
                            s.linking = appended;
                            s.linking_duration = 0.0;
                            continue;
                        }
                        s.file_loaded = false;
                        s.primed = false;
                        if appended.is_some() {
                            // mpv pasaria por su cuenta a la siguiente.
                            self.jobs_gapless(false);
                            let _ = self.jobs.send(json!(["stop"]));
                        }
                        s.play_seq
                    };
                    if seq == 0 {
                        continue;
                    }
                    match reason {
                        "eof" => (cb.on_eof)(seq),
                        "error" => {
                            let detail = msg
                                .get("file_error")
                                .and_then(|v| v.as_str())
                                .unwrap_or("error de reproduccion")
                                .to_string();
                            (cb.on_error)(seq, detail);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    /// La pista enlazada ya se oye: pasa a ser la actual. Si dejo de ser la que
    /// toca, se detiene y se avisa del final como siempre.
    fn finish_linking(&self) {
        let (seq, next) = {
            let s = self.shared.lock_safe();
            match &s.linking {
                Some(next) => (s.play_seq, next.clone()),
                None => return,
            }
        };
        let advanced = (self.cb.on_advance)(seq, &next);
        {
            let mut s = self.shared.lock_safe();
            // Si entretanto se eligio otra cancion, manda esa.
            if s.play_seq != seq || s.linking.is_none() {
                return;
            }
            s.reset_time();
            self.jobs_gapless(false);
            if let Some(new_seq) = advanced {
                s.play_seq = new_seq;
                s.latest_seq = new_seq;
                s.latest_played = true;
                s.source = next.source;
                s.snap.duration = s.linking_duration;
                return;
            }
            s.file_loaded = false;
            let _ = self.jobs.send(json!(["stop"]));
        }
        (self.cb.on_eof)(seq);
    }

    /// Vuelve a la salida elegida si en `OUTPUT_SETTLE` no hubo mas cambios.
    fn reconnect_output_later(&self, revision: u64) {
        let (output, jobs) = (self.output.clone(), self.jobs.clone());
        thread::spawn(move || {
            thread::sleep(OUTPUT_SETTLE);
            let mut out = output.lock_safe();
            if out.revision != revision {
                return;
            }
            if let Some(command) = out.update() {
                let _ = jobs.send(command);
            }
        });
    }

    fn jobs_gapless(&self, linked: bool) {
        let value = gapless_audio(linked, self.eq.lock_safe().normalize);
        let _ = self
            .jobs
            .send(json!(["set_property", "gapless-audio", value]));
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Insiste hasta que mpv arranque, cada vez mas espaciado. `None` si la
    /// aplicacion se cierra mientras tanto.
    fn relaunch(&self) -> Option<IpcStream> {
        let mut wait = Duration::from_millis(500);
        loop {
            let audio = {
                let mut eq = self.eq.lock_safe();
                eq.property = eq.live;
                *eq
            };
            {
                // El proceso nuevo empieza en la salida predeterminada.
                let mut out = self.output.lock_safe();
                out.available = None;
                out.applied = None;
            }
            let settings = (self.cb.audio_settings)();
            if let Ok((child, events)) = launch_mpv(&self.ipc_addr, settings, &audio) {
                *self.proc.lock_safe() = Some(child);
                if self.is_running() {
                    return Some(events);
                }
                // El cierre no llego a ver este proceso.
                kill_engine(&self.proc);
                return None;
            }
            (self.cb.on_lost)(false);
            let until = Instant::now() + wait;
            while Instant::now() < until {
                if !self.is_running() {
                    return None;
                }
                thread::sleep(Duration::from_millis(100));
            }
            wait = (wait * 2).min(ENGINE_RETRY_MAX);
        }
    }
}

/// De donde sale el audio de la siguiente pista: archivo o stream resuelto.
#[derive(Debug, Clone, Default)]
pub struct NextSource {
    pub url: String,
    pub headers: HashMap<String, String>,
}

#[derive(Default)]
struct DeckSlots {
    engines: [Option<Arc<IpcMpvBackend>>; 2],
    active: usize,
    closed: bool,
}

#[derive(Default)]
struct FadeState {
    id: u64,
    running: bool,
}

/// Motores de audio. Uno lleva la reproduccion; el otro solo existe con el
/// fundido cruzado activado, para que dos pistas suenen a la vez.
///
/// `slots` no se retiene mientras se toma otro bloqueo.
#[derive(Default)]
struct Decks {
    slots: Mutex<DeckSlots>,
    fade: Mutex<FadeState>,
    /// Serializa la preparacion de la siguiente pista.
    preparing: Mutex<()>,
}

impl DeckSlots {
    fn active_engine(&self) -> Option<Arc<IpcMpvBackend>> {
        self.engines[self.active].clone()
    }
}

impl Decks {
    fn active_slot(&self) -> usize {
        self.slots.lock_safe().active
    }

    fn other(&self) -> Option<Arc<IpcMpvBackend>> {
        let s = self.slots.lock_safe();
        s.engines[1 - s.active].clone()
    }

    fn all(&self) -> Vec<Arc<IpcMpvBackend>> {
        let s = self.slots.lock_safe();
        s.engines.iter().flatten().cloned().collect()
    }

    fn swap(&self) {
        let mut s = self.slots.lock_safe();
        s.active = 1 - s.active;
    }

    /// Cierra el motor que no lleva la reproduccion, si lo hay.
    fn drop_other(&self) {
        let engine = {
            let mut s = self.slots.lock_safe();
            let other = 1 - s.active;
            s.engines[other].take()
        };
        if let Some(engine) = engine {
            engine.shutdown();
        }
    }

    fn shutdown(&self) {
        let engines = {
            let mut s = self.slots.lock_safe();
            s.closed = true;
            s.engines.clone()
        };
        {
            let mut fade = self.fade.lock_safe();
            fade.id += 1;
            fade.running = false;
        }
        for engine in engines.iter().flatten() {
            engine.shutdown();
        }
    }
}

struct PlayerInner {
    /// Segundos de fundido cruzado; 0 lo desactiva.
    crossfade: f64,
    gapless: bool,
    queue_items: Vec<QueueItem>,
    unshuffled_context: Vec<Track>,
    recent_history: VecDeque<Track>,
    current_index: Option<usize>,
    current_track: Option<Arc<Track>>,
    shuffle: bool,
    loop_mode: LoopMode,
    volume: i32,
    muted: bool,
    eq_gains: [i32; 5],
    eq_preset_name: String,
    play_seq_counter: u64,
    active_play_seq: u64,
    last_eof_dispatched_seq: u64,
    loading_stream: bool,
    pending_resume_sec: Option<f64>,
    clock_pos: f64,
    clock_mono: Instant,
    clock_dur: f64,
    clock_playing: bool,
    /// Ultimo aviso de posicion ya incorporado al reloj.
    clock_sample: Option<Instant>,
    /// Segundos efectivamente reproducidos de la pista actual (sin pausas
    /// ni saltos), acumulados hasta `listen_since`.
    listen_accum: f64,
    listen_since: Option<Instant>,
}

/// Corrige el reloj con una posicion nueva de mpv. Los desvios pequenos se
/// absorben poco a poco y sin retroceder respecto a lo ya mostrado.
fn sync_clock(shown: f64, predicted: f64, target: f64) -> f64 {
    let error = target - predicted;
    if error.abs() > CLOCK_SNAP {
        target
    } else {
        (predicted + error * 0.2).max(shown)
    }
}

impl PlayerInner {
    /// Indice de la pista actual, si hay una y sigue dentro de la cola.
    fn playing_index(&self) -> Option<usize> {
        self.current_track.as_ref()?;
        self.current_index.filter(|i| *i < self.queue_items.len())
    }

    /// Deja la pista que sonaba en pausa donde iba, lista para reanudar.
    /// `false` si no habia ninguna o aun no habia empezado a cargarse.
    fn park_for_resume(&mut self) -> bool {
        let seq = self.active_play_seq;
        if self.current_track.is_none()
            || self.loading_stream
            || seq == 0
            || self.last_eof_dispatched_seq == seq
        {
            return false;
        }
        self.pending_resume_sec = Some(self.clock_pos);
        self.active_play_seq = 0;
        self.set_clock_playing(false);
        true
    }

    /// Avanza el reloj hasta ahora y devuelve la posicion. Entre avisos de mpv
    /// (unos diez por segundo) interpola.
    fn advance_clock(&mut self, sample: TimeSample, playing: bool, duration: f64) -> f64 {
        let now = Instant::now();
        let mut pos = self.clock_pos;
        if self.clock_playing {
            pos += now.duration_since(self.clock_mono).as_secs_f64();
        }
        if self.clock_sample != Some(sample.at) {
            self.clock_sample = Some(sample.at);
            let since = if playing {
                now.duration_since(sample.at).as_secs_f64()
            } else {
                0.0
            };
            pos = sync_clock(self.clock_pos, pos, sample.pos + since);
        }
        if duration > 0.0 {
            pos = pos.min(duration);
        }
        self.clock_pos = pos;
        self.clock_mono = now;
        pos
    }

    /// Cambia el estado del reloj acumulando el tiempo realmente escuchado.
    fn set_clock_playing(&mut self, playing: bool) {
        let now = Instant::now();
        if let Some(since) = self.listen_since.take() {
            self.listen_accum += now.duration_since(since).as_secs_f64();
        }
        if playing {
            self.listen_since = Some(now);
        }
        self.clock_playing = playing;
    }

    /// Pista que seguira a la actual sin intervencion del usuario. `None` si no
    /// se puede saber aun: al repetir la cola en aleatorio se vuelve a barajar.
    fn upcoming(&self) -> Option<&Track> {
        if self.loop_mode == LoopMode::One {
            if let Some(cur) = self.current_track.as_deref() {
                return Some(cur);
            }
        }
        let next = self.current_index.map_or(0, |i| i + 1);
        if let Some(item) = self.queue_items.get(next) {
            return Some(&item.track);
        }
        let reshuffles = self.shuffle && self.queue_items.len() > 1;
        if self.loop_mode == LoopMode::Queue && !reshuffles {
            return self.queue_items.first().map(|i| &i.track);
        }
        None
    }

    /// `seq` es lo que suena y sigue pudiendo enlazarse con otra pista.
    fn is_live(&self, seq: u64) -> bool {
        seq > 0
            && seq == self.active_play_seq
            && !self.loading_stream
            && self.last_eof_dispatched_seq != seq
    }

    /// Pasa a `next`, que ya esta sonando. `tail` son los segundos de la pista
    /// anterior que aun se oiran bajo el fundido. `None` si ya no es la que toca.
    fn advance_to(&mut self, next: &Track, tail: f64) -> Option<(u64, PlayerEvent)> {
        if self.upcoming()?.youtube_id != next.youtube_id {
            return None;
        }
        let duration = self.clock_dur;
        let mut played = self.listened() + tail;
        if duration > 0.0 {
            played = played.min(duration);
        }
        if !(self.loop_mode == LoopMode::One && self.current_track.is_some()) {
            let following = self.current_index.map_or(0, |i| i + 1);
            self.current_index = Some(if following < self.queue_items.len() {
                following
            } else {
                0
            });
        }
        self.play_seq_counter += 1;
        let seq = self.play_seq_counter;
        AudioPlayer::arm_playback_unlocked(self, seq, next, 0.0, next.duracion as f64);
        self.clock_sample = None;
        self.set_clock_playing(true);
        self.reset_listen();
        let event = PlayerEvent::TrackAdvanced {
            track: Box::new(next.clone()),
            played,
            duration,
        };
        Some((seq, event))
    }

    /// Segundos reproducidos de la pista actual.
    fn listened(&self) -> f64 {
        self.listen_accum
            + self
                .listen_since
                .map_or(0.0, |since| since.elapsed().as_secs_f64())
    }

    fn reset_listen(&mut self) {
        self.listen_accum = 0.0;
        self.listen_since = self.clock_playing.then(Instant::now);
    }
}

pub struct AudioPlayer {
    inner: Arc<Mutex<PlayerInner>>,
    decks: Arc<Decks>,
    on_event: EventCallback,
}

/// Espera al momento de fundir la transicion `seq` con la pista preparada.
/// Termina sin hacer nada si se descarta o si suena otra cosa.
fn watch_crossfade(
    inner: &Arc<Mutex<PlayerInner>>,
    decks: &Arc<Decks>,
    engine: &IpcMpvBackend,
    on_event: &EventCallback,
    seq: u64,
) {
    while engine.running.load(Ordering::Relaxed) {
        let due = {
            let s = engine.shared.lock_safe();
            if s.play_seq != seq || s.prepared.is_none() {
                return;
            }
            s.due_fade()
        };
        if let Some(event) = due.and_then(|left| start_crossfade(inner, decks, seq, left)) {
            on_event(event);
            return;
        }
        thread::sleep(FADE_WATCH);
    }
}

/// Empieza el fundido hacia la pista que espera en el otro motor. Si aun no
/// tiene audio listo no hace nada: hay que volver a intentarlo.
fn start_crossfade(
    inner: &Arc<Mutex<PlayerInner>>,
    decks: &Arc<Decks>,
    seq: u64,
    left: f64,
) -> Option<PlayerEvent> {
    let event = {
        // Con este bloqueo tomado no puede empezar otro cambio de cancion.
        let mut g = inner.lock_safe();
        let next = decks.other()?;
        if !g.is_live(seq) || !next.standby_ready() {
            return None;
        }
        let current = decks.slots.lock_safe().active_engine()?;
        let prepared = current.shared.lock_safe().prepared.clone()?;
        let (new_seq, event) = g.advance_to(&prepared.track, left)?;
        current.release_tail();
        next.start_standby(new_seq);
        decks.swap();
        let id = {
            let mut fade = decks.fade.lock_safe();
            fade.id += 1;
            fade.running = true;
            fade.id
        };
        let (fade_inner, fade_decks) = (inner.clone(), decks.clone());
        let (from, to) = (current.clone(), next.clone());
        let spawned = thread::Builder::new()
            .name("crossfade".into())
            .spawn(move || run_fade(&fade_inner, &fade_decks, (&from, &to), id, left));
        if spawned.is_err() {
            // Sin hilo no hay fundido: se corta de una a otra.
            decks.fade.lock_safe().running = false;
            next.set_volume(f64::from(g.volume));
            current.unload();
        }
        event
    };
    Some(event)
}

/// Baja una pista mientras sube la otra, hasta acabar o ser interrumpido.
fn run_fade(
    inner: &Mutex<PlayerInner>,
    decks: &Decks,
    (from, to): (&IpcMpvBackend, &IpcMpvBackend),
    id: u64,
    length: f64,
) {
    let started = Instant::now();
    loop {
        let t = started.elapsed().as_secs_f64() / length;
        let volume = f64::from(inner.lock_safe().volume);
        {
            let mut fade = decks.fade.lock_safe();
            if fade.id != id {
                return;
            }
            let (out, into) = fade_factors(t);
            to.set_volume(volume * into);
            if t >= 1.0 {
                fade.running = false;
                from.unload();
                return;
            }
            from.set_volume(volume * out);
        }
        thread::sleep(FADE_STEP);
    }
}

impl AudioPlayer {
    pub fn new(on_event: EventCallback) -> Result<Self> {
        let inner = Arc::new(Mutex::new(PlayerInner {
            crossfade: 0.0,
            gapless: false,
            queue_items: Vec::new(),
            unshuffled_context: Vec::new(),
            recent_history: VecDeque::with_capacity(15),
            current_index: None,
            current_track: None,
            shuffle: false,
            loop_mode: LoopMode::Off,
            volume: 75,
            muted: false,
            eq_gains: [0, 0, 0, 0, 0],
            eq_preset_name: "Plano".to_string(),
            play_seq_counter: 0,
            active_play_seq: 0,
            last_eof_dispatched_seq: 0,
            loading_stream: false,
            pending_resume_sec: None,
            clock_pos: 0.0,
            clock_mono: Instant::now(),
            clock_dur: 0.0,
            clock_playing: false,
            clock_sample: None,
            listen_accum: 0.0,
            listen_since: None,
        }));

        let decks = Arc::<Decks>::default();
        let engine = IpcMpvBackend::new(
            0,
            EngineAudio::default(),
            Self::callbacks(0, &inner, &decks, &on_event),
        )?;
        decks.slots.lock_safe().engines[0] = Some(Arc::new(engine));
        Ok(Self {
            inner,
            decks,
            on_event,
        })
    }

    /// Reacciones a los avisos del motor `slot`.
    fn callbacks(
        slot: usize,
        inner: &Arc<Mutex<PlayerInner>>,
        decks: &Arc<Decks>,
        on_event: &EventCallback,
    ) -> BackendCallbacks {
        let eof_inner = inner.clone();
        let eof_event = on_event.clone();
        let eof_cb = Arc::new(move |seq: u64| {
            let should_fire = {
                let mut g = eof_inner.lock_safe();
                if g.loading_stream
                    || g.active_play_seq == 0
                    || (seq > 0 && seq != g.active_play_seq)
                    || g.last_eof_dispatched_seq == g.active_play_seq
                {
                    false
                } else {
                    g.last_eof_dispatched_seq = g.active_play_seq;
                    g.set_clock_playing(false);
                    g.clock_mono = Instant::now();
                    true
                }
            };
            if should_fire {
                eof_event(PlayerEvent::TrackFinished);
            }
        });

        let err_inner = inner.clone();
        let err_event = on_event.clone();
        let error_cb = Arc::new(move |seq: u64, message: String| {
            let failed = {
                let mut g = err_inner.lock_safe();
                if g.loading_stream
                    || g.active_play_seq == 0
                    || seq != g.active_play_seq
                    || g.last_eof_dispatched_seq == seq
                {
                    None
                } else {
                    g.last_eof_dispatched_seq = seq;
                    g.set_clock_playing(false);
                    g.clock_mono = Instant::now();
                    g.current_track.as_deref().cloned()
                }
            };
            if let Some(track) = failed {
                err_event(PlayerEvent::PlaybackError {
                    track: Box::new(track),
                    message,
                });
            }
        });

        let lost_inner = inner.clone();
        let lost_decks = decks.clone();
        let lost_event = on_event.clone();
        let on_lost = Arc::new(move |resume: bool| {
            // El otro motor no lleva la reproduccion: con relanzarlo basta.
            if lost_decks.active_slot() == slot && lost_inner.lock_safe().park_for_resume() {
                lost_event(PlayerEvent::EngineLost { resume });
            }
        });

        let settings_inner = inner.clone();
        let audio_settings = Arc::new(move || {
            let g = settings_inner.lock_safe();
            (g.volume, g.muted)
        });

        let restart_inner = inner.clone();
        let restart_cb = Arc::new(move |seq: u64| {
            let mut g = restart_inner.lock_safe();
            if g.loading_stream || (seq > 0 && seq != g.active_play_seq) {
                return;
            }
            if g.current_track.is_some() {
                if !g.clock_playing {
                    g.set_clock_playing(true);
                }
                g.clock_mono = Instant::now();
            }
        });

        let advance_inner = inner.clone();
        let advance_event = on_event.clone();
        let on_advance = Arc::new(move |seq: u64, next: &Prepared| {
            let (new_seq, event) = {
                let mut g = advance_inner.lock_safe();
                if !g.is_live(seq) {
                    return None;
                }
                g.advance_to(&next.track, 0.0)?
            };
            advance_event(event);
            Some(new_seq)
        });

        BackendCallbacks {
            on_eof: eof_cb,
            on_playback_restart: restart_cb,
            on_error: error_cb,
            on_lost,
            audio_settings,
            on_advance,
        }
    }

    /// Motor que lleva la reproduccion.
    fn backend(&self) -> Arc<IpcMpvBackend> {
        self.decks
            .slots
            .lock_safe()
            .active_engine()
            .expect("siempre hay un motor activo")
    }

    /// El otro motor, arrancandolo si hace falta. Puede tardar.
    fn ensure_other_deck(&self) -> Result<Arc<IpcMpvBackend>> {
        if let Some(engine) = self.decks.other() {
            return Ok(engine);
        }
        let slot = 1 - self.decks.active_slot();
        let audio = *self.backend().eq.lock_safe();
        let callbacks = Self::callbacks(slot, &self.inner, &self.decks, &self.on_event);
        let engine = Arc::new(IpcMpvBackend::new(slot, audio, callbacks)?);
        let closed = {
            let mut s = self.decks.slots.lock_safe();
            if !s.closed {
                s.engines[slot] = Some(engine.clone());
            }
            s.closed
        };
        if closed {
            engine.shutdown();
            bail!("El reproductor se esta cerrando.");
        }
        let wanted = self.backend().output.lock_safe().wanted.clone();
        engine.set_output(wanted);
        // Por si cambiaron mientras arrancaba.
        let audio = *self.backend().eq.lock_safe();
        engine.set_normalize(audio.normalize);
        engine.set_equalizer(audio.live);
        Ok(engine)
    }

    /// Corta el fundido en curso, si lo hay, y vacia el otro motor.
    fn end_fade(&self) {
        let volume = f64::from(self.inner.lock_safe().volume);
        {
            let mut fade = self.decks.fade.lock_safe();
            fade.id += 1;
            if std::mem::take(&mut fade.running) {
                self.backend().set_volume(volume);
            }
        }
        if let Some(other) = self.decks.other() {
            other.unload();
        }
    }

    /// Salidas de audio conectadas.
    pub fn audio_devices(&self) -> Vec<AudioDevice> {
        let backend = self.backend();
        let out = backend.output.lock_safe();
        out.available.clone().unwrap_or_default()
    }

    /// Elige la salida de audio por su identificador; `None` es la
    /// predeterminada del sistema.
    pub fn set_audio_device(&self, name: Option<&str>) {
        for engine in self.decks.all() {
            engine.set_output(name.map(str::to_string));
        }
    }

    /// Iguala el volumen de todas las canciones.
    pub fn set_normalize(&self, on: bool) {
        for engine in self.decks.all() {
            engine.set_normalize(on);
        }
    }

    /// Como se enlazan las pistas. El fundido, si lo hay, manda sobre `gapless`.
    pub fn set_transitions(&self, crossfade_secs: u8, gapless: bool) {
        let crossfade = f64::from(crossfade_secs.min(CROSSFADE_MAX));
        let gapless = gapless && crossfade == 0.0;
        {
            let mut g = self.inner.lock_safe();
            if g.crossfade == crossfade && g.gapless == gapless {
                return;
            }
            g.crossfade = crossfade;
            g.gapless = gapless;
        }
        self.cancel_next();
        for engine in self.decks.all() {
            engine.set_gapless(gapless);
        }
        if crossfade == 0.0 {
            self.end_fade();
            self.decks.drop_other();
        }
    }

    /// Pista que sonara al acabar la actual, si ya se sabe.
    pub fn upcoming_track(&self) -> Option<Track> {
        self.inner.lock_safe().upcoming().cloned()
    }

    /// Descarta la siguiente pista preparada.
    pub fn cancel_next(&self) {
        self.backend().clear_prepared();
        if !self.decks.fade.lock_safe().running {
            if let Some(other) = self.decks.other() {
                other.unload();
            }
        }
    }

    /// Deja lista la siguiente pista para enlazarla con la actual, segun lo
    /// elegido en `set_transitions`. Puede arrancar otro motor: no debe llamarse
    /// desde el hilo de la interfaz. `false` si ya no es la que toca.
    pub fn prepare_next(&self, track: &Track, source: &NextSource) -> Result<bool> {
        let _turn = self.decks.preparing.lock_safe();
        let fades = {
            let g = self.inner.lock_safe();
            if !g.gapless && g.crossfade == 0.0 {
                return Ok(false);
            }
            g.crossfade > 0.0
        };
        // Un fundido en curso ocupa los dos motores.
        while self.decks.fade.lock_safe().running {
            thread::sleep(Duration::from_millis(100));
        }
        self.backend().clear_prepared();
        let other = if fades {
            let engine = self.ensure_other_deck()?;
            engine.load_standby(source);
            Some(engine)
        } else {
            None
        };

        let g = self.inner.lock_safe();
        let seq = g.active_play_seq;
        let wanted = g.is_live(seq)
            && fades == (g.crossfade > 0.0)
            && (fades || g.gapless)
            && g.upcoming()
                .is_some_and(|t| t.youtube_id == track.youtube_id);
        let next = Prepared {
            track: track.clone(),
            fade: fades.then(|| fade_length(g.crossfade, g.clock_dur, track.duracion as f64)),
            source: source.clone(),
        };
        let current = self.backend();
        let ready = wanted && current.set_prepared(seq, next);
        let disabled = g.crossfade == 0.0;
        drop(g);
        if let Some(engine) = other.filter(|_| !ready) {
            engine.unload();
            if disabled {
                self.decks.drop_other();
            }
        }
        if ready && fades {
            let (inner, decks) = (self.inner.clone(), self.decks.clone());
            let on_event = self.on_event.clone();
            thread::Builder::new()
                .name("crossfade-wait".into())
                .spawn(move || watch_crossfade(&inner, &decks, &current, &on_event, seq))
                .context("No se pudo preparar el fundido")?;
        }
        Ok(ready)
    }

    fn record_history_unlocked(inner: &mut PlayerInner, track: &Track) {
        inner
            .recent_history
            .retain(|t| t.youtube_id != track.youtube_id);
        if inner.recent_history.len() >= 15 {
            inner.recent_history.pop_front();
        }
        inner.recent_history.push_back(track.clone());
    }

    pub fn queue_len(&self) -> usize {
        self.inner.lock_safe().queue_items.len()
    }

    /// Segundos realmente escuchados de la pista actual desde que empezo a
    /// sonar (descuenta pausas y saltos con la barra).
    pub fn played_seconds(&self) -> f64 {
        self.inner.lock_safe().listened()
    }

    pub fn queue(&self) -> Vec<Track> {
        self.inner
            .lock_safe()
            .queue_items
            .iter()
            .map(|i| i.track.clone())
            .collect()
    }

    /// Estado completo para guardar la sesion, leido con un solo bloqueo.
    pub fn session_state(&self, auto_radio: bool, offline_mode: bool) -> SessionState {
        let g = self.inner.lock_safe();
        let mut pos = 0.0;
        if g.current_track.is_some() {
            pos = g.clock_pos;
            if g.clock_playing {
                pos += g.clock_mono.elapsed().as_secs_f64();
                if g.clock_dur > 0.0 {
                    pos = pos.min(g.clock_dur);
                }
            }
        }
        SessionState {
            queue: g
                .queue_items
                .iter()
                .map(|i| SessionTrackEntry::from_track(&i.track, Some(i.source.as_str())))
                .collect(),
            unshuffled_context: g
                .unshuffled_context
                .iter()
                .map(|t| SessionTrackEntry::from_track(t, None))
                .collect(),
            current_index: g.current_index.map_or(-1, |i| i as i64),
            position_sec: pos.max(0.0),
            volume: g.volume,
            muted: g.muted,
            shuffle: g.shuffle,
            loop_mode: g.loop_mode.as_str().to_string(),
            auto_radio,
            offline_mode,
            eq_gains: g.eq_gains.to_vec(),
            eq_preset: g.eq_preset_name.clone(),
        }
    }

    pub fn last_in_queue(&self) -> Option<Track> {
        self.inner
            .lock_safe()
            .queue_items
            .last()
            .map(|i| i.track.clone())
    }

    /// Origen de los elementos de la cola en `range`, sin clonar las pistas.
    pub fn queue_sources(&self, range: std::ops::Range<usize>) -> Vec<QueueSource> {
        let g = self.inner.lock_safe();
        g.queue_items
            .iter()
            .skip(range.start)
            .take(range.len())
            .map(|i| i.source)
            .collect()
    }

    pub fn recent_history(&self) -> Vec<Track> {
        self.inner
            .lock_safe()
            .recent_history
            .iter()
            .cloned()
            .collect()
    }

    pub fn current_index(&self) -> Option<usize> {
        self.inner.lock_safe().current_index
    }

    pub fn current_track(&self) -> Option<Track> {
        self.inner.lock_safe().current_track.as_deref().cloned()
    }

    pub fn loop_mode(&self) -> LoopMode {
        self.inner.lock_safe().loop_mode
    }

    pub fn eq_gains(&self) -> [i32; 5] {
        self.inner.lock_safe().eq_gains
    }

    pub fn eq_preset_name(&self) -> String {
        self.inner.lock_safe().eq_preset_name.clone()
    }

    pub fn has_pending_resume(&self) -> bool {
        let g = self.inner.lock_safe();
        g.pending_resume_sec.is_some() && g.current_track.is_some()
    }

    pub fn consume_pending_resume(&self) -> f64 {
        let mut g = self.inner.lock_safe();
        g.pending_resume_sec.take().unwrap_or(0.0).max(0.0)
    }

    pub fn set_volume_and_mute(&self, volume: i32, muted: bool) {
        let clamped = volume.clamp(0, 100);
        {
            let mut g = self.inner.lock_safe();
            g.volume = clamped;
            g.muted = muted;
        }
        // Durante un fundido, el volumen nuevo lo aplica el propio fundido.
        let fade = self.decks.fade.lock_safe();
        for engine in self.decks.all() {
            if !fade.running {
                engine.set_volume(f64::from(clamped));
            }
            engine.set_mute(muted);
        }
    }

    pub fn set_shuffle_and_loop(&self, shuffle: bool, loop_mode: LoopMode) {
        let mut g = self.inner.lock_safe();
        g.shuffle = shuffle;
        g.loop_mode = loop_mode;
    }

    pub fn restore_session_queue(
        &self,
        items: Vec<QueueItem>,
        current_index: usize,
        unshuffled_context: Vec<Track>,
        position_sec: f64,
    ) -> Option<Track> {
        let mut g = self.inner.lock_safe();
        if items.is_empty() {
            return None;
        }
        let idx = current_index.min(items.len() - 1);
        let chosen = items[idx].track.clone();
        let dur = chosen.duracion as f64;
        let mut pos = position_sec.max(0.0);
        if dur > 0.0 && pos >= (dur - 2.0).max(0.0) {
            pos = 0.0;
        }
        g.unshuffled_context = if unshuffled_context.is_empty() {
            items
                .iter()
                .filter(|i| i.source == QueueSource::Context)
                .map(|i| i.track.clone())
                .collect()
        } else {
            unshuffled_context
        };
        g.queue_items = items;
        g.current_index = Some(idx);
        g.current_track = Some(Arc::new(chosen.clone()));
        g.loading_stream = false;
        g.active_play_seq = 0;
        g.clock_pos = pos;
        g.clock_dur = dur;
        g.set_clock_playing(false);
        g.reset_listen();
        g.clock_mono = Instant::now();
        g.pending_resume_sec = Some(pos);
        Self::record_history_unlocked(&mut g, &chosen);
        Some(chosen)
    }

    pub fn non_radio_remaining(&self) -> usize {
        let g = self.inner.lock_safe();
        let Some(idx) = g.current_index else {
            return 0;
        };
        g.queue_items
            .iter()
            .skip(idx + 1)
            .filter(|i| i.source != QueueSource::Radio)
            .count()
    }

    pub fn radio_remaining(&self) -> usize {
        let g = self.inner.lock_safe();
        let Some(idx) = g.current_index else {
            return 0;
        };
        g.queue_items
            .iter()
            .skip(idx + 1)
            .filter(|i| i.source == QueueSource::Radio)
            .count()
    }

    pub fn set_eq_gains(&self, gains: [i32; 5], preset_name: &str) -> [i32; 5] {
        let clamped = gains.map(|g| g.clamp(EQ_MIN_DB, EQ_MAX_DB));
        {
            let mut g = self.inner.lock_safe();
            g.eq_gains = clamped;
            g.eq_preset_name = preset_name.to_string();
        }
        for engine in self.decks.all() {
            engine.set_equalizer(clamped);
        }
        clamped
    }

    pub fn apply_eq_preset(&self, preset_name: &str) -> [i32; 5] {
        let (name, vals) = EQ_PRESETS
            .iter()
            .find(|(n, _)| *n == preset_name)
            .copied()
            .unwrap_or(EQ_PRESETS[0]);
        self.set_eq_gains(vals, name)
    }

    pub fn start_single_track(&self, track: Track) -> Track {
        let mut g = self.inner.lock_safe();
        g.queue_items = vec![QueueItem {
            track: track.clone(),
            source: QueueSource::Context,
        }];
        g.unshuffled_context = vec![track.clone()];
        g.current_index = Some(0);
        g.current_track = Some(Arc::new(track.clone()));
        Self::record_history_unlocked(&mut g, &track);
        track
    }

    pub fn select_queue_index(&self, index: usize) -> Option<Track> {
        let mut g = self.inner.lock_safe();
        let chosen = g.queue_items.get(index)?.track.clone();
        g.current_index = Some(index);
        g.current_track = Some(Arc::new(chosen.clone()));
        Self::record_history_unlocked(&mut g, &chosen);
        Some(chosen)
    }

    pub fn set_queue_and_select(&self, tracks: Vec<Track>, start_index: usize) -> Option<Track> {
        if tracks.is_empty() {
            self.clear_queue();
            return None;
        }
        let mut g = self.inner.lock_safe();
        let idx = start_index.min(tracks.len() - 1);
        let chosen = tracks[idx].clone();
        g.unshuffled_context = tracks.clone();
        if g.shuffle && tracks.len() > 1 {
            let mut rest: Vec<Track> = tracks
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != idx)
                .map(|(_, t)| t.clone())
                .collect();
            rest.shuffle(&mut rand::rng());
            let mut items = Vec::with_capacity(tracks.len());
            items.push(QueueItem {
                track: chosen.clone(),
                source: QueueSource::Context,
            });
            for t in rest {
                items.push(QueueItem {
                    track: t,
                    source: QueueSource::Context,
                });
            }
            g.queue_items = items;
            g.current_index = Some(0);
        } else {
            g.queue_items = tracks
                .into_iter()
                .map(|t| QueueItem {
                    track: t,
                    source: QueueSource::Context,
                })
                .collect();
            g.current_index = Some(idx);
        }
        g.current_track = Some(Arc::new(chosen.clone()));
        Self::record_history_unlocked(&mut g, &chosen);
        Some(chosen)
    }

    pub fn enqueue_user(&self, track: Track) -> (usize, bool) {
        let mut g = self.inner.lock_safe();
        let Some(cur_idx) = g.playing_index() else {
            if g.queue_items.is_empty() {
                g.queue_items = vec![QueueItem {
                    track: track.clone(),
                    source: QueueSource::Context,
                }];
                g.unshuffled_context = vec![track.clone()];
                g.current_index = Some(0);
            } else {
                g.queue_items.push(QueueItem {
                    track: track.clone(),
                    source: QueueSource::Context,
                });
                g.unshuffled_context.push(track.clone());
                g.current_index = Some(g.queue_items.len() - 1);
            }
            g.current_track = Some(Arc::new(track.clone()));
            Self::record_history_unlocked(&mut g, &track);
            return (0, true);
        };

        let mut idx_counter = 0usize;
        g.queue_items.retain(|item| {
            let keep = !(idx_counter > cur_idx
                && item.source == QueueSource::Radio
                && item.track.youtube_id == track.youtube_id);
            idx_counter += 1;
            keep
        });

        let mut insert_at = cur_idx + 1;
        while insert_at < g.queue_items.len()
            && g.queue_items[insert_at].source == QueueSource::User
        {
            insert_at += 1;
        }
        g.queue_items.insert(
            insert_at,
            QueueItem {
                track,
                source: QueueSource::User,
            },
        );
        (insert_at - cur_idx, false)
    }

    pub fn enqueue_radio(&self, tracks: &[Track]) -> usize {
        let mut g = self.inner.lock_safe();
        let mut existing: std::collections::HashSet<String> = g
            .queue_items
            .iter()
            .map(|i| i.track.youtube_id.clone())
            .collect();
        if let Some(cur) = &g.current_track {
            existing.insert(cur.youtube_id.clone());
        }
        let mut added = 0;
        for tr in tracks {
            if existing.contains(&tr.youtube_id) {
                continue;
            }
            existing.insert(tr.youtube_id.clone());
            g.queue_items.push(QueueItem {
                track: tr.clone(),
                source: QueueSource::Radio,
            });
            added += 1;
        }
        added
    }

    /// Abre una transicion que solo detiene la reproduccion.
    fn begin_stop_unlocked(inner: &mut PlayerInner) -> u64 {
        inner.play_seq_counter += 1;
        inner.active_play_seq = 0;
        inner.loading_stream = false;
        inner.set_clock_playing(false);
        inner.clock_mono = Instant::now();
        inner.play_seq_counter
    }

    /// Detiene el audio conservando la cola y la pista actual; al pulsar
    /// reproducir se retoma desde `resume_at_sec`.
    pub fn stop_with_resume(&self, resume_at_sec: f64) {
        let seq = {
            let mut g = self.inner.lock_safe();
            if g.current_track.is_some() {
                g.pending_resume_sec = Some(resume_at_sec.max(0.0));
                g.clock_pos = resume_at_sec.max(0.0);
            }
            Self::begin_stop_unlocked(&mut g)
        };
        self.end_fade();
        self.backend().stop(seq);
    }

    pub fn clear_queue(&self) {
        let seq = {
            let mut g = self.inner.lock_safe();
            g.queue_items.clear();
            g.unshuffled_context.clear();
            g.current_index = None;
            g.current_track = None;
            g.clock_pos = 0.0;
            g.clock_dur = 0.0;
            Self::begin_stop_unlocked(&mut g)
        };
        self.end_fade();
        self.backend().stop(seq);
    }

    pub fn remove_from_queue(&self, index: usize) -> (bool, Option<Track>) {
        let mut stop_seq = None;
        let res = {
            let mut g = self.inner.lock_safe();
            if index >= g.queue_items.len() {
                return (false, None);
            }
            let removed = g.queue_items.remove(index);
            if removed.source == QueueSource::Context {
                if let Some(pos) = g
                    .unshuffled_context
                    .iter()
                    .position(|t| t.youtube_id == removed.track.youtube_id)
                {
                    g.unshuffled_context.remove(pos);
                }
            }

            let Some(cur_idx) = g.current_index else {
                return (false, None);
            };
            if index < cur_idx {
                g.current_index = Some(cur_idx - 1);
                (false, None)
            } else if index == cur_idx {
                stop_seq = Some(Self::begin_stop_unlocked(&mut g));
                if index < g.queue_items.len() {
                    let nxt = g.queue_items[index].track.clone();
                    g.current_index = Some(index);
                    g.current_track = Some(Arc::new(nxt.clone()));
                    Self::record_history_unlocked(&mut g, &nxt);
                    (true, Some(nxt))
                } else {
                    g.current_index = g.queue_items.len().checked_sub(1);
                    g.current_track = None;
                    (true, None)
                }
            } else {
                (false, None)
            }
        };
        if let Some(seq) = stop_seq {
            self.end_fade();
            self.backend().stop(seq);
        }
        res
    }

    pub fn peek_next_track(&self, manual: bool) -> Option<Track> {
        let g = self.inner.lock_safe();
        if g.queue_items.is_empty() {
            return None;
        }
        if !manual && g.loop_mode == LoopMode::One {
            if let Some(cur) = &g.current_track {
                return Some(Track::clone(cur));
            }
        }
        let next_idx = g.current_index.map(|i| i + 1).unwrap_or(0);
        if next_idx < g.queue_items.len() {
            return Some(g.queue_items[next_idx].track.clone());
        }
        if g.loop_mode == LoopMode::Queue || (manual && g.loop_mode == LoopMode::One) {
            return g.queue_items.first().map(|i| i.track.clone());
        }
        None
    }

    pub fn step_next(&self, manual: bool) -> Option<Track> {
        let mut g = self.inner.lock_safe();
        if g.queue_items.is_empty() {
            return None;
        }
        if !manual && g.loop_mode == LoopMode::One {
            if let Some(cur) = g.current_track.as_deref() {
                return Some(cur.clone());
            }
        }
        let next_idx = g.current_index.map(|i| i + 1).unwrap_or(0);
        if next_idx < g.queue_items.len() {
            let chosen = g.queue_items[next_idx].track.clone();
            g.current_index = Some(next_idx);
            g.current_track = Some(Arc::new(chosen.clone()));
            Self::record_history_unlocked(&mut g, &chosen);
            return Some(chosen);
        }
        if g.loop_mode == LoopMode::Queue || (manual && g.loop_mode == LoopMode::One) {
            if g.shuffle && g.queue_items.len() > 1 {
                let mut non_radio: Vec<QueueItem> = g
                    .queue_items
                    .iter()
                    .filter(|i| i.source != QueueSource::Radio)
                    .cloned()
                    .collect();
                let radio: Vec<QueueItem> = g
                    .queue_items
                    .iter()
                    .filter(|i| i.source == QueueSource::Radio)
                    .cloned()
                    .collect();
                non_radio.shuffle(&mut rand::rng());
                non_radio.extend(radio);
                g.queue_items = non_radio;
            }
            let chosen = g.queue_items[0].track.clone();
            g.current_index = Some(0);
            g.current_track = Some(Arc::new(chosen.clone()));
            Self::record_history_unlocked(&mut g, &chosen);
            return Some(chosen);
        }
        g.current_track = None;
        None
    }

    pub fn step_previous(&self) -> Option<Track> {
        let has_track = self.inner.lock_safe().current_track.is_some();
        if has_track && self.backend().get_time_pos() > 4.0 {
            self.seek_to_seconds(0.0);
            return None;
        }
        let mut seek_zero = false;
        let res = {
            let mut g = self.inner.lock_safe();
            if g.queue_items.is_empty() {
                return None;
            }
            if g.current_track.is_none() {
                let target = g
                    .current_index
                    .filter(|&i| i < g.queue_items.len())
                    .unwrap_or(g.queue_items.len() - 1);
                let chosen = g.queue_items[target].track.clone();
                g.current_index = Some(target);
                g.current_track = Some(Arc::new(chosen.clone()));
                Self::record_history_unlocked(&mut g, &chosen);
                return Some(chosen);
            }
            let cur_idx = g.current_index.unwrap_or(0).min(g.queue_items.len());
            if cur_idx > 0 {
                let prev = cur_idx - 1;
                let chosen = g.queue_items[prev].track.clone();
                g.current_index = Some(prev);
                g.current_track = Some(Arc::new(chosen.clone()));
                Self::record_history_unlocked(&mut g, &chosen);
                Some(chosen)
            } else if matches!(g.loop_mode, LoopMode::Queue | LoopMode::One) {
                let last = g.queue_items.len() - 1;
                let chosen = g.queue_items[last].track.clone();
                g.current_index = Some(last);
                g.current_track = Some(Arc::new(chosen.clone()));
                Self::record_history_unlocked(&mut g, &chosen);
                Some(chosen)
            } else {
                g.current_index = Some(0);
                g.current_track = Some(Arc::new(g.queue_items[0].track.clone()));
                g.clock_pos = 0.0;
                g.clock_mono = Instant::now();
                seek_zero = true;
                None
            }
        };
        if seek_zero {
            self.backend().seek_absolute(0.0);
        }
        res
    }

    /// Activa la reproduccion de la transicion `seq`. Devuelve `false` si
    /// despues de ella ya empezo otra (cambio rapido de cancion).
    fn arm_playback_unlocked(
        inner: &mut PlayerInner,
        seq: u64,
        track: &Track,
        pos: f64,
        dur: f64,
    ) -> bool {
        if seq == 0 || seq != inner.play_seq_counter {
            return false;
        }
        inner.active_play_seq = seq;
        inner.loading_stream = false;
        inner.pending_resume_sec = None;
        inner.current_track = Some(Arc::new(track.clone()));
        Self::record_history_unlocked(inner, track);
        inner.clock_pos = pos;
        inner.clock_dur = dur;
        inner.set_clock_playing(false);
        inner.clock_mono = Instant::now();
        true
    }

    /// Empieza el cambio a `track`: detiene lo que suena y devuelve el numero
    /// de transicion que deben usar `play_local_if_available` o
    /// `start_resolved_stream`.
    pub fn prepare_track_switch(&self, track: &Track, start_at_sec: f64) -> u64 {
        let pos = start_at_sec.max(0.0);
        let seq = {
            let mut g = self.inner.lock_safe();
            g.play_seq_counter += 1;
            let seq = g.play_seq_counter;
            g.active_play_seq = 0;
            g.loading_stream = true;
            g.pending_resume_sec = None;
            g.current_track = Some(Arc::new(track.clone()));
            g.clock_pos = pos;
            g.clock_dur = track.duracion as f64;
            g.set_clock_playing(false);
            g.reset_listen();
            g.clock_mono = Instant::now();
            seq
        };
        self.end_fade();
        self.backend().stop(seq);
        seq
    }

    pub fn play_local_if_available(&self, track: &Track, start_at_sec: f64, seq: u64) -> bool {
        let Some(local) = &track.ruta_local else {
            return false;
        };
        let p = Path::new(local);
        if !p.is_file() || p.metadata().map(|m| m.len() == 0).unwrap_or(true) {
            return false;
        }
        let pos = start_at_sec.max(0.0);
        let armed = {
            let mut g = self.inner.lock_safe();
            Self::arm_playback_unlocked(&mut g, seq, track, pos, track.duracion as f64)
        };
        if armed {
            let source = NextSource {
                url: local.clone(),
                ..Default::default()
            };
            self.backend().play_url(&source, seq, pos);
        }
        armed
    }

    /// Reproduce un stream ya resuelto. Devuelve `false` si la transicion
    /// `seq` ya no es la vigente.
    pub fn start_resolved_stream(
        &self,
        track: &mut Track,
        resolved: &ResolvedStream,
        start_at_sec: f64,
        seq: u64,
    ) -> bool {
        let pos = start_at_sec.max(0.0);
        let armed = {
            let mut g = self.inner.lock_safe();
            if resolved.duration > 0 && track.duracion == 0 {
                track.duracion = resolved.duration;
            }
            let dur = if track.duracion > 0 {
                track.duracion as f64
            } else {
                resolved.duration as f64
            };
            Self::arm_playback_unlocked(&mut g, seq, track, pos, dur)
        };
        if armed {
            let source = NextSource {
                url: resolved.stream_url.clone(),
                headers: resolved.http_headers.clone(),
            };
            self.backend().play_url(&source, seq, pos);
        }
        armed
    }

    /// La transicion `seq` aun no suena: mpv esta abriendo o llenando el
    /// stream. Deja de ser cierto si falla, se pausa o se elige otra cancion.
    fn is_starting(&self, seq: u64) -> bool {
        let starting = {
            let g = self.inner.lock_safe();
            g.active_play_seq == seq && !g.clock_playing && g.last_eof_dispatched_seq != seq
        };
        starting && !self.backend().get_pause()
    }

    /// Espera a que la transicion `seq` empiece a sonar, como mucho `limit`.
    pub async fn wait_until_started(&self, seq: u64, limit: Duration) {
        let deadline = Instant::now() + limit;
        while self.is_starting(seq) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub fn toggle_pause(&self) -> bool {
        let backend = self.backend();
        let paused = !backend.get_pause();
        if paused && self.decks.fade.lock_safe().running {
            self.end_fade();
        }
        backend.set_pause(paused);
        let now = Instant::now();
        let mut g = self.inner.lock_safe();
        if g.clock_playing {
            g.clock_pos += now.duration_since(g.clock_mono).as_secs_f64();
        }
        let playing = !paused && g.current_track.is_some();
        g.set_clock_playing(playing);
        g.clock_mono = now;
        paused
    }

    pub fn seek_to_seconds(&self, seconds: f64) {
        let target = seconds.max(0.0);
        self.backend().seek_absolute(target);
        let mut g = self.inner.lock_safe();
        g.clock_pos = target;
        g.clock_mono = Instant::now();
    }

    pub fn seek_ratio(&self, ratio: f64) {
        let mut dur = self.backend().get_duration();
        if dur <= 0.0 {
            if let Some(cur) = self.current_track() {
                dur = cur.duracion as f64;
            }
        }
        if dur > 0.0 {
            self.seek_to_seconds(ratio.clamp(0.0, 1.0) * dur);
        }
    }

    pub fn toggle_mute(&self) -> bool {
        let muted = {
            let mut g = self.inner.lock_safe();
            g.muted = !g.muted;
            g.muted
        };
        for engine in self.decks.all() {
            engine.set_mute(muted);
        }
        muted
    }

    pub fn toggle_shuffle(&self) -> bool {
        let mut g = self.inner.lock_safe();
        g.shuffle = !g.shuffle;
        if g.queue_items.is_empty() {
            return g.shuffle;
        }
        let mut rng = rand::rng();

        let Some(cur_idx) = g.playing_index() else {
            let user_items: Vec<QueueItem> = g
                .queue_items
                .iter()
                .filter(|i| i.source == QueueSource::User)
                .cloned()
                .collect();
            let radio_items: Vec<QueueItem> = g
                .queue_items
                .iter()
                .filter(|i| i.source == QueueSource::Radio)
                .cloned()
                .collect();
            let mut ctx_items: Vec<QueueItem> = if g.shuffle {
                let mut v: Vec<QueueItem> = g
                    .queue_items
                    .iter()
                    .filter(|i| i.source == QueueSource::Context)
                    .cloned()
                    .collect();
                v.shuffle(&mut rng);
                v
            } else {
                g.unshuffled_context
                    .iter()
                    .cloned()
                    .map(|t| QueueItem {
                        track: t,
                        source: QueueSource::Context,
                    })
                    .collect()
            };
            let mut next_q = user_items;
            next_q.append(&mut ctx_items);
            next_q.extend(radio_items);
            g.queue_items = next_q;
            g.current_index = None;
            return g.shuffle;
        };

        let past: Vec<QueueItem> = g.queue_items[..cur_idx].to_vec();
        let current_item = g.queue_items[cur_idx].clone();
        let tail = &g.queue_items[cur_idx + 1..];

        let user_end = tail
            .iter()
            .position(|i| i.source != QueueSource::User)
            .unwrap_or(tail.len());
        let user_block = &tail[..user_end];
        let after_user = &tail[user_end..];

        let mut future_ctx: Vec<QueueItem> = after_user
            .iter()
            .filter(|i| i.source == QueueSource::Context)
            .cloned()
            .collect();
        let future_radio: Vec<QueueItem> = after_user
            .iter()
            .filter(|i| i.source == QueueSource::Radio)
            .cloned()
            .collect();
        let extra_user: Vec<QueueItem> = after_user
            .iter()
            .filter(|i| i.source == QueueSource::User)
            .cloned()
            .collect();

        if g.shuffle {
            future_ctx.shuffle(&mut rng);
            let mut next_q = past.clone();
            next_q.push(current_item);
            next_q.extend_from_slice(user_block);
            next_q.extend(extra_user);
            next_q.extend(future_ctx);
            next_q.extend(future_radio);
            g.queue_items = next_q;
            g.current_index = Some(past.len());
        } else {
            // Al desactivar el aleatorio se conserva lo ya reproducido (`past`),
            // la pista actual y las de usuario/radio; solo las pistas de contexto
            // pendientes vuelven a su orden original, continuando desde la
            // posicion de la pista actual cuando esta es de contexto.
            let mut pending: std::collections::HashMap<String, usize> = HashMap::new();
            for item in &future_ctx {
                *pending.entry(item.track.youtube_id.clone()).or_default() += 1;
            }
            let ctx_len = g.unshuffled_context.len();
            let start = if current_item.source == QueueSource::Context {
                g.unshuffled_context
                    .iter()
                    .position(|t| t.youtube_id == current_item.track.youtube_id)
                    .map(|p| p + 1)
                    .unwrap_or(0)
            } else {
                0
            };
            let mut ordered_ctx: Vec<QueueItem> = Vec::with_capacity(future_ctx.len());
            for k in 0..ctx_len {
                let t = &g.unshuffled_context[(start + k) % ctx_len];
                if let Some(n) = pending.get_mut(&t.youtube_id) {
                    if *n > 0 {
                        *n -= 1;
                        ordered_ctx.push(QueueItem {
                            track: t.clone(),
                            source: QueueSource::Context,
                        });
                    }
                }
            }
            // Pistas de contexto que no figuran en el orden original: al final.
            for item in future_ctx {
                if let Some(n) = pending.get_mut(&item.track.youtube_id) {
                    if *n > 0 {
                        *n -= 1;
                        ordered_ctx.push(item);
                    }
                }
            }
            let mut next_q = past.clone();
            next_q.push(current_item);
            next_q.extend_from_slice(user_block);
            next_q.extend(extra_user);
            next_q.extend(ordered_ctx);
            next_q.extend(future_radio);
            g.queue_items = next_q;
            g.current_index = Some(past.len());
        }
        g.shuffle
    }

    pub fn cycle_loop(&self) -> LoopMode {
        let mut g = self.inner.lock_safe();
        g.loop_mode = match g.loop_mode {
            LoopMode::Off => LoopMode::Queue,
            LoopMode::Queue => LoopMode::One,
            LoopMode::One => LoopMode::Off,
        };
        g.loop_mode
    }

    pub fn get_audio_activity(&self) -> (bool, f32) {
        let (has_track, vol, muted, playing_clock) = {
            let g = self.inner.lock_safe();
            (
                g.current_track.is_some(),
                g.volume,
                g.muted,
                g.clock_playing,
            )
        };
        if !has_track || muted || vol <= 0 || !playing_clock {
            return (false, 0.0);
        }
        (true, vol as f32 / 100.0)
    }

    pub fn get_smooth_playback_state(&self) -> (Option<Arc<Track>>, f64, f64, bool) {
        let g = self.inner.lock_safe();
        let Some(track) = g.current_track.clone() else {
            return (None, 0.0, 0.0, false);
        };
        let mut pos = g.clock_pos;
        if g.clock_playing {
            pos += g.clock_mono.elapsed().as_secs_f64();
            if g.clock_dur > 0.0 {
                pos = pos.min(g.clock_dur);
            }
        }
        (Some(track), pos.max(0.0), g.clock_dur, g.clock_playing)
    }

    pub fn get_status(&self) -> PlayerStatus {
        let (track, vol, muted, shuffle, loop_mode, loading, pending_resume, saved_pos, seq_before) = {
            let g = self.inner.lock_safe();
            (
                g.current_track.clone(),
                g.volume,
                g.muted,
                g.shuffle,
                g.loop_mode,
                g.loading_stream,
                g.pending_resume_sec,
                g.clock_pos,
                g.active_play_seq,
            )
        };

        let status = |current_track: Option<Arc<Track>>,
                      is_playing,
                      is_paused,
                      time_pos: f64,
                      duration: f64| {
            let progress_ratio = if duration > 0.0 {
                (time_pos / duration).clamp(0.0, 1.0)
            } else {
                0.0
            };
            PlayerStatus {
                current_track,
                is_playing,
                is_paused,
                time_pos,
                duration,
                progress_ratio,
                volume: vol,
                muted,
                shuffle,
                loop_mode,
            }
        };

        let Some(track) = track else {
            return status(None, false, false, 0.0, 0.0);
        };
        let track_dur = track.duracion as f64;

        if let Some(resume_pos) = pending_resume {
            return status(Some(track), false, true, resume_pos, track_dur);
        }

        if loading {
            {
                let mut g = self.inner.lock_safe();
                g.clock_dur = track_dur;
                g.set_clock_playing(false);
                g.clock_mono = Instant::now();
            }
            return status(Some(track), false, false, saved_pos, track_dur);
        }

        let (idle, paused, core_idle, file_loaded, raw_time, mpv_dur) =
            self.backend().get_playback_snapshot();
        let duration = if file_loaded && mpv_dur > 0.0 {
            mpv_dur
        } else {
            track_dur
        };
        let sample = raw_time.filter(|_| !idle && file_loaded);
        let actually_playing = sample.is_some() && !paused && !core_idle;
        let mut time_pos = match sample {
            Some(t) => t.pos,
            None if idle => 0.0,
            None => saved_pos,
        };

        {
            let mut g = self.inner.lock_safe();
            if !g.loading_stream && g.active_play_seq == seq_before {
                g.clock_dur = duration;
                if let Some(sample) = sample {
                    time_pos = g.advance_clock(sample, actually_playing, duration);
                } else {
                    g.clock_pos = time_pos;
                    g.clock_mono = Instant::now();
                }
                if g.clock_playing != actually_playing {
                    g.set_clock_playing(actually_playing);
                }
            }
        }

        status(Some(track), !idle && !paused, paused, time_pos, duration)
    }

    /// PID de los procesos de mpv en marcha.
    pub fn engine_pids(&self) -> Vec<u32> {
        self.decks
            .all()
            .iter()
            .filter_map(|engine| engine.proc.lock_safe().as_ref().map(Child::id))
            .collect()
    }

    pub fn shutdown(&self) {
        self.decks.shutdown();
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.decks.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, source: QueueSource) -> QueueItem {
        QueueItem {
            track: Track::new(
                id,
                id,
                "c",
                100,
                format!("https://www.youtube.com/watch?v={id}"),
            ),
            source,
        }
    }

    fn decks_with(engine: IpcMpvBackend) -> Arc<Decks> {
        let decks = Arc::<Decks>::default();
        decks.slots.lock_safe().engines[0] = Some(Arc::new(engine));
        decks
    }

    fn ids(items: &[QueueItem]) -> Vec<&str> {
        items.iter().map(|i| i.track.youtube_id.as_str()).collect()
    }

    fn inner_with(queue: Vec<QueueItem>, ctx: Vec<&str>, cur: usize) -> PlayerInner {
        PlayerInner {
            crossfade: 0.0,
            gapless: false,
            current_track: Some(Arc::new(queue[cur].track.clone())),
            queue_items: queue,
            unshuffled_context: ctx
                .into_iter()
                .map(|id| {
                    Track::new(
                        id,
                        id,
                        "c",
                        100,
                        format!("https://www.youtube.com/watch?v={id}"),
                    )
                })
                .collect(),
            recent_history: VecDeque::new(),
            current_index: Some(cur),
            shuffle: true,
            loop_mode: LoopMode::Off,
            volume: 75,
            muted: false,
            eq_gains: [0; 5],
            eq_preset_name: String::new(),
            play_seq_counter: 0,
            active_play_seq: 0,
            last_eof_dispatched_seq: 0,
            loading_stream: false,
            pending_resume_sec: None,
            clock_pos: 0.0,
            clock_mono: Instant::now(),
            clock_dur: 0.0,
            clock_playing: false,
            clock_sample: None,
            listen_accum: 0.0,
            listen_since: None,
        }
    }

    #[test]
    fn desactivar_aleatorio_conserva_historial() {
        use QueueSource::*;
        // Contexto original A..F; en aleatorio sonaron D, U (usuario) y B.
        let queue = vec![
            item("D", Context),
            item("U", User),
            item("B", Context),
            item("F", Context),
            item("A", Context),
            item("E", Context),
            item("R", Radio),
        ];
        let mut g = inner_with(queue, vec!["A", "B", "C", "D", "E", "F"], 2);
        // C ya no esta en la cola: sigue habiendo pendientes F, A, E.
        unshuffle_for_test(&mut g);
        assert_eq!(ids(&g.queue_items), vec!["D", "U", "B", "E", "F", "A", "R"]);
        assert_eq!(g.current_index, Some(2));

        // Pista actual que no esta en el contexto original: no se pierde nada.
        let queue = vec![item("X", Context), item("F", Context), item("A", Context)];
        let mut g = inner_with(queue, vec!["A", "F"], 0);
        unshuffle_for_test(&mut g);
        assert_eq!(ids(&g.queue_items), vec!["X", "A", "F"]);
    }

    fn unshuffle_for_test(g: &mut PlayerInner) {
        let (tx, _rx) = mpsc::channel();
        let player = AudioPlayer {
            inner: Arc::new(Mutex::new(std::mem::replace(
                g,
                inner_with(vec![item("Z", QueueSource::Context)], vec![], 0),
            ))),
            decks: decks_with(IpcMpvBackend::detached_for_test(tx)),
            on_event: Arc::new(|_| {}),
        };
        assert!(!player.toggle_shuffle());
        *g = std::mem::replace(
            &mut *player.inner.lock_safe(),
            inner_with(vec![item("Z", QueueSource::Context)], vec![], 0),
        );
    }

    #[test]
    fn test_build_mpv_equalizer_af() {
        assert_eq!(build_mpv_equalizer_af(&[0, 0, 0, 0, 0]), "");
        let af = build_mpv_equalizer_af(&[7, 5, 0, 0, 1]);
        assert!(af.starts_with("@eq0:lavfi=[equalizer=f=60:t=q:w=1:g=7],@eq1:"));
        assert!(af.contains("equalizer=f=14000:t=q:w=1:g=1"));
    }

    #[test]
    fn el_ecualizador_no_recrea_el_filtro_en_marcha() {
        let (tx, jobs) = mpsc::channel();
        let backend = IpcMpvBackend::detached_for_test(tx);
        let sent = || -> Vec<String> {
            jobs.try_iter()
                .map(|payload| payload[0].as_str().unwrap().to_string())
                .collect()
        };
        backend.shared.lock_safe().file_loaded = true;
        backend.set_equalizer([1, 0, 0, 0, 0]);
        assert_eq!(sent(), ["set_property"]);
        backend.set_equalizer([4, 2, 0, 0, 0]);
        assert_eq!(sent(), ["af-command", "af-command"]);
        // Un salto recrea el filtro: antes se fija lo cambiado, una sola vez.
        backend.seek_absolute(5.0);
        assert_eq!(sent(), ["set_property", "seek"]);
        backend.seek_absolute(6.0);
        assert_eq!(sent(), ["seek"]);
    }

    #[test]
    fn la_normalizacion_va_antes_del_ecualizador() {
        assert_eq!(build_mpv_af(&[0; 5], false), "");
        assert_eq!(build_mpv_af(&[0; 5], true), NORMALIZE_AF);
        let af = build_mpv_af(&[3, 0, 0, 0, 0], true);
        assert!(af.starts_with("@norm:lavfi=[loudnorm="));
        assert!(af.contains("],@eq0:lavfi=[equalizer=f=60"));

        // Cambiar el ecualizador no la quita, y repetir el valor no hace nada.
        let (tx, jobs) = mpsc::channel();
        let backend = IpcMpvBackend::detached_for_test(tx);
        backend.set_normalize(true);
        backend.set_normalize(true);
        backend.set_equalizer([3, 0, 0, 0, 0]);
        let sent: Vec<Value> = jobs.try_iter().collect();
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[1], json!(["set_property", "gapless-audio", "no"]));
        assert_eq!(sent[2][2], af);
    }

    #[test]
    fn el_fundido_mantiene_la_potencia_y_cabe_en_las_pistas() {
        let gain = |f: f64| f.powi(3);
        for step in 0..=10 {
            let (out, into) = fade_factors(f64::from(step) / 10.0);
            let power = gain(out).powi(2) + gain(into).powi(2);
            assert!((power - 1.0).abs() < 1e-9, "{step}: {power}");
        }
        assert!(fade_factors(0.0).1 < 1e-9 && fade_factors(1.0).0 < 1e-4);
        assert_eq!(fade_length(6.0, 200.0, 180.0), 6.0);
        assert_eq!(fade_length(6.0, 200.0, 9.0), 3.0);
        assert_eq!(fade_length(6.0, 0.0, 0.0), 6.0);
    }

    /// Reproductor con dos motores sin proceso: el activo suena `A` (100 s).
    fn linked_player(crossfade: f64) -> (AudioPlayer, [mpsc::Receiver<Value>; 2]) {
        let (tx_a, rx_a) = mpsc::channel();
        let (tx_b, rx_b) = mpsc::channel();
        let queue = ["A", "B", "C"].map(|id| item(id, QueueSource::Context));
        let mut g = inner_with(queue.to_vec(), vec![], 0);
        g.shuffle = false;
        g.crossfade = crossfade;
        g.gapless = crossfade == 0.0;
        g.play_seq_counter = 1;
        g.active_play_seq = 1;
        g.clock_dur = 100.0;
        let decks = decks_with(IpcMpvBackend::detached_for_test(tx_a));
        decks.slots.lock_safe().engines[1] = Some(Arc::new(IpcMpvBackend::detached_for_test(tx_b)));
        let player = AudioPlayer {
            inner: Arc::new(Mutex::new(g)),
            decks,
            on_event: Arc::new(|_| {}),
        };
        {
            let backend = player.backend();
            let mut s = backend.shared.lock_safe();
            s.play_seq = 1;
            s.latest_seq = 1;
            s.file_loaded = true;
            s.snap.idle = false;
            s.snap.duration = 100.0;
        }
        (player, [rx_a, rx_b])
    }

    fn commands(jobs: &mpsc::Receiver<Value>) -> Vec<String> {
        jobs.try_iter()
            .map(|c| format!("{} {}", c[0], c[2]).replace('"', ""))
            .collect()
    }

    fn source() -> NextSource {
        NextSource {
            url: "/b.opus".into(),
            headers: HashMap::new(),
        }
    }

    #[test]
    fn solo_se_prepara_la_pista_que_toca() {
        let (player, [active, _other]) = linked_player(0.0);
        let track = |id| item(id, QueueSource::Context).track;
        assert!(!player.prepare_next(&track("C"), &source()).unwrap());
        assert!(player.prepare_next(&track("B"), &source()).unwrap());
        assert!(commands(&active).contains(&"loadfile append".to_string()));
        player.cancel_next();
        assert_eq!(
            commands(&active),
            ["playlist-clear null", "set_property weak"]
        );

        // Al elegir otra cancion, lo preparado se descarta con el `stop`.
        assert!(player.prepare_next(&track("B"), &source()).unwrap());
        player.prepare_track_switch(&track("C"), 0.0);
        assert!(player.backend().shared.lock_safe().prepared.is_none());
        assert!(!player.prepare_next(&track("B"), &source()).unwrap());
    }

    #[test]
    fn avanzar_mide_lo_escuchado_y_respeta_la_repeticion() {
        let (player, _jobs) = linked_player(0.0);
        let mut g = player.inner.lock_safe();
        g.listen_accum = 95.0;
        let b = item("B", QueueSource::Context).track;
        let (seq, event) = g.advance_to(&b, 10.0).unwrap();
        assert_eq!((seq, g.current_index), (2, Some(1)));
        assert!(g.is_live(2) && !g.is_live(1));
        assert!(g.listened() < 1.0);
        let PlayerEvent::TrackAdvanced { played, .. } = event else {
            panic!("evento inesperado");
        };
        assert_eq!(played, 100.0);
        // Ya no es la siguiente.
        assert!(g.advance_to(&b, 0.0).is_none());

        g.loop_mode = LoopMode::One;
        g.advance_to(&b, 0.0).unwrap();
        assert_eq!(g.current_index, Some(1));

        g.current_index = Some(2);
        g.loop_mode = LoopMode::Off;
        assert!(g.upcoming().is_none());
        g.loop_mode = LoopMode::Queue;
        assert_eq!(g.upcoming().unwrap().youtube_id, "A");
        // Al repetir en aleatorio se baraja: aun no se sabe cual sigue.
        g.shuffle = true;
        assert!(g.upcoming().is_none());
    }

    #[test]
    fn el_fundido_cambia_de_motor_y_se_puede_cortar() {
        let (player, [old_jobs, new_jobs]) = linked_player(5.0);
        let b = item("B", QueueSource::Context).track;
        assert!(player.prepare_next(&b, &source()).unwrap());
        let (old, new) = (player.backend(), player.decks.other().unwrap());

        let at = |pos| {
            let mut s = old.shared.lock_safe();
            s.snap.core_idle = false;
            s.snap.time_pos = Some(TimeSample::now(pos));
            s.due_fade()
        };
        assert_eq!(at(90.0), None);
        assert!((3.9..=4.0).contains(&at(96.0).unwrap()));
        // Sin mas avisos de mpv, el tiempo sigue corriendo.
        at(94.98);
        assert!(old.shared.lock_safe().due_fade().is_none());
        thread::sleep(Duration::from_millis(40));
        assert!(old.shared.lock_safe().due_fade().is_some());

        // Sin audio listo en el otro motor, se espera.
        let start = || start_crossfade(&player.inner, &player.decks, 1, 4.0);
        assert!(start().is_none());
        {
            let mut s = new.shared.lock_safe();
            s.primed = true;
            s.file_loaded = true;
        }
        assert!(start().is_some());
        assert!(Arc::ptr_eq(&player.backend(), &new));
        assert_eq!(player.current_track().unwrap().youtube_id, "B");
        assert!(start().is_none());

        thread::sleep(Duration::from_millis(60));
        commands(&new_jobs);
        // Al pausar se corta: la que sale calla y la que entra sube del todo.
        assert!(player.toggle_pause());
        assert!(commands(&old_jobs).contains(&"stop null".to_string()));
        let sent = commands(&new_jobs);
        assert!(sent.ends_with(&["set_property 75.0".into(), "set_property true".into()]));
        assert!(!player.decks.fade.lock_safe().running);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mpv_sobrevive_al_hilo_que_lo_pide() {
        if Command::new("mpv").arg("--version").output().is_err() {
            return;
        }
        let callbacks = BackendCallbacks {
            on_eof: Arc::new(|_| {}),
            on_playback_restart: Arc::new(|_| {}),
            on_error: Arc::new(|_, _| {}),
            on_advance: Arc::new(|_, _| None),
            on_lost: Arc::new(|_| {}),
            audio_settings: Arc::new(|| (50, false)),
        };
        let start = move || IpcMpvBackend::new(7, EngineAudio::default(), callbacks);
        let engine = thread::spawn(start).join().unwrap().unwrap();
        let pid = engine.proc.lock_safe().as_ref().map(Child::id);
        thread::sleep(Duration::from_millis(1500));
        // Si se cerro, el vigilante ya puso otro proceso en su lugar.
        let after = engine.proc.lock_safe().as_ref().map(Child::id);
        engine.shutdown();
        assert!(pid.is_some());
        assert_eq!(pid, after, "mpv se cerro solo");
    }

    #[test]
    fn la_salida_elegida_vuelve_al_reconectarse() {
        let list = |bt: bool| {
            let mut all = json!([
                {"name": "auto", "description": "Autoselect device"},
                {"name": "pipewire", "description": "Default (pipewire)"},
                {"name": "pipewire/altavoz", "description": "Altavoz"},
                {"name": "pulse/altavoz", "description": "Altavoz"},
                {"name": "alsa/hdmi", "description": "HDMI"},
            ]);
            if bt {
                let device = json!({"name": "pipewire/bt", "description": " "});
                all.as_array_mut().unwrap().push(device);
            }
            Some(parse_audio_devices(&all))
        };
        let names = |l: Option<Vec<AudioDevice>>| -> Vec<String> {
            l.unwrap().into_iter().map(|d| d.label).collect()
        };
        assert_eq!(names(list(true)), ["Altavoz", "pipewire/bt"]);

        let mut out = OutputState {
            wanted: Some("pipewire/bt".into()),
            ..Default::default()
        };
        let mut set = |available| {
            out.available = available;
            out.update().map(|c| c[2].as_str().unwrap().to_string())
        };
        // Aun no se sabe que hay, o no esta: no se toca mpv.
        assert_eq!(set(None), None);
        assert_eq!(set(list(false)), None);
        assert_eq!(set(list(true)).as_deref(), Some("pipewire/bt"));
        assert_eq!(set(list(true)), None);
        assert_eq!(set(list(false)).as_deref(), Some("auto"));
        assert_eq!(set(list(true)).as_deref(), Some("pipewire/bt"));
        out.wanted = None;
        assert_eq!(out.update().unwrap()[2], "auto");
    }

    #[test]
    fn una_salida_que_reaparece_espera_a_estabilizarse() {
        let list = |names: &[&str]| {
            let device = |n: &&str| AudioDevice {
                name: n.to_string(),
                label: n.to_string(),
            };
            Some(names.iter().map(device).collect::<Vec<_>>())
        };
        let mut out = OutputState {
            wanted: Some("usb".into()),
            ..Default::default()
        };
        // Al arrancar se usa enseguida.
        assert!(!out.devices_changed(list(&["usb", "hdmi"])));
        assert_eq!(out.update().unwrap()[2], "usb");
        // Al desconectarse se pasa sin esperar a la predeterminada.
        assert!(!out.devices_changed(list(&["hdmi"])));
        assert_eq!(out.update().unwrap()[2], "auto");
        // Al volver se espera, y cada aviso nuevo invalida la espera anterior.
        assert!(out.devices_changed(list(&["usb", "hdmi"])));
        let waiting = out.revision;
        assert!(!out.devices_changed(list(&["hdmi"])));
        assert_eq!(out.update(), None);
        assert_ne!(out.revision, waiting);
        // Sin salida elegida no hay nada que esperar.
        out.wanted = None;
        assert!(!out.devices_changed(list(&["usb", "hdmi"])));
    }

    #[test]
    fn una_posicion_anterior_al_salto_se_ignora() {
        let mut s = IpcShared {
            seeking: Some(TimeSample::now(60.0)),
            ..Default::default()
        };
        s.snap.time_pos = s.seeking;
        s.time_changed(Some(12.0));
        s.time_changed(None);
        assert_eq!(s.snap.time_pos.unwrap().pos, 60.0);
        s.time_changed(Some(60.1));
        s.time_changed(Some(59.0));
        assert_eq!(s.snap.time_pos.unwrap().pos, 59.0);
    }

    #[test]
    fn el_reloj_interpola_entre_avisos() {
        let mut g = inner_with(vec![item("A", QueueSource::Context)], vec![], 0);
        let sample = TimeSample::now(10.0);
        g.advance_clock(sample, true, 100.0);
        g.set_clock_playing(true);
        thread::sleep(Duration::from_millis(30));
        let pos = g.advance_clock(sample, true, 100.0);
        assert!((10.03..10.2).contains(&pos), "{pos}");
        // Desvio pequeno: no retrocede. Grande: salta.
        assert_eq!(sync_clock(5.0, 5.01, 4.9), 5.0);
        assert_eq!(sync_clock(5.0, 5.01, 2.0), 2.0);
    }

    #[test]
    fn un_indice_fuera_de_la_cola_no_rompe_nada() {
        let (tx, _jobs) = mpsc::channel();
        let mut g = inner_with(
            vec![
                item("A", QueueSource::Context),
                item("B", QueueSource::User),
            ],
            vec!["A"],
            0,
        );
        g.current_index = Some(9);
        let player = AudioPlayer {
            inner: Arc::new(Mutex::new(g)),
            decks: decks_with(IpcMpvBackend::detached_for_test(tx)),
            on_event: Arc::new(|_| {}),
        };
        player.toggle_shuffle();
        assert_eq!(player.queue_len(), 2);
        player.inner.lock_safe().current_index = Some(9);
        assert!(player.step_previous().is_some());
        player.inner.lock_safe().current_index = Some(9);
        player.enqueue_user(item("C", QueueSource::User).track);
        assert_eq!(player.queue_len(), 3);
    }

    #[tokio::test]
    async fn la_espera_termina_al_sonar_fallar_o_cambiar() {
        let (tx, _jobs) = mpsc::channel();
        let mut g = inner_with(vec![item("A", QueueSource::Context)], vec![], 0);
        g.active_play_seq = 3;
        let player = AudioPlayer {
            inner: Arc::new(Mutex::new(g)),
            decks: decks_with(IpcMpvBackend::detached_for_test(tx)),
            on_event: Arc::new(|_| {}),
        };
        assert!(player.is_starting(3));
        assert!(!player.is_starting(2));
        // Sin noticias de mpv no se queda esperando.
        player
            .wait_until_started(3, Duration::from_millis(60))
            .await;
        assert!(player.is_starting(3));

        player.inner.lock_safe().set_clock_playing(true);
        assert!(!player.is_starting(3));
        player.inner.lock_safe().set_clock_playing(false);
        player.backend().set_pause(true);
        assert!(!player.is_starting(3));
        player.backend().set_pause(false);
        player.inner.lock_safe().last_eof_dispatched_seq = 3;
        assert!(!player.is_starting(3));
    }

    #[test]
    fn si_mpv_muere_la_pista_queda_pendiente() {
        let mut g = inner_with(vec![item("A", QueueSource::Context)], vec![], 0);
        g.clock_pos = 42.0;
        g.active_play_seq = 0;
        assert!(!g.park_for_resume());
        g.active_play_seq = 3;
        assert!(g.park_for_resume());
        assert_eq!(g.pending_resume_sec, Some(42.0));
        assert!(!g.park_for_resume());
    }
}

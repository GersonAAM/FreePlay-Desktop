use std::collections::VecDeque;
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

use anyhow::{bail, Context, Result};
use rand::seq::SliceRandom;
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

#[derive(Default)]
struct IpcShared {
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
}

impl IpcShared {
    /// Olvida la posicion al cambiar de archivo.
    fn reset_time(&mut self) {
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

/// Ganancias del ecualizador en mpv. Las del filtro en marcha se pierden al
/// saltar de posicion o cambiar de archivo; entonces valen las de la propiedad.
#[derive(Default)]
struct EqState {
    property: [i32; 5],
    live: [i32; 5],
}

/// Propiedades que mpv notifica en el canal de eventos.
const OBSERVED_PROPS: [(u64, &str); 5] = [
    (1, "pause"),
    (2, "core-idle"),
    (3, "idle-active"),
    (4, "playback-time"),
    (5, "duration"),
];

type SeqCallback = Arc<dyn Fn(u64) + Send + Sync>;
type ErrorCallback = Arc<dyn Fn(u64, String) + Send + Sync>;

struct BackendCallbacks {
    on_eof: SeqCallback,
    on_playback_restart: SeqCallback,
    on_error: ErrorCallback,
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
    eq: Arc<Mutex<EqState>>,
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
    fn new(callbacks: BackendCallbacks) -> Result<Self> {
        #[cfg(unix)]
        let (ipc_addr, ipc_dir) = {
            let (dir, owned) =
                private_ipc_dir().context("No se pudo preparar el socket IPC de mpv")?;
            let sock = dir.join(format!("mpv-{}.sock", std::process::id()));
            (sock.to_string_lossy().into_owned(), owned.then_some(dir))
        };
        #[cfg(windows)]
        let ipc_addr = {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            format!(r"\\.\pipe\freeplay-mpv-{}-{nanos:x}", std::process::id())
        };

        let (child, event_stream) = match launch_mpv(&ipc_addr, 75, false, &[0; 5]) {
            Ok(started) => started,
            Err(e) => {
                #[cfg(unix)]
                if let Some(dir) = &ipc_dir {
                    let _ = std::fs::remove_dir(dir);
                }
                return Err(e);
            }
        };

        let running = Arc::new(AtomicBool::new(true));
        let shared = Arc::<Mutex<IpcShared>>::default();

        let (jobs_tx, jobs_rx) = mpsc::channel::<Value>();
        let cmd_addr = ipc_addr.clone();
        thread::Builder::new()
            .name("mpv-ipc-cmd".into())
            .spawn(move || Self::command_loop(&cmd_addr, jobs_rx))
            .context("No se pudo iniciar el hilo IPC de mpv")?;

        let proc = Arc::new(Mutex::new(Some(child)));
        let eq = Arc::<Mutex<EqState>>::default();
        let supervisor = Supervisor {
            ipc_addr: ipc_addr.clone(),
            proc: proc.clone(),
            running: running.clone(),
            shared: shared.clone(),
            eq: eq.clone(),
            cb: callbacks,
        };
        thread::Builder::new()
            .name("mpv-ipc-events".into())
            .spawn(move || supervisor.run(event_stream))
            .context("No se pudo iniciar el hilo de eventos de mpv")?;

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

    fn event_loop(
        stream: IpcStream,
        running: &AtomicBool,
        shared: &Mutex<IpcShared>,
        cb: &BackendCallbacks,
    ) {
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
        while running.load(Ordering::Relaxed) {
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
                        Some("playback-time") => s.time_changed(data.and_then(Value::as_f64)),
                        Some("duration") => {
                            s.snap.duration = data.and_then(Value::as_f64).unwrap_or(0.0)
                        }
                        _ => {}
                    }
                }
                "start-file" => {
                    let mut s = shared.lock_safe();
                    s.file_loaded = false;
                    s.reset_time();
                }
                "file-loaded" => {
                    shared.lock_safe().file_loaded = true;
                }
                "playback-restart" => {
                    let seq = {
                        let mut s = shared.lock_safe();
                        s.file_loaded = true;
                        s.play_seq
                    };
                    if seq > 0 {
                        (cb.on_playback_restart)(seq);
                    }
                }
                "end-file" => {
                    let seq = {
                        let mut s = shared.lock_safe();
                        s.file_loaded = false;
                        s.play_seq
                    };
                    let reason = msg.get("reason").and_then(|v| v.as_str()).unwrap_or("");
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

    /// Encola un comando sin esperar respuesta (no bloquea a quien llama).
    fn send(&self, args: Value) {
        let _ = self.jobs.send(args);
    }

    /// Carga una URL o archivo para la transicion `play_seq`. Se ignora si ya
    /// llego una transicion mas nueva, de modo que una carga atrasada nunca
    /// reemplaza a la vigente.
    fn play_url(
        &self,
        url: &str,
        headers: &std::collections::HashMap<String, String>,
        play_seq: u64,
        start_sec: f64,
    ) {
        let mut s = self.shared.lock_safe();
        if play_seq < s.latest_seq {
            return;
        }
        s.latest_seq = play_seq;
        s.latest_played = true;
        s.play_seq = play_seq;
        s.file_loaded = false;
        s.reset_time();
        s.snap.pause = false;
        self.fix_equalizer();

        let header_list: Vec<String> = headers
            .iter()
            .filter(|(k, v)| is_safe_header(k, v))
            .map(|(k, v)| format!("{k}: {v}"))
            .collect();
        // Los comandos se encolan con el bloqueo tomado para que su orden
        // coincida con el de las transiciones.
        self.send(json!(["set_property", "http-header-fields", header_list]));
        self.send(json!(["set_property", "pause", false]));
        if start_sec > 0.05 {
            // La posicion inicial va en el propio loadfile: mpv empieza a
            // decodificar ahi y no suena un fragmento desde 0.
            self.send(json!({
                "name": "loadfile",
                "url": url,
                "flags": "replace",
                "options": format!("start={start_sec:.3}"),
            }));
        } else {
            self.send(json!(["loadfile", url, "replace"]));
        }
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
        s.reset_time();
        self.send(json!(["stop"]));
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
            eq.property = eq.live;
            self.send(json!([
                "set_property",
                "af",
                build_mpv_equalizer_af(&eq.live)
            ]));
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
            s.snap.core_idle,
            s.file_loaded,
            s.snap.time_pos,
            s.snap.duration,
        )
    }

    fn set_volume(&self, volume: i32) {
        self.send(json!(["set_property", "volume", volume]));
    }

    fn set_mute(&self, muted: bool) {
        self.send(json!(["set_property", "mute", muted]));
    }

    fn seek_absolute(&self, seconds: f64) {
        let target = seconds.max(0.0);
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

/// Arranca mpv y abre su canal de eventos.
fn launch_mpv(
    ipc_addr: &str,
    volume: i32,
    muted: bool,
    gains: &[i32; 5],
) -> Result<(Child, IpcStream)> {
    // El directorio es privado: borrar un socket viejo aqui es seguro.
    #[cfg(unix)]
    let _ = std::fs::remove_file(ipc_addr);

    let mut cmd = Command::new(resolve_tool_bin("mpv"));
    cmd.args(["--no-video", "--no-terminal", "--idle=yes", "--ytdl=no"])
        .arg(format!("--volume={volume}"))
        .arg(format!("--mute={}", if muted { "yes" } else { "no" }))
        .arg(format!("--af={}", build_mpv_equalizer_af(gains)))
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
    eq: Arc<Mutex<EqState>>,
    cb: BackendCallbacks,
}

impl Supervisor {
    /// Vive en su propio hilo hasta el cierre de la aplicacion.
    fn run(self, mut events: IpcStream) {
        let mut crashes: Vec<Instant> = Vec::new();
        loop {
            IpcMpvBackend::event_loop(events, &self.running, &self.shared, &self.cb);
            if !self.is_running() {
                return;
            }
            kill_engine(&self.proc);
            {
                let mut s = self.shared.lock_safe();
                s.file_loaded = false;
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

    fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Insiste hasta que mpv arranque, cada vez mas espaciado. `None` si la
    /// aplicacion se cierra mientras tanto.
    fn relaunch(&self) -> Option<IpcStream> {
        let mut wait = Duration::from_millis(500);
        loop {
            let (volume, muted) = (self.cb.audio_settings)();
            let gains = {
                let mut eq = self.eq.lock_safe();
                eq.property = eq.live;
                eq.live
            };
            if let Ok((child, events)) = launch_mpv(&self.ipc_addr, volume, muted, &gains) {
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

struct PlayerInner {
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

    fn reset_listen(&mut self) {
        self.listen_accum = 0.0;
        self.listen_since = self.clock_playing.then(Instant::now);
    }
}

pub struct AudioPlayer {
    inner: Arc<Mutex<PlayerInner>>,
    backend: Arc<IpcMpvBackend>,
}

impl AudioPlayer {
    pub fn new(on_event: Arc<dyn Fn(PlayerEvent) + Send + Sync>) -> Result<Self> {
        let inner = Arc::new(Mutex::new(PlayerInner {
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
        let on_lost = Arc::new(move |resume: bool| {
            if lost_inner.lock_safe().park_for_resume() {
                on_event(PlayerEvent::EngineLost { resume });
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

        let backend = Arc::new(IpcMpvBackend::new(BackendCallbacks {
            on_eof: eof_cb,
            on_playback_restart: restart_cb,
            on_error: error_cb,
            on_lost,
            audio_settings,
        })?);
        Ok(Self { inner, backend })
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
        let g = self.inner.lock_safe();
        g.listen_accum
            + g.listen_since
                .map(|t| t.elapsed().as_secs_f64())
                .unwrap_or(0.0)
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
        self.backend.set_volume(clamped);
        self.backend.set_mute(muted);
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
        self.backend.set_equalizer(clamped);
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
        self.backend.stop(seq);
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
        self.backend.stop(seq);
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
            self.backend.stop(seq);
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
        if has_track && self.backend.get_time_pos() > 4.0 {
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
            self.backend.seek_absolute(0.0);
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
        self.backend.stop(seq);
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
            let empty = std::collections::HashMap::new();
            self.backend.play_url(local, &empty, seq, pos);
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
            self.backend
                .play_url(&resolved.stream_url, &resolved.http_headers, seq, pos);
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
        starting && !self.backend.get_pause()
    }

    /// Espera a que la transicion `seq` empiece a sonar, como mucho `limit`.
    pub async fn wait_until_started(&self, seq: u64, limit: Duration) {
        let deadline = Instant::now() + limit;
        while self.is_starting(seq) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub fn toggle_pause(&self) -> bool {
        let paused = !self.backend.get_pause();
        self.backend.set_pause(paused);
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
        self.backend.seek_absolute(target);
        let mut g = self.inner.lock_safe();
        g.clock_pos = target;
        g.clock_mono = Instant::now();
    }

    pub fn seek_ratio(&self, ratio: f64) {
        let mut dur = self.backend.get_duration();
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
        self.backend.set_mute(muted);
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
            let mut pending: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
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
            self.backend.get_playback_snapshot();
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

    /// PID del proceso de mpv mientras siga en marcha.
    pub fn engine_pid(&self) -> Option<u32> {
        self.backend
            .proc
            .lock_safe()
            .as_ref()
            .map(|child| child.id())
    }

    pub fn shutdown(&self) {
        self.backend.shutdown();
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.backend.shutdown();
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

    fn ids(items: &[QueueItem]) -> Vec<&str> {
        items.iter().map(|i| i.track.youtube_id.as_str()).collect()
    }

    fn inner_with(queue: Vec<QueueItem>, ctx: Vec<&str>, cur: usize) -> PlayerInner {
        PlayerInner {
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
            backend: Arc::new(IpcMpvBackend::detached_for_test(tx)),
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
            backend: Arc::new(IpcMpvBackend::detached_for_test(tx)),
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
            backend: Arc::new(IpcMpvBackend::detached_for_test(tx)),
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
        player.backend.set_pause(true);
        assert!(!player.is_starting(3));
        player.backend.set_pause(false);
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

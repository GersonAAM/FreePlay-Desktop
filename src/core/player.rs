use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use rand::seq::SliceRandom;
use serde_json::{json, Value};

use crate::core::database::Track;
use crate::core::youtube::{resolve_tool_bin, ResolvedStream};

#[cfg(unix)]
struct IpcStream(UnixStream);

#[cfg(windows)]
struct IpcStream(std::fs::File);

impl IpcStream {
    fn connect(addr: &str) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let s = UnixStream::connect(addr)?;
            let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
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
            Ok(Self(UnixStream::connect(addr)?))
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

pub fn build_mpv_equalizer_af(gains: &[i32; 5]) -> String {
    if gains.iter().all(|&g| g == 0) {
        return String::new();
    }
    let filters: Vec<String> = EQ_FREQS
        .iter()
        .zip(gains.iter())
        .map(|(f, g)| format!("equalizer=f={f}:t=q:w=1:g={g}"))
        .collect();
    format!("lavfi=[{}]", filters.join(","))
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
    pub current_track: Option<Track>,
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

struct IpcShared {
    play_seq: u64,
    file_loaded: bool,
    pending_seek_sec: f64,
}

struct IpcMpvBackend {
    ipc_addr: String,
    proc: Mutex<Child>,
    cmd_sock: Mutex<Option<IpcStream>>,
    req_id: AtomicU64,
    running: Arc<AtomicBool>,
    shared: Arc<Mutex<IpcShared>>,
}

impl IpcMpvBackend {
    fn new(
        on_eof: Arc<dyn Fn(u64) + Send + Sync>,
        on_playback_restart: Arc<dyn Fn(u64) + Send + Sync>,
    ) -> Result<Self> {
        #[cfg(unix)]
        let ipc_addr = {
            let p = format!("/tmp/mpv-socket-{}", std::process::id());
            if Path::new(&p).exists() {
                let _ = std::fs::remove_file(&p);
            }
            p
        };
        #[cfg(windows)]
        let ipc_addr = format!(r"\\.\pipe\mpv-pipe-{}", std::process::id());

        let ipc_arg = format!("--input-ipc-server={ipc_addr}");
        let mut cmd = Command::new(resolve_tool_bin("mpv"));
        cmd.args([
            "--no-video",
            "--no-terminal",
            "--idle=yes",
            "--ytdl=no",
            "--volume=75",
            &ipc_arg,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let child = cmd
            .spawn()
            .context("No se encontro o no se pudo iniciar 'mpv'. Instalalo en tu sistema.")?;

        let deadline = Instant::now() + Duration::from_secs(4);
        let mut ready = false;
        while Instant::now() < deadline {
            if IpcStream::connect_event_listener(&ipc_addr).is_ok() {
                ready = true;
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }
        if !ready {
            bail!("No se pudo inicializar el socket/pipe IPC de mpv.");
        }

        let running = Arc::new(AtomicBool::new(true));
        let shared = Arc::new(Mutex::new(IpcShared {
            play_seq: 0,
            file_loaded: false,
            pending_seek_sec: 0.0,
        }));

        let backend = Self {
            ipc_addr: ipc_addr.clone(),
            proc: Mutex::new(child),
            cmd_sock: Mutex::new(None),
            req_id: AtomicU64::new(0),
            running: running.clone(),
            shared: shared.clone(),
        };

        let ev_ipc_addr = ipc_addr;
        thread::spawn(move || {
            let Ok(stream) = IpcStream::connect_event_listener(&ev_ipc_addr) else {
                return;
            };
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            while running.load(Ordering::Relaxed) {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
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
                            "start-file" => {
                                if let Ok(mut s) = shared.lock() {
                                    s.file_loaded = false;
                                }
                            }
                            "file-loaded" => {
                                let seek_target = if let Ok(mut s) = shared.lock() {
                                    s.file_loaded = true;
                                    let t = s.pending_seek_sec;
                                    s.pending_seek_sec = 0.0;
                                    t
                                } else {
                                    0.0
                                };
                                if seek_target > 0.2 {
                                    if let Ok(mut cmd_s) = IpcStream::connect(&ev_ipc_addr) {
                                        let payload = json!({
                                            "command": ["seek", seek_target, "absolute"]
                                        })
                                        .to_string()
                                            + "\n";
                                        let _ = cmd_s.write_all(payload.as_bytes());
                                    }
                                }
                            }
                            "playback-restart" => {
                                let seq = if let Ok(mut s) = shared.lock() {
                                    s.file_loaded = true;
                                    s.play_seq
                                } else {
                                    0
                                };
                                if seq > 0 {
                                    on_playback_restart(seq);
                                }
                            }
                            "end-file" => {
                                let seq = if let Ok(mut s) = shared.lock() {
                                    s.file_loaded = false;
                                    s.play_seq
                                } else {
                                    0
                                };
                                let reason = msg.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                                if reason == "eof" && seq > 0 {
                                    on_eof(seq);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        });

        Ok(backend)
    }

    fn command(&self, args: Value) -> Option<Value> {
        let req_id = self.req_id.fetch_add(1, Ordering::Relaxed) + 1;
        let payload = json!({
            "command": args,
            "request_id": req_id
        })
        .to_string()
            + "\n";

        let mut sock_guard = self.cmd_sock.lock().ok()?;
        for _attempt in 0..2 {
            if sock_guard.is_none() {
                let s = IpcStream::connect(&self.ipc_addr).ok()?;
                *sock_guard = Some(s);
            }
            if let Some(stream) = sock_guard.as_mut() {
                if stream.write_all(payload.as_bytes()).is_err() {
                    *sock_guard = None;
                    continue;
                }
                let mut reader = BufReader::new(stream.try_clone().ok()?);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => {
                            *sock_guard = None;
                            break;
                        }
                        Ok(_) => {
                            if let Ok(msg) = serde_json::from_str::<Value>(line.trim()) {
                                if msg.get("request_id").and_then(|v| v.as_u64()) == Some(req_id) {
                                    return msg.get("data").cloned();
                                }
                            }
                        }
                    }
                }
            }
        }
        None
    }

    fn play_url(
        &self,
        url: &str,
        headers: &std::collections::HashMap<String, String>,
        play_seq: u64,
        start_sec: f64,
    ) {
        if let Ok(mut s) = self.shared.lock() {
            s.play_seq = play_seq;
            s.file_loaded = false;
            s.pending_seek_sec = start_sec.max(0.0);
        }
        let header_list: Vec<String> = headers
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect();
        self.command(json!(["set_property", "http-header-fields", header_list]));
        self.command(json!(["set_property", "pause", false]));
        self.command(json!(["loadfile", url, "replace"]));
    }

    fn set_audio_filter(&self, af_chain: &str) {
        self.command(json!(["set_property", "af", af_chain]));
    }

    fn set_pause(&self, paused: bool) {
        self.command(json!(["set_property", "pause", paused]));
    }

    fn get_pause(&self) -> bool {
        self.command(json!(["get_property", "pause"]))
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    fn stop(&self) {
        if let Ok(mut s) = self.shared.lock() {
            s.play_seq = 0;
            s.file_loaded = false;
            s.pending_seek_sec = 0.0;
        }
        self.command(json!(["stop"]));
    }

    fn get_time_pos(&self) -> f64 {
        self.command(json!(["get_property", "playback-time"]))
            .and_then(|v| v.as_f64())
            .or_else(|| {
                self.command(json!(["get_property", "time-pos"]))
                    .and_then(|v| v.as_f64())
            })
            .unwrap_or(0.0)
    }

    fn get_duration(&self) -> f64 {
        self.command(json!(["get_property", "duration"]))
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
    }

    fn is_idle(&self) -> bool {
        self.command(json!(["get_property", "idle-active"]))
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
    }

    fn get_playback_snapshot(&self) -> (bool, bool, bool, bool, Option<f64>, f64) {
        let file_loaded = self.shared.lock().map(|s| s.file_loaded).unwrap_or(false);
        let idle = self.is_idle();
        if idle {
            return (true, false, true, false, None, 0.0);
        }
        let paused = self.get_pause();
        let core_idle = self
            .command(json!(["get_property", "core-idle"]))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let raw_time = self
            .command(json!(["get_property", "playback-time"]))
            .and_then(|v| v.as_f64())
            .or_else(|| {
                self.command(json!(["get_property", "time-pos"]))
                    .and_then(|v| v.as_f64())
            });
        let duration = self.get_duration();
        (false, paused, core_idle, file_loaded, raw_time, duration)
    }

    fn set_volume(&self, volume: i32) {
        self.command(json!(["set_property", "volume", volume]));
    }

    fn set_mute(&self, muted: bool) {
        self.command(json!(["set_property", "mute", muted]));
    }

    fn seek_absolute(&self, seconds: f64) {
        self.command(json!(["seek", seconds.max(0.0), "absolute"]));
    }

    fn shutdown(&self) {
        self.running.store(false, Ordering::Relaxed);
        let _ = self.command(json!(["quit"]));
        if let Ok(mut sock) = self.cmd_sock.lock() {
            *sock = None;
        }
        if let Ok(mut child) = self.proc.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.ipc_addr);
    }
}

struct PlayerInner {
    queue_items: Vec<QueueItem>,
    unshuffled_context: Vec<Track>,
    recent_history: VecDeque<Track>,
    current_index: Option<usize>,
    current_track: Option<Track>,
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
}

pub struct AudioPlayer {
    inner: Arc<Mutex<PlayerInner>>,
    backend: Arc<IpcMpvBackend>,
}

impl AudioPlayer {
    pub fn new(on_track_finished: Arc<dyn Fn() + Send + Sync>) -> Result<Self> {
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
        }));

        let eof_inner = inner.clone();
        let eof_cb = Arc::new(move |seq: u64| {
            let should_fire = {
                let mut g = eof_inner.lock().unwrap();
                if g.loading_stream || g.active_play_seq == 0 {
                    false
                } else if seq > 0 && seq != g.active_play_seq {
                    false
                } else if g.last_eof_dispatched_seq == g.active_play_seq {
                    false
                } else {
                    g.last_eof_dispatched_seq = g.active_play_seq;
                    g.clock_playing = false;
                    g.clock_mono = Instant::now();
                    true
                }
            };
            if should_fire {
                on_track_finished();
            }
        });

        let restart_inner = inner.clone();
        let restart_cb = Arc::new(move |seq: u64| {
            let mut g = restart_inner.lock().unwrap();
            if g.loading_stream || (seq > 0 && seq != g.active_play_seq) {
                return;
            }
            if g.current_track.is_some() {
                g.clock_playing = true;
                g.clock_mono = Instant::now();
            }
        });

        let backend = Arc::new(IpcMpvBackend::new(eof_cb, restart_cb)?);
        backend.set_volume(75);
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

    pub fn queue(&self) -> Vec<Track> {
        self.inner
            .lock()
            .unwrap()
            .queue_items
            .iter()
            .map(|i| i.track.clone())
            .collect()
    }

    pub fn queue_items(&self) -> Vec<QueueItem> {
        self.inner.lock().unwrap().queue_items.clone()
    }

    pub fn unshuffled_context(&self) -> Vec<Track> {
        self.inner.lock().unwrap().unshuffled_context.clone()
    }

    pub fn recent_history(&self) -> Vec<Track> {
        self.inner
            .lock()
            .unwrap()
            .recent_history
            .iter()
            .cloned()
            .collect()
    }

    pub fn current_index(&self) -> Option<usize> {
        self.inner.lock().unwrap().current_index
    }

    pub fn current_track(&self) -> Option<Track> {
        self.inner.lock().unwrap().current_track.clone()
    }

    pub fn shuffle_enabled(&self) -> bool {
        self.inner.lock().unwrap().shuffle
    }

    pub fn loop_mode(&self) -> LoopMode {
        self.inner.lock().unwrap().loop_mode
    }

    pub fn eq_gains(&self) -> [i32; 5] {
        self.inner.lock().unwrap().eq_gains
    }

    pub fn eq_preset_name(&self) -> String {
        self.inner.lock().unwrap().eq_preset_name.clone()
    }

    pub fn volume(&self) -> i32 {
        self.inner.lock().unwrap().volume
    }

    pub fn is_muted(&self) -> bool {
        self.inner.lock().unwrap().muted
    }

    pub fn has_pending_resume(&self) -> bool {
        let g = self.inner.lock().unwrap();
        g.pending_resume_sec.is_some() && g.current_track.is_some()
    }

    pub fn consume_pending_resume(&self) -> f64 {
        let mut g = self.inner.lock().unwrap();
        g.pending_resume_sec.take().unwrap_or(0.0).max(0.0)
    }

    pub fn set_volume_and_mute(&self, volume: i32, muted: bool) {
        let clamped = volume.clamp(0, 100);
        {
            let mut g = self.inner.lock().unwrap();
            g.volume = clamped;
            g.muted = muted;
        }
        self.backend.set_volume(clamped);
        self.backend.set_mute(muted);
    }

    pub fn set_shuffle_and_loop(&self, shuffle: bool, loop_mode: LoopMode) {
        let mut g = self.inner.lock().unwrap();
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
        let mut g = self.inner.lock().unwrap();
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
        g.current_track = Some(chosen.clone());
        g.loading_stream = false;
        g.active_play_seq = 0;
        g.clock_pos = pos;
        g.clock_dur = dur;
        g.clock_playing = false;
        g.clock_mono = Instant::now();
        g.pending_resume_sec = Some(pos);
        Self::record_history_unlocked(&mut g, &chosen);
        Some(chosen)
    }

    pub fn non_radio_remaining(&self) -> usize {
        let g = self.inner.lock().unwrap();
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
        let g = self.inner.lock().unwrap();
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
        let af_str = build_mpv_equalizer_af(&clamped);
        {
            let mut g = self.inner.lock().unwrap();
            g.eq_gains = clamped;
            g.eq_preset_name = preset_name.to_string();
        }
        self.backend.set_audio_filter(&af_str);
        clamped
    }

    pub fn adjust_eq_band(&self, band_index: usize, delta_db: i32) -> [i32; 5] {
        let updated = {
            let g = self.inner.lock().unwrap();
            let mut arr = g.eq_gains;
            if band_index < arr.len() {
                arr[band_index] = (arr[band_index] + delta_db).clamp(EQ_MIN_DB, EQ_MAX_DB);
            }
            arr
        };
        let matched = EQ_PRESETS
            .iter()
            .find(|(_, vals)| *vals == updated)
            .map(|(name, _)| *name)
            .unwrap_or("Personalizado");
        self.set_eq_gains(updated, matched)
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
        let mut g = self.inner.lock().unwrap();
        g.queue_items = vec![QueueItem {
            track: track.clone(),
            source: QueueSource::Context,
        }];
        g.unshuffled_context = vec![track.clone()];
        g.current_index = Some(0);
        g.current_track = Some(track.clone());
        Self::record_history_unlocked(&mut g, &track);
        track
    }

    pub fn select_queue_index(&self, index: usize) -> Option<Track> {
        let mut g = self.inner.lock().unwrap();
        let chosen = g.queue_items.get(index)?.track.clone();
        g.current_index = Some(index);
        g.current_track = Some(chosen.clone());
        Self::record_history_unlocked(&mut g, &chosen);
        Some(chosen)
    }

    pub fn set_queue_and_select(&self, tracks: Vec<Track>, start_index: usize) -> Option<Track> {
        if tracks.is_empty() {
            self.clear_queue();
            return None;
        }
        let mut g = self.inner.lock().unwrap();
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
            rest.shuffle(&mut rand::thread_rng());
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
        g.current_track = Some(chosen.clone());
        Self::record_history_unlocked(&mut g, &chosen);
        Some(chosen)
    }

    pub fn enqueue_user(&self, track: Track) -> (usize, bool) {
        let mut g = self.inner.lock().unwrap();
        if g.queue_items.is_empty() || g.current_track.is_none() || g.current_index.is_none() {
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
            g.current_track = Some(track.clone());
            Self::record_history_unlocked(&mut g, &track);
            return (0, true);
        }

        let cur_idx = g.current_index.unwrap();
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
        let mut g = self.inner.lock().unwrap();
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

    pub fn clear_queue(&self) {
        {
            let mut g = self.inner.lock().unwrap();
            g.queue_items.clear();
            g.unshuffled_context.clear();
            g.current_index = None;
            g.current_track = None;
            g.clock_pos = 0.0;
            g.clock_dur = 0.0;
            g.clock_playing = false;
            g.clock_mono = Instant::now();
        }
        self.backend.stop();
    }

    pub fn remove_from_queue(&self, index: usize) -> (bool, Option<Track>) {
        let mut stop_needed = false;
        let res = {
            let mut g = self.inner.lock().unwrap();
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
                stop_needed = true;
                if index < g.queue_items.len() {
                    let nxt = g.queue_items[index].track.clone();
                    g.current_index = Some(index);
                    g.current_track = Some(nxt.clone());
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
        if stop_needed {
            self.backend.stop();
        }
        res
    }

    pub fn peek_next_track(&self, manual: bool) -> Option<Track> {
        let g = self.inner.lock().unwrap();
        if g.queue_items.is_empty() {
            return None;
        }
        if !manual && g.loop_mode == LoopMode::One {
            if let Some(cur) = &g.current_track {
                return Some(cur.clone());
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
        let mut g = self.inner.lock().unwrap();
        if g.queue_items.is_empty() {
            return None;
        }
        if !manual && g.loop_mode == LoopMode::One {
            if let Some(cur) = g.current_track.clone() {
                return Some(cur);
            }
        }
        let next_idx = g.current_index.map(|i| i + 1).unwrap_or(0);
        if next_idx < g.queue_items.len() {
            let chosen = g.queue_items[next_idx].track.clone();
            g.current_index = Some(next_idx);
            g.current_track = Some(chosen.clone());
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
                non_radio.shuffle(&mut rand::thread_rng());
                non_radio.extend(radio);
                g.queue_items = non_radio;
            }
            let chosen = g.queue_items[0].track.clone();
            g.current_index = Some(0);
            g.current_track = Some(chosen.clone());
            Self::record_history_unlocked(&mut g, &chosen);
            return Some(chosen);
        }
        g.current_track = None;
        None
    }

    pub fn step_previous(&self) -> Option<Track> {
        let has_track = self.inner.lock().unwrap().current_track.is_some();
        if has_track && self.backend.get_time_pos() > 4.0 {
            self.seek_to_seconds(0.0);
            return None;
        }
        let mut seek_zero = false;
        let res = {
            let mut g = self.inner.lock().unwrap();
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
                g.current_track = Some(chosen.clone());
                Self::record_history_unlocked(&mut g, &chosen);
                return Some(chosen);
            }
            let cur_idx = g.current_index.unwrap_or(0);
            if cur_idx > 0 {
                let prev = cur_idx - 1;
                let chosen = g.queue_items[prev].track.clone();
                g.current_index = Some(prev);
                g.current_track = Some(chosen.clone());
                Self::record_history_unlocked(&mut g, &chosen);
                Some(chosen)
            } else if matches!(g.loop_mode, LoopMode::Queue | LoopMode::One) {
                let last = g.queue_items.len() - 1;
                let chosen = g.queue_items[last].track.clone();
                g.current_index = Some(last);
                g.current_track = Some(chosen.clone());
                Self::record_history_unlocked(&mut g, &chosen);
                Some(chosen)
            } else {
                g.current_index = Some(0);
                g.current_track = Some(g.queue_items[0].track.clone());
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

    fn arm_playback_unlocked(inner: &mut PlayerInner, track: &Track, pos: f64, dur: f64) -> u64 {
        inner.play_seq_counter += 1;
        let seq = inner.play_seq_counter;
        inner.active_play_seq = seq;
        inner.loading_stream = false;
        inner.pending_resume_sec = None;
        inner.current_track = Some(track.clone());
        Self::record_history_unlocked(inner, track);
        inner.clock_pos = pos;
        inner.clock_dur = dur;
        inner.clock_playing = false;
        inner.clock_mono = Instant::now();
        seq
    }

    pub fn prepare_track_switch(&self, track: &Track, start_at_sec: f64) -> u64 {
        let pos = start_at_sec.max(0.0);
        let seq = {
            let mut g = self.inner.lock().unwrap();
            g.play_seq_counter += 1;
            let seq = g.play_seq_counter;
            g.active_play_seq = 0;
            g.loading_stream = true;
            g.pending_resume_sec = None;
            g.current_track = Some(track.clone());
            g.clock_pos = pos;
            g.clock_dur = track.duracion as f64;
            g.clock_playing = false;
            g.clock_mono = Instant::now();
            seq
        };
        self.backend.stop();
        seq
    }

    pub fn play_local_if_available(&self, track: &Track, start_at_sec: f64) -> bool {
        let Some(local) = &track.ruta_local else {
            return false;
        };
        let p = Path::new(local);
        if !p.is_file() || p.metadata().map(|m| m.len() == 0).unwrap_or(true) {
            return false;
        }
        let pos = start_at_sec.max(0.0);
        let seq = {
            let mut g = self.inner.lock().unwrap();
            Self::arm_playback_unlocked(&mut g, track, pos, track.duracion as f64)
        };
        let empty = std::collections::HashMap::new();
        self.backend.play_url(local, &empty, seq, pos);
        true
    }

    pub fn start_resolved_stream(
        &self,
        track: &mut Track,
        resolved: &ResolvedStream,
        start_at_sec: f64,
    ) {
        let pos = start_at_sec.max(0.0);
        let seq = {
            let mut g = self.inner.lock().unwrap();
            if resolved.duration > 0 && track.duracion == 0 {
                track.duracion = resolved.duration;
            }
            let dur = if track.duracion > 0 {
                track.duracion as f64
            } else {
                resolved.duration as f64
            };
            Self::arm_playback_unlocked(&mut g, track, pos, dur)
        };
        self.backend
            .play_url(&resolved.stream_url, &resolved.http_headers, seq, pos);
    }

    pub fn toggle_pause(&self) -> bool {
        let paused = !self.backend.get_pause();
        self.backend.set_pause(paused);
        let now = Instant::now();
        let mut g = self.inner.lock().unwrap();
        if g.clock_playing {
            g.clock_pos += now.duration_since(g.clock_mono).as_secs_f64();
        }
        g.clock_playing = !paused && g.current_track.is_some();
        g.clock_mono = now;
        paused
    }

    pub fn seek_to_seconds(&self, seconds: f64) {
        let target = seconds.max(0.0);
        self.backend.seek_absolute(target);
        let mut g = self.inner.lock().unwrap();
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

    pub fn change_volume(&self, delta: i32) -> i32 {
        let vol = {
            let mut g = self.inner.lock().unwrap();
            g.volume = (g.volume + delta).clamp(0, 100);
            g.volume
        };
        self.backend.set_volume(vol);
        vol
    }

    pub fn toggle_mute(&self) -> bool {
        let muted = {
            let mut g = self.inner.lock().unwrap();
            g.muted = !g.muted;
            g.muted
        };
        self.backend.set_mute(muted);
        muted
    }

    pub fn toggle_shuffle(&self) -> bool {
        let mut g = self.inner.lock().unwrap();
        g.shuffle = !g.shuffle;
        if g.queue_items.is_empty() {
            return g.shuffle;
        }
        let mut rng = rand::thread_rng();

        if g.current_track.is_none() || g.current_index.is_none() {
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
        }

        let cur_idx = g.current_index.unwrap();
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
        } else if current_item.source == QueueSource::Context {
            if let Some(ctx_pos) = g
                .unshuffled_context
                .iter()
                .position(|t| t.youtube_id == current_item.track.youtube_id)
            {
                let restored_past: Vec<QueueItem> = g.unshuffled_context[..ctx_pos]
                    .iter()
                    .cloned()
                    .map(|t| QueueItem {
                        track: t,
                        source: QueueSource::Context,
                    })
                    .collect();
                let restored_future: Vec<QueueItem> = g.unshuffled_context[ctx_pos + 1..]
                    .iter()
                    .cloned()
                    .map(|t| QueueItem {
                        track: t,
                        source: QueueSource::Context,
                    })
                    .collect();
                let past_len = restored_past.len();
                let mut next_q = restored_past;
                next_q.push(current_item);
                next_q.extend_from_slice(user_block);
                next_q.extend(extra_user);
                next_q.extend(restored_future);
                next_q.extend(future_radio);
                g.queue_items = next_q;
                g.current_index = Some(past_len);
                return g.shuffle;
            }
        } else {
            let remaining_ids: std::collections::HashSet<String> = future_ctx
                .iter()
                .map(|i| i.track.youtube_id.clone())
                .collect();
            let ordered_ctx: Vec<QueueItem> = g
                .unshuffled_context
                .iter()
                .filter(|t| remaining_ids.contains(&t.youtube_id))
                .cloned()
                .map(|t| QueueItem {
                    track: t,
                    source: QueueSource::Context,
                })
                .collect();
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
        let mut g = self.inner.lock().unwrap();
        g.loop_mode = match g.loop_mode {
            LoopMode::Off => LoopMode::Queue,
            LoopMode::Queue => LoopMode::One,
            LoopMode::One => LoopMode::Off,
        };
        g.loop_mode
    }

    pub fn get_audio_activity(&self) -> (bool, f32) {
        let (has_track, vol, muted, playing_clock) = {
            let g = self.inner.lock().unwrap();
            (g.current_track.is_some(), g.volume, g.muted, g.clock_playing)
        };
        if !has_track || muted || vol <= 0 || !playing_clock {
            return (false, 0.0);
        }
        (true, vol as f32 / 100.0)
    }

    pub fn get_smooth_playback_state(&self) -> (Option<Track>, f64, f64, bool) {
        let g = self.inner.lock().unwrap();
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
            let g = self.inner.lock().unwrap();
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

        let Some(track) = track else {
            return PlayerStatus {
                current_track: None,
                is_playing: false,
                is_paused: false,
                time_pos: 0.0,
                duration: 0.0,
                progress_ratio: 0.0,
                volume: vol,
                muted,
                shuffle,
                loop_mode,
            };
        };

        if let Some(resume_pos) = pending_resume {
            let dur = track.duracion as f64;
            let ratio = if dur > 0.0 {
                (resume_pos / dur).clamp(0.0, 1.0)
            } else {
                0.0
            };
            return PlayerStatus {
                current_track: Some(track),
                is_playing: false,
                is_paused: true,
                time_pos: resume_pos,
                duration: dur,
                progress_ratio: ratio,
                volume: vol,
                muted,
                shuffle,
                loop_mode,
            };
        }

        if loading {
            let dur = track.duracion as f64;
            let ratio = if dur > 0.0 {
                (saved_pos / dur).clamp(0.0, 1.0)
            } else {
                0.0
            };
            {
                let mut g = self.inner.lock().unwrap();
                g.clock_dur = dur;
                g.clock_playing = false;
                g.clock_mono = Instant::now();
            }
            return PlayerStatus {
                current_track: Some(track),
                is_playing: false,
                is_paused: false,
                time_pos: saved_pos,
                duration: dur,
                progress_ratio: ratio,
                volume: vol,
                muted,
                shuffle,
                loop_mode,
            };
        }

        let (idle, paused, core_idle, file_loaded, raw_time, mpv_dur) =
            self.backend.get_playback_snapshot();
        let duration = if file_loaded && mpv_dur > 0.0 {
            mpv_dur
        } else {
            track.duracion as f64
        };
        let (time_pos, actually_playing) = if !idle && file_loaded {
            if let Some(rt) = raw_time {
                (rt.max(0.0), !paused && !core_idle)
            } else {
                (saved_pos, false)
            }
        } else {
            (if idle { 0.0 } else { saved_pos }, false)
        };
        let ui_playing = !idle && !paused;
        let ratio = if duration > 0.0 {
            (time_pos / duration).clamp(0.0, 1.0)
        } else {
            0.0
        };

        {
            let mut g = self.inner.lock().unwrap();
            if !g.loading_stream && g.active_play_seq == seq_before {
                g.clock_pos = time_pos;
                g.clock_dur = duration;
                g.clock_playing = actually_playing;
                g.clock_mono = Instant::now();
            }
        }

        PlayerStatus {
            current_track: Some(track),
            is_playing: ui_playing,
            is_paused: paused,
            time_pos,
            duration,
            progress_ratio: ratio,
            volume: vol,
            muted,
            shuffle,
            loop_mode,
        }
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

    #[test]
    fn test_build_mpv_equalizer_af() {
        assert_eq!(build_mpv_equalizer_af(&[0, 0, 0, 0, 0]), "");
        let af = build_mpv_equalizer_af(&[7, 5, 0, 0, 1]);
        assert!(af.starts_with("lavfi=["));
        assert!(af.contains("equalizer=f=60:t=q:w=1:g=7"));
        assert!(af.contains("equalizer=f=14000:t=q:w=1:g=1"));
    }
}

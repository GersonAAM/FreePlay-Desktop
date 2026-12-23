use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use strsim::{jaro_winkler, normalized_levenshtein};
use tokio::process::Command;
use tokio::sync::{watch, Mutex, OnceCell};
use url::Url;

use crate::core::clock::unix_now;
use crate::core::database::{app_data_dir, Track};
use crate::core::diagnostics::record_error;
use crate::core::net;
use crate::core::text::{
    brackets_re, channel_suffix_re, label_word_re, normalize, normalize_title, variant_tags,
    video_noise_re, TITLE_SEPARATORS,
};
use crate::core::ytdlp_update;

const MAX_STREAM_CACHE: usize = 64;
/// Datos que se piden a yt-dlp al resolver un video. El JSON completo ocupa
/// cientos de KB, casi todo formatos que no se usan.
const RESOLVE_TEMPLATE: &str = "%(.{url,http_headers,duration,artist,creator,track,subtitles})j";
/// Consultas de busqueda cuyos resultados se conservan para paginar.
const MAX_SEARCH_CACHE: usize = 8;

/// Plazos maximos para los procesos externos.
const YTDLP_QUERY_TIMEOUT: Duration = Duration::from_secs(45);
const YTDLP_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const TOOL_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Extensiones de audio que puede dejar yt-dlp en la carpeta offline.
const OFFLINE_EXTENSIONS: &[&str] = &[
    "opus", "m4a", "ogg", "webm", "mp3", "mp4", "aac", "mka", "mkv", "flac", "wav",
];

/// Ejecutable de una herramienta. Para yt-dlp manda la copia que mantiene la
/// app, si la hay.
pub fn resolve_tool_bin(name: &str) -> PathBuf {
    if name == "yt-dlp" {
        let managed = ytdlp_update::managed_bin();
        if managed.is_file() {
            return managed;
        }
    }
    system_tool_bin(name)
}

/// Como `resolve_tool_bin`, sin contar la copia de la app: junto al ejecutable
/// o en `PATH`.
pub fn system_tool_bin(name: &str) -> PathBuf {
    #[cfg(windows)]
    let bin_name = if name.ends_with(".exe") {
        name.to_string()
    } else {
        format!("{name}.exe")
    };
    #[cfg(not(windows))]
    let bin_name = name.to_string();

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let local = dir.join(&bin_name);
            if local.is_file() {
                return local;
            }
        }
    }
    PathBuf::from(bin_name)
}

pub fn configure_tokio_cmd(cmd: &mut Command) {
    // Si la tarea se cancela, se agota el plazo o se cierra la app, el
    // subproceso se termina en lugar de quedar huerfano.
    cmd.kill_on_drop(true);
    cmd.stdin(std::process::Stdio::null());
    #[cfg(target_os = "linux")]
    crate::core::child::die_with_app(cmd.as_std_mut());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

/// Ejecuta el comando y espera su salida como maximo `timeout`.
pub async fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> Result<Output> {
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(res) => Ok(res?),
        Err(_) => bail!(
            "El proceso excedio el tiempo maximo de {} s",
            timeout.as_secs()
        ),
    }
}

/// ID de video de YouTube: 11 caracteres de `[A-Za-z0-9_-]`.
pub fn is_valid_youtube_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn playlist_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{2,}$").unwrap())
}

fn youtube_host_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:https?://)?(?:(?:www|m|music)\.)?(?:youtube\.com|youtu\.be)/").unwrap()
    })
}

/// Palabras que distinguen versiones de una misma cancion. Solo se ignoran al
/// buscar duplicados; para la letra la version si importa.
fn version_noise_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\b(?:live\s+session|sessions|session|en\s+vivo|unplugged|acustico|acoustic|old\s+version|new\s+version|version)\b"
        ).unwrap()
    })
}

fn scheme_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*://").unwrap())
}

pub fn default_offline_dir() -> PathBuf {
    app_data_dir().join("offline")
}

/// Carpeta usada por versiones anteriores; solo se lee.
fn legacy_offline_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".local/share/termusic/offline"))
}

/// Parametro `list` de un enlace de YouTube, si lo tiene y es valido.
pub fn youtube_playlist_param(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    let cleaned = if scheme_re().is_match(trimmed) {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&cleaned).ok()?;
    let host = parsed.host_str()?.to_lowercase();
    if !matches!(
        host.as_str(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com"
    ) {
        return None;
    }
    let list = parsed
        .query_pairs()
        .find(|(k, v)| k == "list" && !v.is_empty())
        .map(|(_, v)| v.into_owned())?;
    playlist_id_re().is_match(&list).then_some(list)
}

/// Titulo reducido a la cancion, para detectar duplicados.
pub fn limpiar_titulo(titulo: &str) -> String {
    normalize_title(
        titulo,
        &[brackets_re(), video_noise_re(), version_noise_re()],
    )
}

pub(crate) fn limpiar_canal(canal: &str) -> String {
    normalize(canal, &[channel_suffix_re(), label_word_re()])
}

pub(crate) fn split_artist_song(raw_title: &str) -> Option<(String, String)> {
    let no_brackets = brackets_re().replace_all(raw_title, " ");
    for sep in TITLE_SEPARATORS {
        if let Some((left, right)) = no_brackets.split_once(sep) {
            let c_left = limpiar_titulo(left);
            let c_right = limpiar_titulo(right);
            if !c_left.is_empty() && !c_right.is_empty() {
                return Some((c_left, c_right));
            }
        }
    }
    None
}

fn sorted_tokens(clean_text: &str) -> String {
    let mut tokens: Vec<&str> = clean_text.split_whitespace().collect();
    tokens.sort_unstable();
    tokens.join(" ")
}

pub(crate) fn sim_ratio(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let jw = jaro_winkler(a, b);
    let lv = normalized_levenshtein(a, b);
    jw.max(lv)
}

pub fn calcular_similitud_pistas(a: &Track, b: &Track) -> f64 {
    if a.youtube_id == b.youtube_id {
        return 1.0;
    }
    let clean_a = limpiar_titulo(&a.titulo);
    let clean_b = limpiar_titulo(&b.titulo);
    if clean_a.is_empty() || clean_b.is_empty() {
        return 0.0;
    }
    if clean_a == clean_b {
        return 1.0;
    }

    let split_a = split_artist_song(&a.titulo);
    let split_b = split_artist_song(&b.titulo);

    if let (Some((p1_a, p2_a)), Some((p1_b, p2_b))) = (&split_a, &split_b) {
        let same_artist = sim_ratio(p1_a, p1_b);
        let swapped = sim_ratio(p1_a, p2_b).min(sim_ratio(p2_a, p1_b));
        if swapped > 0.78 {
            return swapped;
        }
        if same_artist > 0.80 {
            return sim_ratio(p2_a, p2_b);
        }
    }

    let chan_a = limpiar_canal(&a.canal);
    let chan_b = limpiar_canal(&b.canal);
    if let (Some((p1_a, p2_a)), None) = (&split_a, &split_b) {
        if !chan_b.is_empty() && (sim_ratio(p1_a, &chan_b) > 0.75 || chan_b.contains(p1_a.as_str()))
        {
            return sim_ratio(p2_a, &clean_b);
        }
    }
    if let (None, Some((p1_b, p2_b))) = (&split_a, &split_b) {
        if !chan_a.is_empty() && (sim_ratio(p1_b, &chan_a) > 0.75 || chan_a.contains(p1_b.as_str()))
        {
            return sim_ratio(&clean_a, p2_b);
        }
    }

    let direct = sim_ratio(&clean_a, &clean_b);
    let sorted = sim_ratio(&sorted_tokens(&clean_a), &sorted_tokens(&clean_b));
    direct.max(sorted)
}

pub fn es_pista_clon(candidata: &Track, referencias: &[Track], umbral: f64) -> bool {
    referencias
        .iter()
        .any(|r| calcular_similitud_pistas(candidata, r) > umbral)
}

fn lyrics_title_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b(?:letras?|lyrics?)\b").unwrap())
}

/// Umbral minimo de coincidencia de texto para considerar relevante un resultado.
const RELEVANCIA_MINIMA: f64 = 0.5;

/// Resultado de busqueda con los metadatos que usa el ranking.
#[derive(Debug, Clone)]
pub struct SearchCandidate {
    pub track: Track,
    pub verified: bool,
    pub views: u64,
}

/// Fraccion (0..1) de palabras de la consulta presentes en el titulo o el canal.
pub fn relevancia_busqueda(query: &str, track: &Track) -> f64 {
    let q = normalize(query, &[]);
    let q_tokens: Vec<&str> = q.split_whitespace().collect();
    if q_tokens.is_empty() {
        return 1.0;
    }
    let hay = normalize(&format!("{} {}", track.titulo, track.canal), &[]);
    let hay_tokens: Vec<&str> = hay.split_whitespace().collect();
    let hits = q_tokens
        .iter()
        .filter(|qt| {
            hay_tokens
                .iter()
                .any(|ht| ht == *qt || (qt.len() >= 4 && jaro_winkler(qt, ht) >= 0.92))
        })
        .count();
    hits as f64 / q_tokens.len() as f64
}

/// Canal verificado u oficial: insignia de verificado, canal "- Topic" o VEVO.
fn es_canal_oficial(channel: &str, verified_flag: bool) -> bool {
    let lower = channel.to_lowercase();
    verified_flag || lower.trim_end().ends_with("- topic") || lower.contains("vevo")
}

/// El titulo indica que el video muestra la letra ("Letra", "Lyrics", "Lyric Video").
pub fn titulo_indica_letra(titulo: &str) -> bool {
    lyrics_title_re().is_match(titulo)
}

/// Ordena resultados por niveles jerarquicos:
///
/// 1. Verificado + con letra.
/// 2. Verificado sin letra.
/// 3. No oficial + con letra.
/// 4. No oficial sin letra.
///
/// Dentro de cada nivel se desempata por vistas (mayor a menor) y luego por el
/// orden original de YouTube. Los resultados que no coinciden con la consulta
/// quedan al final, despues de los cuatro niveles.
pub fn rank_search_results(
    query: &str,
    candidates: Vec<SearchCandidate>,
    has_lyrics: impl Fn(&Track) -> bool,
) -> Vec<Track> {
    let mut scored: Vec<(u8, u64, usize, Track)> = candidates
        .into_iter()
        .enumerate()
        .map(|(pos, c)| {
            let level = if relevancia_busqueda(query, &c.track) < RELEVANCIA_MINIMA {
                5
            } else {
                let letra = has_lyrics(&c.track);
                match (c.verified, letra) {
                    (true, true) => 1,
                    (true, false) => 2,
                    (false, true) => 3,
                    (false, false) => 4,
                }
            };
            (level, c.views, pos, c.track)
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
    scored.into_iter().map(|(_, _, _, t)| t).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Video,
    Playlist,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedTarget {
    pub kind: TargetKind,
    pub resource_id: String,
    pub canonical_url: String,
}

/// Metadatos del video que sirven para buscar su letra.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VideoMeta {
    pub artist: Option<String>,
    pub track: Option<String>,
    /// Subtitulos manuales en formato json3: `(idioma, url)`.
    pub subtitles: Vec<(String, String)>,
}

impl VideoMeta {
    fn from_info(info: &Value) -> Self {
        let text = |key: &str| {
            info.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let json3 = |formats: &Value| -> Option<String> {
            formats
                .as_array()?
                .iter()
                .find(|f| f.get("ext").and_then(Value::as_str) == Some("json3"))?
                .get("url")?
                .as_str()
                .map(str::to_string)
        };
        let subtitles = info
            .get("subtitles")
            .and_then(Value::as_object)
            .map(|langs| {
                langs
                    .iter()
                    .filter_map(|(lang, formats)| Some((lang.clone(), json3(formats)?)))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            artist: text("artist").or_else(|| text("creator")),
            track: text("track"),
            subtitles,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedStream {
    pub youtube_id: String,
    pub stream_url: String,
    pub http_headers: HashMap<String, String>,
    pub duration: u64,
    pub expires_at: f64,
    #[serde(default)]
    pub meta: VideoMeta,
}

impl ResolvedStream {
    pub fn is_expired(&self) -> bool {
        unix_now() >= self.expires_at
    }
}

pub fn canonical_video_url(video_id: &str) -> Result<String> {
    if !is_valid_youtube_id(video_id) {
        bail!("ID de video de YouTube invalido: {video_id:?}");
    }
    Ok(format!("https://www.youtube.com/watch?v={video_id}"))
}

/// IDs de canal: `UC` seguido de 22 caracteres URL-safe.
pub fn is_valid_channel_id(id: &str) -> bool {
    id.len() == 24
        && id.starts_with("UC")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn canonical_playlist_url(playlist_id: &str) -> Result<String> {
    if !playlist_id_re().is_match(playlist_id) {
        bail!("ID de playlist de YouTube invalido: {playlist_id:?}");
    }
    Ok(format!(
        "https://www.youtube.com/playlist?list={playlist_id}"
    ))
}

pub fn is_youtube_url(text: &str) -> bool {
    let candidate = text.trim();
    if candidate.is_empty() {
        return false;
    }
    if candidate.to_lowercase().contains("googlevideo.com") {
        return true;
    }
    youtube_host_re().is_match(candidate)
}

pub fn normalize_youtube_url(raw_url: &str) -> Result<NormalizedTarget> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        bail!("La URL proporcionada esta vacia.");
    }
    let cleaned = if scheme_re().is_match(trimmed) {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };

    let parsed = Url::parse(&cleaned).context("URL invalida")?;
    let host = parsed.host_str().unwrap_or("").to_lowercase();

    if host.contains("googlevideo.com") {
        bail!(
            "Las URLs temporales de stream (googlevideo.com) no se pueden guardar ni normalizar."
        );
    }

    const VALID_HOSTS: &[&str] = &[
        "youtube.com",
        "www.youtube.com",
        "m.youtube.com",
        "music.youtube.com",
        "youtu.be",
        "www.youtu.be",
    ];
    if !VALID_HOSTS.contains(&host.as_str()) {
        bail!("Dominio no soportado: {host}");
    }

    let path_parts: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();

    let mut video_id: Option<String> = None;
    let mut list_id: Option<String> = None;
    for (k, v) in parsed.query_pairs() {
        if k == "v" && video_id.is_none() && !v.is_empty() {
            video_id = Some(v.into_owned());
        } else if k == "list" && list_id.is_none() && !v.is_empty() {
            list_id = Some(v.into_owned());
        }
    }

    if host == "youtu.be" || host == "www.youtu.be" {
        let vid = path_parts
            .first()
            .copied()
            .context("Enlace corto youtu.be sin identificador de video.")?;
        return Ok(NormalizedTarget {
            kind: TargetKind::Video,
            resource_id: vid.to_string(),
            canonical_url: canonical_video_url(vid)?,
        });
    }

    if path_parts.first().copied() == Some("playlist") {
        let pid = list_id.context("Enlace de playlist sin parametro 'list'.")?;
        let canonical = canonical_playlist_url(&pid)?;
        return Ok(NormalizedTarget {
            kind: TargetKind::Playlist,
            resource_id: pid,
            canonical_url: canonical,
        });
    }

    if path_parts.len() >= 2 && matches!(path_parts[0], "shorts" | "live" | "embed" | "v") {
        let vid = path_parts[1];
        return Ok(NormalizedTarget {
            kind: TargetKind::Video,
            resource_id: vid.to_string(),
            canonical_url: canonical_video_url(vid)?,
        });
    }

    if let Some(vid) = video_id {
        let canonical = canonical_video_url(&vid)?;
        return Ok(NormalizedTarget {
            kind: TargetKind::Video,
            resource_id: vid,
            canonical_url: canonical,
        });
    }

    if let Some(pid) = list_id {
        let canonical = canonical_playlist_url(&pid)?;
        return Ok(NormalizedTarget {
            kind: TargetKind::Playlist,
            resource_id: pid,
            canonical_url: canonical,
        });
    }

    bail!("No se encontro un ID de video o playlist valido en: {raw_url}")
}

fn parse_stream_expiry(stream_url: &str) -> f64 {
    if let Ok(parsed) = Url::parse(stream_url) {
        for (k, v) in parsed.query_pairs() {
            if k == "expire" {
                if let Ok(exp) = v.parse::<f64>() {
                    // Margen de 90 s antes de que caduque; si ya esta vencida o a
                    // punto de vencer, la entrada queda caducada en la cache.
                    return exp - 90.0;
                }
            }
        }
    }
    unix_now() + 1500.0
}

#[derive(Default)]
struct StreamCache {
    map: HashMap<String, ResolvedStream>,
    order: VecDeque<String>,
}

impl StreamCache {
    fn get(&mut self, vid: &str) -> Option<ResolvedStream> {
        let hit = self.map.get(vid)?.clone();
        if hit.is_expired() {
            self.map.remove(vid);
            self.order.retain(|id| id != vid);
            return None;
        }
        self.order.retain(|id| id != vid);
        self.order.push_back(vid.to_string());
        Some(hit)
    }

    fn insert(&mut self, resolved: ResolvedStream) {
        let vid = resolved.youtube_id.clone();
        self.map.insert(vid.clone(), resolved);
        self.order.retain(|id| id != &vid);
        self.order.push_back(vid);
        while self.order.len() > MAX_STREAM_CACHE {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
    }
}

impl StreamCache {
    /// Recupera las URLs aun vigentes de la sesion anterior.
    fn load(path: &Path) -> Self {
        let saved: Vec<ResolvedStream> = std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let mut cache = Self::default();
        for entry in saved {
            if !entry.is_expired()
                && is_valid_youtube_id(&entry.youtube_id)
                && entry.stream_url.starts_with("https://")
            {
                cache.insert(entry);
            }
        }
        cache
    }

    /// Entradas de la menos a la mas reciente, como las espera `load`.
    fn entries(&self) -> Vec<ResolvedStream> {
        self.order
            .iter()
            .filter_map(|id| self.map.get(id).cloned())
            .collect()
    }
}

/// Escribe `data` en `path` con permisos solo para el usuario: las URLs de
/// stream incluyen su direccion IP.
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("{}.part", std::process::id()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let res = opts
        .open(&tmp)
        .and_then(|mut f| f.write_all(data))
        .and_then(|_| std::fs::rename(&tmp, path));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Mientras exista, las consultas secundarias a yt-dlp (radio, Inicio, letras,
/// precargas) esperan: la cancion elegida tiene prioridad.
pub struct PlaybackPriority(Arc<watch::Sender<usize>>);

impl Drop for PlaybackPriority {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

/// Resultados ya obtenidos de una busqueda, para servir bloques sucesivos.
struct SearchPages {
    results: Vec<SearchCandidate>,
    exhausted: bool,
}

#[derive(Default)]
struct SearchCache {
    map: HashMap<String, SearchPages>,
    order: VecDeque<String>,
}

impl SearchCache {
    fn touch(&mut self, key: &str) {
        self.order.retain(|k| k != key);
        self.order.push_back(key.to_string());
        while self.order.len() > MAX_SEARCH_CACHE {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
    }
}

#[derive(Clone)]
pub struct YouTubeService {
    offline_dir: PathBuf,
    cache: Arc<Mutex<StreamCache>>,
    inflight: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    search_cache: Arc<Mutex<SearchCache>>,
    /// Donde se guardan las URLs resueltas entre sesiones, y su turno de escritura.
    cache_file: Option<PathBuf>,
    saving: Arc<Mutex<()>>,
    /// Canciones elegidas por el usuario que se estan resolviendo.
    priority: Arc<watch::Sender<usize>>,
}

impl YouTubeService {
    pub fn new(offline_dir: PathBuf) -> Self {
        Self {
            offline_dir,
            cache: Arc::new(Mutex::new(StreamCache::default())),
            inflight: Arc::new(Mutex::new(HashMap::new())),
            search_cache: Arc::new(Mutex::new(SearchCache::default())),
            cache_file: None,
            saving: Arc::default(),
            priority: Arc::new(watch::channel(0).0),
        }
    }

    pub fn default_service() -> Self {
        Self::new(default_offline_dir())
            .with_cache_file(dirs::cache_dir().map(|d| d.join("freeplay").join("streams.json")))
    }

    fn with_cache_file(mut self, path: Option<PathBuf>) -> Self {
        if let Some(path) = &path {
            self.cache = Arc::new(Mutex::new(StreamCache::load(path)));
        }
        self.cache_file = path;
        self
    }

    /// Da prioridad a la cancion que se va a reproducir hasta soltar el valor.
    pub fn prioritize_playback(&self) -> PlaybackPriority {
        self.priority.send_modify(|n| *n += 1);
        PlaybackPriority(self.priority.clone())
    }

    /// Espera a que no haya ninguna cancion elegida resolviendose. Llamar sin
    /// tener tomado el turno de una pista: la elegida podria necesitarlo.
    async fn yield_to_playback(&self) {
        let _ = self.priority.subscribe().wait_for(|n| *n == 0).await;
    }

    /// Guarda la URL en memoria y, en segundo plano, en disco.
    async fn remember(&self, resolved: ResolvedStream) {
        self.cache.lock().await.insert(resolved);
        let Some(path) = self.cache_file.clone() else {
            return;
        };
        let svc = self.clone();
        tokio::spawn(async move {
            // De una en una y leyendo la cache al llegar el turno: la ultima
            // escritura siempre contiene lo mas reciente.
            let _turn = svc.saving.lock().await;
            let entries = svc.cache.lock().await.entries();
            let _ = tokio::task::spawn_blocking(move || {
                if let Ok(data) = serde_json::to_vec(&entries) {
                    let _ = write_private(&path, &data);
                }
            })
            .await;
        });
    }

    async fn track_lock(&self, vid: &str) -> Arc<Mutex<()>> {
        let mut guard = self.inflight.lock().await;
        // Una tarea cancelada no llega a quitar su entrada.
        guard.retain(|_, lock| Arc::strong_count(lock) > 1);
        guard
            .entry(vid.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Quita la entrada de `inflight` si nadie mas la esta usando.
    async fn release_track_lock(&self, vid: &str, lock: Arc<Mutex<()>>) {
        let mut guard = self.inflight.lock().await;
        // Una referencia en el mapa y otra en `lock`: no hay otros esperando.
        if Arc::strong_count(&lock) <= 2 {
            guard.remove(vid);
        }
    }

    /// Ejecuta yt-dlp con `opts` y un unico argumento posicional `target`,
    /// separado por `--` para que nunca se interprete como opcion.
    async fn run_ytdlp_json(&self, opts: &[&str], target: &str) -> Result<Value> {
        net::ensure_online()?;
        let mut cmd = Command::new(resolve_tool_bin("yt-dlp"));
        cmd.args(opts).arg("--").arg(target);
        configure_tokio_cmd(&mut cmd);
        let output = net::run_online_cmd(&mut cmd, YTDLP_QUERY_TIMEOUT)
            .await
            .context("No se pudo ejecutar 'yt-dlp'. Asegurate de tenerlo instalado en PATH.")
            .inspect_err(|e| record_error("yt-dlp", &format!("{e:#}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let msg = stderr.trim();
            record_error("yt-dlp", msg);
            if msg.is_empty() {
                bail!("yt-dlp fallo con codigo {:?}", output.status.code());
            } else {
                bail!("yt-dlp error: {msg}");
            }
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let parsed: Value = serde_json::from_str(stdout.trim())
            .context("No se pudo parsear la salida JSON de yt-dlp")?;
        Ok(parsed)
    }

    fn entry_to_track(entry: &Value) -> Option<Track> {
        let obj = entry.as_object()?;
        let mut vid = obj
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !is_valid_youtube_id(&vid) {
            let url_candidate = obj
                .get("url")
                .and_then(|v| v.as_str())
                .or_else(|| obj.get("webpage_url").and_then(|v| v.as_str()))
                .unwrap_or("");
            if !url_candidate.is_empty() && is_youtube_url(url_candidate) {
                if let Ok(norm) = normalize_youtube_url(url_candidate) {
                    if norm.kind == TargetKind::Video {
                        vid = norm.resource_id;
                    }
                }
            }
        }
        if !is_valid_youtube_id(&vid) {
            return None;
        }

        let title = obj
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if title.is_empty() || title == "[Private video]" || title == "[Deleted video]" {
            return None;
        }

        let channel = obj
            .get("channel")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                obj.get("uploader")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                obj.get("artist")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or("Desconocido")
            .trim()
            .to_string();

        let duration = obj
            .get("duration")
            .and_then(|v| v.as_f64())
            .map(|d| d.max(0.0) as u64)
            .unwrap_or(0);

        let canonical = canonical_video_url(&vid).ok()?;
        Some(Track::new(vid, title, channel, duration, canonical))
    }

    fn entry_to_candidate(entry: &Value) -> Option<SearchCandidate> {
        let track = Self::entry_to_track(entry)?;
        let verified_flag = entry
            .get("channel_is_verified")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let views = entry
            .get("view_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let verified = es_canal_oficial(&track.canal, verified_flag);
        Some(SearchCandidate {
            track,
            verified,
            views,
        })
    }

    pub async fn search_or_extract(
        &self,
        query_or_url: &str,
        max_results: usize,
    ) -> Result<(String, Vec<Track>)> {
        let raw = query_or_url.trim();
        if raw.is_empty() {
            return Ok(("Vacio".to_string(), Vec::new()));
        }

        if is_youtube_url(raw) {
            let target = normalize_youtube_url(raw)?;
            if target.kind == TargetKind::Playlist {
                let info = self
                    .run_ytdlp_json(
                        &[
                            "--flat-playlist",
                            "--dump-single-json",
                            "--quiet",
                            "--no-warnings",
                            "--ignore-errors",
                        ],
                        &target.canonical_url,
                    )
                    .await?;
                let pl_title = info
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Playlist {}", target.resource_id));
                let tracks = info
                    .get("entries")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().filter_map(Self::entry_to_track).collect())
                    .unwrap_or_default();
                return Ok((format!("Playlist YT: {pl_title}"), tracks));
            }

            let mut info = self
                .run_ytdlp_json(
                    &[
                        "--flat-playlist",
                        "--no-playlist",
                        "--dump-single-json",
                        "--quiet",
                        "--no-warnings",
                    ],
                    &target.canonical_url,
                )
                .await?;
            if let Some(obj) = info.as_object_mut() {
                obj.insert("id".to_string(), Value::String(target.resource_id.clone()));
            }
            let track = Self::entry_to_track(&info)
                .context("El video es privado, fue eliminado o no esta disponible.")?;
            return Ok(("Enlace directo de YouTube".to_string(), vec![track]));
        }

        let search_target = format!("ytsearch{max_results}:{raw}");
        let info = self
            .run_ytdlp_json(
                &[
                    "--flat-playlist",
                    "--dump-single-json",
                    "--quiet",
                    "--no-warnings",
                    "--ignore-errors",
                ],
                &search_target,
            )
            .await?;
        let tracks = info
            .get("entries")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(Self::entry_to_track).collect())
            .unwrap_or_default();
        Ok((format!("YouTube: '{raw}'"), tracks))
    }

    /// Obtiene un bloque de resultados de busqueda empezando en `offset`.
    /// yt-dlp siempre recorre la busqueda desde el primer resultado, asi que
    /// los resultados se guardan y cada nueva consulta pide el doble de lo
    /// que ya habia: el costo total crece de forma lineal, no cuadratica.
    pub async fn search_candidates(
        &self,
        query: &str,
        offset: usize,
        count: usize,
    ) -> Result<Vec<SearchCandidate>> {
        let raw = query.trim();
        if raw.is_empty() || count == 0 {
            return Ok(Vec::new());
        }
        let end = offset + count;
        let key = raw.to_lowercase();

        let fetch_n = {
            let mut cache = self.search_cache.lock().await;
            if offset == 0 {
                // Una busqueda nueva siempre trae resultados frescos.
                cache.map.remove(&key);
            }
            match cache.map.get(&key) {
                Some(p) if p.exhausted || p.results.len() >= end => {
                    let out = p.results.iter().skip(offset).take(count).cloned().collect();
                    cache.touch(&key);
                    return Ok(out);
                }
                Some(p) => end.max(p.results.len() * 2),
                None => end,
            }
        };

        let search_target = format!("ytsearch{fetch_n}:{raw}");
        let info = self
            .run_ytdlp_json(
                &[
                    "--flat-playlist",
                    "--dump-single-json",
                    "--quiet",
                    "--no-warnings",
                    "--ignore-errors",
                ],
                &search_target,
            )
            .await?;
        let results: Vec<SearchCandidate> = info
            .get("entries")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(Self::entry_to_candidate).collect())
            .unwrap_or_default();
        let raw_count = info
            .get("entries")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);

        let out: Vec<SearchCandidate> = results.iter().skip(offset).take(count).cloned().collect();
        let mut cache = self.search_cache.lock().await;
        cache.map.insert(
            key.clone(),
            SearchPages {
                exhausted: raw_count < fetch_n,
                results,
            },
        );
        cache.touch(&key);
        Ok(out)
    }

    /// Igual que `search_candidates`, pero en el orden original de YouTube.
    pub async fn search_block(
        &self,
        query: &str,
        offset: usize,
        count: usize,
    ) -> Result<Vec<Track>> {
        Ok(self
            .search_candidates(query, offset, count)
            .await?
            .into_iter()
            .map(|c| c.track)
            .collect())
    }

    /// Busca en YouTube la version que mejor coincide con una cancion de otra
    /// plataforma, usando la duracion para descartar en vivo, covers o remixes.
    pub async fn find_best_match(
        &self,
        artist: &str,
        title: &str,
        duration_secs: u64,
    ) -> Option<Track> {
        self.yield_to_playback().await;
        let query = if artist.trim().is_empty() {
            title.trim().to_string()
        } else {
            format!("{} - {}", artist.trim(), title.trim())
        };
        let candidates = self.search_block(&query, 0, 5).await.ok()?;
        let original = variant_tags(title);

        candidates
            .into_iter()
            .enumerate()
            .map(|(rank, tr)| {
                let mut score = rank as f64 * 4.0;
                if duration_secs > 0 && tr.duracion > 0 {
                    score += (tr.duracion as f64 - duration_secs as f64).abs();
                }
                let extra = variant_tags(&tr.titulo).difference(&original).count();
                score += 60.0 * extra as f64;
                (score, tr)
            })
            .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(_, tr)| tr)
    }

    /// Busca el canal oficial de un artista: devuelve `(channel_id, nombre)`.
    /// Solo acepta canales cuyo nombre coincide con el artista, prefiriendo
    /// los verificados, para no confundirlo con canales de letras o fans.
    pub async fn find_artist_channel(&self, artist: &str) -> Option<(String, String)> {
        self.yield_to_playback().await;
        let key = limpiar_canal(artist);
        if key.is_empty() {
            return None;
        }
        let target = format!("ytsearch10:{}", artist.trim());
        let info = self
            .run_ytdlp_json(
                &[
                    "--flat-playlist",
                    "--dump-single-json",
                    "--quiet",
                    "--no-warnings",
                    "--ignore-errors",
                ],
                &target,
            )
            .await
            .ok()?;
        let mut best: Option<(f64, String, String)> = None;
        for entry in info.get("entries")?.as_array()? {
            let id = entry
                .get("channel_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = entry
                .get("channel")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !is_valid_channel_id(id) || name.is_empty() {
                continue;
            }
            let sim = sim_ratio(&limpiar_canal(name), &key);
            if sim < 0.85 {
                continue;
            }
            let verified = entry
                .get("channel_is_verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let score = sim + if verified { 1.0 } else { 0.0 };
            if best.as_ref().is_none_or(|b| score > b.0) {
                best = Some((score, id.to_string(), name.to_string()));
            }
        }
        best.map(|(_, id, name)| (id, name))
    }

    /// Albumes y sencillos de un canal, del mas reciente al mas antiguo:
    /// `(playlist_id, titulo)`.
    pub async fn channel_releases(
        &self,
        channel_id: &str,
        max: usize,
    ) -> Result<Vec<(String, String)>> {
        self.yield_to_playback().await;
        if !is_valid_channel_id(channel_id) {
            bail!("ID de canal de YouTube invalido: {channel_id:?}");
        }
        let url = format!("https://www.youtube.com/channel/{channel_id}/releases");
        let max_str = max.to_string();
        let info = self
            .run_ytdlp_json(
                &[
                    "--flat-playlist",
                    "--playlist-end",
                    &max_str,
                    "--dump-single-json",
                    "--quiet",
                    "--no-warnings",
                    "--ignore-errors",
                ],
                &url,
            )
            .await?;
        let releases = info
            .get("entries")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|e| {
                        let id = e.get("id").and_then(Value::as_str)?;
                        let title = e.get("title").and_then(Value::as_str)?.trim();
                        (canonical_playlist_url(id).is_ok() && !title.is_empty())
                            .then(|| (id.to_string(), title.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(releases)
    }

    /// Canciones de una playlist (o album) de YouTube, en su orden original.
    pub async fn playlist_tracks(&self, playlist_id: &str) -> Result<Vec<Track>> {
        self.yield_to_playback().await;
        let url = canonical_playlist_url(playlist_id)?;
        let info = self
            .run_ytdlp_json(
                &[
                    "--flat-playlist",
                    "--dump-single-json",
                    "--quiet",
                    "--no-warnings",
                    "--ignore-errors",
                ],
                &url,
            )
            .await?;
        Ok(info
            .get("entries")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Self::entry_to_track).collect())
            .unwrap_or_default())
    }

    pub async fn obtener_recomendaciones(
        &self,
        video_id: &str,
        pista_actual: Option<&Track>,
        historial_reciente: &[Track],
        cola_actual: &[Track],
        max_extract: usize,
        similarity_threshold: f64,
    ) -> Vec<Track> {
        if !is_valid_youtube_id(video_id) {
            return Vec::new();
        }
        self.yield_to_playback().await;
        let mix_url = format!("https://www.youtube.com/watch?v={video_id}&list=RD{video_id}");
        let max_str = max_extract.to_string();
        let mut raw_entries: Vec<Value> = self
            .run_ytdlp_json(
                &[
                    "--flat-playlist",
                    "--yes-playlist",
                    "--playlist-end",
                    &max_str,
                    "--dump-single-json",
                    "--quiet",
                    "--no-warnings",
                    "--ignore-errors",
                ],
                &mix_url,
            )
            .await
            .ok()
            .and_then(|v| v.get("entries").and_then(|e| e.as_array()).cloned())
            .unwrap_or_default();

        if raw_entries.is_empty() {
            if let Some(cur) = pista_actual {
                let seed_query = limpiar_titulo(&format!("{} mix", cur.canal));
                if !seed_query.is_empty() {
                    let target = format!("ytsearch15:{seed_query}");
                    raw_entries = self
                        .run_ytdlp_json(
                            &[
                                "--flat-playlist",
                                "--dump-single-json",
                                "--quiet",
                                "--no-warnings",
                                "--ignore-errors",
                            ],
                            &target,
                        )
                        .await
                        .ok()
                        .and_then(|v| v.get("entries").and_then(|e| e.as_array()).cloned())
                        .unwrap_or_default();
                }
            }
        }

        let mut referencias: Vec<Track> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();
        seen_ids.insert(video_id.to_string());

        if let Some(cur) = pista_actual {
            seen_ids.insert(cur.youtube_id.clone());
            referencias.push(cur.clone());
        }
        for item in historial_reciente.iter().rev().take(15) {
            seen_ids.insert(item.youtube_id.clone());
            referencias.push(item.clone());
        }
        for item in cola_actual {
            seen_ids.insert(item.youtube_id.clone());
            referencias.push(item.clone());
        }

        let mut recomendadas = Vec::new();
        for entry in &raw_entries {
            let Some(candidata) = Self::entry_to_track(entry) else {
                continue;
            };
            if seen_ids.contains(&candidata.youtube_id) {
                continue;
            }
            if candidata.duracion > 1080 {
                continue;
            }
            if es_pista_clon(&candidata, &referencias, similarity_threshold) {
                continue;
            }
            seen_ids.insert(candidata.youtube_id.clone());
            referencias.push(candidata.clone());
            recomendadas.push(candidata);
        }
        recomendadas
    }

    /// Busca un archivo offline ya descargado (tambien en la carpeta antigua).
    pub fn find_existing_offline_file(&self, youtube_id: &str) -> Option<PathBuf> {
        find_offline_in(&self.offline_dir, youtube_id)
            .or_else(|| legacy_offline_dir().and_then(|d| find_offline_in(&d, youtube_id)))
    }

    /// Borra la descarga de una cancion de la carpeta de la aplicacion. Nunca
    /// toca archivos de otras carpetas.
    pub fn delete_offline_file(&self, youtube_id: &str) {
        while let Some(path) = find_offline_in(&self.offline_dir, youtube_id) {
            if std::fs::remove_file(path).is_err() {
                return;
            }
        }
    }

    pub async fn download_track_offline(&self, track: &Track) -> Result<PathBuf> {
        let norm = normalize_youtube_url(&track.url_permanente)?;
        let vid = norm.resource_id;
        // Dos playlists pueden descargar la misma cancion a la vez.
        let key = format!("offline:{vid}");
        let lock = self.track_lock(&key).await;
        let result = {
            let _guard = lock.lock().await;
            self.download_locked(track, vid, &norm.canonical_url).await
        };
        self.release_track_lock(&key, lock).await;
        result
    }

    async fn download_locked(&self, track: &Track, vid: String, url: &str) -> Result<PathBuf> {
        let offline_dir = self.offline_dir.clone();
        let local = track.ruta_local.clone();
        let svc = self.clone();
        let vid_c = vid.clone();
        let existing = tokio::task::spawn_blocking(move || -> Result<Option<PathBuf>> {
            if let Some(local) = local {
                let p = PathBuf::from(local);
                if p.is_file() && p.metadata().map(|m| m.len() > 0).unwrap_or(false) {
                    return Ok(Some(p));
                }
            }
            std::fs::create_dir_all(&offline_dir)?;
            Ok(svc.find_existing_offline_file(&vid_c))
        })
        .await??;
        if let Some(p) = existing {
            return Ok(p);
        }

        self.yield_to_playback().await;
        let has_ffmpeg = ffmpeg_available().await;
        let outtmpl = self.offline_dir.join(format!("{vid}.%(ext)s"));
        let outtmpl_str = outtmpl.to_string_lossy().to_string();

        let mut args = vec![
            "--no-playlist",
            "--quiet",
            "--no-warnings",
            "--no-simulate",
            "--print",
            "after_move:filepath",
            "-o",
            &outtmpl_str,
        ];
        if has_ffmpeg {
            args.extend_from_slice(&["-f", "bestaudio/best", "-x", "--audio-format", "best"]);
        } else {
            args.extend_from_slice(&["-f", "bestaudio[ext=m4a]/bestaudio/best"]);
        }

        let mut cmd = Command::new(resolve_tool_bin("yt-dlp"));
        cmd.args(&args).arg("--").arg(url);
        configure_tokio_cmd(&mut cmd);
        net::ensure_online()?;
        let mut partial = PartialDownload {
            dir: &self.offline_dir,
            id: &vid,
            finished: false,
        };
        let output = net::run_online_cmd(&mut cmd, YTDLP_DOWNLOAD_TIMEOUT).await;
        partial.finished = true;
        drop(partial);
        let output = output
            .context("No se pudo ejecutar yt-dlp para descarga offline")
            .inspect_err(|e| record_error("Descarga", &format!("{e:#}")))?;
        if !output.status.success() {
            record_error("Descarga", &String::from_utf8_lossy(&output.stderr));
            bail!("Fallo la descarga offline de '{}'", track.titulo);
        }

        // Ruta real que reporta yt-dlp (la extension depende del formato).
        let printed = String::from_utf8_lossy(&output.stdout)
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(PathBuf::from);
        let offline_dir = self.offline_dir.clone();
        let svc = self.clone();
        let found = tokio::task::spawn_blocking(move || {
            printed
                .filter(|p| p.starts_with(&offline_dir) && p.is_file())
                .or_else(|| svc.find_existing_offline_file(&vid))
        })
        .await?;
        found.with_context(|| {
            format!(
                "No se pudo guardar el archivo offline para '{}'.",
                track.titulo
            )
        })
    }

    pub async fn resolve_audio_stream(
        &self,
        track: &Track,
        force_refresh: bool,
    ) -> Result<ResolvedStream> {
        // Incluso una URL ya resuelta haria que mpv descargue el audio.
        net::ensure_online()?;
        let norm = normalize_youtube_url(&track.url_permanente)?;
        let vid = norm.resource_id.clone();

        let lock = self.track_lock(&vid).await;
        let result = {
            let _guard = lock.lock().await;
            self.resolve_locked(track, &norm, force_refresh).await
        };
        self.release_track_lock(&vid, lock).await;
        result
    }

    async fn resolve_locked(
        &self,
        track: &Track,
        norm: &NormalizedTarget,
        force_refresh: bool,
    ) -> Result<ResolvedStream> {
        let vid = norm.resource_id.clone();
        if !force_refresh {
            let mut cache = self.cache.lock().await;
            if let Some(hit) = cache.get(&vid) {
                return Ok(hit);
            }
        }

        let info = self
            .run_ytdlp_json(
                &[
                    "-f",
                    "bestaudio/best",
                    "--print",
                    RESOLVE_TEMPLATE,
                    "--no-playlist",
                    "--quiet",
                    "--no-warnings",
                ],
                &norm.canonical_url,
            )
            .await?;

        let stream_url = info
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .with_context(|| {
                format!(
                    "No fue posible resolver el stream de audio para '{}'.",
                    track.titulo
                )
            })?;

        let mut headers = HashMap::new();
        if let Some(obj) = info.get("http_headers").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    if is_safe_header(k, s) {
                        headers.insert(k.clone(), s.to_string());
                    }
                }
            }
        }

        let duration = info
            .get("duration")
            .and_then(|v| v.as_f64())
            .map(|d| d.max(0.0) as u64)
            .filter(|&d| d > 0)
            .unwrap_or(track.duracion);

        let resolved = ResolvedStream {
            youtube_id: vid,
            expires_at: parse_stream_expiry(&stream_url),
            stream_url,
            http_headers: headers,
            duration,
            meta: VideoMeta::from_info(&info),
        };

        self.remember(resolved.clone()).await;
        Ok(resolved)
    }

    /// Deja resuelto el stream de una pista que quiza suene despues.
    pub async fn preload_stream(&self, track: &Track) -> Result<ResolvedStream> {
        self.yield_to_playback().await;
        self.resolve_audio_stream(track, false).await
    }

    /// Metadatos del video. Comparte consulta con la resolucion del stream: si
    /// la cancion acaba de resolverse, no se vuelve a llamar a yt-dlp.
    pub async fn video_meta(&self, track: &Track) -> Result<VideoMeta> {
        Ok(self.preload_stream(track).await?.meta)
    }
}

/// Cabecera HTTP sin saltos de linea ni caracteres de control.
pub fn is_safe_header(name: &str, value: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_graphic() && b != b':')
        && !value.chars().any(|c| c == '\r' || c == '\n' || c == '\0')
}

/// Al cancelar una descarga, borra los archivos a medias que deja yt-dlp. Si
/// termina con error se conservan: el siguiente intento los continua.
struct PartialDownload<'a> {
    dir: &'a Path,
    id: &'a str,
    finished: bool,
}

impl Drop for PartialDownload<'_> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let prefix = format!("{}.", self.id);
        for entry in std::fs::read_dir(self.dir).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

fn find_offline_in(dir: &Path, youtube_id: &str) -> Option<PathBuf> {
    if !is_valid_youtube_id(youtube_id) || !dir.is_dir() {
        return None;
    }
    OFFLINE_EXTENSIONS.iter().find_map(|ext| {
        let cand = dir.join(format!("{youtube_id}.{ext}"));
        cand.metadata()
            .ok()
            .filter(|m| m.is_file() && m.len() > 0)
            .map(|_| cand)
    })
}

/// Detecta ffmpeg una sola vez por sesion.
async fn ffmpeg_available() -> bool {
    static HAS_FFMPEG: OnceCell<bool> = OnceCell::const_new();
    *HAS_FFMPEG.get_or_init(|| which_exists("ffmpeg")).await
}

async fn which_exists(bin: &str) -> bool {
    let resolved = resolve_tool_bin(bin);
    if resolved.is_file() {
        return true;
    }
    #[cfg(windows)]
    let check_bin = "where";
    #[cfg(not(windows))]
    let check_bin = "which";
    let mut cmd = Command::new(check_bin);
    cmd.arg(bin);
    configure_tokio_cmd(&mut cmd);
    run_with_timeout(&mut cmd, TOOL_CHECK_TIMEOUT)
        .await
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_youtube_urls() {
        let v1 = normalize_youtube_url("https://youtu.be/dQw4w9WgXcQ?t=10").unwrap();
        assert_eq!(v1.kind, TargetKind::Video);
        assert_eq!(v1.resource_id, "dQw4w9WgXcQ");
        assert_eq!(
            v1.canonical_url,
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );

        let v2 = normalize_youtube_url("music.youtube.com/watch?v=dQw4w9WgXcQ&list=RDdQw4w9WgXcQ")
            .unwrap();
        assert_eq!(v2.kind, TargetKind::Video);
        assert_eq!(v2.resource_id, "dQw4w9WgXcQ");

        let pl = normalize_youtube_url("https://www.youtube.com/playlist?list=PL12345").unwrap();
        assert_eq!(pl.kind, TargetKind::Playlist);
        assert_eq!(pl.resource_id, "PL12345");

        assert!(normalize_youtube_url("https://rr1---sn.googlevideo.com/videoplayback").is_err());

        assert_eq!(
            youtube_playlist_param("https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL12345")
                .as_deref(),
            Some("PL12345")
        );
        assert_eq!(youtube_playlist_param("https://youtu.be/dQw4w9WgXcQ"), None);
        assert_eq!(
            youtube_playlist_param("https://evil.com/watch?list=PL12345"),
            None
        );
    }

    #[test]
    fn test_limpieza_conserva_alfabetos_no_latinos() {
        assert_eq!(
            limpiar_titulo("YOASOBI「アイドル」Official Music Video"),
            "yoasobi アイドル"
        );
        assert!(!limpiar_titulo("Кино - Группа крови").is_empty());
        assert!(!limpiar_canal("아이유").is_empty());
        let t = Track::new(
            "aaaaaaaaaa1",
            "Кино - Группа крови",
            "Кино",
            280,
            "https://www.youtube.com/watch?v=aaaaaaaaaa1",
        );
        assert!(relevancia_busqueda("Группа крови", &t) > 0.9);
        assert!(relevancia_busqueda("otra cosa", &t) < 0.5);
    }

    #[test]
    fn test_expiracion_stream() {
        let past = format!(
            "https://x.googlevideo.com/videoplayback?expire={}",
            unix_now() as u64 - 10
        );
        assert!(parse_stream_expiry(&past) < unix_now());
        let future = unix_now() + 3600.0;
        let url = format!(
            "https://x.googlevideo.com/videoplayback?expire={}",
            future as u64
        );
        assert!(parse_stream_expiry(&url) <= future);
    }

    fn stream(id: &str, expires_in: f64) -> ResolvedStream {
        ResolvedStream {
            youtube_id: id.to_string(),
            stream_url: format!("https://x.googlevideo.com/{id}"),
            http_headers: HashMap::new(),
            duration: 10,
            expires_at: unix_now() + expires_in,
            meta: VideoMeta::default(),
        }
    }

    #[tokio::test]
    async fn las_urls_vigentes_sobreviven_al_reinicio() {
        let dir = std::env::temp_dir().join(format!("fp_streams_{}", std::process::id()));
        let file = dir.join("streams.json");
        let svc = YouTubeService::new(dir.clone()).with_cache_file(Some(file.clone()));
        svc.remember(stream("aaaaaaaaaa1", 3600.0)).await;
        svc.remember(stream("aaaaaaaaaa2", -1.0)).await;
        for _ in 0..200 {
            if StreamCache::load(&file).map.contains_key("aaaaaaaaaa1")
                && svc.saving.try_lock().is_ok()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let mut loaded = StreamCache::load(&file);
        assert!(loaded.get("aaaaaaaaaa1").is_some());
        assert!(loaded.get("aaaaaaaaaa2").is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn lo_secundario_espera_a_la_cancion_elegida() {
        let svc = YouTubeService::new(PathBuf::new());
        let (first, second) = (svc.prioritize_playback(), svc.prioritize_playback());
        let wait = || tokio::time::timeout(Duration::from_millis(30), svc.yield_to_playback());
        assert!(wait().await.is_err());
        drop(first);
        assert!(wait().await.is_err());
        drop(second);
        assert!(wait().await.is_ok());
    }

    #[test]
    fn borrar_una_descarga_no_toca_las_demas() {
        let dir = std::env::temp_dir().join(format!("fp_offline_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "aaaaaaaaaa1.opus",
            "aaaaaaaaaa1.webm.part",
            "aaaaaaaaaa2.m4a",
        ] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let svc = YouTubeService::new(dir.clone());
        svc.delete_offline_file("aaaaaaaaaa1");
        svc.delete_offline_file("../../etc/x");
        assert!(!dir.join("aaaaaaaaaa1.opus").exists());
        drop(PartialDownload {
            dir: &dir,
            id: "aaaaaaaaaa1",
            finished: false,
        });
        assert!(!dir.join("aaaaaaaaaa1.webm.part").exists());
        assert!(dir.join("aaaaaaaaaa2.m4a").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn metadatos_del_video() {
        let info = serde_json::json!({
            "creator": " Artista ",
            "track": "",
            "subtitles": {
                "es": [{"ext": "vtt", "url": "v"}, {"ext": "json3", "url": "j"}],
                "live_chat": [{"ext": "json"}],
            },
        });
        let meta = VideoMeta::from_info(&info);
        assert_eq!(meta.artist.as_deref(), Some("Artista"));
        assert_eq!(meta.track, None);
        assert_eq!(meta.subtitles, vec![("es".to_string(), "j".to_string())]);
    }

    #[test]
    fn test_cabeceras_seguras() {
        assert!(is_safe_header("User-Agent", "Mozilla/5.0"));
        assert!(!is_safe_header("User-Agent", "x\r\nInjected: 1"));
        assert!(!is_safe_header("Bad Name", "x"));
    }

    #[test]
    fn test_anti_clones_similarity() {
        let orig = Track::new(
            "abc12345678",
            "Daft Punk - Instant Crush (Official Video)",
            "Daft Punk",
            337,
            "https://www.youtube.com/watch?v=abc12345678",
        );
        let clone = Track::new(
            "xyz98765432",
            "Instant Crush - Daft Punk (Lyrics / Audio Oficial)",
            "LyricsChannel",
            335,
            "https://www.youtube.com/watch?v=xyz98765432",
        );
        let other = Track::new(
            "def11122233",
            "Tame Impala - Let It Happen",
            "Tame Impala",
            467,
            "https://www.youtube.com/watch?v=def11122233",
        );
        assert!(es_pista_clon(&clone, std::slice::from_ref(&orig), 0.72));
        assert!(!es_pista_clon(&other, &[orig], 0.72));
    }

    fn cand(id: &str, title: &str, channel: &str, verified: bool, views: u64) -> SearchCandidate {
        SearchCandidate {
            track: Track::new(id, title, channel, 200, canonical_video_url(id).unwrap()),
            verified,
            views,
        }
    }

    #[test]
    fn test_ranking_por_niveles() {
        let results = vec![
            cand(
                "aaaaaaaaaa1",
                "Bad Bunny - DtMF (Cover)",
                "Fan Covers",
                false,
                9_000_000,
            ),
            cand(
                "aaaaaaaaaa2",
                "Bad Bunny - DtMF (Letra)",
                "Lyrics Fan",
                false,
                50_000,
            ),
            cand("aaaaaaaaaa3", "DtMF", "Bad Bunny - Topic", true, 1_000_000),
            cand(
                "aaaaaaaaaa4",
                "Bad Bunny - DtMF (Lyric Video)",
                "Bad Bunny",
                true,
                500_000,
            ),
            cand(
                "aaaaaaaaaa5",
                "Gatitos graciosos compilacion",
                "Random",
                true,
                99_000_000,
            ),
            cand("aaaaaaaaaa6", "DtMF", "Bad Bunny - Topic", true, 2_000_000),
        ];
        let ranked = rank_search_results("bad bunny dtmf", results, |t| {
            titulo_indica_letra(&t.titulo)
        });
        let ids: Vec<&str> = ranked.iter().map(|t| t.youtube_id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "aaaaaaaaaa4",
                "aaaaaaaaaa6",
                "aaaaaaaaaa3",
                "aaaaaaaaaa2",
                "aaaaaaaaaa1",
                "aaaaaaaaaa5"
            ]
        );
    }
}

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Rect, RichText, Sense,
    Stroke, UiBuilder, Vec2,
};
use tokio::sync::mpsc;

use crate::core::audio_fft::{AudioCaptureEngine, ShapeMode};
use crate::core::covers::{build_http_client, fetch_youtube_cover, import_custom_cover, remove_custom_cover_file};
use crate::core::database::{
    format_seconds, MusicDatabase, Playlist, PlaylistSort, Track,
};
use crate::core::lyrics::{
    find_active_line_index, is_verified_lyrics_payload, parse_lyrics_payload, tag_verified_lyrics,
    LyricsDocument, LyricsService,
};
use crate::core::player::{
    AudioPlayer, LoopMode, PlayerEvent, PlayerStatus, QueueItem, QueueSource, EQ_BAND_LABELS,
    EQ_MAX_DB, EQ_MIN_DB, EQ_PRESETS,
};
use crate::core::importer::{self, ImportSource, ImportedTracks};
use crate::core::home::{self, HomeAlbum, HomeFeed};
use crate::core::{net, share};
use crate::core::recommender::{
    artist_key, rank_recommendations, reward_for, DimScores, ListenEvent, RankContext, RecommenderSettings,
    WeightMode, DIM_DESCRIPTIONS, DIM_NAMES, NUM_DIMS,
};
use crate::core::audio_fft::ColorMode;
use crate::core::youtube::{
    is_youtube_url, rank_search_results, titulo_indica_letra, ResolvedStream, SearchCandidate, YouTubeService,
};
use crate::gui::covers::{CoverArt, CoverCache};
use crate::gui::visualizer::{paint_visualizer, GuiVisualizerState};
use crate::gui::widgets::{
    darken, icon_button, lerp_color, paint_cover, paint_gradient, paint_icon, paint_playing_bars,
    paint_vertical_gradient, pill, round_fill_button, seed_color, soft_button, soft_shadow,
    thin_slider, trunc_galley, Icon,
};

// Paleta oscura inspirada en Apple Music / Spotify
// Paleta: base #20062D; acentos #EC375D, #E53174, #E12F9F, #D836BF, #C430D0
const PAL_CREAM: Color32 = Color32::from_rgb(0xf9, 0xf0, 0xf6);
const PAL_ROSE: Color32 = Color32::from_rgb(0xec, 0x37, 0x5d);
const PAL_RASPBERRY: Color32 = Color32::from_rgb(0xe5, 0x31, 0x74);
const PAL_MAGENTA: Color32 = Color32::from_rgb(0xe1, 0x2f, 0x9f);
const PAL_ORCHID: Color32 = Color32::from_rgb(0xd8, 0x36, 0xbf);
const PAL_VIOLET: Color32 = Color32::from_rgb(0xc4, 0x30, 0xd0);
const PAL_PLUM: Color32 = Color32::from_rgb(0x4a, 0x14, 0x60);
const PAL_BASE: Color32 = Color32::from_rgb(0x20, 0x06, 0x2d);

const BG_BASE: Color32 = PAL_BASE;
const BG_SIDEBAR: Color32 = Color32::from_rgb(0x17, 0x04, 0x21);
const BG_BAR: Color32 = Color32::from_rgb(0x2a, 0x0a, 0x3a);
const BG_CARD: Color32 = Color32::from_rgb(0x2e, 0x0c, 0x40);
const BG_ELEVATED: Color32 = Color32::from_rgb(0x3d, 0x15, 0x53);
const BG_HOVER: Color32 = Color32::from_rgb(0x36, 0x11, 0x4a);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(0x47, 0x1a, 0x5e);
const ACCENT_PRIMARY: Color32 = PAL_RASPBERRY;
const ACCENT_CYAN: Color32 = PAL_ORCHID;
const ACCENT_GREEN: Color32 = Color32::from_rgb(0x5f, 0xc9, 0x8a);
const ACCENT_RED: Color32 = PAL_ROSE;
const TEXT_PRIMARY: Color32 = PAL_CREAM;
const TEXT_SECONDARY: Color32 = Color32::from_rgb(0xc8, 0xb6, 0xd2);
const TEXT_MUTED: Color32 = Color32::from_rgb(0x8e, 0x78, 0x9c);

const ROW_H: f32 = 58.0;
/// Canciones que se piden a YouTube en cada bloque de resultados.
const SEARCH_BLOCK: usize = 20;
/// Canciones de Spotify/Apple Music que se buscan en YouTube a la vez al importar.
const IMPORT_CONCURRENCY: usize = 4;
/// Intervalos de repintado: animaciones fluidas, barra de progreso e inactivo.
const REPAINT_ANIMATION: Duration = Duration::from_millis(16);
const REPAINT_PLAYING: Duration = Duration::from_millis(250);
const REPAINT_ROW_ANIMATION: Duration = Duration::from_millis(50);
/// Cada cuanto se comprueba si el contenido del Inicio esta desactualizado.
const HOME_RECHECK: Duration = Duration::from_secs(30 * 60);

/// Modo edicion de una playlist: nombre, portada y orden de canciones.
/// Los cambios de nombre y orden se aplican al pulsar Guardar.
struct PlaylistEdit {
    playlist_id: i64,
    name: String,
    tracks: Vec<Track>,
    /// Orden con el que se abrio la edicion, para saber si se reordeno.
    original_ids: Vec<i64>,
    drag_from: Option<usize>,
    drop_at: Option<usize>,
}

enum EditRowAction {
    MoveUp(usize),
    MoveDown(usize),
    Remove(usize),
}

#[derive(Default)]
struct ImportModal {
    url: String,
    name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchMode {
    Local,
    Youtube,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewKind {
    Explore,
    Library,
    Queue,
    /// Vista inmersiva "Ahora Suena / Letras".
    Lyrics,
    Visualizer,
    Playlist,
    /// Album o sencillo de un artista, abierto desde el Inicio.
    Album,
    SearchResults,
    Settings,
}

#[derive(Debug, Clone)]
enum CoverTarget {
    Song(Track),
    Playlist(i64),
}

impl CoverTarget {
    fn file_key(&self) -> String {
        match self {
            CoverTarget::Song(t) => format!("song_{}", t.youtube_id),
            CoverTarget::Playlist(id) => format!("playlist_{id}"),
        }
    }
}

enum RowAction {
    Play(usize),
    Enqueue(Track),
    Save(Track),
    ChangeCover(Track),
    ResetCover(Track),
    RemoveFromPlaylist(i64),
    Dislike(Track),
    DeleteFromLibrary(Track),
}

enum PlaylistAction {
    Play(i64),
    ChangeCover(i64),
    ResetCover(i64),
    TogglePin(i64, bool),
    Rename(i64, String),
    Share(i64),
    Delete(Playlist),
}

enum GuiEvent {
    TrackFinished,
    /// mpv no pudo reproducir la pista (archivo danado, URL caducada...).
    PlaybackFailed {
        track: Track,
        message: String,
    },
    SearchDone {
        token: u64,
        label: String,
        tracks: Vec<Track>,
        is_playlist: bool,
        /// Consulta de texto para pedir mas bloques; `None` si fue un enlace.
        query: Option<String>,
    },
    SearchError {
        token: u64,
        err: String,
    },
    SearchMore {
        token: u64,
        tracks: Vec<Track>,
    },
    SearchMoreError {
        token: u64,
        err: String,
    },
    ImportProgress {
        done: usize,
        total: usize,
    },
    ImportDone {
        playlist_id: i64,
        name: String,
        added: usize,
        missing: usize,
    },
    ImportError(String),
    StreamResolved {
        token: u64,
        seq: u64,
        track: Track,
        resolved: ResolvedStream,
        start_at_sec: f64,
    },
    StreamError {
        token: u64,
        track_title: String,
        err: String,
    },
    RadioDone {
        token: u64,
        recs: Vec<Track>,
        scores: Vec<(String, DimScores)>,
        auto_play: bool,
    },
    LyricsDone {
        token: u64,
        doc: LyricsDocument,
    },
    OfflineProgress {
        done: usize,
        total: usize,
    },
    OfflineComplete {
        playlist_id: i64,
        ok_count: usize,
        total: usize,
    },
    CoverPicked {
        target: CoverTarget,
        result: Option<std::result::Result<PathBuf, String>>,
    },
    /// Contenido nuevo del Inicio; `None` si el guardado sigue vigente.
    HomeFeedDone(Option<Box<HomeFeed>>),
}

/// Emisor de eventos hacia la interfaz que ademas la despierta, para que la
/// GUI pueda quedarse quieta mientras no hay nada que pintar.
#[derive(Clone)]
struct EventTx {
    tx: mpsc::UnboundedSender<GuiEvent>,
    ctx: Arc<OnceLock<egui::Context>>,
}

impl EventTx {
    fn send(&self, ev: GuiEvent) -> std::result::Result<(), mpsc::error::SendError<GuiEvent>> {
        let res = self.tx.send(ev);
        if let Some(ctx) = self.ctx.get() {
            ctx.request_repaint();
        }
        res
    }
}

/// Galerias de texto de la vista de letras, reutilizadas entre frames.
struct LyricsLayoutCache {
    youtube_id: String,
    line_count: usize,
    wrap_w: f32,
    font_size: f32,
    active: isize,
    galleys: Vec<Arc<egui::Galley>>,
}

/// Modal de texto (crear o renombrar playlist).
struct NameModal {
    playlist_id: Option<i64>,
    name: String,
    /// Pedir el foco solo en el primer frame tras abrirlo.
    focus_pending: bool,
}

struct FreePlayGui {
    rt: tokio::runtime::Handle,
    db: MusicDatabase,
    yt: YouTubeService,
    lyrics_service: LyricsService,
    player: Arc<AudioPlayer>,
    audio_engine: AudioCaptureEngine,
    viz_state: GuiVisualizerState,
    covers: CoverCache,
    logo: Option<egui::TextureHandle>,

    tx: EventTx,
    rx: mpsc::UnboundedReceiver<GuiEvent>,
    ui_ctx: Arc<OnceLock<egui::Context>>,

    search_mode: SearchMode,
    search_input: String,
    active_view: ViewKind,
    view_before_immersive: ViewKind,

    new_playlist_modal: Option<NameModal>,
    rename_playlist_modal: Option<NameModal>,
    delete_playlist_modal: Option<Playlist>,
    delete_song_modal: Option<Track>,
    save_modal_track: Option<Track>,
    save_modal_new_pl: String,
    save_modal_error: Option<String>,

    playlists: Arc<Vec<Playlist>>,
    playlist_first_track: HashMap<i64, Track>,
    custom_song_covers: HashMap<String, String>,
    active_playlist_id: Option<i64>,
    active_playlist_name: String,
    displayed_tracks: Vec<Track>,
    last_search_tracks: Vec<Track>,
    last_search_label: String,
    search_is_playlist: bool,
    search_query: String,
    search_token: u64,
    search_has_more: bool,
    search_loading_more: bool,
    import_modal: Option<ImportModal>,
    import_busy: bool,
    playlist_edit: Option<PlaylistEdit>,

    play_token: u64,
    radio_token: u64,
    auto_radio_enabled: bool,
    radio_fetching: bool,
    preloaded_target_id: Option<String>,
    consecutive_errors: usize,
    /// Pistas sin descargar saltadas seguidas en modo sin conexion.
    offline_skips: usize,
    /// Pista cuyo stream ya se reintento tras un error de reproduccion.
    stream_retry_id: Option<String>,

    lyrics_token: u64,
    current_lyrics: Option<LyricsDocument>,
    lyrics_loading: bool,
    lyrics_offset_sec: f64,
    lyrics_layout: Option<LyricsLayoutCache>,

    downloading_playlists: HashSet<i64>,
    status_banner: Option<(String, Color32, Instant)>,
    last_session_save: Instant,
    start_instant: Instant,
    cached_status: PlayerStatus,

    seek_drag: Option<f32>,
    header_tint: Color32,
    ambient: [Color32; 2],
    /// Hay una transicion de color de fondo en curso (necesita repintado).
    tint_animating: bool,
    show_eq_detail: bool,
    cover_dialog_open: bool,
    settings_offline_songs: Vec<Track>,
    rec_settings: RecommenderSettings,
    /// Sub-puntajes de las canciones que propuso la radio, para aprender de ellas.
    rec_scores: HashMap<String, DimScores>,
    listening_now: Option<ActiveListen>,

    home_feed: Arc<HomeFeed>,
    home_loading: bool,
    home_checked_at: Option<Instant>,
    active_album: Option<HomeAlbum>,
}

/// Cancion que esta sonando, para medir cuanto se escucho al cambiar.
struct ActiveListen {
    track: Track,
    started_at: f64,
    /// Segundos escuchados en tramos anteriores (al reanudar la misma pista).
    base_secs: f64,
}

fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

impl FreePlayGui {
    fn new(rt: tokio::runtime::Handle, initial_query: Option<String>) -> Result<Self> {
        let db = MusicDatabase::open_default()?;
        let yt = YouTubeService::default_service();
        let lyrics_service = LyricsService::new();
        let (raw_tx, rx) = mpsc::unbounded_channel();
        let ui_ctx = Arc::new(OnceLock::new());
        let tx = EventTx {
            tx: raw_tx,
            ctx: ui_ctx.clone(),
        };

        let ev_tx = tx.clone();
        let player = Arc::new(AudioPlayer::new(Arc::new(move |ev| {
            let _ = ev_tx.send(match ev {
                PlayerEvent::TrackFinished => GuiEvent::TrackFinished,
                PlayerEvent::PlaybackError { track, message } => {
                    GuiEvent::PlaybackFailed { track: *track, message }
                }
            });
        }))?);

        let act_player = player.clone();
        let audio_engine = AudioCaptureEngine::new(Arc::new(move || {
            act_player.get_audio_activity()
        }));

        let cached_status = player.get_status();
        let covers = CoverCache::new(rt.clone());

        let rec_settings = RecommenderSettings::load(&db.recommender_settings_path());
        let home_feed = Arc::new(HomeFeed::load(&db.home_feed_path()));
        let mut app = Self {
            home_feed,
            home_loading: false,
            home_checked_at: None,
            active_album: None,
            rec_settings,
            rec_scores: HashMap::new(),
            listening_now: None,
            rt,
            db,
            yt,
            lyrics_service,
            player,
            audio_engine,
            viz_state: GuiVisualizerState::default(),
            covers,
            logo: None,
            tx,
            rx,
            ui_ctx,
            search_mode: SearchMode::Youtube,
            search_input: String::new(),
            active_view: ViewKind::Explore,
            view_before_immersive: ViewKind::Explore,
            new_playlist_modal: None,
            rename_playlist_modal: None,
            delete_playlist_modal: None,
            delete_song_modal: None,
            save_modal_track: None,
            save_modal_new_pl: String::new(),
            save_modal_error: None,
            playlists: Arc::new(Vec::new()),
            playlist_first_track: HashMap::new(),
            custom_song_covers: HashMap::new(),
            active_playlist_id: None,
            active_playlist_name: String::new(),
            displayed_tracks: Vec::new(),
            last_search_tracks: Vec::new(),
            last_search_label: String::new(),
            search_is_playlist: false,
            search_query: String::new(),
            search_token: 0,
            search_has_more: false,
            search_loading_more: false,
            import_modal: None,
            import_busy: false,
            playlist_edit: None,
            play_token: 0,
            radio_token: 0,
            auto_radio_enabled: false,
            radio_fetching: false,
            preloaded_target_id: None,
            consecutive_errors: 0,
            offline_skips: 0,
            stream_retry_id: None,
            lyrics_token: 0,
            current_lyrics: None,
            lyrics_loading: false,
            lyrics_offset_sec: 0.0,
            lyrics_layout: None,
            downloading_playlists: HashSet::new(),
            status_banner: None,
            last_session_save: Instant::now(),
            start_instant: Instant::now(),
            cached_status,
            seek_drag: None,
            header_tint: darken(ACCENT_PRIMARY, 0.35),
            ambient: [PAL_PLUM, PAL_BASE],
            tint_animating: false,
            show_eq_detail: false,
            cover_dialog_open: false,
            settings_offline_songs: Vec::new(),
        };

        app.refresh_playlists();
        app.reload_custom_covers();
        app.load_library_tracks("");
        app.active_view = ViewKind::Explore;
        app.restore_session();

        if let Some(q) = initial_query {
            let trimmed = q.trim().to_string();
            if !trimmed.is_empty() {
                app.search_input = trimmed.clone();
                app.trigger_youtube_search(trimmed);
            }
        }

        Ok(app)
    }

    fn notify(&mut self, msg: &str, color: Color32) {
        self.status_banner = Some((
            msg.to_string(),
            color,
            Instant::now() + Duration::from_secs(4),
        ));
    }

    fn sync_capture_engine(&self) {
        let viz_on =
            self.active_view == ViewKind::Visualizer && self.viz_state.shape_mode != ShapeMode::Karaoke;
        if viz_on {
            self.audio_engine.start();
        } else {
            self.audio_engine.stop();
        }
    }

    fn refresh_playlists(&mut self) {
        if let Ok(pls) = self.db.list_playlists() {
            self.playlist_first_track = self.db.playlist_first_tracks().unwrap_or_default();
            self.playlists = Arc::new(pls);
        }
    }

    /// Vuelve a cargar la lista visible si muestra la biblioteca o la playlist
    /// indicada (tras guardar o borrar canciones).
    fn refresh_visible_collection(&mut self, changed_playlist: Option<i64>) {
        match self.active_view {
            ViewKind::Library | ViewKind::Explore => self.load_library_tracks(""),
            ViewKind::Playlist => {
                let same = changed_playlist.is_none() || self.active_playlist_id == changed_playlist;
                if let (true, Some(id)) = (same, self.active_playlist_id) {
                    if let Some(pl) = self.db.get_playlist(id).ok().flatten() {
                        let mut tracks = self.db.get_playlist_songs(pl.id, "").unwrap_or_default();
                        let _ = self.db.hydrate_local_paths(&mut tracks);
                        self.displayed_tracks = tracks;
                    }
                }
            }
            _ => {}
        }
    }

    fn load_library_tracks(&mut self, filter: &str) {
        let mut tracks = self.db.get_all_songs(filter).unwrap_or_default();
        let _ = self.db.hydrate_local_paths(&mut tracks);
        self.displayed_tracks = tracks;
    }

    fn load_library(&mut self, filter: &str) {
        self.active_view = ViewKind::Library;
        self.active_playlist_id = None;
        self.active_playlist_name.clear();
        self.load_library_tracks(filter);
        self.sync_capture_engine();
    }

    fn load_playlist(&mut self, pl: &Playlist, filter: &str) {
        self.active_view = ViewKind::Playlist;
        self.active_playlist_id = Some(pl.id);
        self.active_playlist_name = pl.nombre.clone();
        let mut tracks = self.db.get_playlist_songs(pl.id, filter).unwrap_or_default();
        let _ = self.db.hydrate_local_paths(&mut tracks);
        self.displayed_tracks = tracks;
        self.sync_capture_engine();
    }

    fn load_queue(&mut self) {
        self.active_view = ViewKind::Queue;
        self.displayed_tracks = self.player.queue();
        self.sync_capture_engine();
    }

    /// Guarda la sesion en segundo plano para no bloquear la interfaz.
    fn save_session(&mut self) {
        let state = self.player.session_state(self.auto_radio_enabled, net::is_offline());
        self.rt.spawn_blocking(self.db.session_writer(state));
        self.last_session_save = Instant::now();
    }

    fn restore_session(&mut self) {
        let Some(data) = self.db.load_session_state() else {
            return;
        };
        net::set_offline(data.offline_mode);
        self.player.set_volume_and_mute(data.volume, data.muted);
        self.player.set_shuffle_and_loop(
            data.shuffle,
            LoopMode::from_str_lossy(&data.loop_mode),
        );
        if data.eq_gains.len() == 5 {
            let gains = [
                data.eq_gains[0],
                data.eq_gains[1],
                data.eq_gains[2],
                data.eq_gains[3],
                data.eq_gains[4],
            ];
            let preset = if data.eq_preset.is_empty() {
                "Personalizado"
            } else {
                &data.eq_preset
            };
            self.player.set_eq_gains(gains, preset);
        }
        self.auto_radio_enabled = data.auto_radio;
        let mut items: Vec<QueueItem> = data
            .queue
            .into_iter()
            .filter_map(|e| e.into_track())
            .map(|(tr, src)| QueueItem {
                track: tr,
                source: QueueSource::from_str_lossy(&src),
            })
            .collect();
        for item in items.iter_mut() {
            item.track.refresh_local_ok();
        }
        if items.is_empty() {
            return;
        }
        let ctx_tracks: Vec<Track> = data
            .unshuffled_context
            .into_iter()
            .filter_map(|e| e.into_track().map(|(t, _)| t))
            .collect();
        let idx = if data.current_index >= 0 {
            data.current_index as usize
        } else {
            0
        };
        if let Some(chosen) =
            self.player
                .restore_session_queue(items, idx, ctx_tracks, data.position_sec)
        {
            if let Ok(Some(raw)) = self.db.get_song_lyrics(&chosen.youtube_id) {
                if is_verified_lyrics_payload(Some(&raw)) {
                    self.current_lyrics = Some(parse_lyrics_payload(
                        &chosen.youtube_id,
                        &raw,
                        chosen.duracion as f64,
                        "Offline",
                    ));
                }
            }
            self.cached_status = self.player.get_status();
        }
    }

    fn trigger_youtube_search(&mut self, query: String) {
        let q = query.trim().to_string();
        if q.is_empty() {
            return;
        }
        if net::is_offline() {
            self.notify("Sin conexión: buscando en tu biblioteca", ACCENT_CYAN);
            self.load_library(&q);
            return;
        }
        self.notify(&format!("Buscando en YouTube: {q}..."), ACCENT_CYAN);
        self.search_token += 1;
        let token = self.search_token;
        self.search_loading_more = false;
        let yt = self.yt.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let result = if is_youtube_url(&q) {
                yt.search_or_extract(&q, SEARCH_BLOCK).await.map(|(label, tracks)| (label, tracks, None))
            } else {
                yt.search_candidates(&q, 0, SEARCH_BLOCK)
                    .await
                    .map(|cands| (format!("YouTube: '{q}'"), rank_candidates(&db, &q, cands), Some(q.clone())))
            };
            match result {
                Ok((label, mut tracks, query)) => {
                    let _ = db.hydrate_local_paths(&mut tracks);
                    let is_pl = label.starts_with("Playlist YT:");
                    let _ = tx.send(GuiEvent::SearchDone {
                        token,
                        label,
                        tracks,
                        is_playlist: is_pl,
                        query,
                    });
                }
                Err(e) => {
                    let _ = tx.send(GuiEvent::SearchError { token, err: e.to_string() });
                }
            }
        });
    }

    /// Pide el siguiente bloque de resultados en segundo plano.
    fn load_more_search_results(&mut self) {
        if !self.search_has_more
            || self.search_loading_more
            || self.search_query.is_empty()
            || net::is_offline()
        {
            return;
        }
        self.search_loading_more = true;
        let token = self.search_token;
        let q = self.search_query.clone();
        let offset = self.last_search_tracks.len();
        let yt = self.yt.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            match yt.search_candidates(&q, offset, SEARCH_BLOCK).await {
                Ok(cands) => {
                    let mut tracks = rank_candidates(&db, &q, cands);
                    let _ = db.hydrate_local_paths(&mut tracks);
                    let _ = tx.send(GuiEvent::SearchMore { token, tracks });
                }
                Err(e) => {
                    let _ = tx.send(GuiEvent::SearchMoreError { token, err: e.to_string() });
                }
            }
        });
    }

    fn start_playlist_import(&mut self, url: String, custom_name: String) {
        let url = url.trim().to_string();
        if url.is_empty() || self.import_busy {
            return;
        }
        let Some(source) = importer::detect_source(&url) else {
            self.notify("Enlace no reconocido: usa Spotify, YouTube Music, Apple Music o un código de FreePlay", ACCENT_RED);
            return;
        };
        // Un codigo de FreePlay se lee sin conexion; los enlaces necesitan red.
        if net::is_offline() && source != ImportSource::FreePlay {
            self.notify("Desactiva el modo sin conexión para importar enlaces", ACCENT_CYAN);
            return;
        }
        self.import_busy = true;
        self.import_modal = None;
        self.notify("Leyendo playlist...", ACCENT_CYAN);
        let yt = self.yt.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let http = build_http_client();
            let imported = match importer::fetch_playlist(&http, &yt, &url).await {
                Ok(pl) => pl,
                Err(e) => {
                    let _ = tx.send(GuiEvent::ImportError(format!("{e:#}")));
                    return;
                }
            };

            let tracks: Vec<Option<Track>> = match imported.tracks {
                ImportedTracks::Resolved(list) => list.into_iter().map(Some).collect(),
                ImportedTracks::External(list) => {
                    let total = list.len();
                    let _ = tx.send(GuiEvent::ImportProgress { done: 0, total });
                    let sem = Arc::new(tokio::sync::Semaphore::new(IMPORT_CONCURRENCY));
                    let mut set = tokio::task::JoinSet::new();
                    for (idx, ext) in list.into_iter().enumerate() {
                        let yt = yt.clone();
                        let sem = sem.clone();
                        set.spawn(async move {
                            let _permit = sem.acquire_owned().await.ok();
                            (idx, yt.find_best_match(&ext.artist, &ext.title, ext.duration_secs).await)
                        });
                    }
                    let mut out = vec![None; total];
                    let mut done = 0;
                    while let Some(res) = set.join_next().await {
                        if let Ok((idx, tr)) = res {
                            out[idx] = tr;
                        }
                        done += 1;
                        if done % 5 == 0 || done == total {
                            let _ = tx.send(GuiEvent::ImportProgress { done, total });
                        }
                    }
                    out
                }
            };

            let total = tracks.len();
            let found: Vec<Track> = tracks.into_iter().flatten().collect();
            if found.is_empty() {
                let _ = tx.send(GuiEvent::ImportError(
                    "No se encontro ninguna cancion de la playlist en YouTube.".to_string(),
                ));
                return;
            }

            let base = if custom_name.trim().is_empty() {
                imported.name.clone()
            } else {
                custom_name.trim().to_string()
            };
            let base = if base.is_empty() {
                format!("Importada de {}", imported.source.label())
            } else {
                base
            };
            // El nombre de playlist es unico: si ya existe, se numera.
            let existing: HashSet<String> = db
                .list_playlists()
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.nombre.to_lowercase())
                .collect();
            let mut name = base.clone();
            let mut n = 2;
            while existing.contains(&name.to_lowercase()) {
                name = format!("{base} ({n})");
                n += 1;
            }

            let pl = match db.create_playlist(&name) {
                Ok(pl) => pl,
                Err(e) => {
                    let _ = tx.send(GuiEvent::ImportError(format!("No se pudo crear la playlist: {e}")));
                    return;
                }
            };
            let mut added = 0;
            for tr in &found {
                if db.add_song_to_playlist(pl.id, tr).unwrap_or(false) {
                    added += 1;
                }
            }
            let _ = tx.send(GuiEvent::ImportDone {
                playlist_id: pl.id,
                name: pl.nombre,
                added,
                missing: total - found.len(),
            });
        });
    }

    fn start_playback(&mut self, mut track: Track, start_at_sec: f64) {
        if track.ruta_local.is_none() {
            if let Ok(Some(db_track)) = self.db.get_song_by_youtube_id(&track.youtube_id) {
                if db_track.tiene_archivo_local() {
                    track.ruta_local = db_track.ruta_local;
                }
            }
            if track.ruta_local.is_none() {
                if let Some(hit) = self.yt.find_existing_offline_file(&track.youtube_id) {
                    let p = hit.to_string_lossy().to_string();
                    let _ = self.db.set_song_local_path(&track.youtube_id, Some(&p));
                    track.ruta_local = Some(p);
                }
            }
        }
        track.refresh_local_ok();
        if net::is_offline() && !track.local_ok {
            self.skip_unavailable_offline(&track);
            return;
        }
        self.offline_skips = 0;

        let resuming = start_at_sec > 0.0
            && self.listening_now.as_ref().is_some_and(|l| l.track.youtube_id == track.youtube_id);
        if resuming {
            let played = self.player.played_seconds();
            if let Some(l) = self.listening_now.as_mut() {
                l.base_secs += played;
            }
        } else {
            let replay = start_at_sec <= 0.0
                && self.player.loop_mode() != LoopMode::One
                && self.listening_now.as_ref().is_some_and(|l| l.track.youtube_id == track.youtube_id);
            if replay {
                self.listening_now = None;
                self.apply_feedback(&track.youtube_id, ListenEvent::LikeOrReplay);
            } else {
                self.close_listening();
            }
        }
        if self.stream_retry_id.as_deref() != Some(track.youtube_id.as_str()) {
            self.stream_retry_id = None;
        }
        self.play_token += 1;
        let token = self.play_token;
        self.preloaded_target_id = None;
        let seq = self.player.prepare_track_switch(&track, start_at_sec);
        self.load_lyrics_for_track(&track, false);
        self.covers.ensure_youtube(&track.youtube_id);


        if self.player.play_local_if_available(&track, start_at_sec, seq) {
            self.consecutive_errors = 0;
            self.open_listening(&track);
            self.maybe_replenish_radio();
            self.save_session();
            return;
        }

        self.resolve_and_play(track, start_at_sec, token, seq, false);
        self.save_session();
    }

    /// En modo sin conexion salta a la siguiente cancion descargada de la cola;
    /// si no hay ninguna, detiene la reproduccion.
    fn skip_unavailable_offline(&mut self, track: &Track) {
        self.offline_skips += 1;
        if self.offline_skips <= self.player.queue_len() {
            if let Some(next) = self.player.step_next(true) {
                self.notify(&format!("Sin conexión: «{}» no está descargada", track.titulo), ACCENT_CYAN);
                self.start_playback(next, 0.0);
                return;
            }
        }
        self.offline_skips = 0;
        self.close_listening();
        self.play_token += 1;
        self.player.stop_with_resume(0.0);
        self.notify("Sin conexión: no hay canciones descargadas en la cola", ACCENT_CYAN);
    }

    /// Activa o desactiva el modo sin conexion: con el activado la app no usa
    /// la red (busquedas, streaming, radio, letras, portadas ni descargas).
    fn set_offline_mode(&mut self, on: bool) {
        if on == net::is_offline() {
            return;
        }
        net::set_offline(on);
        self.preloaded_target_id = None;
        if on {
            // Lo que suena por streaming seguiria descargando: se pasa a una
            // cancion descargada.
            let streaming = self.player.current_track().filter(|t| {
                !t.local_ok && !self.player.has_pending_resume()
            });
            if let Some(track) = streaming {
                self.start_playback(track, 0.0);
            }
            self.notify("Modo sin conexión: solo canciones descargadas, sin uso de red", ACCENT_GREEN);
        } else {
            self.covers.retry_failed_youtube();
            self.notify("Conexión reactivada", ACCENT_CYAN);
        }
        self.save_session();
    }

    /// Resuelve el stream de la pista en segundo plano y lo reproduce al llegar.
    fn resolve_and_play(&mut self, track: Track, start_at_sec: f64, token: u64, seq: u64, force_refresh: bool) {
        let yt = self.yt.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            match yt.resolve_audio_stream(&track, force_refresh).await {
                Ok(resolved) => {
                    let _ = tx.send(GuiEvent::StreamResolved {
                        token,
                        seq,
                        track,
                        resolved,
                        start_at_sec,
                    });
                }
                Err(e) => {
                    let _ = tx.send(GuiEvent::StreamError {
                        token,
                        track_title: track.titulo,
                        err: e.to_string(),
                    });
                }
            }
        });
    }

    /// mpv no pudo reproducir la pista actual: se reintenta una vez con un
    /// stream recien resuelto (la URL pudo caducar o el archivo local estar
    /// danado); si vuelve a fallar se avisa y se pasa a la siguiente.
    fn handle_playback_failure(&mut self, track: Track, message: String) {
        let is_current = self
            .player
            .current_track()
            .is_some_and(|c| c.youtube_id == track.youtube_id);
        if !is_current {
            return;
        }
        if self.stream_retry_id.as_deref() != Some(track.youtube_id.as_str()) && !net::is_offline() {
            self.stream_retry_id = Some(track.youtube_id.clone());
            self.notify(&format!("Reintentando '{}'…", track.titulo), ACCENT_CYAN);
            let (_, pos, _, _) = self.player.get_smooth_playback_state();
            let played = self.player.played_seconds();
            if let Some(l) = self.listening_now.as_mut() {
                l.base_secs += played;
            }
            self.play_token += 1;
            let token = self.play_token;
            let seq = self.player.prepare_track_switch(&track, pos);
            let mut streamed = track;
            // Si fallo el archivo local, se intenta por streaming.
            streamed.ruta_local = None;
            streamed.local_ok = false;
            self.resolve_and_play(streamed, pos, token, seq, true);
            return;
        }
        self.consecutive_errors += 1;
        self.notify(&format!("No se pudo reproducir '{}': {message}", track.titulo), ACCENT_RED);
        if self.consecutive_errors < 3 {
            self.next_track();
        }
    }

    fn maybe_replenish_radio(&mut self) {
        if !self.auto_radio_enabled || self.radio_fetching {
            return;
        }
        if self.player.non_radio_remaining() > 0 {
            return;
        }
        if self.player.radio_remaining() <= 2 {
            if let Some(seed) = self
                .player
                .current_track()
                .or_else(|| self.player.queue().last().cloned())
            {
                self.trigger_radio(seed, self.radio_token, false);
            }
        }
    }

    /// Se acabo la cola (busqueda suelta o fin de una playlist): sigue con
    /// recomendaciones a partir de la ultima cancion.
    fn continue_with_radio(&mut self) {
        let Some(seed) = self.player.queue().last().cloned() else {
            return;
        };
        if !self.auto_radio_enabled {
            self.auto_radio_enabled = true;
            self.radio_token += 1;
            self.notify("Fin de la cola: continuando con recomendaciones", ACCENT_CYAN);
        }
        self.trigger_radio(seed, self.radio_token, true);
    }

    fn open_listening(&mut self, track: &Track) {
        let same = self
            .listening_now
            .as_ref()
            .is_some_and(|l| l.track.youtube_id == track.youtube_id);
        if !same {
            self.listening_now = Some(ActiveListen {
                track: track.clone(),
                started_at: unix_now(),
                base_secs: 0.0,
            });
        }
    }

    /// Cierra la escucha en curso: la guarda en el historial y, si la cancion
    /// vino de la radio, ajusta los pesos segun cuanto se escucho. Cuenta el
    /// tiempo realmente reproducido, no la posicion de la barra: adelantar
    /// hasta el final no registra una escucha completa.
    fn close_listening(&mut self) {
        let Some(listen) = self.listening_now.take() else {
            return;
        };
        let (_, _, dur, _) = self.player.get_smooth_playback_state();
        let dur = if dur > 0.0 { dur } else { listen.track.duracion as f64 };
        let mut seconds = listen.base_secs + self.player.played_seconds();
        if dur > 0.0 {
            seconds = seconds.min(dur);
        }
        let fraction = if dur > 0.0 { (seconds / dur).clamp(0.0, 1.0) } else { 0.0 };
        let artist = artist_key(&listen.track);
        let _ = self
            .db
            .record_listen(&listen.track.youtube_id, &artist, listen.started_at, fraction, seconds);
        self.apply_feedback(&listen.track.youtube_id, ListenEvent::Listened { fraction, seconds });
    }

    fn apply_feedback(&mut self, youtube_id: &str, event: ListenEvent) {
        let Some(scores) = self.rec_scores.get(youtube_id).copied() else {
            return;
        };
        if self.rec_settings.learn(&scores, reward_for(event)) {
            self.rec_settings.save(&self.db.recommender_settings_path());
        }
    }

    fn trigger_radio(&mut self, seed: Track, session_token: u64, auto_play: bool) {
        if !self.auto_radio_enabled || self.radio_fetching || net::is_offline() {
            return;
        }
        self.radio_fetching = true;
        let yt = self.yt.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        let cur = self.player.current_track();
        let hist = self.player.recent_history();
        let cola = self.player.queue();
        let settings = self.rec_settings.clone();
        self.rt.spawn(async move {
            let candidates = yt
                .obtener_recomendaciones(&seed.youtube_id, cur.as_ref(), &hist, &cola, 40, 0.72)
                .await;
            let stats = db.listening_stats(5000).unwrap_or_default();
            let ctx = RankContext {
                seed: &seed,
                session: &hist,
                stats: &stats,
                settings: &settings,
                now: unix_now(),
            };
            let ranked = rank_recommendations(candidates, &ctx);
            let scores = ranked.iter().map(|s| (s.track.youtube_id.clone(), s.scores)).collect();
            let mut recs: Vec<Track> = ranked.into_iter().map(|s| s.track).collect();
            let _ = db.hydrate_local_paths(&mut recs);
            let _ = tx.send(GuiEvent::RadioDone {
                token: session_token,
                recs,
                scores,
                auto_play,
            });
        });
    }

    fn load_lyrics_for_track(&mut self, track: &Track, force_refresh: bool) {
        self.lyrics_token += 1;
        let token = self.lyrics_token;
        self.lyrics_offset_sec = 0.0;

        if !force_refresh {
            if let Ok(Some(raw)) = self.db.get_song_lyrics(&track.youtube_id) {
                if is_verified_lyrics_payload(Some(&raw)) {
                    self.current_lyrics = Some(parse_lyrics_payload(
                        &track.youtube_id,
                        &raw,
                        track.duracion as f64,
                        "Offline",
                    ));
                    self.lyrics_loading = false;
                    return;
                }
            }
        }

        self.current_lyrics = None;
        if net::is_offline() {
            self.lyrics_loading = false;
            return;
        }
        self.lyrics_loading = true;
        let ls = self.lyrics_service.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        let tr = track.clone();
        self.rt.spawn(async move {
            let doc = ls
                .fetch_lyrics(&tr, tr.duracion as f64, force_refresh)
                .await;
            if doc.network_verified && !doc.raw_text.is_empty() {
                let tagged = tag_verified_lyrics(&doc.raw_text);
                let _ = db.save_song_lyrics_if_exists(&tr.youtube_id, &tagged);
            }
            let _ = tx.send(GuiEvent::LyricsDone { token, doc });
        });
    }

    fn play_track_at_row(&mut self, row: usize) {
        let Some(track) = self.displayed_tracks.get(row).cloned() else {
            return;
        };
        match self.active_view {
            ViewKind::Queue => {
                if let Some(chosen) = self.player.select_queue_index(row) {
                    self.start_playback(chosen, 0.0);
                }
            }
            ViewKind::SearchResults => {
                if self.search_is_playlist {
                    self.auto_radio_enabled = false;
                    self.radio_token += 1;
                    let tracks = self.displayed_tracks.clone();
                    if let Some(chosen) = self.player.set_queue_and_select(tracks, row) {
                        self.start_playback(chosen, 0.0);
                    }
                } else {
                    self.auto_radio_enabled = true;
                    self.radio_token += 1;
                    let rtok = self.radio_token;
                    let chosen = self.player.start_single_track(track);
                    self.start_playback(chosen.clone(), 0.0);
                    self.trigger_radio(chosen, rtok, false);
                }
            }
            ViewKind::Explore | ViewKind::Library | ViewKind::Playlist | ViewKind::Album => {
                self.auto_radio_enabled = false;
                self.radio_token += 1;
                let tracks = self.displayed_tracks.clone();
                if let Some(chosen) = self.player.set_queue_and_select(tracks, row) {
                    self.start_playback(chosen, 0.0);
                }
            }
            _ => {}
        }
    }

    fn next_track(&mut self) {
        if let Some(nxt) = self.player.step_next(true) {
            self.start_playback(nxt, 0.0);
            self.maybe_replenish_radio();
        } else {
            self.continue_with_radio();
        }
        if self.active_view == ViewKind::Queue {
            self.load_queue();
        }
    }

    fn prev_track(&mut self) {
        if let Some(prev) = self.player.step_previous() {
            self.start_playback(prev, 0.0);
        }
        if self.active_view == ViewKind::Queue {
            self.load_queue();
        }
    }

    fn toggle_pause_or_resume(&mut self) {
        if self.player.has_pending_resume() {
            let pos = self.player.consume_pending_resume();
            if let Some(tr) = self.player.current_track() {
                self.start_playback(tr, pos);
            }
            return;
        }
        if self.player.current_track().is_some() {
            self.player.toggle_pause();
        }
    }

    fn download_active_playlist_offline(&mut self) {
        let Some(pl_id) = self.active_playlist_id else {
            return;
        };
        if self.downloading_playlists.contains(&pl_id) {
            return;
        }
        if net::is_offline() {
            self.notify("Desactiva el modo sin conexión para descargar", ACCENT_CYAN);
            return;
        }
        let tracks = self.db.get_playlist_songs(pl_id, "").unwrap_or_default();
        if tracks.is_empty() {
            return;
        }
        self.downloading_playlists.insert(pl_id);
        let total = tracks.len();
        self.notify(&format!("Descargando {total} pistas offline..."), ACCENT_CYAN);
        let yt = self.yt.clone();
        let db = self.db.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let http = build_http_client();
            let mut ok_count = 0usize;
            for (idx, tr) in tracks.iter().enumerate() {
                if net::is_offline() {
                    break;
                }
                // La portada se guarda en cache para que este disponible sin conexion.
                let _ = fetch_youtube_cover(&http, &tr.youtube_id).await;
                if let Ok(path) = yt.download_track_offline(tr).await {
                    let p = path.to_string_lossy().to_string();
                    let _ = db.set_song_local_path(&tr.youtube_id, Some(&p));
                    ok_count += 1;
                }
                let _ = tx.send(GuiEvent::OfflineProgress {
                    done: idx + 1,
                    total,
                });
            }
            let _ = db.set_playlist_offline(pl_id, ok_count == total);
            let _ = tx.send(GuiEvent::OfflineComplete {
                playlist_id: pl_id,
                ok_count,
                total,
            });
        });
    }

    fn process_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                GuiEvent::HomeFeedDone(feed) => {
                    self.home_loading = false;
                    if let Some(feed) = feed {
                        self.home_feed = Arc::new(*feed);
                    }
                }
                GuiEvent::PlaybackFailed { track, message } => {
                    self.handle_playback_failure(track, message);
                    if self.active_view == ViewKind::Queue {
                        self.load_queue();
                    }
                }
                GuiEvent::TrackFinished => {
                    self.close_listening();
                    if let Some(nxt) = self.player.step_next(false) {
                        self.start_playback(nxt, 0.0);
                        self.maybe_replenish_radio();
                    } else {
                        self.continue_with_radio();
                    }
                    if self.active_view == ViewKind::Queue {
                        self.load_queue();
                    }
                }
                GuiEvent::SearchDone {
                    token,
                    label,
                    tracks,
                    is_playlist,
                    query,
                } => {
                    // Una busqueda anterior que llega tarde no pisa la actual.
                    if token != self.search_token {
                        continue;
                    }
                    let count = tracks.len();
                    self.search_has_more = query.is_some() && count >= SEARCH_BLOCK;
                    self.search_query = query.unwrap_or_default();
                    self.search_loading_more = false;
                    self.last_search_label = label;
                    self.last_search_tracks = tracks.clone();
                    self.search_is_playlist = is_playlist;
                    self.displayed_tracks = tracks;
                    self.active_view = ViewKind::SearchResults;
                    self.sync_capture_engine();
                    self.notify(&format!("{count} resultados encontrados"), ACCENT_GREEN);
                }
                GuiEvent::SearchError { token, err } => {
                    if token == self.search_token {
                        self.notify(&format!("Error de busqueda: {err}"), ACCENT_RED);
                    }
                }
                GuiEvent::SearchMore { token, tracks } => {
                    if token == self.search_token {
                        self.search_loading_more = false;
                        self.search_has_more = tracks.len() >= SEARCH_BLOCK;
                        let seen: HashSet<String> =
                            self.last_search_tracks.iter().map(|t| t.youtube_id.clone()).collect();
                        let fresh: Vec<Track> =
                            tracks.into_iter().filter(|t| !seen.contains(&t.youtube_id)).collect();
                        if fresh.is_empty() {
                            self.search_has_more = false;
                        }
                        self.last_search_tracks.extend(fresh.iter().cloned());
                        if self.active_view == ViewKind::SearchResults {
                            self.displayed_tracks.extend(fresh);
                        }
                    }
                }
                GuiEvent::SearchMoreError { token, err } => {
                    if token == self.search_token {
                        self.search_loading_more = false;
                        self.search_has_more = false;
                        self.notify(&format!("No se pudieron cargar mas resultados: {err}"), ACCENT_RED);
                    }
                }
                GuiEvent::ImportProgress { done, total } => {
                    self.notify(&format!("Buscando canciones en YouTube: {done}/{total}"), ACCENT_CYAN);
                }
                GuiEvent::ImportDone {
                    playlist_id,
                    name,
                    added,
                    missing,
                } => {
                    self.import_busy = false;
                    self.refresh_playlists();
                    let immersive = matches!(self.active_view, ViewKind::Lyrics | ViewKind::Visualizer);
                    if !immersive {
                        if let Some(pl) = self.db.get_playlist(playlist_id).ok().flatten() {
                            self.load_playlist(&pl, "");
                        }
                    }
                    let msg = if missing > 0 {
                        format!("'{name}' importada: {added} canciones ({missing} no encontradas)")
                    } else {
                        format!("'{name}' importada: {added} canciones")
                    };
                    self.notify(&msg, ACCENT_GREEN);
                }
                GuiEvent::ImportError(e) => {
                    self.import_busy = false;
                    self.notify(&format!("No se pudo importar: {e}"), ACCENT_RED);
                }
                GuiEvent::StreamResolved {
                    token,
                    seq,
                    mut track,
                    resolved,
                    start_at_sec,
                } => {
                    if token == self.play_token
                        && self
                            .player
                            .start_resolved_stream(&mut track, &resolved, start_at_sec, seq)
                    {
                        self.consecutive_errors = 0;
                        self.open_listening(&track);
                        self.maybe_replenish_radio();
                    }
                }
                GuiEvent::StreamError {
                    token,
                    track_title,
                    err,
                } => {
                    if token == self.play_token {
                        self.consecutive_errors += 1;
                        self.notify(&format!("Error '{track_title}': {err}"), ACCENT_RED);
                        if self.consecutive_errors < 3 {
                            self.next_track();
                        }
                    }
                }
                GuiEvent::RadioDone {
                    token,
                    recs,
                    scores,
                    auto_play,
                } => {
                    self.radio_fetching = false;
                    if token == self.radio_token && self.auto_radio_enabled {
                        if self.rec_scores.len() > 500 {
                            self.rec_scores.clear();
                        }
                        self.rec_scores.extend(scores);
                        let added = self.player.enqueue_radio(&recs);
                        if auto_play && added > 0 {
                            if let Some(nxt) = self.player.step_next(false) {
                                self.start_playback(nxt, 0.0);
                            }
                        }
                        if self.active_view == ViewKind::Queue {
                            self.load_queue();
                        }
                    }
                }
                GuiEvent::LyricsDone { token, doc } => {
                    if token == self.lyrics_token {
                        self.lyrics_loading = false;
                        self.current_lyrics = Some(doc);
                    }
                }
                GuiEvent::OfflineProgress { done, total } => {
                    self.notify(&format!("Offline: {done}/{total}"), ACCENT_CYAN);
                }
                GuiEvent::OfflineComplete {
                    playlist_id,
                    ok_count,
                    total,
                } => {
                    self.downloading_playlists.remove(&playlist_id);
                    self.refresh_playlists();
                    if self.active_view == ViewKind::Playlist
                        && self.active_playlist_id == Some(playlist_id)
                    {
                        if let Some(pl) = self.db.get_playlist(playlist_id).ok().flatten() {
                            self.load_playlist(&pl, "");
                        }
                    }
                    self.notify(
                        &format!("Offline completado: {ok_count}/{total}"),
                        ACCENT_GREEN,
                    );
                    if self.active_view == ViewKind::Settings {
                        self.reload_settings_lists();
                    }
                }
                GuiEvent::CoverPicked { target, result } => {
                    self.cover_dialog_open = false;
                    match result {
                        None => {}
                        Some(Ok(path)) => self.apply_custom_cover(target, &path),
                        Some(Err(e)) => {
                            self.notify(&format!("No se pudo usar la imagen: {e}"), ACCENT_RED)
                        }
                    }
                }
            }
        }

        if let Some((_, _, exp)) = &self.status_banner {
            if Instant::now() >= *exp {
                self.status_banner = None;
            }
        }

        let status = self.player.get_status();
        if status.is_playing && self.last_session_save.elapsed() >= Duration::from_secs(15) {
            self.save_session();
        }
        if status.is_playing && status.progress_ratio >= 0.80 && !net::is_offline() {
            if let Some(nxt) = self.player.peek_next_track(false) {
                if self.preloaded_target_id.as_deref() != Some(&nxt.youtube_id) {
                    self.preloaded_target_id = Some(nxt.youtube_id.clone());
                    let yt = self.yt.clone();
                    self.rt.spawn(async move {
                        let _ = yt.preload_stream(&nxt).await;
                    });
                }
            }
        }
        self.cached_status = status;
    }

    // ------------------------------------------------------------------
    // Portadas
    // ------------------------------------------------------------------

    fn reload_custom_covers(&mut self) {
        self.custom_song_covers = self.db.custom_song_covers().unwrap_or_default();
    }

    fn reload_settings_lists(&mut self) {
        self.settings_offline_songs = self.db.offline_songs().unwrap_or_default();
        self.refresh_playlists();
    }

    fn cover_for(&mut self, track: &Track) -> Option<CoverArt> {
        let custom = self.custom_song_covers.get(&track.youtube_id).map(String::as_str);
        self.covers.for_track(track, custom)
    }

    fn playlist_art(&mut self, playlist_id: i64) -> Option<CoverArt> {
        let custom = self
            .playlists
            .iter()
            .find(|p| p.id == playlist_id)
            .and_then(|p| p.cover_path.as_deref());
        if let Some(art) = custom.and_then(|path| self.covers.from_path(path)) {
            return Some(art);
        }
        let first = self.playlist_first_track.get(&playlist_id)?;
        let custom = self.custom_song_covers.get(&first.youtube_id).map(String::as_str);
        self.covers.for_track(first, custom)
    }

    fn has_custom_cover(&self, target: &CoverTarget) -> bool {
        match target {
            CoverTarget::Song(t) => self.custom_song_covers.contains_key(&t.youtube_id),
            CoverTarget::Playlist(id) => self
                .playlists
                .iter()
                .any(|p| p.id == *id && p.cover_path.is_some()),
        }
    }

    fn pick_cover(&mut self, target: CoverTarget) {
        if self.cover_dialog_open {
            return;
        }
        self.cover_dialog_open = true;
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let picked = rfd::AsyncFileDialog::new()
                .set_title("Elegir portada")
                .add_filter("Imagenes", &["jpg", "jpeg", "png", "webp"])
                .pick_file()
                .await;
            let result = match picked {
                None => None,
                Some(handle) => {
                    let src = handle.path().to_path_buf();
                    let key = target.file_key();
                    let res = tokio::task::spawn_blocking(move || import_custom_cover(&src, &key))
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r.map_err(|e| e.to_string()));
                    Some(res)
                }
            };
            let _ = tx.send(GuiEvent::CoverPicked { target, result });
        });
    }

    fn apply_custom_cover(&mut self, target: CoverTarget, path: &std::path::Path) {
        let new_path = path.to_string_lossy().to_string();
        let result = match &target {
            CoverTarget::Song(track) => {
                self.forget_custom_cover(&target);
                self.db
                    .upsert_song(track)
                    .and_then(|_| self.db.set_song_cover(&track.youtube_id, Some(&new_path)))
            }
            CoverTarget::Playlist(id) => {
                self.forget_custom_cover(&target);
                self.db.set_playlist_cover(*id, Some(&new_path))
            }
        };
        match result {
            Ok(()) => self.notify("Portada actualizada", ACCENT_GREEN),
            Err(e) => {
                remove_custom_cover_file(&new_path);
                self.notify(&format!("No se pudo guardar la portada: {e}"), ACCENT_RED);
            }
        }
        self.reload_custom_covers();
        self.refresh_playlists();
    }

    /// Borra del disco y de la cache la portada personalizada anterior.
    fn forget_custom_cover(&mut self, target: &CoverTarget) {
        let old = match target {
            CoverTarget::Song(t) => self.custom_song_covers.get(&t.youtube_id).cloned(),
            CoverTarget::Playlist(id) => self
                .playlists
                .iter()
                .find(|p| p.id == *id)
                .and_then(|p| p.cover_path.clone()),
        };
        if let Some(old) = old {
            self.covers.invalidate(&old);
            remove_custom_cover_file(&old);
        }
    }

    fn delete_song_from_library(&mut self, track: &Track) {
        let Some(song_id) = track.id else {
            return;
        };
        match self.db.delete_song(song_id) {
            Ok(cover) => {
                if let Some(path) = cover.or_else(|| self.custom_song_covers.get(&track.youtube_id).cloned()) {
                    self.covers.invalidate(&path);
                    remove_custom_cover_file(&path);
                }
                self.reload_custom_covers();
                self.refresh_playlists();
                self.refresh_visible_collection(None);
                self.notify(&format!("'{}' eliminada de la biblioteca", track.titulo), ACCENT_CYAN);
            }
            Err(e) => self.notify(&format!("No se pudo eliminar: {e}"), ACCENT_RED),
        }
    }

    fn reset_cover(&mut self, target: CoverTarget) {
        self.forget_custom_cover(&target);
        let res = match &target {
            CoverTarget::Song(t) => self.db.set_song_cover(&t.youtube_id, None),
            CoverTarget::Playlist(id) => self.db.set_playlist_cover(*id, None),
        };
        self.reload_custom_covers();
        self.refresh_playlists();
        match res {
            Ok(()) => self.notify("Portada restaurada", ACCENT_GREEN),
            Err(e) => self.notify(&format!("Error al restaurar: {e}"), ACCENT_RED),
        }
    }

    // ------------------------------------------------------------------
    // Navegacion
    // ------------------------------------------------------------------

    fn open_settings(&mut self) {
        if self.active_view == ViewKind::Lyrics {
            self.view_before_immersive = ViewKind::Settings;
        }
        self.active_view = ViewKind::Settings;
        self.reload_settings_lists();
        self.sync_capture_engine();
    }

    fn open_now_playing(&mut self) {
        if self.active_view != ViewKind::Lyrics {
            self.view_before_immersive = self.active_view;
        }
        self.active_view = ViewKind::Lyrics;
        self.sync_capture_engine();
    }

    fn close_now_playing(&mut self) {
        let back = match self.view_before_immersive {
            ViewKind::Lyrics => ViewKind::Explore,
            v => v,
        };
        self.active_view = back;
        if back == ViewKind::Queue {
            self.load_queue();
        }
        self.sync_capture_engine();
    }

    /// Reproduce `tracks` empezando por `index`, como cola fija.
    fn play_tracks_at(&mut self, mut tracks: Vec<Track>, index: usize) {
        if index >= tracks.len() {
            return;
        }
        let _ = self.db.hydrate_local_paths(&mut tracks);
        self.auto_radio_enabled = false;
        self.radio_token += 1;
        if let Some(chosen) = self.player.set_queue_and_select(tracks, index) {
            self.start_playback(chosen, 0.0);
        }
    }

    /// Pide en segundo plano lo nuevo de tus artistas. Sin `force` solo se
    /// consulta YouTube si lo guardado es viejo o tus artistas cambiaron.
    fn refresh_home(&mut self, force: bool) {
        if self.home_loading || net::is_offline() {
            return;
        }
        if !force && self.home_checked_at.is_some_and(|t| t.elapsed() < HOME_RECHECK) {
            return;
        }
        self.home_checked_at = Some(Instant::now());
        self.home_loading = true;
        let (yt, db, tx) = (self.yt.clone(), self.db.clone(), self.tx.clone());
        let prev = self.home_feed.clone();
        self.rt.spawn(async move {
            let stats = db.listening_stats(5000).unwrap_or_default();
            let library = db.get_all_songs("").unwrap_or_default();
            let keys = home::top_artists(&stats, &library, home::HOME_ARTISTS);
            let now = unix_now();
            if keys.is_empty() || (!force && !prev.is_stale(&keys, now)) {
                let _ = tx.send(GuiEvent::HomeFeedDone(None));
                return;
            }
            let feed = home::build_feed(&yt, keys, prev.channels.clone(), now).await;
            // Sin resultados suele ser un fallo de red: se conserva lo anterior.
            if feed.is_empty() && !prev.is_empty() {
                let _ = tx.send(GuiEvent::HomeFeedDone(None));
                return;
            }
            feed.save(&db.home_feed_path());
            let _ = tx.send(GuiEvent::HomeFeedDone(Some(Box::new(feed))));
        });
    }

    fn open_album(&mut self, album: HomeAlbum) {
        let mut tracks = album.tracks.clone();
        let _ = self.db.hydrate_local_paths(&mut tracks);
        self.displayed_tracks = tracks;
        self.active_album = Some(album);
        self.active_view = ViewKind::Album;
        self.active_playlist_id = None;
        self.active_playlist_name.clear();
        self.sync_capture_engine();
    }

    /// Guarda el album abierto como playlist. Si ya existe una con su nombre,
    /// la abre en lugar de duplicarla.
    fn save_album_as_playlist(&mut self) {
        let Some(album) = self.active_album.clone() else {
            return;
        };
        let name = album.title.trim().to_string();
        if let Some(pl) = self.playlists.iter().find(|p| p.nombre.eq_ignore_ascii_case(&name)).cloned() {
            self.notify(&format!("Ya tienes una playlist llamada '{}'", pl.nombre), ACCENT_CYAN);
            self.load_playlist(&pl, "");
            return;
        }
        let pl = match self.db.create_playlist(&name) {
            Ok(pl) => pl,
            Err(e) => {
                self.notify(&playlist_name_error(&e, &name), ACCENT_RED);
                return;
            }
        };
        let added = album
            .tracks
            .iter()
            .filter(|t| self.db.add_song_to_playlist(pl.id, t).unwrap_or(false))
            .count();
        self.refresh_playlists();
        self.notify(&format!("'{}' guardado como playlist · {added} canciones", pl.nombre), ACCENT_GREEN);
    }

    fn play_tracks_from_start(&mut self, tracks: Vec<Track>) {
        if tracks.is_empty() {
            return;
        }
        self.auto_radio_enabled = false;
        self.radio_token += 1;
        if let Some(chosen) = self.player.set_queue_and_select(tracks, 0) {
            self.start_playback(chosen, 0.0);
        }
    }

    fn run_search(&mut self) {
        let q = self.search_input.clone();
        match self.search_mode {
            SearchMode::Youtube => self.trigger_youtube_search(q),
            SearchMode::Local => {
                if let Some(pl_id) = self.active_playlist_id.filter(|_| self.active_view == ViewKind::Playlist) {
                    if let Some(pl) = self.db.get_playlist(pl_id).ok().flatten() {
                        self.load_playlist(&pl, &q);
                    }
                } else {
                    self.load_library(&q);
                }
            }
        }
    }

    fn apply_row_action(&mut self, action: RowAction) {
        match action {
            RowAction::Play(i) => self.play_track_at_row(i),
            RowAction::Enqueue(tr) => {
                let (ahead, started) = self.player.enqueue_user(tr.clone());
                if started {
                    self.start_playback(tr, 0.0);
                } else {
                    self.notify(&format!("Encolada (#{ahead}): {}", tr.titulo), ACCENT_CYAN);
                }
                if self.active_view == ViewKind::Queue {
                    self.load_queue();
                }
            }
            RowAction::Dislike(tr) => {
                self.apply_feedback(&tr.youtube_id, ListenEvent::Dislike);
                self.rec_scores.remove(&tr.youtube_id);
                let is_current = self
                    .player
                    .current_track()
                    .is_some_and(|c| c.youtube_id == tr.youtube_id);
                if is_current {
                    // Se quita de la cola para que no vuelva a sonar con "repetir cola".
                    self.close_listening();
                    let removed = self
                        .player
                        .current_index()
                        .map(|idx| self.player.remove_from_queue(idx));
                    match removed {
                        Some((_, Some(next))) => {
                            self.start_playback(next, 0.0);
                            self.maybe_replenish_radio();
                        }
                        Some((_, None)) => self.continue_with_radio(),
                        None => self.next_track(),
                    }
                    if self.active_view == ViewKind::Queue {
                        self.load_queue();
                    }
                } else {
                    let after = self.player.current_index().map(|i| i + 1).unwrap_or(0);
                    if let Some(idx) = self
                        .player
                        .queue()
                        .iter()
                        .enumerate()
                        .skip(after)
                        .find(|(_, t)| t.youtube_id == tr.youtube_id)
                        .map(|(i, _)| i)
                    {
                        self.player.remove_from_queue(idx);
                    }
                    if self.active_view == ViewKind::Queue {
                        self.load_queue();
                    }
                }
                self.notify("No volveremos a priorizar canciones así", ACCENT_CYAN);
            }
            RowAction::Save(tr) => self.open_save_modal(tr),
            RowAction::DeleteFromLibrary(tr) => {
                self.delete_song_modal = Some(tr);
            }
            RowAction::ChangeCover(tr) => self.pick_cover(CoverTarget::Song(tr)),
            RowAction::ResetCover(tr) => self.reset_cover(CoverTarget::Song(tr)),
            RowAction::RemoveFromPlaylist(song_id) => {
                if let Some(pl_id) = self.active_playlist_id {
                    if self.db.remove_song_from_playlist(pl_id, song_id).is_ok() {
                        self.refresh_playlists();
                        if let Some(pl) = self.db.get_playlist(pl_id).ok().flatten() {
                            self.load_playlist(&pl, "");
                        }
                        self.notify("Quitada de la playlist", ACCENT_CYAN);
                    }
                }
            }
        }
    }

    /// Abre el dialogo para guardar una cancion en la biblioteca o una playlist.
    fn open_save_modal(&mut self, tr: Track) {
        self.save_modal_track = Some(tr);
        self.save_modal_new_pl.clear();
        self.save_modal_error = None;
    }

    fn show_playlist_context_menu(
        &self,
        resp: &egui::Response,
        pl: &Playlist,
        actions: &mut Vec<PlaylistAction>,
    ) {
        let has_custom = self.has_custom_cover(&CoverTarget::Playlist(pl.id));
        resp.context_menu(|ui| {
            if ui.button("Reproducir").clicked() {
                actions.push(PlaylistAction::Play(pl.id));
                ui.close();
            }
            ui.separator();
            if ui.button("Cambiar portada…").clicked() {
                actions.push(PlaylistAction::ChangeCover(pl.id));
                ui.close();
            }
            if has_custom && ui.button("Restaurar portada").clicked() {
                actions.push(PlaylistAction::ResetCover(pl.id));
                ui.close();
            }
            ui.separator();
            let pin_label = if pl.pinned { "Desfijar" } else { "Fijar" };
            if ui.button(pin_label).clicked() {
                actions.push(PlaylistAction::TogglePin(pl.id, !pl.pinned));
                ui.close();
            }
            if ui.button("Editar nombre…").clicked() {
                actions.push(PlaylistAction::Rename(pl.id, pl.nombre.clone()));
                ui.close();
            }
            if ui
                .button("Compartir (copiar código)")
                .on_hover_text("Copia un código con las canciones para pegarlo en «Importar playlist»")
                .clicked()
            {
                actions.push(PlaylistAction::Share(pl.id));
                ui.close();
            }
            ui.separator();
            if ui
                .button(RichText::new("Eliminar playlist…").color(ACCENT_RED))
                .clicked()
            {
                actions.push(PlaylistAction::Delete(pl.clone()));
                ui.close();
            }
        });
    }

    /// Copia al portapapeles el codigo para compartir la playlist.
    fn share_playlist(&mut self, playlist_id: i64) {
        let Some(pl) = self.db.get_playlist(playlist_id).ok().flatten() else {
            return;
        };
        let tracks = self.db.get_playlist_songs(playlist_id, "").unwrap_or_default();
        match share::encode(&pl.nombre, &tracks) {
            Ok(code) => {
                if let Some(ctx) = self.ui_ctx.get() {
                    ctx.copy_text(code);
                }
                self.notify(
                    &format!("Código de «{}» copiado: pégalo en «Importar playlist»", pl.nombre),
                    ACCENT_GREEN,
                );
            }
            Err(e) => self.notify(&format!("No se pudo compartir: {e}"), ACCENT_RED),
        }
    }

    fn apply_playlist_actions(&mut self, actions: Vec<PlaylistAction>) {
        for action in actions {
            match action {
                PlaylistAction::Play(id) => {
                    let tracks = self.db.get_playlist_songs(id, "").unwrap_or_default();
                    self.play_tracks_from_start(tracks);
                }
                PlaylistAction::ChangeCover(id) => self.pick_cover(CoverTarget::Playlist(id)),
                PlaylistAction::ResetCover(id) => self.reset_cover(CoverTarget::Playlist(id)),
                PlaylistAction::TogglePin(id, pinned) => {
                    match self.db.set_playlist_pinned(id, pinned) {
                        Ok(()) => {
                            self.refresh_playlists();
                            self.notify(
                                if pinned { "Playlist fijada" } else { "Playlist desfijada" },
                                ACCENT_CYAN,
                            );
                        }
                        Err(e) => self.notify(&format!("No se pudo fijar: {e}"), ACCENT_RED),
                    }
                }
                PlaylistAction::Rename(id, name) => {
                    self.rename_playlist_modal = Some(NameModal {
                        playlist_id: Some(id),
                        name,
                        focus_pending: true,
                    });
                }
                PlaylistAction::Share(id) => self.share_playlist(id),
                PlaylistAction::Delete(pl) => {
                    self.delete_playlist_modal = Some(pl);
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Barra lateral
    // ------------------------------------------------------------------

    fn render_sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("sidebar")
            .exact_width(244.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(BG_SIDEBAR)
                    .inner_margin(egui::Margin::symmetric(12, 16)),
            )
            .show(ctx, |ui| {
                paint_vertical_gradient(
                    ui.painter(),
                    ui.max_rect().expand2(vec2(12.0, 16.0)),
                    PAL_BASE,
                    BG_SIDEBAR,
                );
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
                    if let Some(logo) = &self.logo {
                        egui::Image::from_texture(egui::load::SizedTexture::from_handle(logo))
                            .paint_at(ui, r);
                    } else {
                        ui.painter().rect_filled(r, CornerRadius::same(8), ACCENT_PRIMARY);
                        crate::gui::widgets::paint_icon(ui.painter(), r.shrink(7.0), Icon::Play, Color32::WHITE);
                    }
                    ui.add_space(4.0);
                    ui.label(RichText::new("FreePlay").color(TEXT_PRIMARY).size(20.0).strong());
                });
                ui.add_space(18.0);

                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    if nav_item(ui, "Configuración", self.active_view == ViewKind::Settings) {
                        self.open_settings();
                    }
                    ui.add_space(4.0);
                    ui.separator();

                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        section_label(ui, "MENÚ");
                        if nav_item(ui, "Inicio", self.active_view == ViewKind::Explore) {
                            self.active_view = ViewKind::Explore;
                            self.active_playlist_id = None;
                            self.load_library_tracks("");
                            self.sync_capture_engine();
                        }
                        if nav_item(ui, "Biblioteca", self.active_view == ViewKind::Library) {
                            self.load_library("");
                        }
                        let q_lbl = format!("Cola  ·  {}", self.player.queue_len());
                        if nav_item(ui, &q_lbl, self.active_view == ViewKind::Queue) {
                            self.load_queue();
                        }
                        if nav_item(ui, "Ahora suena / Letras", self.active_view == ViewKind::Lyrics) {
                            self.open_now_playing();
                        }
                        if nav_item(ui, "Visualizador", self.active_view == ViewKind::Visualizer) {
                            self.active_view = ViewKind::Visualizer;
                            self.sync_capture_engine();
                        }

                        ui.add_space(16.0);
                        ui.horizontal(|ui| {
                            section_label(ui, "PLAYLISTS");
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let add = egui::Button::new(RichText::new("+ Nueva").size(12.0).color(TEXT_SECONDARY))
                                    .fill(Color32::TRANSPARENT)
                                    .corner_radius(CornerRadius::same(12));
                                if ui.add(add).on_hover_text("Crear playlist").clicked() {
                                    self.new_playlist_modal = Some(NameModal {
                                        playlist_id: None,
                                        name: String::new(),
                                        focus_pending: true,
                                    });
                                }
                                let import_lbl = if self.import_busy { "Importando..." } else { "Importar" };
                                let import = egui::Button::new(RichText::new(import_lbl).size(12.0).color(TEXT_SECONDARY))
                                    .fill(Color32::TRANSPARENT)
                                    .corner_radius(CornerRadius::same(12));
                                if ui
                                    .add_enabled(!self.import_busy, import)
                                    .on_hover_text("Importar playlist de Spotify, YouTube Music o Apple Music")
                                    .clicked()
                                {
                                    self.import_modal = Some(ImportModal::default());
                                }
                            });
                        });
                        ui.add_space(4.0);

                        let mut pl_actions = Vec::new();
                        let mut open_pl = None;
                        egui::ScrollArea::vertical()
                            .id_salt("sidebar_playlists")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                if self.playlists.is_empty() {
                                    ui.label(
                                        RichText::new("Crea tu primera playlist con «+ Nueva».")
                                            .color(TEXT_MUTED)
                                            .size(12.0),
                                    );
                                }
                                let playlists = self.playlists.clone();
                                for pl in playlists.iter() {
                                    if self.sidebar_playlist_row(ui, pl, &mut pl_actions) {
                                        open_pl = Some(pl.clone());
                                    }
                                }
                            });
                        self.apply_playlist_actions(pl_actions);
                        if let Some(pl) = open_pl {
                            self.load_playlist(&pl, "");
                        }
                    });
                });
            });
    }

    fn sidebar_playlist_row(
        &mut self,
        ui: &mut egui::Ui,
        pl: &Playlist,
        actions: &mut Vec<PlaylistAction>,
    ) -> bool {
        let active =
            self.active_view == ViewKind::Playlist && self.active_playlist_id == Some(pl.id);
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 50.0), Sense::click());
        if !ui.is_rect_visible(rect) {
            return false;
        }
        let painter = ui.painter().clone();
        if active || resp.hovered() {
            painter.rect_filled(rect, CornerRadius::same(8), if active { BG_ELEVATED } else { BG_HOVER });
        }
        let cover = Rect::from_min_size(rect.min + vec2(6.0, 7.0), Vec2::splat(36.0));
        let art = self.playlist_art(pl.id);
        paint_cover(ui, cover, art.as_ref(), 6, &pl.nombre);

        let tx = cover.right() + 10.0;
        let max_w = rect.right() - tx - if pl.pinned { 22.0 } else { 6.0 };
        let name_col = if active { ACCENT_PRIMARY } else { TEXT_PRIMARY };
        painter.galley(pos2(tx, rect.top() + 8.0), trunc_galley(ui, &pl.nombre, 13.5, name_col, max_w), name_col);
        if pl.pinned {
            let pin_rect = Rect::from_center_size(pos2(rect.right() - 12.0, rect.top() + 16.0), Vec2::splat(12.0));
            paint_icon(&painter, pin_rect, Icon::Pin, ACCENT_PRIMARY);
        }
        let sub = if self.downloading_playlists.contains(&pl.id) {
            "Descargando…".to_string()
        } else {
            format!(
                "Playlist · {}{}",
                pl.total_canciones,
                if pl.offline { " · Offline" } else { "" }
            )
        };
        painter.galley(pos2(tx, rect.top() + 28.0), trunc_galley(ui, &sub, 11.5, TEXT_MUTED, max_w), TEXT_MUTED);
        self.show_playlist_context_menu(&resp, pl, actions);
        resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
    }

    // ------------------------------------------------------------------
    // Barra inferior de reproduccion
    // ------------------------------------------------------------------

    fn render_player_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("player_bar")
            .exact_height(90.0)
            .frame(
                egui::Frame::new()
                    .fill(BG_BAR)
                    .inner_margin(egui::Margin::symmetric(16, 10))
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                paint_gradient(
                    ui.painter(),
                    ui.max_rect().expand2(vec2(16.0, 10.0)),
                    PAL_PLUM,
                    PAL_BASE,
                    darken(PAL_PLUM, 0.7),
                    darken(PAL_BASE, 0.7),
                );
                let full = ui.max_rect();
                // En ventanas estrechas (mosaico, HiDPI) las columnas se reparten
                // el ancho disponible sin invertirse ni solaparse.
                let avail = full.width().max(0.0);
                let mut left_w = (avail * 0.27).clamp(190.0, 330.0);
                let mut right_w = (avail * 0.32).clamp(240.0, 440.0);
                let min_center = 220.0;
                let overflow = left_w + right_w + 32.0 + min_center - avail;
                if overflow > 0.0 {
                    let scale = ((left_w + right_w - overflow) / (left_w + right_w)).max(0.0);
                    left_w *= scale;
                    right_w *= scale;
                }
                let left = Rect::from_min_size(full.min, vec2(left_w, full.height()));
                let right = Rect::from_min_max(pos2(full.right() - right_w, full.top()), full.max);
                let center_l = left.right() + 16.0;
                let center = Rect::from_min_max(
                    pos2(center_l, full.top()),
                    pos2((right.left() - 16.0).max(center_l), full.bottom()),
                );
                ui.scope_builder(
                    UiBuilder::new().max_rect(left).layout(Layout::left_to_right(Align::Center)),
                    |ui| self.bar_now_playing(ui),
                );
                ui.scope_builder(
                    UiBuilder::new().max_rect(center).layout(Layout::top_down(Align::Center)),
                    |ui| self.bar_transport(ui),
                );
                ui.scope_builder(
                    UiBuilder::new().max_rect(right).layout(Layout::right_to_left(Align::Center)),
                    |ui| self.bar_actions(ui, right_w),
                );
            });
    }

    fn bar_now_playing(&mut self, ui: &mut egui::Ui) {
        let Some(tr) = self.cached_status.current_track.clone() else {
            let (r, _) = ui.allocate_exact_size(Vec2::splat(52.0), Sense::hover());
            ui.painter().rect_filled(r, CornerRadius::same(8), BG_ELEVATED);
            ui.add_space(10.0);
            ui.vertical(|ui| {
                ui.add_space(16.0);
                ui.label(RichText::new("Sin reproducción").color(TEXT_SECONDARY).size(14.0));
                ui.label(RichText::new("Busca o elige una canción").color(TEXT_MUTED).size(12.0));
            });
            return;
        };
        let art = self.cover_for(&tr);
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(52.0), Sense::click());
        soft_shadow(ui.painter(), rect, 8, 12, 120);
        paint_cover(ui, rect, art.as_ref(), 8, &tr.titulo);
        let mut open = resp
            .on_hover_text("Abrir «Ahora suena»")
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked();
        ui.add_space(10.0);
        let save_w = 30.0;
        let text_w = (ui.available_width() - save_w - 6.0).max(0.0);
        ui.vertical(|ui| {
            ui.set_max_width(text_w);
            ui.add_space(16.0);
            let title = ui.add(
                egui::Label::new(RichText::new(&tr.titulo).color(TEXT_PRIMARY).size(14.0).strong())
                    .truncate()
                    .sense(Sense::click()),
            );
            if title.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                open = true;
            }
            let tag = if tr.local_ok {
                "Offline"
            } else if self.auto_radio_enabled {
                "Radio"
            } else {
                "Stream"
            };
            ui.add(
                egui::Label::new(
                    RichText::new(format!("{}  ·  {tag}", tr.canal))
                        .color(TEXT_SECONDARY)
                        .size(12.0),
                )
                .truncate(),
            );
        });
        if icon_button(ui, Icon::Add, save_w, TEXT_SECONDARY, TEXT_PRIMARY)
            .on_hover_text("Guardar en biblioteca o playlist")
            .clicked()
        {
            self.open_save_modal((*tr).clone());
        }
        if open {
            self.open_now_playing();
        }
    }

    fn bar_transport(&mut self, ui: &mut egui::Ui) {
        let w = ui.available_width();
        ui.add_space(2.0);
        ui.allocate_ui_with_layout(vec2(w, 40.0), Layout::left_to_right(Align::Center), |ui| {
            let gap = 14.0;
            let total = 32.0 * 4.0 + 40.0 + gap * 4.0;
            ui.add_space(((w - total) / 2.0).max(0.0));
            ui.spacing_mut().item_spacing.x = gap;
            self.transport_buttons(ui, 32.0, 40.0, Color32::WHITE, Color32::from_rgb(0x10, 0x10, 0x14), TEXT_SECONDARY);
        });
        ui.add_space(4.0);
        self.progress_row(ui, w.min(620.0), false);
    }

    fn transport_buttons(
        &mut self,
        ui: &mut egui::Ui,
        small: f32,
        big: f32,
        play_fill: Color32,
        play_fg: Color32,
        idle: Color32,
    ) {
        let shuffle = self.cached_status.shuffle;
        let loop_mode = self.cached_status.loop_mode;
        let playing = self.cached_status.is_playing;

        let shuffle_col = if shuffle { ACCENT_PRIMARY } else { idle };
        if icon_button(ui, Icon::Shuffle, small, shuffle_col, if shuffle { ACCENT_PRIMARY } else { TEXT_PRIMARY })
            .on_hover_text(if shuffle { "Aleatorio: activado" } else { "Aleatorio" })
            .clicked()
        {
            self.player.toggle_shuffle();
        }
        if icon_button(ui, Icon::Prev, small, TEXT_PRIMARY, Color32::WHITE)
            .on_hover_text("Anterior")
            .clicked()
        {
            self.prev_track();
        }
        let play_icon = if playing { Icon::Pause } else { Icon::Play };
        if round_fill_button(ui, play_icon, big, play_fill, play_fg)
            .on_hover_text(if playing { "Pausar" } else { "Reproducir" })
            .clicked()
        {
            self.toggle_pause_or_resume();
        }
        if icon_button(ui, Icon::Next, small, TEXT_PRIMARY, Color32::WHITE)
            .on_hover_text("Siguiente")
            .clicked()
        {
            self.next_track();
        }
        let (rep_icon, rep_col, rep_tip) = match loop_mode {
            LoopMode::Off => (Icon::Repeat, idle, "Repetir: desactivado"),
            LoopMode::Queue => (Icon::Repeat, ACCENT_PRIMARY, "Repetir: cola"),
            LoopMode::One => (Icon::RepeatOne, ACCENT_PRIMARY, "Repetir: una"),
        };
        if icon_button(ui, rep_icon, small, rep_col, if loop_mode == LoopMode::Off { TEXT_PRIMARY } else { ACCENT_PRIMARY })
            .on_hover_text(rep_tip)
            .clicked()
        {
            self.player.cycle_loop();
        }
    }

    fn progress_row(&mut self, ui: &mut egui::Ui, width: f32, immersive: bool) {
        let dur = self.cached_status.duration;
        let has_dur = dur.is_finite() && dur > 0.0;
        let ratio = self
            .seek_drag
            .unwrap_or(self.cached_status.progress_ratio as f32);
        let shown_pos = if has_dur && self.seek_drag.is_some() {
            ratio as f64 * dur
        } else {
            self.cached_status.time_pos
        };
        let time_w = 48.0;
        let lbl_col = if immersive {
            Color32::from_white_alpha(170)
        } else {
            TEXT_SECONDARY
        };
        ui.allocate_ui_with_layout(vec2(width, 18.0), Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.add_sized(
                [time_w, 16.0],
                egui::Label::new(RichText::new(format_seconds(shown_pos)).monospace().size(11.0).color(lbl_col)),
            );
            let bar_w = (width - 2.0 * time_w - 16.0).max(60.0);
            let track_col = Color32::from_white_alpha(if immersive { 55 } else { 40 });
            let fill = if immersive { Color32::WHITE } else { PAL_CREAM };
            let (resp, picked) = thin_slider(ui, bar_w, ratio, fill, track_col);
            if has_dur {
                if let Some(v) = picked {
                    if resp.drag_stopped() || resp.clicked() {
                        self.player.seek_ratio(v as f64);
                        self.seek_drag = None;
                    } else {
                        self.seek_drag = Some(v);
                    }
                } else if resp.drag_stopped() {
                    if let Some(v) = self.seek_drag.take() {
                        self.player.seek_ratio(v as f64);
                    }
                } else if self.seek_drag.is_some() && !ui.input(|i| i.pointer.any_down()) {
                    self.seek_drag = None;
                }
            }
            let remaining = if has_dur {
                format!("-{}", format_seconds((dur - shown_pos).max(0.0)))
            } else {
                "--:--".to_string()
            };
            ui.add_sized(
                [time_w, 16.0],
                egui::Label::new(RichText::new(remaining).monospace().size(11.0).color(lbl_col)),
            );
        });
    }

    fn bar_actions(&mut self, ui: &mut egui::Ui, right_w: f32) {
        let compact = right_w < 400.0;
        ui.spacing_mut().item_spacing.x = 6.0;
        let muted = self.cached_status.muted;
        let vol = self.cached_status.volume as f32 / 100.0;
        let (vresp, picked) = thin_slider(
            ui,
            if compact { 72.0 } else { 96.0 },
            if muted { 0.0 } else { vol },
            PAL_CREAM,
            Color32::from_white_alpha(40),
        );
        vresp.on_hover_text(format!("Volumen {}%", self.cached_status.volume));
        if let Some(v) = picked {
            self.player.set_volume_and_mute((v * 100.0).round() as i32, false);
        }
        let vol_icon = if muted || self.cached_status.volume == 0 { Icon::Mute } else { Icon::Volume };
        if icon_button(ui, vol_icon, 30.0, if muted { ACCENT_RED } else { TEXT_SECONDARY }, TEXT_PRIMARY)
            .on_hover_text(if muted { "Activar sonido" } else { "Silenciar" })
            .clicked()
        {
            self.player.toggle_mute();
        }
        ui.add_space(4.0);
        let settings_lbl = if compact { "Ajustes" } else { "Configuración" };
        if soft_button(ui, settings_lbl, self.active_view == ViewKind::Settings, ACCENT_PRIMARY).clicked() {
            self.open_settings();
        }
        let viz_lbl = if compact { "Visual" } else { "Visualizador" };
        if soft_button(ui, viz_lbl, self.active_view == ViewKind::Visualizer, ACCENT_PRIMARY).clicked() {
            self.active_view = ViewKind::Visualizer;
            self.sync_capture_engine();
        }
        if soft_button(ui, "Letras", self.active_view == ViewKind::Lyrics, ACCENT_PRIMARY).clicked() {
            if self.active_view == ViewKind::Lyrics {
                self.close_now_playing();
            } else {
                self.open_now_playing();
            }
        }
    }

    // ------------------------------------------------------------------
    // Area central
    // ------------------------------------------------------------------

    fn view_tint(&mut self) -> Color32 {
        let art = match self.active_view {
            ViewKind::Playlist => self.active_playlist_id.and_then(|id| self.playlist_art(id)),
            ViewKind::Library | ViewKind::Album => self
                .displayed_tracks
                .first()
                .cloned()
                .and_then(|t| self.cover_for(&t)),
            _ => None,
        };
        match (self.active_view, art) {
            (_, Some(a)) => darken(a.primary, 0.55),
            (ViewKind::Explore, None) => darken(PAL_MAGENTA, 0.55),
            (ViewKind::Library, None) => darken(ACCENT_PRIMARY, 0.40),
            (ViewKind::Playlist, None) => darken(seed_color(&self.active_playlist_name), 0.55),
            _ => PAL_PLUM,
        }
    }

    fn render_central(
        &mut self,
        ctx: &egui::Context,
        now_t: f32,
        smooth_track: Option<&Track>,
        smooth_pos: f64,
    ) {
        let immersive = self.active_view == ViewKind::Lyrics;
        let margin = if immersive {
            egui::Margin::same(0)
        } else {
            egui::Margin::symmetric(26, 18)
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG_BASE).inner_margin(margin))
            .show(ctx, |ui| {
                if immersive {
                    self.render_now_playing(ui, now_t, smooth_track, smooth_pos);
                    return;
                }

                let target = self.view_tint();
                self.header_tint = lerp_color(self.header_tint, target, 0.10);
                self.tint_animating = color_distance(self.header_tint, target) > 3;
                let panel = ui.max_rect().expand2(vec2(26.0, 18.0));
                let grad_h = 380.0_f32.min(panel.height());
                let tint_r = if self.active_view == ViewKind::Explore {
                    lerp_color(self.header_tint, darken(PAL_VIOLET, 0.45), 0.8)
                } else {
                    lerp_color(self.header_tint, PAL_BASE, 0.45)
                };
                paint_gradient(
                    ui.painter(),
                    Rect::from_min_size(panel.min, vec2(panel.width(), grad_h)),
                    self.header_tint,
                    tint_r,
                    BG_BASE,
                    BG_BASE,
                );

                // Salir de la playlist descarta la edicion sin guardar.
                if let Some(edit) = &self.playlist_edit {
                    if self.active_view != ViewKind::Playlist || self.active_playlist_id != Some(edit.playlist_id) {
                        self.playlist_edit = None;
                    }
                }

                self.render_top_bar(ui);
                ui.add_space(20.0);

                match self.active_view {
                    ViewKind::Explore => self.render_explore(ui),
                    ViewKind::Album => {
                        self.render_album_header(ui);
                        ui.add_space(18.0);
                        self.render_track_list(ui);
                    }
                    ViewKind::Library => {
                        self.render_collection_header(ui, None);
                        ui.add_space(18.0);
                        self.render_track_list(ui);
                    }
                    ViewKind::Playlist => {
                        self.render_collection_header(ui, self.active_playlist_id);
                        ui.add_space(18.0);
                        if self.playlist_edit.is_some() {
                            self.render_playlist_edit_list(ui);
                        } else {
                            self.render_track_list(ui);
                        }
                    }
                    ViewKind::SearchResults => {
                        let title = self.last_search_label.clone();
                        let count = self.displayed_tracks.len();
                        let sub = if self.search_loading_more {
                            format!("{count} resultados de YouTube · cargando 20 más...")
                        } else if self.search_has_more {
                            format!("{count} resultados de YouTube · desplázate para ver más")
                        } else {
                            format!("{count} resultados de YouTube")
                        };
                        self.render_simple_header(ui, &title, &sub, true);
                        ui.add_space(12.0);
                        self.render_track_list(ui);
                    }
                    ViewKind::Queue => {
                        let sub = if self.auto_radio_enabled {
                            format!("{} pistas · Radio Anti-Clones activa", self.displayed_tracks.len())
                        } else {
                            format!("{} pistas", self.displayed_tracks.len())
                        };
                        self.render_simple_header(ui, "Cola de reproducción", &sub, false);
                        ui.add_space(12.0);
                        self.render_track_list(ui);
                    }
                    ViewKind::Visualizer => {
                        self.render_visualizer_view(ui, now_t, smooth_track, smooth_pos)
                    }
                    ViewKind::Settings => self.render_settings(ui),
                    ViewKind::Lyrics => {}
                }
            });
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui) {
        let mut toggle_offline = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let input_w = (ui.available_width() - 420.0).clamp(180.0, 560.0);
            let mut enter = false;
            egui::Frame::new()
                .fill(Color32::from_white_alpha(16))
                .corner_radius(CornerRadius::same(20))
                .inner_margin(egui::Margin::symmetric(16, 8))
                .show(ui, |ui| {
                    ui.set_width(input_w);
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.search_input)
                            .frame(false)
                            .desired_width(input_w)
                            .font(FontId::proportional(14.0))
                            .text_color(TEXT_PRIMARY)
                            .hint_text("Buscar en YouTube, tu biblioteca o pegar un enlace…"),
                    );
                    enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                });

            egui::Frame::new()
                .fill(Color32::from_white_alpha(12))
                .corner_radius(CornerRadius::same(18))
                .inner_margin(egui::Margin::same(3))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for (mode, label) in [(SearchMode::Youtube, "Online"), (SearchMode::Local, "Local")] {
                        let active = self.search_mode == mode;
                        let btn = egui::Button::new(
                            RichText::new(label)
                                .size(12.5)
                                .color(if active { Color32::BLACK } else { TEXT_SECONDARY }),
                        )
                        .fill(if active { Color32::WHITE } else { Color32::TRANSPARENT })
                        .corner_radius(CornerRadius::same(15))
                        .min_size(vec2(64.0, 28.0));
                        if ui.add(btn).clicked() {
                            self.search_mode = mode;
                        }
                    }
                });

            let search = egui::Button::new(RichText::new("Buscar").color(Color32::WHITE).size(13.0).strong())
                .fill(lerp_color(PAL_ROSE, PAL_VIOLET, 0.4))
                .corner_radius(CornerRadius::same(18))
                .min_size(vec2(84.0, 34.0));
            if ui.add(search).clicked() || enter {
                self.run_search();
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let offline = net::is_offline();
                let (label, fill, text_col, hint) = if offline {
                    (
                        "●  Sin conexión",
                        ACCENT_GREEN,
                        Color32::BLACK,
                        "Modo sin conexión activo: no se usa la red. Solo suenan canciones descargadas. \
                         Clic para volver a conectarte.",
                    )
                } else {
                    (
                        "○  Modo sin conexión",
                        Color32::from_white_alpha(12),
                        TEXT_SECONDARY,
                        "No consumir nada de red (ideal para juegos en línea): solo canciones descargadas, \
                         sin búsquedas, radio, letras ni portadas nuevas.",
                    )
                };
                let btn = egui::Button::new(RichText::new(label).size(12.5).color(text_col).strong())
                    .fill(fill)
                    .corner_radius(CornerRadius::same(18))
                    .min_size(vec2(140.0, 34.0));
                if ui.add(btn).on_hover_text(hint).clicked() {
                    toggle_offline = Some(!offline);
                }
            });
        });
        if let Some(on) = toggle_offline {
            self.set_offline_mode(on);
        }
    }

    fn render_explore(&mut self, ui: &mut egui::Ui) {
        self.refresh_home(false);
        let feed = self.home_feed.clone();
        let loading = self.home_loading;
        let recent: Vec<Track> = self.displayed_tracks.iter().take(12).cloned().collect();

        let mut refresh = false;
        let mut see_library = false;
        let mut play: Option<(Vec<Track>, usize)> = None;
        let mut open_album: Option<HomeAlbum> = None;
        let mut row_actions: Vec<RowAction> = Vec::new();
        let mut open_pl: Option<Playlist> = None;
        let mut play_pl: Option<i64> = None;
        let mut pl_actions = Vec::new();

        egui::ScrollArea::vertical()
            .id_salt("home_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Inicio").size(34.0).color(TEXT_PRIMARY).strong());
                        ui.label(
                            RichText::new("Lo nuevo de los artistas que escuchas, sus álbumes y tus playlists.")
                                .color(TEXT_SECONDARY)
                                .size(13.5),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let label = if loading { "Actualizando…" } else { "Actualizar" };
                        let resp = outline_button(ui, label).on_hover_text("Buscar lanzamientos nuevos de tus artistas");
                        if resp.clicked() && !loading {
                            refresh = true;
                        }
                    });
                });
                ui.add_space(22.0);

                // Lo nuevo de tus artistas
                home_section(ui, "Lo nuevo de tus artistas", "Canciones de sus lanzamientos más recientes");
                if feed.new_tracks.is_empty() {
                    self.home_placeholder(ui, loading);
                } else {
                    let tracks = &feed.new_tracks;
                    card_row(ui, "home_new", |ui| {
                        for (i, t) in tracks.iter().enumerate() {
                            let art = self.cover_for(t);
                            let (resp, play_hit) =
                                media_card(ui, ("home_new", i), art.as_ref(), &t.titulo, &t.canal);
                            track_card_menu(&resp, t, &mut row_actions);
                            if play_hit || resp.clicked() {
                                play = Some((tracks.clone(), i));
                            }
                        }
                    });
                }
                ui.add_space(22.0);

                // Albumes y sencillos
                if !feed.albums.is_empty() || (loading && feed.is_empty()) {
                    home_section(ui, "Álbumes y sencillos", "Ábrelos como una playlist o guárdalos en tu biblioteca");
                    if feed.albums.is_empty() {
                        self.home_placeholder(ui, loading);
                    } else {
                        card_row(ui, "home_albums", |ui| {
                            for (i, album) in feed.albums.iter().enumerate() {
                                let art = album.tracks.first().and_then(|t| self.cover_for(t));
                                let sub = format!("{} · {}", album.kind_label(), album.artist);
                                let (resp, play_hit) =
                                    media_card(ui, ("home_album", i), art.as_ref(), &album.title, &sub);
                                if play_hit {
                                    play = Some((album.tracks.clone(), 0));
                                } else if resp.clicked() {
                                    open_album = Some(album.clone());
                                }
                            }
                        });
                    }
                    ui.add_space(22.0);
                }

                // Tus playlists
                if !self.playlists.is_empty() {
                    home_section(ui, "Tus playlists", "");
                    let playlists = self.playlists.clone();
                    card_row(ui, "home_playlists", |ui| {
                        for pl in playlists.iter() {
                            let art = self.playlist_art(pl.id);
                            let sub = format!("{} canciones", pl.total_canciones);
                            let (resp, play_hit) =
                                media_card(ui, ("home_pl", pl.id), art.as_ref(), &pl.nombre, &sub);
                            if pl.pinned && ui.is_rect_visible(resp.rect) {
                                let cover = Rect::from_min_size(resp.rect.min + vec2(9.0, 9.0), Vec2::splat(132.0));
                                let badge = Rect::from_center_size(cover.right_top() + vec2(-14.0, 14.0), Vec2::splat(22.0));
                                ui.painter().circle_filled(badge.center(), 11.0, Color32::from_black_alpha(170));
                                paint_icon(ui.painter(), badge.shrink(4.0), Icon::Pin, ACCENT_PRIMARY);
                            }
                            self.show_playlist_context_menu(&resp, pl, &mut pl_actions);
                            if play_hit {
                                play_pl = Some(pl.id);
                            } else if resp.clicked() {
                                open_pl = Some(pl.clone());
                            }
                        }
                    });
                    ui.add_space(22.0);
                }

                // Agregadas recientemente
                if !recent.is_empty() {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| home_section(ui, "Agregadas recientemente", "Lo último que guardaste"));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if outline_button(ui, "Ver biblioteca").clicked() {
                                see_library = true;
                            }
                        });
                    });
                    card_row(ui, "home_recent", |ui| {
                        for (i, t) in recent.iter().enumerate() {
                            let art = self.cover_for(t);
                            let (resp, play_hit) =
                                media_card(ui, ("home_recent", i), art.as_ref(), &t.titulo, &t.canal);
                            track_card_menu(&resp, t, &mut row_actions);
                            if play_hit || resp.clicked() {
                                play = Some((self.displayed_tracks.clone(), i));
                            }
                        }
                    });
                } else if feed.is_empty() && !loading {
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("Busca en YouTube y guarda tus canciones favoritas: tu Inicio se irá llenando con lo que escuchas.")
                            .color(TEXT_MUTED)
                            .size(13.0),
                    );
                }
                ui.add_space(12.0);
            });

        if refresh {
            self.refresh_home(true);
        }
        for a in row_actions {
            self.apply_row_action(a);
        }
        self.apply_playlist_actions(pl_actions);
        if let Some((tracks, i)) = play {
            self.play_tracks_at(tracks, i);
        }
        if let Some(id) = play_pl {
            let tracks = self.db.get_playlist_songs(id, "").unwrap_or_default();
            self.play_tracks_from_start(tracks);
        }
        if see_library {
            self.load_library("");
        } else if let Some(pl) = open_pl {
            self.load_playlist(&pl, "");
        } else if let Some(album) = open_album {
            self.open_album(album);
        }
    }

    /// Hueco de una seccion del Inicio: tarjetas en carga o un aviso.
    fn home_placeholder(&self, ui: &mut egui::Ui, loading: bool) {
        if loading {
            let t = self.start_instant.elapsed().as_secs_f32();
            let alpha = (10.0 + 8.0 * (t * 3.0).sin()) as u8;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                for _ in 0..6 {
                    let (rect, _) = ui.allocate_exact_size(vec2(150.0, 196.0), Sense::hover());
                    let cover = Rect::from_min_size(rect.min + vec2(9.0, 9.0), Vec2::splat(132.0));
                    let p = ui.painter();
                    p.rect_filled(cover, CornerRadius::same(10), Color32::from_white_alpha(alpha));
                    let line = |y: f32, w: f32| Rect::from_min_size(pos2(cover.left(), cover.bottom() + y), vec2(w, 9.0));
                    p.rect_filled(line(11.0, 110.0), CornerRadius::same(4), Color32::from_white_alpha(alpha));
                    p.rect_filled(line(30.0, 70.0), CornerRadius::same(4), Color32::from_white_alpha(alpha / 2));
                }
            });
            ui.ctx().request_repaint_after(Duration::from_millis(60));
        } else {
            let msg = if net::is_offline() {
                "Sin conexión: conéctate para ver lo nuevo de tus artistas."
            } else {
                "Escucha y guarda música: aquí aparecerán los lanzamientos de los artistas que más escuchas."
            };
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(msg).color(TEXT_SECONDARY).size(13.0));
            });
        }
    }

    fn render_album_header(&mut self, ui: &mut egui::Ui) {
        let Some(album) = self.active_album.clone() else {
            return;
        };
        let art = album.tracks.first().and_then(|t| self.cover_for(t));
        let mut play_all = false;
        let mut save = false;
        let saved = self.playlists.iter().any(|p| p.nombre.eq_ignore_ascii_case(album.title.trim()));
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(148.0), Sense::hover());
            soft_shadow(ui.painter(), rect, 12, 36, 160);
            paint_cover(ui, rect, art.as_ref(), 12, &album.title);
            ui.add_space(22.0);
            ui.vertical(|ui| {
                ui.add_space(18.0);
                ui.label(
                    RichText::new(album.kind_label().to_uppercase())
                        .size(11.5)
                        .color(TEXT_SECONDARY)
                        .strong(),
                );
                ui.add(
                    egui::Label::new(RichText::new(&album.title).size(38.0).color(TEXT_PRIMARY).strong()).truncate(),
                );
                ui.label(
                    RichText::new(format!(
                        "{} · {} canciones · {}",
                        album.artist,
                        album.tracks.len(),
                        human_duration(album.total_secs())
                    ))
                    .size(13.0)
                    .color(TEXT_SECONDARY),
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    if round_fill_button(ui, Icon::Play, 50.0, ACCENT_PRIMARY, Color32::WHITE)
                        .on_hover_text("Reproducir")
                        .clicked()
                    {
                        play_all = true;
                    }
                    let label = if saved { "Abrir playlist guardada" } else { "Guardar como playlist" };
                    if outline_button(ui, label).clicked() {
                        save = true;
                    }
                });
            });
        });
        if play_all {
            let tracks = self.displayed_tracks.clone();
            self.play_tracks_from_start(tracks);
        }
        if save {
            self.save_album_as_playlist();
        }
    }

    fn render_collection_header(&mut self, ui: &mut egui::Ui, playlist_id: Option<i64>) {
        let (kind_label, title) = match playlist_id {
            Some(_) => ("PLAYLIST", self.active_playlist_name.clone()),
            None => ("COLECCIÓN", "Biblioteca".to_string()),
        };
        let editing = playlist_id.is_some()
            && self.playlist_edit.as_ref().map(|e| Some(e.playlist_id)) == Some(playlist_id);
        let (count, total_secs) = match (&self.playlist_edit, editing) {
            (Some(e), true) => (e.tracks.len(), e.tracks.iter().map(|t| t.duracion).sum::<u64>()),
            _ => (self.displayed_tracks.len(), self.displayed_tracks.iter().map(|t| t.duracion).sum()),
        };
        let playlist = playlist_id.and_then(|id| self.playlists.iter().find(|p| p.id == id).cloned());
        let art = playlist_id.and_then(|id| self.playlist_art(id));

        let mut play_all = false;
        let mut download = false;
        let mut change_cover = false;
        let mut reset_cover = false;
        let mut start_edit = false;
        let mut save_edit = false;
        let mut cancel_edit = false;
        let mut new_sort: Option<PlaylistSort> = None;
        let mut pl_actions = Vec::new();
        ui.horizontal(|ui| {
            let side = 148.0;
            let (rect, cover_resp) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
            soft_shadow(ui.painter(), rect, 12, 36, 160);
            if playlist_id.is_some() {
                paint_cover(ui, rect, art.as_ref(), 12, &title);
                if cover_resp.hovered() {
                    ui.painter().rect_filled(rect, CornerRadius::same(12), Color32::from_black_alpha(120));
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        "Cambiar portada",
                        FontId::proportional(13.0),
                        Color32::WHITE,
                    );
                }
                if let Some(pl) = &playlist {
                    self.show_playlist_context_menu(&cover_resp, pl, &mut pl_actions);
                }
                if cover_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    change_cover = true;
                }
            } else {
                self.paint_library_mosaic(ui, rect);
            }

            ui.add_space(22.0);
            ui.vertical(|ui| {
                ui.add_space(18.0);
                ui.label(
                    RichText::new(if editing { "EDITANDO PLAYLIST" } else { kind_label })
                        .size(11.5)
                        .color(if editing { ACCENT_PRIMARY } else { TEXT_SECONDARY })
                        .strong(),
                );
                if let (true, Some(edit)) = (editing, self.playlist_edit.as_mut()) {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut edit.name)
                            .font(FontId::proportional(30.0))
                            .text_color(TEXT_PRIMARY)
                            .hint_text("Nombre de la playlist")
                            .desired_width((ui.available_width() - 20.0).min(520.0)),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        save_edit = true;
                    }
                } else {
                    ui.add(
                        egui::Label::new(RichText::new(&title).size(38.0).color(TEXT_PRIMARY).strong())
                            .truncate(),
                    );
                }
                let mut sub = format!("{count} canciones · {}", human_duration(total_secs));
                if editing {
                    sub.push_str(" · Arrastra ≡ o usa las flechas para reordenar");
                } else if playlist.as_ref().map(|p| p.offline).unwrap_or(false) {
                    sub.push_str(" · Disponible offline");
                }
                ui.label(RichText::new(sub).size(13.0).color(TEXT_SECONDARY));
                ui.add_space(12.0);
                if editing {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        let save = egui::Button::new(RichText::new("Guardar").color(Color32::WHITE).size(13.0).strong())
                            .fill(ACCENT_PRIMARY)
                            .corner_radius(CornerRadius::same(17))
                            .min_size(vec2(96.0, 34.0));
                        if ui.add(save).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            save_edit = true;
                        }
                        if outline_button(ui, "Cancelar").clicked() {
                            cancel_edit = true;
                        }
                        if outline_button(ui, "Cambiar portada…").clicked() {
                            change_cover = true;
                        }
                        if playlist.as_ref().is_some_and(|p| p.cover_path.is_some())
                            && outline_button(ui, "Restaurar portada").clicked()
                        {
                            reset_cover = true;
                        }
                    });
                    return;
                }
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    if round_fill_button(ui, Icon::Play, 50.0, ACCENT_PRIMARY, Color32::WHITE)
                        .on_hover_text("Reproducir")
                        .clicked()
                    {
                        play_all = true;
                    }
                    if let Some(pl) = &playlist {
                        let downloading = self.downloading_playlists.contains(&pl.id);
                        let label = if downloading {
                            "Descargando…"
                        } else if pl.offline {
                            "Descargada · Actualizar"
                        } else {
                            "Descargar Offline"
                        };
                        if outline_button(ui, label).clicked() && !downloading {
                            download = true;
                        }
                        if outline_button(ui, "Editar").on_hover_text("Cambiar nombre, portada y orden").clicked() {
                            start_edit = true;
                        }
                        if outline_button(ui, "Compartir")
                            .on_hover_text("Copia un código con las canciones para pegarlo en «Importar playlist»")
                            .clicked()
                        {
                            pl_actions.push(PlaylistAction::Share(pl.id));
                        }
                        let sort_resp = outline_button(ui, &format!("Ordenar: {}  ▾", pl.orden.label()))
                            .on_hover_text("Cambiar el orden de las canciones");
                        egui::Popup::menu(&sort_resp).show(|ui| {
                            ui.set_min_width(210.0);
                            for sort in PlaylistSort::ALL {
                                if ui.selectable_label(pl.orden == sort, sort.label()).clicked() && pl.orden != sort {
                                    new_sort = Some(sort);
                                }
                            }
                        });
                    }
                });
            });
        });

        if start_edit {
            if let Some(pl) = &playlist {
                let tracks = self.db.get_playlist_songs(pl.id, "").unwrap_or_default();
                self.playlist_edit = Some(PlaylistEdit {
                    playlist_id: pl.id,
                    name: pl.nombre.clone(),
                    original_ids: tracks.iter().filter_map(|t| t.id).collect(),
                    tracks,
                    drag_from: None,
                    drop_at: None,
                });
            }
        }
        if save_edit {
            self.save_playlist_edit();
        }
        if let (Some(sort), Some(id)) = (new_sort, playlist_id) {
            match self.db.set_playlist_sort(id, sort) {
                Ok(()) => {
                    self.refresh_playlists();
                    self.refresh_visible_collection(Some(id));
                }
                Err(e) => self.notify(&format!("No se pudo cambiar el orden: {e}"), ACCENT_RED),
            }
        }
        if cancel_edit {
            self.playlist_edit = None;
        }
        if reset_cover {
            if let Some(id) = playlist_id {
                self.reset_cover(CoverTarget::Playlist(id));
            }
        }

        if play_all {
            let tracks = self.displayed_tracks.clone();
            self.play_tracks_from_start(tracks);
        }
        if download {
            self.download_active_playlist_offline();
        }
        if change_cover {
            if let Some(id) = playlist_id {
                self.pick_cover(CoverTarget::Playlist(id));
            }
        }
        self.apply_playlist_actions(pl_actions);
    }

    fn paint_library_mosaic(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let firsts: Vec<Track> = self.displayed_tracks.iter().take(4).cloned().collect();
        let arts: Vec<Option<CoverArt>> = firsts.iter().map(|t| self.cover_for(t)).collect();
        if arts.len() == 4 && arts.iter().all(Option::is_some) {
            let half = rect.width() / 2.0;
            let r = 12u8;
            let radii = [
                CornerRadius { nw: r, ne: 0, sw: 0, se: 0 },
                CornerRadius { nw: 0, ne: r, sw: 0, se: 0 },
                CornerRadius { nw: 0, ne: 0, sw: r, se: 0 },
                CornerRadius { nw: 0, ne: 0, sw: 0, se: r },
            ];
            for (i, art) in arts.iter().enumerate() {
                let Some(art) = art else { continue };
                let q = Rect::from_min_size(
                    rect.min + vec2((i % 2) as f32 * half, (i / 2) as f32 * half),
                    Vec2::splat(half),
                );
                egui::Image::from_texture(egui::load::SizedTexture::from_handle(&art.texture))
                    .corner_radius(radii[i])
                    .paint_at(ui, q);
            }
        } else {
            let first = arts.into_iter().next().flatten();
            paint_cover(ui, rect, first.as_ref(), 12, "Biblioteca");
        }
    }

    fn render_simple_header(&mut self, ui: &mut egui::Ui, title: &str, subtitle: &str, show_play: bool) {
        let mut play = false;
        ui.horizontal(|ui| {
            let text_w = (ui.available_width() - 70.0).max(120.0);
            ui.vertical(|ui| {
                ui.set_max_width(text_w);
                ui.add(egui::Label::new(RichText::new(title).size(30.0).color(TEXT_PRIMARY).strong()).truncate());
                ui.label(RichText::new(subtitle).size(13.0).color(TEXT_SECONDARY));
            });
            if show_play && !self.displayed_tracks.is_empty() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if round_fill_button(ui, Icon::Play, 46.0, ACCENT_PRIMARY, Color32::WHITE)
                        .on_hover_text("Reproducir")
                        .clicked()
                    {
                        play = true;
                    }
                });
            }
        });
        if play {
            if self.search_is_playlist {
                let tracks = self.displayed_tracks.clone();
                self.play_tracks_from_start(tracks);
            } else {
                self.play_track_at_row(0);
            }
        }
    }

    // ------------------------------------------------------------------
    // Lista de canciones
    // ------------------------------------------------------------------

    fn render_track_list(&mut self, ui: &mut egui::Ui) {
        if self.displayed_tracks.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("No hay canciones en esta vista todavía").color(TEXT_SECONDARY).size(16.0));
                ui.label(
                    RichText::new("Busca en YouTube y guarda tus favoritas para verlas aquí.")
                        .color(TEXT_MUTED)
                        .size(13.0),
                );
            });
            return;
        }
        let tracks = std::mem::take(&mut self.displayed_tracks);
        let cur_vid = self
            .cached_status
            .current_track
            .as_ref()
            .map(|t| t.youtube_id.clone())
            .unwrap_or_default();
        let playing = self.cached_status.is_playing;
        let queue_sources = (self.active_view == ViewKind::Queue).then(|| self.player.queue_sources());
        let in_playlist = (self.active_view == ViewKind::Playlist)
            .then_some(self.active_playlist_id)
            .flatten();
        let now_t = self.start_instant.elapsed().as_secs_f32();
        let mut actions: Vec<RowAction> = Vec::new();
        let mut near_end = false;

        // Cabecera de columnas
        let w = ui.available_width();
        let (hdr, _) = ui.allocate_exact_size(vec2(w, 26.0), Sense::hover());
        let p = ui.painter();
        p.text(pos2(hdr.left() + 22.0, hdr.center().y), Align2::CENTER_CENTER, "#", FontId::proportional(12.0), TEXT_MUTED);
        p.text(pos2(hdr.left() + 44.0, hdr.center().y), Align2::LEFT_CENTER, "Título", FontId::proportional(12.0), TEXT_MUTED);
        p.text(pos2(hdr.right() - 14.0, hdr.center().y), Align2::RIGHT_CENTER, "Duración", FontId::proportional(12.0), TEXT_MUTED);
        p.hline(hdr.x_range(), hdr.bottom(), Stroke::new(1.0_f32, BORDER_SUBTLE));
        ui.add_space(4.0);

        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .id_salt("track_list")
                .auto_shrink([false, false])
                .show_rows(ui, ROW_H, tracks.len(), |ui, range| {
                    near_end = range.end + 5 >= tracks.len();
                    for i in range {
                        let tr = &tracks[i];
                        let source = queue_sources.as_ref().and_then(|q| q.get(i).copied());
                        self.track_row(ui, i, tr, tr.youtube_id == cur_vid, playing, now_t, source, in_playlist, &mut actions);
                    }
                });
        });

        self.displayed_tracks = tracks;
        for a in actions {
            self.apply_row_action(a);
        }
        if near_end && self.active_view == ViewKind::SearchResults {
            self.load_more_search_results();
        }
    }

    fn save_playlist_edit(&mut self) {
        let Some(edit) = self.playlist_edit.take() else {
            return;
        };
        let pl_id = edit.playlist_id;
        let new_name = edit.name.trim().to_string();
        if new_name.is_empty() {
            self.notify("El nombre de la playlist no puede estar vacío", ACCENT_RED);
            self.playlist_edit = Some(edit);
            return;
        }
        if new_name != self.active_playlist_name {
            if let Err(e) = self.db.rename_playlist(pl_id, &new_name) {
                let msg = if e.to_string().contains("UNIQUE") {
                    format!("Ya existe una playlist llamada '{new_name}'")
                } else {
                    format!("No se pudo renombrar: {e}")
                };
                self.notify(&msg, ACCENT_RED);
                self.playlist_edit = Some(edit);
                return;
            }
        }
        let ids: Vec<i64> = edit.tracks.iter().filter_map(|t| t.id).collect();
        let kept: HashSet<i64> = ids.iter().copied().collect();
        let original_kept: Vec<i64> = edit.original_ids.iter().copied().filter(|id| kept.contains(id)).collect();
        // Reordenar a mano fija el orden personalizado; si solo se quitaron
        // canciones se respeta el orden que ya tenia la playlist.
        let reordered = ids != original_kept;
        let was_custom = self
            .playlists
            .iter()
            .find(|p| p.id == pl_id)
            .is_some_and(|p| p.orden == PlaylistSort::Custom);
        let result = if reordered {
            self.db
                .set_playlist_order(pl_id, &ids)
                .and_then(|_| self.db.set_playlist_sort(pl_id, PlaylistSort::Custom))
        } else {
            edit.original_ids
                .iter()
                .filter(|id| !kept.contains(id))
                .try_for_each(|id| self.db.remove_song_from_playlist(pl_id, *id))
        };
        if let Err(e) = result {
            self.notify(&format!("No se pudo guardar el orden: {e}"), ACCENT_RED);
            self.playlist_edit = Some(edit);
            return;
        }
        self.refresh_playlists();
        if let Some(pl) = self.db.get_playlist(pl_id).ok().flatten() {
            self.load_playlist(&pl, "");
        }
        let removed = edit.original_ids.len().saturating_sub(ids.len());
        let mut msg = "Playlist guardada".to_string();
        if removed > 0 {
            msg.push_str(&format!(" · {removed} canciones quitadas"));
        }
        if reordered && !was_custom {
            msg.push_str(" · Orden personalizado");
        }
        self.notify(&msg, ACCENT_GREEN);
    }

    fn render_playlist_edit_list(&mut self, ui: &mut egui::Ui) {
        let Some(mut edit) = self.playlist_edit.take() else {
            return;
        };
        if edit.tracks.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("Esta playlist quedó vacía").color(TEXT_SECONDARY).size(16.0));
            });
            self.playlist_edit = Some(edit);
            return;
        }

        let w = ui.available_width();
        let (hdr, _) = ui.allocate_exact_size(vec2(w, 26.0), Sense::hover());
        let p = ui.painter();
        p.text(pos2(hdr.left() + 52.0, hdr.center().y), Align2::CENTER_CENTER, "#", FontId::proportional(12.0), TEXT_MUTED);
        p.text(pos2(hdr.left() + 74.0, hdr.center().y), Align2::LEFT_CENTER, "Título", FontId::proportional(12.0), TEXT_MUTED);
        p.hline(hdr.x_range(), hdr.bottom(), Stroke::new(1.0_f32, BORDER_SUBTLE));
        ui.add_space(4.0);

        let (pointer, released) =
            ui.input(|i| (i.pointer.interact_pos(), i.pointer.any_released() || !i.pointer.primary_down()));
        let n = edit.tracks.len();
        let mut actions = Vec::new();
        let mut drop_at = None;
        let mut drop_line: Option<(f32, std::ops::RangeInclusive<f32>)> = None;

        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .id_salt("playlist_edit_list")
                .auto_shrink([false, false])
                .show_rows(ui, ROW_H, n, |ui, range| {
                    let clip = ui.clip_rect();
                    for i in range {
                        let tr = &edit.tracks[i];
                        let w = ui.available_width();
                        let (rect, _) = ui.allocate_exact_size(vec2(w, ROW_H), Sense::hover());
                        let row = rect.shrink2(vec2(0.0, 2.0));
                        let painter = ui.painter().clone();
                        let dragged = edit.drag_from == Some(i);
                        if dragged {
                            painter.rect_filled(row, CornerRadius::same(8), ACCENT_PRIMARY.gamma_multiply(0.18));
                        } else if ui.rect_contains_pointer(rect) && edit.drag_from.is_none() {
                            painter.rect_filled(row, CornerRadius::same(8), Color32::from_white_alpha(9));
                        }

                        // Asa para arrastrar
                        let handle = Rect::from_center_size(pos2(row.left() + 18.0, row.center().y), vec2(30.0, ROW_H - 8.0));
                        let h_resp = ui
                            .interact(handle, ui.id().with(("edit_drag", tr.youtube_id.as_str())), Sense::drag())
                            .on_hover_cursor(egui::CursorIcon::Grab);
                        if h_resp.drag_started() {
                            edit.drag_from = Some(i);
                        }
                        let h_col = if h_resp.hovered() || dragged { TEXT_PRIMARY } else { TEXT_MUTED };
                        for k in -1..=1 {
                            let y = handle.center().y + k as f32 * 5.0;
                            painter.hline(handle.center().x - 7.0..=handle.center().x + 7.0, y, Stroke::new(1.6_f32, h_col));
                        }

                        painter.text(
                            pos2(row.left() + 52.0, row.center().y),
                            Align2::CENTER_CENTER,
                            format!("{}", i + 1),
                            FontId::proportional(13.0),
                            TEXT_MUTED,
                        );
                        let thumb = Rect::from_min_size(pos2(row.left() + 74.0, row.center().y - 20.0), Vec2::splat(40.0));
                        let art = self.cover_for(tr);
                        paint_cover(ui, thumb, art.as_ref(), 6, &tr.titulo);

                        // Controles a la derecha
                        let btn = vec2(30.0, 26.0);
                        let y0 = row.center().y - btn.y / 2.0;
                        let r_remove = Rect::from_min_size(pos2(row.right() - 14.0 - 64.0, y0), vec2(64.0, btn.y));
                        let r_down = Rect::from_min_size(pos2(r_remove.left() - 8.0 - btn.x, y0), btn);
                        let r_up = Rect::from_min_size(pos2(r_down.left() - 6.0 - btn.x, y0), btn);
                        if i > 0 && arrow_button(ui, r_up, ("up", i), true).on_hover_text("Subir").clicked() {
                            actions.push(EditRowAction::MoveUp(i));
                        }
                        if i + 1 < n && arrow_button(ui, r_down, ("down", i), false).on_hover_text("Bajar").clicked() {
                            actions.push(EditRowAction::MoveDown(i));
                        }
                        if overlay_button(ui, r_remove, ("rm", i), "Quitar").clicked() {
                            actions.push(EditRowAction::Remove(i));
                        }

                        let tx = thumb.right() + 12.0;
                        let max_w = (r_up.left() - 16.0 - tx).max(60.0);
                        painter.galley(pos2(tx, row.center().y - 18.0), trunc_galley(ui, &tr.titulo, 14.5, TEXT_PRIMARY, max_w), TEXT_PRIMARY);
                        painter.galley(pos2(tx, row.center().y + 3.0), trunc_galley(ui, &tr.canal, 12.5, TEXT_SECONDARY, max_w), TEXT_SECONDARY);

                        // Destino de la cancion arrastrada
                        if let (Some(_), Some(pos)) = (edit.drag_from, pointer) {
                            if pos.y >= rect.top() && pos.y < rect.bottom() && clip.y_range().contains(pos.y) {
                                let before = pos.y < rect.center().y;
                                drop_at = Some(if before { i } else { i + 1 });
                                let y = if before { rect.top() } else { rect.bottom() };
                                drop_line = Some((y, rect.left()..=rect.right()));
                            }
                        }
                    }

                    if edit.drag_from.is_some() {
                        if let Some((y, xr)) = drop_line.clone() {
                            ui.painter().hline(xr, y, Stroke::new(2.5_f32, ACCENT_PRIMARY));
                        }
                        // Desplazamiento automatico al arrastrar cerca de los bordes
                        if let Some(pos) = pointer {
                            let edge = 48.0;
                            if pos.y < clip.top() + edge {
                                ui.scroll_with_delta(vec2(0.0, 10.0));
                            } else if pos.y > clip.bottom() - edge {
                                ui.scroll_with_delta(vec2(0.0, -10.0));
                            }
                        }
                    }
                });
        });

        if edit.drag_from.is_some() {
            if drop_at.is_some() {
                edit.drop_at = drop_at;
            }
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            if released {
                if let (Some(from), Some(to)) = (edit.drag_from, edit.drop_at) {
                    let item = edit.tracks.remove(from);
                    let to = if to > from { to - 1 } else { to };
                    edit.tracks.insert(to.min(edit.tracks.len()), item);
                }
                edit.drag_from = None;
                edit.drop_at = None;
            }
        }

        for a in actions {
            match a {
                EditRowAction::MoveUp(i) if i > 0 => edit.tracks.swap(i, i - 1),
                EditRowAction::MoveDown(i) if i + 1 < edit.tracks.len() => edit.tracks.swap(i, i + 1),
                EditRowAction::Remove(i) if i < edit.tracks.len() => {
                    edit.tracks.remove(i);
                }
                _ => {}
            }
        }
        self.playlist_edit = Some(edit);
    }

    #[allow(clippy::too_many_arguments)]
    fn track_row(
        &mut self,
        ui: &mut egui::Ui,
        i: usize,
        tr: &Track,
        is_cur: bool,
        playing: bool,
        now_t: f32,
        source: Option<QueueSource>,
        in_playlist: Option<i64>,
        actions: &mut Vec<RowAction>,
    ) {
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, ROW_H), Sense::click());
        let hovered = ui.rect_contains_pointer(rect);
        let painter = ui.painter().clone();
        let row = rect.shrink2(vec2(0.0, 2.0));
        if is_cur {
            painter.rect_filled(row, CornerRadius::same(8), Color32::from_white_alpha(16));
        } else if hovered {
            painter.rect_filled(row, CornerRadius::same(8), Color32::from_white_alpha(9));
        }

        // Indice / indicador animado
        let idx_c = pos2(row.left() + 22.0, row.center().y);
        if is_cur {
            paint_playing_bars(&painter, Rect::from_center_size(idx_c, vec2(14.0, 14.0)), now_t, playing, ACCENT_PRIMARY);
            if playing {
                ui.ctx().request_repaint_after(REPAINT_ROW_ANIMATION);
            }
        } else if hovered {
            crate::gui::widgets::paint_icon(&painter, Rect::from_center_size(idx_c, Vec2::splat(18.0)), Icon::Play, TEXT_PRIMARY);
        } else {
            painter.text(idx_c, Align2::CENTER_CENTER, format!("{}", i + 1), FontId::proportional(13.0), TEXT_MUTED);
        }

        // Miniatura
        let thumb = Rect::from_min_size(pos2(row.left() + 44.0, row.center().y - 20.0), Vec2::splat(40.0));
        let art = self.cover_for(tr);
        paint_cover(ui, thumb, art.as_ref(), 6, &tr.titulo);

        // Duracion + badge
        let dur_right = row.right() - 14.0;
        painter.text(
            pos2(dur_right, row.center().y),
            Align2::RIGHT_CENTER,
            tr.duracion_formateada(),
            FontId::monospace(12.0),
            TEXT_MUTED,
        );
        let wide = w > 620.0;
        let mut right_edge = dur_right - 60.0;
        if wide {
            let (badge_txt, badge_fg) = match source {
                Some(QueueSource::User) => ("Cola", ACCENT_CYAN),
                Some(QueueSource::Radio) => ("Radio", PAL_ORCHID),
                _ if tr.local_ok => ("Offline", ACCENT_GREEN),
                _ => ("Stream", TEXT_MUTED),
            };
            let badge = pill(&painter, pos2(right_edge, row.center().y), badge_txt, badge_fg, badge_fg.gamma_multiply(0.14));
            right_edge = badge.left() - 10.0;
        }

        // Botones al pasar el raton
        let btn_h = 26.0;
        let btn_w = [64.0, 70.0];
        let reserved = btn_w[0] + btn_w[1] + 12.0;
        if hovered {
            let r_save = Rect::from_min_size(pos2(right_edge - btn_w[1], row.center().y - btn_h / 2.0), vec2(btn_w[1], btn_h));
            let r_queue = Rect::from_min_size(pos2(r_save.left() - 6.0 - btn_w[0], r_save.top()), vec2(btn_w[0], btn_h));
            if overlay_button(ui, r_queue, ("q", i), "+ Cola").clicked() {
                actions.push(RowAction::Enqueue(tr.clone()));
            }
            if overlay_button(ui, r_save, ("s", i), "Guardar").clicked() {
                actions.push(RowAction::Save(tr.clone()));
            }
        }

        // Titulo + artista
        let tx = thumb.right() + 12.0;
        let max_w = (right_edge - reserved - tx).max(60.0);
        let title_col = if is_cur { ACCENT_PRIMARY } else { TEXT_PRIMARY };
        painter.galley(pos2(tx, row.center().y - 18.0), trunc_galley(ui, &tr.titulo, 14.5, title_col, max_w), title_col);
        painter.galley(pos2(tx, row.center().y + 3.0), trunc_galley(ui, &tr.canal, 12.5, TEXT_SECONDARY, max_w), TEXT_SECONDARY);

        if resp.clicked() {
            actions.push(RowAction::Play(i));
        }
        let has_custom = self.custom_song_covers.contains_key(&tr.youtube_id);
        let is_radio_pick = self.rec_scores.contains_key(&tr.youtube_id);
        let in_library = matches!(self.active_view, ViewKind::Library | ViewKind::Explore) && tr.id.is_some();
        resp.context_menu(|ui| {
            if ui.button("Reproducir").clicked() {
                actions.push(RowAction::Play(i));
                ui.close();
            }
            if ui.button("Agregar a la cola").clicked() {
                actions.push(RowAction::Enqueue(tr.clone()));
                ui.close();
            }
            if ui.button("Guardar en playlist…").clicked() {
                actions.push(RowAction::Save(tr.clone()));
                ui.close();
            }
            if is_radio_pick && ui.button("No me gusta").clicked() {
                actions.push(RowAction::Dislike(tr.clone()));
                ui.close();
            }
            ui.separator();
            if ui.button("Cambiar portada…").clicked() {
                actions.push(RowAction::ChangeCover(tr.clone()));
                ui.close();
            }
            if has_custom && ui.button("Restaurar portada").clicked() {
                actions.push(RowAction::ResetCover(tr.clone()));
                ui.close();
            }
            if let (Some(_), Some(song_id)) = (in_playlist, tr.id) {
                ui.separator();
                if ui.button("Quitar de esta playlist").clicked() {
                    actions.push(RowAction::RemoveFromPlaylist(song_id));
                    ui.close();
                }
            }
            if in_library {
                ui.separator();
                if ui
                    .button(RichText::new("Eliminar de la biblioteca…").color(ACCENT_RED))
                    .clicked()
                {
                    actions.push(RowAction::DeleteFromLibrary(tr.clone()));
                    ui.close();
                }
            }
        });
    }

    // ------------------------------------------------------------------
    // Vista inmersiva "Ahora suena / Letras"
    // ------------------------------------------------------------------

    fn render_now_playing(
        &mut self,
        ui: &mut egui::Ui,
        now_t: f32,
        smooth_track: Option<&Track>,
        smooth_pos: f64,
    ) {
        let full = ui.max_rect();
        let cur = self.cached_status.current_track.clone();
        let art = cur.as_ref().and_then(|t| self.cover_for(t));
        let (tp, ts) = match &art {
            Some(a) => (a.primary, a.secondary),
            None => (PAL_PLUM, PAL_BASE),
        };
        self.ambient[0] = lerp_color(self.ambient[0], tp, 0.06);
        self.ambient[1] = lerp_color(self.ambient[1], ts, 0.06);
        self.tint_animating = color_distance(self.ambient[0], tp) > 3 || color_distance(self.ambient[1], ts) > 3;
        let [a0, a1] = self.ambient;

        // Fondo ambiental
        {
            let p = ui.painter();
            paint_gradient(p, full, darken(a0, 0.78), darken(a1, 0.55), darken(a1, 0.38), darken(a0, 0.28));
            paint_vertical_gradient(
                p,
                Rect::from_min_max(pos2(full.left(), full.center().y), full.max),
                Color32::TRANSPARENT,
                Color32::from_black_alpha(120),
            );
        }

        // Barra superior
        let top = Rect::from_min_size(full.min + vec2(20.0, 14.0), vec2(full.width() - 40.0, 36.0));
        let mut close = false;
        let mut resync = false;
        ui.scope_builder(
            UiBuilder::new().max_rect(top).layout(Layout::left_to_right(Align::Center)),
            |ui| {
                if icon_button(ui, Icon::Back, 32.0, Color32::from_white_alpha(200), Color32::WHITE)
                    .on_hover_text("Volver")
                    .clicked()
                {
                    close = true;
                }
                ui.label(RichText::new("Ahora suena").color(Color32::from_white_alpha(200)).size(13.5));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if soft_button(ui, "Re-sincronizar", false, Color32::WHITE).clicked() {
                        resync = true;
                    }
                    if soft_button(ui, "+0.5 s", false, Color32::WHITE).clicked() {
                        self.lyrics_offset_sec += 0.5;
                    }
                    ui.label(
                        RichText::new(format!("Desfase {:+.1} s", self.lyrics_offset_sec))
                            .color(Color32::from_white_alpha(150))
                            .size(12.0),
                    );
                    if soft_button(ui, "-0.5 s", false, Color32::WHITE).clicked() {
                        self.lyrics_offset_sec -= 0.5;
                    }
                    let source = self
                        .current_lyrics
                        .as_ref()
                        .filter(|d| !d.lines.is_empty())
                        .map(|d| d.source.clone());
                    if let Some(source) = source {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!("Fuente: {source}"))
                                .color(Color32::from_white_alpha(110))
                                .size(12.0),
                        );
                    }
                });
            },
        );
        if close {
            self.close_now_playing();
            return;
        }
        if resync && net::is_offline() {
            self.notify("Sin conexión: no se pueden buscar letras", ACCENT_CYAN);
        } else if resync {
            if let Some(tr) = self.player.current_track() {
                let _ = self.db.clear_song_lyrics(&tr.youtube_id);
                self.load_lyrics_for_track(&tr, true);
            }
        }

        // Dos columnas
        let body = Rect::from_min_max(
            pos2(full.left() + 36.0, top.bottom() + 8.0),
            pos2(full.right() - 36.0, full.bottom() - 20.0),
        );
        let gap = 40.0;
        let body = if body.is_positive() { body } else { Rect::from_min_size(body.min, Vec2::ZERO) };
        // Si no caben dos columnas, la letra va debajo de la portada.
        let (left, right) = if body.width() >= 300.0 * 2.0 + gap {
            let left_w = (body.width() - gap) * 0.5;
            let left = Rect::from_min_size(body.min, vec2(left_w, body.height()));
            (left, Rect::from_min_max(pos2(left.right() + gap, body.top()), body.max))
        } else {
            let left_h = (body.height() * 0.55).max(0.0);
            let left = Rect::from_min_size(body.min, vec2(body.width(), left_h));
            let right_top = (left.bottom() + 12.0).min(body.bottom());
            (left, Rect::from_min_max(pos2(body.left(), right_top), body.max))
        };

        let side = 280.0_f32.min(left.width() - 20.0).min(left.height() - 230.0).max(80.0);
        let block_h = side + 220.0;
        let y0 = (left.center().y - block_h / 2.0).max(left.top());
        let cover_rect = Rect::from_center_size(pos2(left.center().x, y0 + side / 2.0), Vec2::splat(side));
        {
            let p = ui.painter();
            // Halo suave que "respira" detras de la portada.
            let pulse = 0.5 + 0.5 * (now_t * 0.6).sin();
            for k in 0..10 {
                let r = side * (0.55 + k as f32 * 0.07) + pulse * 6.0;
                p.circle_filled(cover_rect.center(), r, a0.gamma_multiply(0.035));
            }
            soft_shadow(p, cover_rect, 14, 56, 180);
        }
        let seed = cur.as_ref().map(|t| t.titulo.clone()).unwrap_or_else(|| "FreePlay".into());
        paint_cover(ui, cover_rect, art.as_ref(), 14, &seed);

        let ctrl_w = side.max(320.0).min(left.width()).max(1.0);
        let ctrl = Rect::from_min_size(
            pos2(left.center().x - ctrl_w / 2.0, cover_rect.bottom() + 22.0),
            vec2(ctrl_w, 210.0),
        );
        ui.scope_builder(
            UiBuilder::new().max_rect(ctrl).layout(Layout::top_down(Align::Center)),
            |ui| {
                let (title, artist) = match &cur {
                    Some(t) => (t.titulo.clone(), t.canal.clone()),
                    None => ("Nada reproduciéndose".to_string(), "Elige una canción para empezar".to_string()),
                };
                ui.add(egui::Label::new(RichText::new(title).size(22.0).color(Color32::WHITE).strong()).truncate());
                ui.add(egui::Label::new(RichText::new(artist).size(15.0).color(Color32::from_white_alpha(170))).truncate());
                ui.add_space(14.0);
                self.progress_row(ui, ctrl_w, true);
                ui.add_space(10.0);
                ui.allocate_ui_with_layout(vec2(ctrl_w, 56.0), Layout::left_to_right(Align::Center), |ui| {
                    let gap = 18.0;
                    let total = 34.0 * 4.0 + 56.0 + gap * 4.0;
                    ui.add_space(((ctrl_w - total) / 2.0).max(0.0));
                    ui.spacing_mut().item_spacing.x = gap;
                    self.transport_buttons(ui, 34.0, 56.0, Color32::WHITE, Color32::from_rgb(0x10, 0x10, 0x14), Color32::from_white_alpha(150));
                });
                if let Some(tr) = cur.clone() {
                    ui.add_space(8.0);
                    if soft_button(ui, "+  Guardar en playlist", false, Color32::WHITE)
                        .on_hover_text("Guardar en biblioteca o playlist")
                        .clicked()
                    {
                        self.open_save_modal((*tr).clone());
                    }
                }
            },
        );

        let lyrics_time = smooth_pos + self.lyrics_offset_sec;
        if !right.is_positive() {
            return;
        }
        if let Some(seek_to) = self.paint_immersive_lyrics(ui, right, smooth_track, lyrics_time) {
            self.player.seek_to_seconds((seek_to - self.lyrics_offset_sec).max(0.0));
        }
    }

    /// Letras sincronizadas estilo Apple Music. Devuelve un instante al que
    /// saltar si el usuario hizo clic en una linea.
    fn paint_immersive_lyrics(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        track: Option<&Track>,
        t: f64,
    ) -> Option<f64> {
        let painter = ui.painter_at(rect);
        let msg = |text: &str| {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                text,
                FontId::proportional(18.0),
                Color32::from_white_alpha(150),
            );
        };
        let Some(track) = track else {
            msg("Reproduce una canción para ver la letra");
            return None;
        };
        let doc = self
            .current_lyrics
            .as_ref()
            .filter(|d| d.youtube_id == track.youtube_id);
        if self.lyrics_loading || (self.current_lyrics.is_some() && doc.is_none()) {
            msg("Buscando letra…");
            return None;
        }
        let Some(doc) = doc.filter(|d| !d.lines.is_empty()) else {
            msg("Letra no disponible para esta canción");
            return None;
        };

        let font_size = if rect.width() < 440.0 { 22.0 } else { 28.0 };
        let wrap_w = (rect.width() - 24.0).max(100.0);

        if !doc.synced {
            ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("plain_lyrics")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(rect.height() * 0.15);
                        for line in &doc.lines {
                            ui.label(
                                RichText::new(&line.text)
                                    .size(font_size * 0.8)
                                    .color(Color32::from_white_alpha(215)),
                            );
                            ui.add_space(6.0);
                        }
                        ui.add_space(rect.height() * 0.3);
                    });
            });
            return None;
        }

        let active = find_active_line_index(doc, t);
        let gap = font_size * 0.6;
        let font = FontId::proportional(font_size);

        // Las lineas solo se vuelven a maquetar cuando cambia la cancion, el
        // ancho, el tamano de letra o el verso activo.
        let cache_valid = self.lyrics_layout.as_ref().is_some_and(|c| {
            c.youtube_id == doc.youtube_id
                && c.line_count == doc.lines.len()
                && c.wrap_w == wrap_w
                && c.font_size == font_size
                && c.active == active
        });
        if !cache_valid {
            let galleys = doc
                .lines
                .iter()
                .enumerate()
                .map(|(i, line)| {
                    let dist = (i as isize - active).unsigned_abs();
                    let alpha = match dist {
                        0 => 255,
                        1 => 110,
                        2 => 80,
                        _ => 58,
                    };
                    let text = if line.text.trim().is_empty() { "• • •" } else { line.text.as_str() };
                    let mut job = egui::text::LayoutJob::default();
                    job.wrap.max_width = wrap_w;
                    job.append(text, 0.0, egui::TextFormat::simple(font.clone(), Color32::from_white_alpha(alpha)));
                    ui.fonts_mut(|f| f.layout_job(job))
                })
                .collect();
            self.lyrics_layout = Some(LyricsLayoutCache {
                youtube_id: doc.youtube_id.clone(),
                line_count: doc.lines.len(),
                wrap_w,
                font_size,
                active,
                galleys,
            });
        }
        let mut galleys = self
            .lyrics_layout
            .as_ref()
            .map(|c| c.galleys.clone())
            .unwrap_or_default();

        // El verso activo con palabras se colorea segun el avance: se rehace
        // en cada frame, pero es una sola linea.
        if active >= 0 {
            let line = &doc.lines[active as usize];
            if !line.words.is_empty() {
                let mut job = egui::text::LayoutJob::default();
                job.wrap.max_width = wrap_w;
                for (wi, w) in line.words.iter().enumerate() {
                    let sung = t >= w.start_sec;
                    let col = if sung { Color32::WHITE } else { Color32::from_white_alpha(140) };
                    let txt = if wi + 1 < line.words.len() { format!("{} ", w.text.trim()) } else { w.text.trim().to_string() };
                    job.append(&txt, 0.0, egui::TextFormat::simple(font.clone(), col));
                }
                galleys[active as usize] = ui.fonts_mut(|f| f.layout_job(job));
            }
        }

        let mut ys = Vec::with_capacity(galleys.len());
        let mut y = 0.0;
        for galley in &galleys {
            ys.push(y);
            y += galley.size().y + gap;
        }

        let target = if active >= 0 {
            let a = active as usize;
            ys[a] + galleys[a].size().y / 2.0
        } else {
            0.0
        };
        let anim = ui
            .ctx()
            .animate_value_with_time(egui::Id::new("immersive_lyrics_scroll"), target, 0.45);
        let anchor = rect.top() + rect.height() * 0.40;

        let mut seek = None;
        for (i, galley) in galleys.into_iter().enumerate() {
            let size = galley.size();
            let top = anchor - anim + ys[i];
            if top + size.y < rect.top() - 40.0 || top > rect.bottom() + 40.0 {
                continue;
            }
            let mid = top + size.y / 2.0;
            let edge = ((mid - rect.top()) / 90.0)
                .min((rect.bottom() - mid) / 90.0)
                .clamp(0.0, 1.0);
            let pos = pos2(rect.left() + 12.0, top);
            let line_rect = Rect::from_min_size(pos, size).expand(6.0);
            let hit = line_rect.intersect(rect);
            if hit.is_positive() {
                let resp = ui.interact(hit, egui::Id::new(("lyric_line", i)), Sense::click());
                if resp.hovered() {
                    painter.rect_filled(line_rect, CornerRadius::same(8), Color32::from_white_alpha(10));
                }
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    seek = Some(doc.lines[i].start_sec);
                }
            }
            painter.add(
                egui::epaint::TextShape::new(pos, galley, Color32::WHITE).with_opacity_factor(edge),
            );
        }
        seek
    }

    // ------------------------------------------------------------------
    // Visualizador
    // ------------------------------------------------------------------

    fn render_visualizer_view(
        &mut self,
        ui: &mut egui::Ui,
        now_t: f32,
        smooth_track: Option<&Track>,
        smooth_pos: f64,
    ) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Visualizador").size(30.0).color(TEXT_PRIMARY).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.viz_state.color_mode == ColorMode::Solido
                    && outline_button(ui, &format!("Tono: {}", self.viz_state.solid_preset.as_str())).clicked()
                {
                    self.viz_state.solid_preset = self.viz_state.solid_preset.cycle();
                }
                if outline_button(ui, &format!("Color: {}", self.viz_state.color_mode.as_str())).clicked() {
                    self.viz_state.color_mode = self.viz_state.color_mode.cycle();
                }
                if outline_button(ui, &format!("Forma: {}", self.viz_state.shape_mode.as_str())).clicked() {
                    self.viz_state.shape_mode = self.viz_state.shape_mode.cycle();
                    self.sync_capture_engine();
                }
            });
        });
        ui.add_space(12.0);
        let rect = ui.available_rect_before_wrap();
        // La fisica del espectro solo avanza mientras esta vista se dibuja.
        let snap = self.audio_engine.get_snapshot();
        self.viz_state.physics.step(&snap);
        paint_visualizer(
            ui,
            rect,
            &self.viz_state,
            &snap,
            now_t,
            smooth_track,
            self.current_lyrics.as_ref(),
            self.lyrics_loading,
            smooth_pos + self.lyrics_offset_sec,
        );
    }

    // ------------------------------------------------------------------
    // Configuracion
    // ------------------------------------------------------------------

    fn render_settings(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("settings_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.label(RichText::new("Configuración").size(34.0).color(TEXT_PRIMARY).strong());
                ui.label(
                    RichText::new("Ajusta el sonido y personaliza las portadas de tu música offline.")
                        .color(TEXT_SECONDARY)
                        .size(13.5),
                );
                ui.add_space(20.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.settings_sound(ui);
                });
                ui.add_space(18.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.settings_covers(ui);
                });
                ui.add_space(18.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.settings_recommendations(ui);
                });
                ui.add_space(28.0);
            });
    }

    fn settings_recommendations(&mut self, ui: &mut egui::Ui) {
        section_title(
            ui,
            "Recomendaciones",
            "Qué pesa al elegir la siguiente canción cuando se acaba tu cola o tu playlist.",
        );
        ui.add_space(14.0);

        let mut save = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Modo").color(TEXT_SECONDARY).size(12.5));
            ui.add_space(6.0);
            for mode in [WeightMode::Manual, WeightMode::Automatico, WeightMode::Hibrido] {
                if chip(ui, mode.label(), self.rec_settings.mode == mode).clicked() {
                    self.rec_settings.mode = mode;
                    save = true;
                }
            }
        });
        let hint = match self.rec_settings.mode {
            WeightMode::Manual => "Los porcentajes solo cambian cuando tú los mueves.",
            WeightMode::Automatico => "Los porcentajes se ajustan solos según lo que escuchas, saltas o guardas.",
            WeightMode::Hibrido => "Fija con candado lo que quieras mantener; el resto se ajusta solo.",
        };
        ui.add_space(4.0);
        ui.label(RichText::new(hint).color(TEXT_MUTED).size(12.0));
        ui.add_space(14.0);

        let hybrid = self.rec_settings.mode == WeightMode::Hibrido;
        let learning = self.rec_settings.mode != WeightMode::Manual;
        for i in 0..NUM_DIMS {
            let dim = self.rec_settings.dims[i];
            egui::Frame::new()
                .fill(BG_ELEVATED)
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let mut active = dim.active;
                        if ui.checkbox(&mut active, "").changed() {
                            self.rec_settings.dims[i].active = active;
                            save = true;
                        }
                        ui.vertical(|ui| {
                            let color = if dim.active { TEXT_PRIMARY } else { TEXT_MUTED };
                            ui.label(RichText::new(DIM_NAMES[i]).color(color).size(14.0).strong());
                            ui.label(RichText::new(DIM_DESCRIPTIONS[i]).color(TEXT_MUTED).size(11.5));
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if hybrid {
                                let lbl = if dim.locked { "Fijo" } else { "Libre" };
                                if chip(ui, lbl, dim.locked).clicked() {
                                    self.rec_settings.dims[i].locked = !dim.locked;
                                    save = true;
                                }
                                ui.add_space(8.0);
                            }
                            let share = self.rec_settings.effective_share(i) * 100.0;
                            ui.label(
                                RichText::new(format!("{share:.0} %"))
                                    .color(if dim.active { ACCENT_CYAN } else { TEXT_MUTED })
                                    .size(15.0)
                                    .strong(),
                            );
                        });
                    });
                    ui.add_space(4.0);
                    ui.add_enabled_ui(dim.active, |ui| {
                        ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(80.0);
                        let mut w = dim.weight;
                        let resp = ui.add(
                            egui::Slider::new(&mut w, 0.0..=100.0)
                                .show_value(false)
                                .trailing_fill(true),
                        );
                        if resp.changed() {
                            self.rec_settings.set_user_weight(i, w);
                        }
                        if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                            save = true;
                        }
                        // Marca fantasma: valor que fijo el usuario frente al aprendido.
                        let cfg = self.rec_settings.dims[i].configured;
                        if learning && dim.active && (cfg - self.rec_settings.dims[i].weight).abs() >= 1.0 {
                            let rect = resp.rect;
                            let r = rect.height() / 2.5;
                            let x = rect.left() + r + (rect.width() - 2.0 * r) * (cfg as f32 / 100.0);
                            ui.painter().line_segment(
                                [pos2(x, rect.top() + 1.0), pos2(x, rect.bottom() - 1.0)],
                                Stroke::new(2.0_f32, TEXT_SECONDARY.gamma_multiply(0.6)),
                            );
                            let cfg_share = self.rec_settings.configured_share(i) * 100.0;
                            ui.label(
                                RichText::new(format!("Tu valor: {cfg_share:.0} % · aprendido: {:.0} %", self.rec_settings.effective_share(i) * 100.0))
                                    .color(TEXT_MUTED)
                                    .size(11.0),
                            );
                        }
                    });
                });
            ui.add_space(8.0);
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if learning && outline_button(ui, "Volver a mis valores").clicked() {
                for d in self.rec_settings.dims.iter_mut() {
                    d.weight = d.configured;
                }
                save = true;
            }
            if outline_button(ui, "Restablecer").clicked() {
                self.rec_settings = RecommenderSettings::default();
                save = true;
            }
        });

        if save {
            self.rec_settings.save(&self.db.recommender_settings_path());
        }
    }

    fn settings_sound(&mut self, ui: &mut egui::Ui) {
        section_title(
            ui,
            "Sonido y ecualización",
            "Los cambios se aplican en tiempo real al filtro lavfi de mpv.",
        );
        ui.add_space(16.0);

        let gains = self.player.eq_gains();
        let preset = self.player.eq_preset_name();
        let mut new_gains = gains;
        let mut changed = false;

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Preset").color(TEXT_SECONDARY).size(12.5));
            ui.add_space(6.0);
            for (name, _) in EQ_PRESETS {
                if chip(ui, name, preset == name).clicked() {
                    self.player.apply_eq_preset(name);
                    self.save_session();
                }
            }
            if !EQ_PRESETS.iter().any(|(n, _)| *n == preset) {
                chip(ui, "Personalizado", true);
            }
        });
        ui.add_space(16.0);

        // Controles de tono: Graves = 60/230 Hz, Medios = 910 Hz, Agudos = 3.6/14 kHz.
        // Mover un control desplaza sus bandas manteniendo la forma del preset.
        let bass = ((gains[0] + gains[1]) as f32 / 2.0).round() as i32;
        let mid = gains[2];
        let treble = ((gains[3] + gains[4]) as f32 / 2.0).round() as i32;
        ui.columns(3, |cols| {
            if let Some(v) = tone_card(&mut cols[0], "Graves", "60 – 230 Hz", bass) {
                let d = v - bass;
                new_gains[0] = (gains[0] + d).clamp(EQ_MIN_DB, EQ_MAX_DB);
                new_gains[1] = (gains[1] + d).clamp(EQ_MIN_DB, EQ_MAX_DB);
                changed = true;
            }
            if let Some(v) = tone_card(&mut cols[1], "Medios", "910 Hz", mid) {
                new_gains[2] = v;
                changed = true;
            }
            if let Some(v) = tone_card(&mut cols[2], "Agudos", "3.6 – 14 kHz", treble) {
                let d = v - treble;
                new_gains[3] = (gains[3] + d).clamp(EQ_MIN_DB, EQ_MAX_DB);
                new_gains[4] = (gains[4] + d).clamp(EQ_MIN_DB, EQ_MAX_DB);
                changed = true;
            }
        });

        ui.add_space(14.0);
        ui.horizontal(|ui| {
            let lbl = if self.show_eq_detail {
                "Ocultar ecualizador detallado"
            } else {
                "Ecualizador detallado (5 bandas)"
            };
            if outline_button(ui, lbl).clicked() {
                self.show_eq_detail = !self.show_eq_detail;
            }
            if outline_button(ui, "Restablecer").clicked() {
                self.player.apply_eq_preset("Plano");
                self.save_session();
            }
        });

        if self.show_eq_detail {
            ui.add_space(12.0);
            egui::Frame::new()
                .fill(BG_ELEVATED)
                .corner_radius(CornerRadius::same(14))
                .inner_margin(egui::Margin::same(16))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().slider_width = 150.0;
                        ui.spacing_mut().slider_rail_height = 6.0;
                        for (i, lbl) in EQ_BAND_LABELS.iter().enumerate() {
                            ui.allocate_ui_with_layout(vec2(72.0, 210.0), Layout::top_down(Align::Center), |ui| {
                                ui.label(RichText::new(db_label(new_gains[i])).size(12.5).color(TEXT_PRIMARY));
                                let mut g = new_gains[i];
                                let resp = ui.add(
                                    egui::Slider::new(&mut g, EQ_MIN_DB..=EQ_MAX_DB)
                                        .vertical()
                                        .show_value(false)
                                        .trailing_fill(true),
                                );
                                if resp.changed() {
                                    new_gains[i] = g;
                                    changed = true;
                                }
                                ui.label(RichText::new(*lbl).size(11.5).color(TEXT_MUTED));
                            });
                        }
                    });
                });
        }

        if changed {
            let matched = EQ_PRESETS
                .iter()
                .find(|(_, g)| *g == new_gains)
                .map(|(n, _)| *n)
                .unwrap_or("Personalizado");
            self.player.set_eq_gains(new_gains, matched);
            self.save_session();
        }
    }

    fn settings_covers(&mut self, ui: &mut egui::Ui) {
        section_title(
            ui,
            "Portadas offline",
            "Asigna una imagen de tu PC (.jpg, .png, .webp). La portada personalizada siempre tiene prioridad sobre la miniatura de YouTube.",
        );
        ui.add_space(14.0);

        ui.label(RichText::new("Playlists").size(15.0).color(TEXT_PRIMARY).strong());
        ui.add_space(4.0);
        if self.playlists.is_empty() {
            ui.label(RichText::new("Aún no tienes playlists.").color(TEXT_MUTED).size(12.5));
        }
        let playlists = self.playlists.clone();
        for pl in playlists.iter() {
            let sub = format!(
                "{} canciones · {}",
                pl.total_canciones,
                if pl.offline { "Descargada offline" } else { "Streaming" }
            );
            self.cover_manager_row(ui, CoverTarget::Playlist(pl.id), &pl.nombre, &sub);
        }

        ui.add_space(14.0);
        ui.label(
            RichText::new(format!("Canciones descargadas ({})", self.settings_offline_songs.len()))
                .size(15.0)
                .color(TEXT_PRIMARY)
                .strong(),
        );
        ui.add_space(4.0);
        if self.settings_offline_songs.is_empty() {
            ui.label(
                RichText::new("Descarga una playlist offline para gestionar aquí las portadas de sus canciones.")
                    .color(TEXT_MUTED)
                    .size(12.5),
            );
        }
        // Lista virtualizada: solo se construyen las filas visibles.
        const COVER_ROW_H: f32 = 80.0;
        let total = self.settings_offline_songs.len();
        if total > 0 {
            egui::ScrollArea::vertical()
                .id_salt("settings_offline_songs")
                .max_height((COVER_ROW_H * 6.0).min(COVER_ROW_H * total as f32))
                .auto_shrink([false, true])
                .show_rows(ui, COVER_ROW_H, total, |ui, range| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for i in range {
                        let Some(tr) = self.settings_offline_songs.get(i).cloned() else {
                            break;
                        };
                        let title = tr.titulo.clone();
                        let sub = tr.canal.clone();
                        self.cover_manager_row(ui, CoverTarget::Song(tr), &title, &sub);
                    }
                });
        }
    }

    fn cover_manager_row(&mut self, ui: &mut egui::Ui, target: CoverTarget, title: &str, subtitle: &str) {
        let w = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(w, 80.0), Sense::hover());
        if !ui.is_rect_visible(rect) || rect.width() < 320.0 {
            return;
        }
        let painter = ui.painter().clone();
        if ui.rect_contains_pointer(rect) {
            painter.rect_filled(rect, CornerRadius::same(10), Color32::from_white_alpha(6));
        }
        let thumb = Rect::from_min_size(pos2(rect.left() + 8.0, rect.center().y - 32.0), Vec2::splat(64.0));
        let art = match &target {
            CoverTarget::Song(t) => self.cover_for(t),
            CoverTarget::Playlist(id) => self.playlist_art(*id),
        };
        soft_shadow(&painter, thumb, 8, 12, 110);
        paint_cover(ui, thumb, art.as_ref(), 8, title);

        let has_custom = self.has_custom_cover(&target);
        let salt = target.file_key();
        let r_restore = Rect::from_min_size(pos2(rect.right() - 8.0 - 96.0, rect.center().y - 15.0), vec2(96.0, 30.0));
        let r_change = Rect::from_min_size(pos2(r_restore.left() - 8.0 - 150.0, r_restore.top()), vec2(150.0, 30.0));

        let mut change_ui = ui.new_child(UiBuilder::new().max_rect(r_change).id_salt(("chg", &salt)));
        let change = change_ui.add_sized(
            r_change.size(),
            egui::Button::new(RichText::new("Cambiar Portada...").size(12.5).color(TEXT_PRIMARY))
                .fill(BG_ELEVATED)
                .corner_radius(CornerRadius::same(15)),
        );
        let mut restore_ui = ui.new_child(UiBuilder::new().max_rect(r_restore).id_salt(("rst", &salt)));
        let restore = restore_ui.add_enabled(
            has_custom,
            egui::Button::new(RichText::new("Restaurar").size(12.5))
                .fill(Color32::TRANSPARENT)
                .stroke(Stroke::new(1.0_f32, Color32::from_white_alpha(50)))
                .corner_radius(CornerRadius::same(15))
                .min_size(r_restore.size()),
        );

        let tx = thumb.right() + 14.0;
        let max_w = (r_change.left() - tx - 12.0).max(60.0);
        painter.galley(pos2(tx, rect.center().y - 20.0), trunc_galley(ui, title, 14.0, TEXT_PRIMARY, max_w), TEXT_PRIMARY);
        let state = if has_custom { "Portada personalizada" } else { "Portada por defecto" };
        painter.galley(
            pos2(tx, rect.center().y + 2.0),
            trunc_galley(ui, &format!("{subtitle} · {state}"), 12.0, TEXT_SECONDARY, max_w),
            TEXT_SECONDARY,
        );

        if change.clicked() {
            self.pick_cover(target);
        } else if restore.clicked() {
            self.reset_cover(target);
        }
    }

    // ------------------------------------------------------------------
    // Modales y avisos
    // ------------------------------------------------------------------

    fn render_modals(&mut self, ctx: &egui::Context) {
        if let Some(mut modal) = self.import_modal.take() {
            let mut keep = true;
            let mut submit = false;
            egui::Window::new("Importar playlist")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.set_width(440.0);
                    ui.label(
                        RichText::new(
                            "Trae tus playlists de Spotify, YouTube Music o Apple Music sin iniciar sesión, \
                             o pega un código de FreePlay que te hayan compartido.",
                        )
                            .color(TEXT_SECONDARY)
                            .size(13.0),
                    );
                    ui.add_space(10.0);
                    import_step(ui, 1, "Abre la playlist en su aplicación", &[]);
                    import_step(
                        ui,
                        2,
                        "Hazla pública",
                        &[
                            "Spotify: menú ⋯ de la playlist → «Hacer pública» (o «Añadir al perfil»).",
                            "YouTube Music: Editar playlist → Privacidad: «Pública» o «No listada».",
                            "Apple Music: menú ⋯ → «Mostrar en mi perfil y en búsquedas».",
                        ],
                    );
                    import_step(ui, 3, "Copia el enlace", &["Toca Compartir → «Copiar enlace»."]);
                    import_step(
                        ui,
                        4,
                        "Pega el enlace aquí",
                        &["¿Te compartieron un código «freeplay:…»? Pégalo aquí; no necesita conexión."],
                    );
                    ui.add_space(4.0);
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut modal.url)
                            .hint_text("https://open.spotify.com/playlist/... o freeplay:...")
                            .desired_width(f32::INFINITY),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        submit = true;
                    }
                    let source = importer::detect_source(&modal.url);
                    let (hint, hint_col) = match source {
                        Some(src) => (format!("Detectado: {}", src.label()), ACCENT_GREEN),
                        None if modal.url.trim().is_empty() => (String::new(), TEXT_MUTED),
                        None => ("Enlace no reconocido".to_string(), ACCENT_RED),
                    };
                    if !hint.is_empty() {
                        ui.label(RichText::new(hint).color(hint_col).size(12.0));
                    }
                    ui.add_space(6.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut modal.name)
                            .hint_text("Nombre (opcional, se usa el original)")
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "Las canciones de Spotify y Apple Music se buscan en YouTube en segundo plano. \
                             Spotify solo comparte las primeras 100 canciones sin iniciar sesión.",
                        )
                        .color(TEXT_MUTED)
                        .size(11.5),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let btn = egui::Button::new(RichText::new("Importar").color(Color32::WHITE).strong())
                            .fill(ACCENT_PRIMARY)
                            .corner_radius(CornerRadius::same(14));
                        if ui.add_enabled(source.is_some(), btn).clicked() {
                            submit = true;
                        }
                        if ui.button("Cancelar").clicked() {
                            keep = false;
                        }
                    });
                });
            if submit && importer::detect_source(&modal.url).is_some() {
                self.start_playlist_import(modal.url, modal.name);
            } else if keep {
                self.import_modal = Some(modal);
            }
        }

        if let Some(mut modal) = self.new_playlist_modal.take() {
            let mut keep = true;
            egui::Window::new("Nueva playlist")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut modal.name)
                            .hint_text("Nombre de la playlist")
                            .desired_width(260.0),
                    );
                    if modal.focus_pending {
                        resp.request_focus();
                        modal.focus_pending = false;
                    }
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if (ui.button("Crear").clicked() || enter) && !modal.name.trim().is_empty() {
                            match self.db.create_playlist(&modal.name) {
                                Ok(pl) => {
                                    self.refresh_playlists();
                                    self.notify(&format!("Playlist '{}' creada", pl.nombre), ACCENT_GREEN);
                                    keep = false;
                                }
                                Err(e) => self.notify(&playlist_name_error(&e, modal.name.trim()), ACCENT_RED),
                            }
                        }
                        if ui.button("Cancelar").clicked() {
                            keep = false;
                        }
                    });
                });
            if keep {
                self.new_playlist_modal = Some(modal);
            }
        }

        if let Some(mut modal) = self.rename_playlist_modal.take() {
            let mut keep = true;
            let pl_id = modal.playlist_id.unwrap_or_default();
            egui::Window::new("Editar playlist")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut modal.name)
                            .hint_text("Nombre de la playlist")
                            .desired_width(260.0),
                    );
                    if modal.focus_pending {
                        resp.request_focus();
                        modal.focus_pending = false;
                    }
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if (ui.button("Guardar").clicked() || enter) && !modal.name.trim().is_empty() {
                            match self.db.rename_playlist(pl_id, &modal.name) {
                                Ok(new_name) => {
                                    if self.active_playlist_id == Some(pl_id) {
                                        self.active_playlist_name = new_name.clone();
                                    }
                                    self.refresh_playlists();
                                    self.notify(&format!("Playlist renombrada a '{new_name}'"), ACCENT_GREEN);
                                    keep = false;
                                }
                                Err(e) => self.notify(&playlist_name_error(&e, modal.name.trim()), ACCENT_RED),
                            }
                        }
                        if ui.button("Cancelar").clicked() {
                            keep = false;
                        }
                    });
                });
            if keep {
                self.rename_playlist_modal = Some(modal);
            }
        }

        if let Some(track) = self.delete_song_modal.take() {
            let mut keep = true;
            egui::Window::new("Eliminar de la biblioteca")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(RichText::new(format!("¿Eliminar «{}» de tu biblioteca?", track.titulo)).strong());
                    ui.label(
                        RichText::new("También se quitará de todas tus playlists.")
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new("Eliminar").color(ACCENT_RED)).clicked() {
                            self.delete_song_from_library(&track);
                            keep = false;
                        }
                        if ui.button("Cancelar").clicked() {
                            keep = false;
                        }
                    });
                });
            if keep {
                self.delete_song_modal = Some(track);
            }
        }

        if let Some(pl) = self.delete_playlist_modal.take() {
            let mut keep = true;
            egui::Window::new("Eliminar playlist")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(RichText::new(format!("¿Eliminar la playlist «{}»?", pl.nombre)).strong());
                    ui.label(
                        RichText::new("Las canciones seguirán disponibles en tu Biblioteca.")
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new("Eliminar").color(ACCENT_RED)).clicked() {
                            self.forget_custom_cover(&CoverTarget::Playlist(pl.id));
                            match self.db.delete_playlist(pl.id) {
                                Ok(()) => {
                                    if self.active_view == ViewKind::Playlist
                                        && self.active_playlist_id == Some(pl.id)
                                    {
                                        self.active_playlist_id = None;
                                        self.active_playlist_name.clear();
                                        self.active_view = ViewKind::Explore;
                                        self.displayed_tracks.clear();
                                    }
                                    self.refresh_playlists();
                                    self.notify(&format!("Playlist '{}' eliminada", pl.nombre), ACCENT_CYAN);
                                }
                                Err(e) => self.notify(&format!("No se pudo eliminar: {e}"), ACCENT_RED),
                            }
                            keep = false;
                        }
                        if ui.button("Cancelar").clicked() {
                            keep = false;
                        }
                    });
                });
            if keep {
                self.delete_playlist_modal = Some(pl);
            }
        }

        if let Some(track) = self.save_modal_track.clone() {
            let mut close = false;
            let mut saved_to: Option<Option<i64>> = None;
            egui::Window::new("Guardar canción")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(RichText::new(&track.titulo).strong());
                    ui.separator();
                    if ui.button("Solo en Biblioteca").clicked() {
                        match self.db.upsert_song(&track) {
                            Ok(_) => {
                                self.notify("Guardada en Biblioteca", ACCENT_GREEN);
                                saved_to = Some(None);
                                close = true;
                            }
                            Err(e) => self.save_modal_error = Some(format!("No se pudo guardar: {e}")),
                        }
                    }
                    let playlists = self.playlists.clone();
                    for pl in playlists.iter() {
                        if ui.button(&pl.nombre).clicked() {
                            match self.db.add_song_to_playlist(pl.id, &track) {
                                Ok(added) => {
                                    let msg = if added {
                                        format!("Guardada en '{}'", pl.nombre)
                                    } else {
                                        format!("Ya estaba en '{}'", pl.nombre)
                                    };
                                    self.notify(&msg, ACCENT_GREEN);
                                    saved_to = Some(Some(pl.id));
                                    close = true;
                                }
                                Err(e) => self.save_modal_error = Some(format!("No se pudo guardar: {e}")),
                            }
                        }
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.text_edit_singleline(&mut self.save_modal_new_pl);
                        if ui.button("Crear y Guardar").clicked() && !self.save_modal_new_pl.trim().is_empty() {
                            let name = self.save_modal_new_pl.trim().to_string();
                            match self.db.create_playlist(&name) {
                                Ok(pl) => match self.db.add_song_to_playlist(pl.id, &track) {
                                    Ok(_) => {
                                        self.notify(&format!("Guardada en '{}'", pl.nombre), ACCENT_GREEN);
                                        saved_to = Some(Some(pl.id));
                                        close = true;
                                    }
                                    Err(e) => {
                                        self.save_modal_error =
                                            Some(format!("Playlist creada, pero no se pudo guardar la canción: {e}"))
                                    }
                                },
                                Err(e) => self.save_modal_error = Some(playlist_name_error(&e, &name)),
                            }
                            self.refresh_playlists();
                        }
                    });
                    if let Some(err) = &self.save_modal_error {
                        ui.label(RichText::new(err).color(ACCENT_RED).size(12.0));
                    }
                    if ui.button("Cancelar").clicked() {
                        close = true;
                    }
                });
            if let Some(target) = saved_to {
                self.apply_feedback(&track.youtube_id, ListenEvent::LikeOrReplay);
                self.refresh_playlists();
                self.refresh_visible_collection(target);
            }
            if close {
                self.save_modal_track = None;
                self.save_modal_error = None;
            }
        }
    }

    /// Pide el siguiente repintado segun lo que hay en pantalla: 60 FPS solo
    /// con el visualizador o las letras animadas sonando, ~4 FPS para la barra
    /// de progreso y, en pausa, solo ante eventos o entrada del usuario.
    fn schedule_repaint(&self, ctx: &egui::Context) {
        let playing = self.cached_status.is_playing;
        // Cargando o arrancando una pista: hay que seguir consultando el estado.
        let active = self.cached_status.current_track.is_some() && !self.cached_status.is_paused;
        let animated_view = matches!(self.active_view, ViewKind::Lyrics | ViewKind::Visualizer);
        if playing && animated_view {
            ctx.request_repaint_after(REPAINT_ANIMATION);
        } else if playing || active {
            ctx.request_repaint_after(REPAINT_PLAYING);
        }
        // Transicion de colores de fondo en curso.
        if self.tint_animating {
            ctx.request_repaint_after(REPAINT_ANIMATION);
        }
        if let Some((_, _, exp)) = &self.status_banner {
            ctx.request_repaint_after(exp.saturating_duration_since(Instant::now()));
        }
    }

    fn render_toast(&self, ctx: &egui::Context) {
        let Some((msg, col, _)) = &self.status_banner else {
            return;
        };
        egui::Area::new(egui::Id::new("status_toast"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-24.0, -108.0))
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(BG_ELEVATED)
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(14, 10))
                    .stroke(Stroke::new(1.0_f32, col.gamma_multiply(0.6)))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 6],
                        blur: 18,
                        spread: 0,
                        color: Color32::from_black_alpha(140),
                    })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                            ui.painter().circle_filled(r.center(), 4.0, *col);
                            ui.label(RichText::new(msg).color(TEXT_PRIMARY).size(13.0));
                        });
                    });
            });
    }
}

// ----------------------------------------------------------------------
// Helpers de UI
// ----------------------------------------------------------------------

/// Ordena un bloque de resultados por niveles. Una pista cuenta "con letra" si su
/// titulo lo indica o si ya hay letra guardada para ella en la biblioteca.
fn rank_candidates(db: &MusicDatabase, query: &str, cands: Vec<SearchCandidate>) -> Vec<Track> {
    let with_lyrics = db
        .ids_with_lyrics(cands.iter().map(|c| c.track.youtube_id.as_str()))
        .unwrap_or_default();
    rank_search_results(query, cands, |t| {
        titulo_indica_letra(&t.titulo) || with_lyrics.contains(&t.youtube_id)
    })
}

/// Mensaje legible para errores al crear o renombrar playlists.
fn playlist_name_error(e: &anyhow::Error, name: &str) -> String {
    if e.to_string().contains("UNIQUE") {
        format!("Ya existe una playlist llamada '{name}'")
    } else {
        format!("No se pudo guardar la playlist: {e}")
    }
}

fn import_step(ui: &mut egui::Ui, n: usize, title: &str, details: &[&str]) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
        ui.painter().circle_filled(r.center(), 10.0, ACCENT_PRIMARY);
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            n.to_string(),
            FontId::proportional(11.5),
            Color32::WHITE,
        );
        ui.label(RichText::new(title).color(TEXT_PRIMARY).size(13.5).strong());
    });
    for d in details {
        ui.horizontal(|ui| {
            ui.add_space(28.0);
            ui.label(RichText::new(*d).color(TEXT_SECONDARY).size(12.0));
        });
    }
    ui.add_space(4.0);
}

fn nav_item(ui: &mut egui::Ui, label: &str, active: bool) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 36.0), Sense::click());
    let painter = ui.painter();
    if active || resp.hovered() {
        painter.rect_filled(rect, CornerRadius::same(8), if active { BG_ELEVATED } else { BG_HOVER });
    }
    if active {
        painter.rect_filled(
            Rect::from_min_size(rect.min + vec2(0.0, 9.0), vec2(3.0, 18.0)),
            CornerRadius::same(2),
            ACCENT_PRIMARY,
        );
    }
    painter.text(
        rect.left_center() + vec2(14.0, 0.0),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(14.0),
        if active { TEXT_PRIMARY } else { TEXT_SECONDARY },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Titulo de una seccion del Inicio.
fn home_section(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(RichText::new(title).size(20.0).color(TEXT_PRIMARY).strong());
    if !subtitle.is_empty() {
        ui.label(RichText::new(subtitle).size(12.5).color(TEXT_SECONDARY));
    }
    ui.add_space(8.0);
}

/// Fila horizontal desplazable de tarjetas.
fn card_row(ui: &mut egui::Ui, salt: &str, add_cards: impl FnOnce(&mut egui::Ui)) {
    egui::ScrollArea::horizontal()
        .id_salt(salt)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                add_cards(ui);
            });
        });
}

/// Tarjeta con portada, titulo y subtitulo. Devuelve la respuesta de la
/// tarjeta y si se pulso su boton de reproducir.
fn media_card(
    ui: &mut egui::Ui,
    salt: impl std::hash::Hash,
    art: Option<&CoverArt>,
    title: &str,
    subtitle: &str,
) -> (egui::Response, bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(150.0, 196.0), Sense::click());
    if !ui.is_rect_visible(rect) {
        return (resp, false);
    }
    let hovered = resp.hovered();
    if hovered {
        ui.painter().rect_filled(rect, CornerRadius::same(10), Color32::from_white_alpha(12));
    }
    let cover = Rect::from_min_size(rect.min + vec2(9.0, 9.0), Vec2::splat(132.0));
    soft_shadow(ui.painter(), cover, 10, 20, 120);
    paint_cover(ui, cover, art, 10, title);
    let painter = ui.painter();
    painter.galley(
        pos2(cover.left(), cover.bottom() + 9.0),
        trunc_galley(ui, title, 13.5, TEXT_PRIMARY, cover.width()),
        TEXT_PRIMARY,
    );
    painter.galley(
        pos2(cover.left(), cover.bottom() + 28.0),
        trunc_galley(ui, subtitle, 11.5, TEXT_MUTED, cover.width()),
        TEXT_MUTED,
    );
    let mut play_hit = false;
    if hovered {
        let btn = Rect::from_center_size(cover.right_bottom() - vec2(26.0, 26.0), Vec2::splat(40.0));
        let mut child = ui.new_child(UiBuilder::new().max_rect(btn).id_salt(salt));
        play_hit = round_fill_button(&mut child, Icon::Play, 40.0, ACCENT_PRIMARY, Color32::WHITE).clicked();
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    (resp, play_hit)
}

/// Menu contextual de una tarjeta de cancion.
fn track_card_menu(resp: &egui::Response, track: &Track, actions: &mut Vec<RowAction>) {
    resp.context_menu(|ui| {
        if ui.button("Agregar a la cola").clicked() {
            actions.push(RowAction::Enqueue(track.clone()));
            ui.close();
        }
        if ui.button("Guardar en playlist…").clicked() {
            actions.push(RowAction::Save(track.clone()));
            ui.close();
        }
    });
}

fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).color(TEXT_MUTED).size(11.0).strong());
}

fn section_title(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(RichText::new(title).size(20.0).color(TEXT_PRIMARY).strong());
    ui.label(RichText::new(subtitle).size(12.5).color(TEXT_SECONDARY));
}

fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_CARD)
        .corner_radius(CornerRadius::same(16))
        .inner_margin(egui::Margin::same(22))
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
}

fn outline_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(TEXT_PRIMARY).size(13.0))
            .fill(Color32::from_white_alpha(8))
            .stroke(Stroke::new(1.0_f32, Color32::from_white_alpha(55)))
            .corner_radius(CornerRadius::same(17))
            .min_size(vec2(0.0, 34.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn chip(ui: &mut egui::Ui, text: &str, active: bool) -> egui::Response {
    ui.add(
        egui::Button::new(
            RichText::new(text)
                .size(12.5)
                .color(if active { Color32::BLACK } else { TEXT_PRIMARY }),
        )
        .fill(if active { Color32::WHITE } else { Color32::from_white_alpha(14) })
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(15))
        .min_size(vec2(0.0, 30.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Boton pequeno superpuesto que no altera el cursor de layout del padre.
fn overlay_button(ui: &mut egui::Ui, rect: Rect, salt: impl std::hash::Hash, text: &str) -> egui::Response {
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(salt));
    child.add_sized(
        rect.size(),
        egui::Button::new(RichText::new(text).size(12.0).color(TEXT_PRIMARY))
            .fill(Color32::from_white_alpha(18))
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(13)),
    )
}

fn arrow_button(ui: &mut egui::Ui, rect: Rect, salt: impl std::hash::Hash, up: bool) -> egui::Response {
    let resp = ui
        .interact(rect, ui.id().with(salt), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let p = ui.painter();
    let bg = if resp.hovered() { Color32::from_white_alpha(34) } else { Color32::from_white_alpha(18) };
    p.rect_filled(rect, CornerRadius::same(13), bg);
    let c = rect.center();
    let (dy, s) = (if up { -1.0 } else { 1.0 }, 4.5);
    let pts = vec![pos2(c.x - s, c.y - dy * s * 0.5), pos2(c.x + s, c.y - dy * s * 0.5), pos2(c.x, c.y + dy * s * 0.7)];
    p.add(egui::Shape::convex_polygon(pts, TEXT_PRIMARY, Stroke::NONE));
    resp
}

fn tone_card(ui: &mut egui::Ui, title: &str, range: &str, value: i32) -> Option<i32> {
    let mut out = None;
    egui::Frame::new()
        .fill(BG_ELEVATED)
        .corner_radius(CornerRadius::same(14))
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(title).size(15.0).color(TEXT_PRIMARY).strong());
                    ui.label(RichText::new(range).size(11.5).color(TEXT_MUTED));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(db_label(value))
                            .size(24.0)
                            .color(if value == 0 { TEXT_SECONDARY } else { ACCENT_PRIMARY })
                            .strong(),
                    );
                });
            });
            ui.add_space(10.0);
            let mut v = value;
            ui.spacing_mut().slider_width = ui.available_width();
            ui.spacing_mut().slider_rail_height = 6.0;
            ui.spacing_mut().interact_size.y = 22.0;
            let resp = ui.add(
                egui::Slider::new(&mut v, EQ_MIN_DB..=EQ_MAX_DB)
                    .show_value(false)
                    .trailing_fill(true),
            );
            if resp.changed() {
                out = Some(v);
            }
            if resp.double_clicked() {
                out = Some(0);
            }
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{EQ_MIN_DB} dB")).size(10.5).color(TEXT_MUTED));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(format!("+{EQ_MAX_DB} dB")).size(10.5).color(TEXT_MUTED));
                });
            });
        });
    out
}

fn db_label(v: i32) -> String {
    if v == 0 {
        "0 dB".to_string()
    } else {
        format!("{v:+} dB")
    }
}

fn color_distance(a: Color32, b: Color32) -> u32 {
    let [ar, ag, ab, _] = a.to_array();
    let [br, bg, bb, _] = b.to_array();
    ar.abs_diff(br) as u32 + ag.abs_diff(bg) as u32 + ab.abs_diff(bb) as u32
}

fn human_duration(total_secs: u64) -> String {
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    if h > 0 {
        format!("{h} h {m} min")
    } else {
        format!("{m} min")
    }
}

fn apply_theme(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    let v = &mut style.visuals;
    v.dark_mode = true;
    v.panel_fill = BG_BASE;
    v.window_fill = BG_CARD;
    v.window_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    v.window_corner_radius = CornerRadius::same(14);
    v.menu_corner_radius = CornerRadius::same(10);
    v.extreme_bg_color = BG_ELEVATED;
    v.faint_bg_color = BG_CARD;
    v.selection.bg_fill = ACCENT_PRIMARY;
    v.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.hyperlink_color = ACCENT_CYAN;
    for w in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
        &mut v.widgets.noninteractive,
    ] {
        w.corner_radius = CornerRadius::same(8);
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    v.widgets.inactive.bg_fill = BG_ELEVATED;
    v.widgets.inactive.weak_bg_fill = BG_ELEVATED;
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    v.widgets.hovered.bg_fill = BG_HOVER;
    v.widgets.hovered.weak_bg_fill = BG_HOVER;
    v.widgets.hovered.bg_stroke = Stroke::NONE;
    v.widgets.hovered.fg_stroke = Stroke::new(1.5_f32, Color32::WHITE);
    v.widgets.active.bg_fill = ACCENT_PRIMARY;
    v.widgets.active.weak_bg_fill = PAL_PLUM;
    v.widgets.active.fg_stroke = Stroke::new(1.5_f32, Color32::WHITE);
    style.spacing.item_spacing = vec2(8.0, 6.0);
    style.spacing.button_padding = vec2(12.0, 5.0);
    style.spacing.slider_rail_height = 5.0;
    ctx.set_style(style);
}

impl eframe::App for FreePlayGui {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let _ = self.ui_ctx.set(ctx.clone());
        self.process_events();
        self.covers.poll(ctx);
        self.schedule_repaint(ctx);

        if !ctx.wants_keyboard_input() && ctx.input(|i| i.key_pressed(egui::Key::Space)) {
            self.toggle_pause_or_resume();
        }

        let now_t = self.start_instant.elapsed().as_secs_f32();
        let (smooth_track, smooth_pos, _, _) = self.player.get_smooth_playback_state();

        self.render_player_bar(ctx);
        self.render_sidebar(ctx);
        self.render_central(ctx, now_t, smooth_track.as_deref(), smooth_pos);
        self.render_modals(ctx);
        self.render_toast(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.close_listening();
        // Al salir se escribe en este hilo: el runtime puede cerrarse antes.
        let state = self.player.session_state(self.auto_radio_enabled, net::is_offline());
        (self.db.session_writer(state))();
        self.audio_engine.stop();
        self.player.shutdown();
    }
}

const LOGO_PNG: &[u8] = include_bytes!("../../assets/logo.png");

fn decode_logo() -> Option<image::RgbaImage> {
    image::load_from_memory(LOGO_PNG).ok().map(|img| img.to_rgba8())
}

pub fn run_gui(rt: tokio::runtime::Handle, initial_query: Option<String>) -> Result<()> {
    let logo = decode_logo();

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1240.0, 800.0])
        .with_min_inner_size([960.0, 600.0])
        .with_title("FreePlay Desktop")
        .with_app_id("freeplay-desktop");
    if let Some(img) = &logo {
        viewport = viewport.with_icon(egui::IconData {
            rgba: img.as_raw().clone(),
            width: img.width(),
            height: img.height(),
        });
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let mut app = FreePlayGui::new(rt, initial_query)?;
    eframe::run_native(
        "FreePlay Desktop",
        options,
        Box::new(move |cc| {
            apply_theme(&cc.egui_ctx);
            if let Some(img) = logo {
                let size = [img.width() as usize, img.height() as usize];
                let color = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
                app.logo = Some(cc.egui_ctx.load_texture("app_logo", color, egui::TextureOptions::LINEAR));
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("Error en GUI eframe: {e}"))
}

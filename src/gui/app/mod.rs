use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Rect, RichText, Sense,
    Stroke, UiBuilder, Vec2,
};
use tokio::sync::mpsc;

use crate::core::audio_fft::ColorMode;
use crate::core::audio_fft::{AudioCaptureEngine, ShapeMode};
use crate::core::clock::unix_now;
use crate::core::covers::{
    fetch_youtube_cover, import_custom_cover, remove_custom_cover_file, upgrade_youtube_cover,
};
use crate::core::database::{format_seconds, MusicDatabase, Playlist, PlaylistSort, Track};
use crate::core::diagnostics::record_error;
use crate::core::home::{self, HomeAlbum, HomeFeed};
use crate::core::importer::{self, ImportSource, ImportedTracks};
use crate::core::lyrics::{
    find_active_line_index, is_verified_lyrics_payload, parse_lyrics_payload, tag_verified_lyrics,
    LyricsDocument, LyricsService,
};
use crate::core::memory::{format_bytes, release_free_memory, MemoryUsage};
use crate::core::player::{
    AudioPlayer, LoopMode, NextSource, PlayerEvent, PlayerStatus, QueueItem, QueueSource,
    EQ_BAND_LABELS, EQ_MAX_DB, EQ_MIN_DB, EQ_PRESETS,
};
use crate::core::preferences::{DesktopPreferences, ThemeId};
use crate::core::recommender::{
    artist_key, rank_recommendations, reward_for, DimScores, ListenEvent, RankContext,
    RecommenderSettings, WeightMode, DIM_DESCRIPTIONS, DIM_NAMES, NUM_DIMS,
};
use crate::core::sync::LockExt;
use crate::core::youtube::{
    is_youtube_url, rank_search_results, titulo_indica_letra, SearchCandidate, YouTubeService,
};
use crate::core::{net, share};
use crate::gui::covers::{CoverArt, CoverCache};
use crate::gui::tactile::{
    motion, paint_focus_ring, paint_raised, paint_rounded_gradient, paint_soft_shadow, switch,
    ButtonKind, TactileButton,
};
use crate::gui::theme::{
    self, activate, ensure_contrast, install_fonts, semibold, theme, R_CARD, R_CONTROL, R_PANEL,
};
use crate::gui::visualizer::{paint_visualizer, GuiVisualizerState};
use crate::gui::widgets::{
    approach_color, darken, icon_button, lerp_color, paint_cover, paint_gradient, paint_icon,
    paint_playing_bars, pill, round_fill_button, seed_color, soft_shadow, thin_slider,
    trunc_galley, trunc_galley_font, Icon,
};

mod accent;
mod audio_output;
mod components;
mod cover_actions;
mod diagnostics;
mod events;
mod explore;
mod layout;
mod library;
mod media_controls;
mod memory;
mod mini;
mod modals;
mod navigation;
mod notifications;
mod now_playing;
mod palette;
mod playback;
mod player_bar;
mod search;
mod settings;
mod shortcuts;
mod sidebar;
mod tray;

use components::*;
use diagnostics::{Diagnostics, DiagnosticsEvent};
use media_controls::OsMediaControls;
use memory::MemoryMonitor;
use mini::{MiniPlayer, FULL_MIN_SIZE};
use notifications::TrackNotifier;
use palette::CommandPalette;
use shortcuts::{ShortcutAction, SEARCH_FIELD_ID};
use tray::{SystemTray, TrayCommand};

const ROW_H: f32 = 58.0;
/// Lado de la portada en la barra del reproductor.
const PLAYER_COVER: f32 = 52.0;
/// Lado de la portada en la cabecera de playlists, albumes y biblioteca.
const HEADER_COVER: f32 = 148.0;
/// Lado de la portada en las tarjetas del Inicio.
const CARD_COVER: f32 = 140.0;
/// Tamano de las tarjetas del Inicio, con el margen de la portada.
const CARD_SIZE: Vec2 = vec2(160.0, 208.0);
const CARD_PAD: f32 = 10.0;
/// Resolucion de la portada en el modo inmersivo.
const NOW_PLAYING_COVER: f32 = 512.0;
/// Separacion entre los paneles flotantes y los bordes de la ventana.
const GUTTER: f32 = 12.0;
/// Alto del panel del reproductor, sin contar la separacion inferior.
const PLAYER_BAR_H: f32 = 88.0;
/// Canciones que se piden a YouTube en cada bloque de resultados.
const SEARCH_BLOCK: usize = 20;
/// Canciones de Spotify/Apple Music que se buscan en YouTube a la vez al importar.
const IMPORT_CONCURRENCY: usize = 4;
/// Intervalos de repintado: animaciones fluidas, barra de progreso e inactivo.
const REPAINT_ANIMATION: Duration = Duration::from_millis(16);
const REPAINT_PLAYING: Duration = Duration::from_millis(250);
/// Con la ventana oculta solo hay que seguir el estado del reproductor.
const REPAINT_HIDDEN: Duration = Duration::from_secs(1);
/// Letras en segundo plano: basta con cambiar de verso a tiempo.
const REPAINT_LYRICS_BACKGROUND: Duration = Duration::from_millis(250);
/// Margen sin sonido (cargando la siguiente) antes de detener la captura.
const CAPTURE_GRACE: Duration = Duration::from_secs(5);
/// Segundos de reproduccion tras los que se prepara la siguiente cancion.
const PRELOAD_AFTER_SECS: f64 = 3.0;
/// Tope de la prioridad de una cancion desde que se envia a mpv hasta que suena.
const START_PRIORITY_LIMIT: Duration = Duration::from_secs(3);
/// Cada cuanto se mira si cambio la siguiente cancion.
const NEXT_CHECK_EVERY: Duration = Duration::from_secs(1);
/// Segundos antes del final (o del fundido) en que se prepara el enlace con la
/// siguiente cancion.
const LINK_BEFORE_SECS: f64 = 30.0;
/// Canciones de «Agregadas recientemente» en el Inicio.
const HOME_RECENT: usize = 12;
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
    /// Instante en que el puntero entro en el borde durante un arrastre,
    /// para acelerar el desplazamiento automatico.
    edge_since: Option<f64>,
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
    /// El reproductor ya enlazo con la siguiente pista de la cola.
    TrackAdvanced {
        track: Track,
        played: f64,
        duration: f64,
    },
    /// mpv se cerro y ya se relanzo (o se esta intentando).
    EngineLost {
        resume: bool,
    },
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
    /// El stream de la pista ya se entrego al reproductor.
    StreamStarted {
        token: u64,
        track: Track,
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
    },
    LyricsDone {
        token: u64,
        /// `None` si no se pudo buscar (sin conexion).
        doc: Option<LyricsDocument>,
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
    /// Canciones de la vista actual, leidas en segundo plano.
    TracksLoaded {
        token: u64,
        tracks: Vec<Track>,
    },
    /// Cola lista para reproducirse desde `index`.
    QueueLoaded {
        token: u64,
        tracks: Vec<Track>,
        index: usize,
    },
    OfflineSongsLoaded(Vec<Track>),
    /// Contenido nuevo del Inicio; `None` si el guardado sigue vigente.
    HomeFeedDone(Option<Box<HomeFeed>>),
    /// Orden recibida desde los controles multimedia del sistema.
    MediaControl(souvlaki::MediaControlEvent),
    /// Orden recibida desde el icono de la bandeja.
    Tray(TrayCommand),
    Diagnostics(DiagnosticsEvent),
    MemoryCleaned {
        before: MemoryUsage,
        after: MemoryUsage,
    },
    /// Canciones de la biblioteca para la paleta de comandos.
    PaletteSongs {
        token: u64,
        tracks: Vec<Track>,
    },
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
    /// Ultimo frame en el que habia musica sonando.
    last_playing: Option<Instant>,
    covers: CoverCache,
    logo: Option<egui::TextureHandle>,
    media_controls: Option<OsMediaControls>,
    tray: Option<SystemTray>,
    notifier: TrackNotifier,
    prefs: DesktopPreferences,
    memory: MemoryMonitor,
    diagnostics: Diagnostics,
    /// La ventana esta oculta (o minimizada en Wayland) en la bandeja.
    window_hidden: bool,
    /// Se pidio salir de verdad: el cierre no se desvia a la bandeja.
    quitting: bool,
    /// Ya se aviso en esta sesion de que la app sigue en la bandeja.
    tray_hint_shown: bool,
    is_wayland: bool,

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
    /// Texto con el que se filtran por titulo las canciones de la playlist abierta.
    playlist_search: String,
    displayed_tracks: Vec<Track>,
    /// Identifica la ultima carga de `displayed_tracks`; las anteriores se descartan.
    tracks_token: u64,
    tracks_loading: bool,
    last_search_tracks: Vec<Track>,
    last_search_label: String,
    search_is_playlist: bool,
    search_query: String,
    search_token: u64,
    search_task: Option<tokio::task::AbortHandle>,
    /// Hay una busqueda nueva en curso (no la carga de mas resultados).
    searching: bool,
    search_has_more: bool,
    search_loading_more: bool,
    import_modal: Option<ImportModal>,
    import_busy: bool,
    playlist_edit: Option<PlaylistEdit>,

    play_token: u64,
    /// Identifica la ultima cola pedida en segundo plano.
    queue_token: u64,
    radio_token: u64,
    auto_radio_enabled: bool,
    /// Busqueda de recomendaciones en curso para la cola actual.
    radio_task: Option<tokio::task::AbortHandle>,
    /// La cola termino: las recomendaciones se reproducen al llegar.
    radio_autoplay: bool,
    preloaded_target_id: Option<String>,
    next_checked_at: Instant,
    /// Tareas de la pista actual; se cancelan al cambiar de cancion.
    resolve_task: Option<tokio::task::AbortHandle>,
    lyrics_task: Option<tokio::task::AbortHandle>,
    preload_task: Option<tokio::task::AbortHandle>,
    /// Reproduccion y cancion para las que ya se preparo (o se intento) el enlace.
    linked_target: Option<(u64, String)>,
    link_checked_at: Instant,
    link_task: Option<tokio::task::AbortHandle>,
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

    downloading_playlists: HashMap<i64, tokio::task::AbortHandle>,
    status_banner: Option<(String, Color32, Instant)>,
    last_session_save: Instant,
    start_instant: Instant,
    cached_status: PlayerStatus,

    seek_drag: Option<f32>,
    header_tint: Color32,
    ambient: [Color32; 2],
    /// Hay una transicion de color de fondo en curso (necesita repintado).
    tint_animating: bool,
    /// La paleta de la portada sigue cambiando hacia la de la pista actual.
    palette_animating: bool,
    /// Transicion de tema en curso: colores de partida e inicio.
    theme_fade: Option<(theme::Tokens, Instant)>,
    show_eq_detail: bool,
    /// El ecualizador cambio y falta guardarlo en la sesion.
    eq_save_pending: bool,
    /// Ajustes del recomendador a la espera de escribirse en disco.
    rec_to_save: Arc<Mutex<Option<RecommenderSettings>>>,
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

    /// Modo mini-reproductor activo, con lo necesario para restaurar la ventana.
    mini: Option<MiniPlayer>,
    palette: Option<CommandPalette>,
    /// Accion cuyo atajo se esta grabando en Configuracion.
    shortcut_capture: Option<ShortcutAction>,
}

/// Cancion que esta sonando, para medir cuanto se escucho al cambiar.
struct ActiveListen {
    track: Track,
    started_at: f64,
    /// Segundos escuchados en tramos anteriores (al reanudar la misma pista).
    base_secs: f64,
}

impl FreePlayGui {
    fn new(rt: tokio::runtime::Handle, initial_query: Option<String>) -> Result<Self> {
        let db = MusicDatabase::open_default()?;
        let yt = YouTubeService::default_service();
        let lyrics_service = LyricsService::new(yt.clone());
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
                PlayerEvent::TrackAdvanced {
                    track,
                    played,
                    duration,
                } => GuiEvent::TrackAdvanced {
                    track: *track,
                    played,
                    duration,
                },
                PlayerEvent::PlaybackError { track, message } => GuiEvent::PlaybackFailed {
                    track: *track,
                    message,
                },
                PlayerEvent::EngineLost { resume } => GuiEvent::EngineLost { resume },
            });
        }))?);

        let act_player = player.clone();
        let audio_engine =
            AudioCaptureEngine::new(Arc::new(move || act_player.get_audio_activity()));

        let cached_status = player.get_status();
        let covers = CoverCache::new(rt.clone());

        let rec_settings = RecommenderSettings::load(&db.recommender_settings_path());
        let prefs = DesktopPreferences::load(&db.preferences_path());
        player.set_audio_device(prefs.audio_device.as_ref().map(|d| d.name.as_str()));
        player.set_normalize(prefs.normalize_volume);
        player.set_transitions(prefs.crossfade_secs, prefs.gapless);
        let home_feed = Arc::new(HomeFeed::load(&db.home_feed_path()));
        let mut app = Self {
            home_feed,
            home_loading: false,
            home_checked_at: None,
            active_album: None,
            mini: None,
            palette: None,
            shortcut_capture: None,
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
            last_playing: None,
            covers,
            logo: None,
            media_controls: None,
            tray: None,
            notifier: TrackNotifier::default(),
            prefs,
            memory: MemoryMonitor::default(),
            diagnostics: Diagnostics::default(),
            window_hidden: false,
            quitting: false,
            tray_hint_shown: false,
            is_wayland: false,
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
            playlist_search: String::new(),
            displayed_tracks: Vec::new(),
            tracks_token: 0,
            tracks_loading: false,
            last_search_tracks: Vec::new(),
            last_search_label: String::new(),
            search_is_playlist: false,
            search_query: String::new(),
            search_token: 0,
            search_task: None,
            searching: false,
            search_has_more: false,
            search_loading_more: false,
            import_modal: None,
            import_busy: false,
            playlist_edit: None,
            play_token: 0,
            queue_token: 0,
            radio_token: 0,
            auto_radio_enabled: false,
            radio_task: None,
            radio_autoplay: false,
            preloaded_target_id: None,
            next_checked_at: Instant::now(),
            resolve_task: None,
            lyrics_task: None,
            preload_task: None,
            linked_target: None,
            link_checked_at: Instant::now(),
            link_task: None,
            consecutive_errors: 0,
            offline_skips: 0,
            stream_retry_id: None,
            lyrics_token: 0,
            current_lyrics: None,
            lyrics_loading: false,
            lyrics_offset_sec: 0.0,
            lyrics_layout: None,
            downloading_playlists: HashMap::new(),
            status_banner: None,
            last_session_save: Instant::now(),
            start_instant: Instant::now(),
            cached_status,
            seek_drag: None,
            header_tint: theme().glow,
            ambient: theme().stage,
            tint_animating: false,
            palette_animating: false,
            theme_fade: None,
            show_eq_detail: false,
            eq_save_pending: false,
            rec_to_save: Arc::default(),
            cover_dialog_open: false,
            settings_offline_songs: Vec::new(),
        };

        app.refresh_playlists();
        app.reload_custom_covers();
        app.load_home();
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

    /// El visualizador muestra el espectro (el karaoke no usa la captura).
    fn spectrum_view(&self) -> bool {
        self.mini.is_none()
            && self.active_view == ViewKind::Visualizer
            && self.viz_state.shape_mode != ShapeMode::Karaoke
    }

    /// En segundo plano (por ejemplo, detras de un juego) no se anima nada.
    /// Wayland no avisa de que otra ventana tapa a esta: solo se sabe el foco.
    fn saving_power(&self) -> bool {
        self.prefs.background_saver && self.in_background()
    }

    /// Captura audio solo mientras el espectro esta a la vista y hay musica en
    /// marcha. Se llama en cada frame: repetir el mismo estado no hace nada.
    fn sync_capture_engine(&mut self, ctx: &egui::Context) {
        if self.cached_status.is_playing {
            self.last_playing = Some(Instant::now());
        }
        // Entre canciones (cargando) se mantiene un poco, para no reiniciar
        // `parec`; al acabar la cola se detiene.
        let active = !self.cached_status.is_paused
            && self
                .last_playing
                .is_some_and(|at| at.elapsed() < CAPTURE_GRACE);
        if self.spectrum_view() && active && !self.window_invisible(ctx) && !self.saving_power() {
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
            ViewKind::Library => {
                self.load_tracks(true, |db| db.get_all_songs("").unwrap_or_default())
            }
            ViewKind::Explore => self.load_home(),
            ViewKind::Playlist => {
                let same =
                    changed_playlist.is_none() || self.active_playlist_id == changed_playlist;
                if let (true, Some(id)) = (same, self.active_playlist_id) {
                    let query = self.playlist_search.clone();
                    self.load_tracks(true, move |db| {
                        db.search_playlist_by_title(id, &query).unwrap_or_default()
                    });
                }
            }
            _ => {}
        }
    }

    /// Sustituye la lista visible y descarta cualquier carga en curso.
    fn set_displayed_tracks(&mut self, tracks: Vec<Track>) {
        self.tracks_token += 1;
        self.tracks_loading = false;
        self.displayed_tracks = tracks;
    }

    /// Lee la lista visible en segundo plano: SQLite y el disco no bloquean la
    /// interfaz. Con `keep_current` se sigue viendo la actual hasta que llegue
    /// la nueva; si no, se vacia para no mezclar canciones de otra vista.
    fn load_tracks(
        &mut self,
        keep_current: bool,
        load: impl FnOnce(&MusicDatabase) -> Vec<Track> + Send + 'static,
    ) {
        if !keep_current {
            self.displayed_tracks.clear();
        }
        self.tracks_token += 1;
        self.tracks_loading = true;
        let token = self.tracks_token;
        let (db, tx) = (self.db.clone(), self.tx.clone());
        self.rt.spawn_blocking(move || {
            let mut tracks = load(&db);
            let _ = db.hydrate_local_paths(&mut tracks);
            let _ = tx.send(GuiEvent::TracksLoaded { token, tracks });
        });
    }

    fn load_home(&mut self) {
        let same = self.active_view == ViewKind::Explore;
        self.active_view = ViewKind::Explore;
        self.active_playlist_id = None;
        self.load_tracks(same, |db| db.recent_songs(HOME_RECENT).unwrap_or_default());
    }

    fn load_library(&mut self, filter: &str) {
        let same = self.active_view == ViewKind::Library;
        self.active_view = ViewKind::Library;
        self.active_playlist_id = None;
        self.active_playlist_name.clear();
        let filter = filter.to_string();
        self.load_tracks(same, move |db| {
            db.get_all_songs(&filter).unwrap_or_default()
        });
    }

    fn load_playlist(&mut self, pl: &Playlist, filter: &str) {
        let same = self.active_view == ViewKind::Playlist && self.active_playlist_id == Some(pl.id);
        self.active_view = ViewKind::Playlist;
        self.active_playlist_id = Some(pl.id);
        self.active_playlist_name = pl.nombre.clone();
        self.playlist_search.clear();
        let (id, filter) = (pl.id, filter.to_string());
        self.load_tracks(same, move |db| {
            db.get_playlist_songs(id, &filter).unwrap_or_default()
        });
    }

    fn load_queue(&mut self) {
        self.active_view = ViewKind::Queue;
        let tracks = self.player.queue();
        self.set_displayed_tracks(tracks.clone());
        // Se muestra ya; lo descargado desde que se armo la cola se marca al
        // terminar.
        self.load_tracks(true, move |_| tracks);
    }

    fn toggle_shuffle(&mut self) {
        self.player.toggle_shuffle();
        if self.active_view == ViewKind::Queue {
            self.load_queue();
        }
    }

    /// Guarda la sesion en segundo plano para no bloquear la interfaz.
    fn save_session(&mut self) {
        let state = self
            .player
            .session_state(self.auto_radio_enabled, net::is_offline());
        self.rt.spawn_blocking(self.db.session_writer(state));
        self.last_session_save = Instant::now();
        self.eq_save_pending = false;
    }

    fn restore_session(&mut self) {
        let Some(data) = self.db.load_session_state() else {
            return;
        };
        net::set_offline(data.offline_mode);
        self.player.set_volume_and_mute(data.volume, data.muted);
        self.player
            .set_shuffle_and_loop(data.shuffle, LoopMode::from_str_lossy(&data.loop_mode));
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

    /// Pide el siguiente repintado segun lo que hay en pantalla: 60 FPS solo
    /// con el visualizador o las letras animadas sonando, ~4 FPS para la barra
    /// de progreso y, en pausa, solo ante eventos o entrada del usuario. Con la
    /// ventana oculta basta con seguir el estado del reproductor.
    fn schedule_repaint(&self, ctx: &egui::Context) {
        let playing = self.cached_status.is_playing;
        // Cargando o arrancando una pista: hay que seguir consultando el estado.
        let active = self.cached_status.current_track.is_some() && !self.cached_status.is_paused;
        if self.window_invisible(ctx) {
            if playing || active {
                ctx.request_repaint_after(REPAINT_HIDDEN);
            }
            return;
        }
        let animated_view = self.mini.is_none()
            && matches!(self.active_view, ViewKind::Lyrics | ViewKind::Visualizer);
        // Al pausar, las barras terminan de caer antes de dejar de repintar.
        let settling = self.spectrum_view() && !self.viz_state.physics.is_settled();
        let saving = self.saving_power();
        if (playing && animated_view && !saving) || settling {
            ctx.request_repaint_after(REPAINT_ANIMATION);
        } else if saving && (playing || active) {
            // El espectro ya no se mueve; las letras siguen la cancion.
            ctx.request_repaint_after(if animated_view && !self.spectrum_view() {
                REPAINT_LYRICS_BACKGROUND
            } else {
                REPAINT_HIDDEN
            });
        } else if playing || active {
            ctx.request_repaint_after(REPAINT_PLAYING);
        }
        // Transicion de colores de fondo en curso.
        if self.tint_animating || self.palette_animating {
            ctx.request_repaint_after(REPAINT_ANIMATION);
        }
        if let Some((_, _, exp)) = &self.status_banner {
            ctx.request_repaint_after(exp.saturating_duration_since(Instant::now()));
        }
    }
}

impl eframe::App for FreePlayGui {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let _ = self.ui_ctx.set(ctx.clone());
        self.detect_window_restored(ctx);
        self.process_events();
        self.covers.poll(ctx);
        self.handle_close_request(ctx);
        self.sample_memory(ctx);

        self.handle_shortcuts(ctx);
        self.sync_theme(ctx);
        self.sync_cover_palette();

        if self.mini.is_some() {
            self.render_mini_player(ctx);
        } else {
            let now_t = self.start_instant.elapsed().as_secs_f32();
            let (smooth_track, smooth_pos, _, _) = self.player.get_smooth_playback_state();
            self.paint_backdrop(ctx);
            self.render_player_bar(ctx);
            self.render_sidebar(ctx);
            self.render_central(ctx, now_t, smooth_track.as_deref(), smooth_pos);
            self.render_modals(ctx);
            self.render_palette(ctx);
            self.render_toast(ctx);
        }
        // Al final: las vistas deciden en este frame si hay algo que animar.
        self.sync_capture_engine(ctx);
        self.release_when_hidden(ctx);
        self.schedule_repaint(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.media_controls = None;
        self.tray = None;
        if let Some(record) = self.take_listening() {
            record(&self.db);
        }
        playback::save_pending_settings(&self.rec_to_save, &self.db.recommender_settings_path());
        // Al salir se escribe en este hilo: el runtime puede cerrarse antes.
        let state = self
            .player
            .session_state(self.auto_radio_enabled, net::is_offline());
        (self.db.session_writer(state))();
        self.audio_engine.stop();
        self.player.shutdown();
    }
}

const LOGO_PNG: &[u8] = include_bytes!("../../../assets/logo.png");

fn decode_logo() -> Option<image::RgbaImage> {
    image::load_from_memory(LOGO_PNG)
        .ok()
        .map(|img| img.to_rgba8())
}

pub fn run_gui(rt: tokio::runtime::Handle, initial_query: Option<String>) -> Result<()> {
    let logo = decode_logo();

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1240.0, 800.0])
        .with_min_inner_size(FULL_MIN_SIZE)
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
            install_fonts(&cc.egui_ctx);
            activate(&cc.egui_ctx, theme::palette(app.prefs.theme));
            accent::sync_title_bar(&cc.egui_ctx);
            app.header_tint = theme().glow;
            app.ambient = theme().stage;
            app.viz_state.cover = theme().stage;
            let _ = app.ui_ctx.set(cc.egui_ctx.clone());
            let window = native_window_handle(cc);
            app.is_wayland = window.is_wayland;
            app.media_controls = OsMediaControls::new(window.hwnd, app.tx.clone());
            app.tray = SystemTray::new(&app.rt, app.tx.clone(), logo.as_ref());
            if let Some(img) = logo {
                let size = [img.width() as usize, img.height() as usize];
                let color = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
                app.logo = Some(cc.egui_ctx.load_texture(
                    "app_logo",
                    color,
                    egui::TextureOptions::LINEAR,
                ));
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("Error en GUI eframe: {e}"))
}

struct NativeWindow {
    /// HWND de la ventana principal, requerido por SMTC en Windows.
    hwnd: Option<*mut std::ffi::c_void>,
    is_wayland: bool,
}

fn native_window_handle(cc: &eframe::CreationContext<'_>) -> NativeWindow {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let raw = cc.window_handle().ok().map(|h| h.as_raw());
    let hwnd = match raw {
        #[cfg(windows)]
        Some(RawWindowHandle::Win32(h)) => Some(h.hwnd.get() as *mut std::ffi::c_void),
        _ => None,
    };
    NativeWindow {
        hwnd,
        is_wayland: matches!(raw, Some(RawWindowHandle::Wayland(_))),
    }
}

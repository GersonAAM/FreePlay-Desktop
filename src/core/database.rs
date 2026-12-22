use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use rusqlite::functions::FunctionFlags;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::core::recommender::ListeningStats;
use crate::core::sync::LockExt;
use crate::core::text;
use crate::core::youtube::is_valid_youtube_id;

/// Escuchas que se conservan en `historial_escucha`.
const MAX_HISTORY_ROWS: i64 = 20_000;
/// Parametros por sentencia al consultar listas de IDs.
const SQL_BATCH: usize = 400;
/// Letras de canciones fuera de la biblioteca que se conservan.
const MAX_CACHED_LYRICS: i64 = 2000;
/// Tiempo durante el que se da por bueno que una cancion no tiene letra.
const MISSING_LYRICS_DAYS: i64 = 14;

const SONG_LIST_COLS: &str =
    "id, youtube_id, titulo, canal, duracion, url_permanente, ruta_local, cover_path, agregado_en";
const PLAYLIST_SONG_COLS: &str =
    "c.id, c.youtube_id, c.titulo, c.canal, c.duracion, c.url_permanente, c.ruta_local, c.cover_path, c.agregado_en";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
    pub id: Option<i64>,
    pub youtube_id: String,
    pub titulo: String,
    pub canal: String,
    pub duracion: u64,
    pub url_permanente: String,
    pub agregado_en: Option<String>,
    pub ruta_local: Option<String>,
    pub letra_lrc: Option<String>,
    #[serde(default)]
    pub cover_path: Option<String>,
    /// `ruta_local` apunta a un archivo existente. Se calcula al cargar las
    /// pistas para no consultar el disco en cada frame.
    #[serde(skip)]
    pub local_ok: bool,
}

impl Track {
    pub fn new(
        youtube_id: impl Into<String>,
        titulo: impl Into<String>,
        canal: impl Into<String>,
        duracion: u64,
        url_permanente: impl Into<String>,
    ) -> Self {
        Self {
            id: None,
            youtube_id: youtube_id.into(),
            titulo: titulo.into(),
            canal: canal.into(),
            duracion,
            url_permanente: url_permanente.into(),
            agregado_en: None,
            ruta_local: None,
            letra_lrc: None,
            cover_path: None,
            local_ok: false,
        }
    }

    pub fn duracion_formateada(&self) -> String {
        format_seconds(self.duracion as f64)
    }

    pub fn tiene_archivo_local(&self) -> bool {
        self.ruta_local
            .as_deref()
            .map(|p| !p.is_empty() && Path::new(p).is_file())
            .unwrap_or(false)
    }

    /// Recalcula `local_ok` consultando el disco.
    pub fn refresh_local_ok(&mut self) {
        self.local_ok = self.tiene_archivo_local();
    }
}

/// Normaliza texto para busquedas: minusculas y sin tildes ni diacriticos.
pub fn normalize_search_text(raw: &str) -> String {
    text::fold(raw)
}

/// Patron `LIKE` que busca `query` literalmente (escapando `%`, `_` y `\`).
fn like_pattern(query: &str) -> String {
    let mut out = String::from("%");
    for c in normalize_search_text(query).chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// Criterio con el que se muestran y reproducen las canciones de una playlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PlaylistSort {
    /// Las agregadas mas recientemente primero.
    #[default]
    Recent,
    Oldest,
    Title,
    Artist,
    /// Orden manual definido en el modo edicion.
    Custom,
}

impl PlaylistSort {
    pub const ALL: [PlaylistSort; 5] = [
        PlaylistSort::Recent,
        PlaylistSort::Oldest,
        PlaylistSort::Title,
        PlaylistSort::Artist,
        PlaylistSort::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PlaylistSort::Recent => "Agregadas recientemente",
            PlaylistSort::Oldest => "Más antiguas primero",
            PlaylistSort::Title => "Título (A-Z)",
            PlaylistSort::Artist => "Artista (A-Z)",
            PlaylistSort::Custom => "Orden personalizado",
        }
    }

    fn key(self) -> &'static str {
        match self {
            PlaylistSort::Recent => "recientes",
            PlaylistSort::Oldest => "antiguas",
            PlaylistSort::Title => "titulo",
            PlaylistSort::Artist => "artista",
            PlaylistSort::Custom => "personalizado",
        }
    }

    fn from_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|s| s.key() == key)
            .unwrap_or_default()
    }

    /// Clausula `ORDER BY` sobre `playlist_canciones pc JOIN canciones c`.
    /// Las filas sin `agregada_en` (anteriores a la columna) cuentan como las
    /// mas antiguas y se ordenan por posicion. Las agregadas en el mismo
    /// instante (una importacion) conservan su orden original.
    fn order_sql(self) -> &'static str {
        match self {
            PlaylistSort::Recent => {
                "pc.agregada_en DESC, CASE WHEN pc.agregada_en IS NULL THEN -pc.posicion ELSE pc.posicion END ASC"
            }
            PlaylistSort::Oldest => "pc.agregada_en ASC, pc.posicion ASC",
            PlaylistSort::Title => "fp_norm(c.titulo) ASC, fp_norm(c.canal) ASC, pc.posicion ASC",
            PlaylistSort::Artist => "fp_norm(c.canal) ASC, fp_norm(c.titulo) ASC, pc.posicion ASC",
            PlaylistSort::Custom => "pc.posicion ASC",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: i64,
    pub nombre: String,
    pub creada_en: String,
    pub total_canciones: usize,
    pub offline: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub cover_path: Option<String>,
    #[serde(default)]
    pub orden: PlaylistSort,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionTrackEntry {
    pub y: String,
    pub t: String,
    pub c: String,
    pub d: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub s: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub i: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionState {
    #[serde(default)]
    pub queue: Vec<SessionTrackEntry>,
    #[serde(default)]
    pub unshuffled_context: Vec<SessionTrackEntry>,
    #[serde(default)]
    pub current_index: i64,
    #[serde(default)]
    pub position_sec: f64,
    #[serde(default = "default_volume")]
    pub volume: i32,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default)]
    pub loop_mode: String,
    #[serde(default)]
    pub auto_radio: bool,
    #[serde(default)]
    pub offline_mode: bool,
    #[serde(default)]
    pub eq_gains: Vec<i32>,
    #[serde(default)]
    pub eq_preset: String,
}

fn default_volume() -> i32 {
    75
}

impl SessionTrackEntry {
    pub fn from_track(track: &Track, source: Option<&str>) -> Self {
        Self {
            y: track.youtube_id.clone(),
            t: track.titulo.clone(),
            c: track.canal.clone(),
            d: track.duracion,
            l: track.ruta_local.clone(),
            s: source.map(str::to_string),
            p: track.cover_path.clone(),
            i: track.id,
        }
    }

    pub fn into_track(self) -> Option<(Track, String)> {
        let vid = self.y.trim().to_string();
        if !is_valid_youtube_id(&vid) {
            return None;
        }
        let titulo = {
            let s = self.t.trim();
            if s.is_empty() {
                "Sin titulo".to_string()
            } else {
                s.to_string()
            }
        };
        let canal = {
            let s = self.c.trim();
            if s.is_empty() {
                "Desconocido".to_string()
            } else {
                s.to_string()
            }
        };
        let mut tr = Track::new(
            vid.clone(),
            titulo,
            canal,
            self.d,
            format!("https://www.youtube.com/watch?v={vid}"),
        );
        tr.ruta_local = self.l.filter(|p| !p.is_empty());
        tr.cover_path = self.p.filter(|p| !p.is_empty());
        tr.id = self.i;
        let src = self.s.unwrap_or_else(|| "context".to_string());
        Some((tr, src))
    }
}

pub fn format_seconds(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "--:--".to_string();
    }
    let total = seconds as u64;
    let secs = total % 60;
    let mins = (total / 60) % 60;
    let hours = total / 3600;
    if hours > 0 {
        format!("{hours:02}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

pub fn app_data_dir() -> PathBuf {
    let base = dirs::data_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(|| PathBuf::from(".local/share"));
    base.join("freeplay")
}

pub fn default_db_path() -> PathBuf {
    app_data_dir().join("musica.db")
}

#[derive(Clone)]
pub struct MusicDatabase {
    db_path: PathBuf,
    conn: Arc<Mutex<Connection>>,
    /// Conexion de solo lectura para los listados y estadisticas: en modo WAL
    /// lee a la vez que `conn` escribe, sin hacerla esperar.
    reader: Arc<Mutex<Connection>>,
    /// Ultima secuencia de sesion asignada y la ultima escrita en disco.
    session_seq: Arc<AtomicU64>,
    session_written: Arc<Mutex<u64>>,
}

impl MusicDatabase {
    pub fn open_default() -> Result<Self> {
        Self::new(default_db_path())
    }

    pub fn new(db_path: PathBuf) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("No se pudo crear el directorio {}", parent.display()))?;
        }
        let conn = Self::open_connection(&db_path)?;
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")?;
        Self::init_db(&conn)?;
        let reader = Self::open_connection(&db_path)?;
        reader.execute_batch("PRAGMA query_only = ON;")?;
        Ok(Self {
            db_path,
            conn: Arc::new(Mutex::new(conn)),
            reader: Arc::new(Mutex::new(reader)),
            session_seq: Arc::new(AtomicU64::new(0)),
            session_written: Arc::new(Mutex::new(0)),
        })
    }

    fn open_connection(db_path: &Path) -> Result<Connection> {
        let conn = Connection::open(db_path)
            .with_context(|| format!("No se pudo abrir SQLite en {}", db_path.display()))?;
        // Otra instancia o aplicacion puede estar escribiendo en la misma base.
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.create_scalar_function(
            "fp_norm",
            1,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| {
                let text = ctx.get::<Option<String>>(0)?.unwrap_or_default();
                Ok(normalize_search_text(&text))
            },
        )?;
        Ok(conn)
    }

    fn init_db(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS canciones (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                youtube_id TEXT NOT NULL UNIQUE,
                titulo TEXT NOT NULL,
                canal TEXT NOT NULL DEFAULT 'Desconocido',
                duracion INTEGER NOT NULL DEFAULT 0,
                url_permanente TEXT NOT NULL
                    CHECK (url_permanente NOT LIKE '%googlevideo.com%'),
                ruta_local TEXT DEFAULT NULL,
                letra_lrc TEXT DEFAULT NULL,
                agregado_en DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
            );

            CREATE TABLE IF NOT EXISTS playlists (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                nombre TEXT NOT NULL UNIQUE,
                offline INTEGER NOT NULL DEFAULT 0,
                pinned INTEGER NOT NULL DEFAULT 0,
                orden TEXT NOT NULL DEFAULT 'recientes',
                creada_en DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
            );

            CREATE TABLE IF NOT EXISTS playlist_canciones (
                playlist_id INTEGER NOT NULL,
                cancion_id INTEGER NOT NULL,
                posicion INTEGER NOT NULL,
                agregada_en DATETIME DEFAULT NULL,
                PRIMARY KEY (playlist_id, cancion_id),
                FOREIGN KEY (playlist_id) REFERENCES playlists(id) ON DELETE CASCADE,
                FOREIGN KEY (cancion_id) REFERENCES canciones(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_playlist_posicion
                ON playlist_canciones(playlist_id, posicion);

            CREATE TABLE IF NOT EXISTS historial_escucha (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                youtube_id TEXT NOT NULL,
                artista TEXT NOT NULL DEFAULT '',
                reproducido_en REAL NOT NULL,
                fraccion REAL NOT NULL DEFAULT 0,
                segundos REAL NOT NULL DEFAULT 0
            );

            CREATE INDEX IF NOT EXISTS idx_historial_youtube
                ON historial_escucha(youtube_id);

            -- Letras de canciones que no estan en la biblioteca (radio,
            -- busqueda, Inicio). Vacia: se busco y no tiene letra.
            CREATE TABLE IF NOT EXISTS letras_cache (
                youtube_id TEXT PRIMARY KEY,
                letra TEXT NOT NULL DEFAULT '',
                guardada_en DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            "#,
        )?;

        let mut song_cols = HashSet::new();
        {
            let mut stmt = conn.prepare("PRAGMA table_info(canciones);")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            for col in rows {
                song_cols.insert(col?);
            }
        }
        if !song_cols.contains("ruta_local") {
            conn.execute(
                "ALTER TABLE canciones ADD COLUMN ruta_local TEXT DEFAULT NULL;",
                [],
            )?;
        }
        if !song_cols.contains("letra_lrc") {
            conn.execute(
                "ALTER TABLE canciones ADD COLUMN letra_lrc TEXT DEFAULT NULL;",
                [],
            )?;
        }
        if !song_cols.contains("cover_path") {
            Self::add_column_if_missing(conn, "canciones", "cover_path TEXT DEFAULT NULL")?;
        }

        let mut pl_cols = HashSet::new();
        {
            let mut stmt = conn.prepare("PRAGMA table_info(playlists);")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            for col in rows {
                pl_cols.insert(col?);
            }
        }
        if !pl_cols.contains("offline") {
            conn.execute(
                "ALTER TABLE playlists ADD COLUMN offline INTEGER NOT NULL DEFAULT 0;",
                [],
            )?;
        }
        if !pl_cols.contains("cover_path") {
            Self::add_column_if_missing(conn, "playlists", "cover_path TEXT DEFAULT NULL")?;
        }
        if !pl_cols.contains("pinned") {
            Self::add_column_if_missing(conn, "playlists", "pinned INTEGER NOT NULL DEFAULT 0")?;
        }
        if !pl_cols.contains("orden") {
            Self::add_column_if_missing(
                conn,
                "playlists",
                "orden TEXT NOT NULL DEFAULT 'recientes'",
            )?;
        }
        Self::add_column_if_missing(
            conn,
            "playlist_canciones",
            "agregada_en DATETIME DEFAULT NULL",
        )?;
        Self::prune_history(conn)?;
        conn.execute(
            "DELETE FROM letras_cache WHERE youtube_id NOT IN (
                 SELECT youtube_id FROM letras_cache ORDER BY guardada_en DESC LIMIT ?1
             );",
            params![MAX_CACHED_LYRICS],
        )?;
        Ok(())
    }

    /// Conserva solo las ultimas `MAX_HISTORY_ROWS` escuchas.
    fn prune_history(conn: &Connection) -> Result<()> {
        conn.execute(
            "DELETE FROM historial_escucha WHERE id <= (
                 SELECT id FROM historial_escucha ORDER BY id DESC LIMIT 1 OFFSET ?1
             );",
            params![MAX_HISTORY_ROWS],
        )?;
        Ok(())
    }

    /// Ejecuta `ALTER TABLE ... ADD COLUMN` tolerando que otra instancia
    /// (u otra aplicacion que comparte `musica.db`) ya la haya creado.
    fn add_column_if_missing(conn: &Connection, table: &str, column_def: &str) -> Result<()> {
        match conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column_def};"), []) {
            Ok(_) => Ok(()),
            Err(e) if e.to_string().contains("duplicate column") => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn validate_permanent_url(url: &str) -> Result<()> {
        let lowered = url.to_lowercase();
        if lowered.contains("googlevideo.com") {
            bail!("Prohibido guardar URLs temporales de stream (googlevideo.com) en SQLite.");
        }
        if !lowered.starts_with("https://www.youtube.com/watch?v=") {
            bail!("Se esperaba una URL canonica de YouTube, se recibio: {url}");
        }
        Ok(())
    }

    fn row_to_track(row: &Row<'_>) -> rusqlite::Result<Track> {
        let dur: i64 = row.get("duracion")?;
        let letra_lrc = row.get::<_, Option<String>>("letra_lrc").unwrap_or(None);
        let cover_path = row
            .get::<_, Option<String>>("cover_path")
            .unwrap_or(None)
            .filter(|p| !p.is_empty());
        Ok(Track {
            id: Some(row.get("id")?),
            youtube_id: row.get("youtube_id")?,
            titulo: row.get("titulo")?,
            canal: row.get("canal")?,
            duracion: dur.max(0) as u64,
            url_permanente: row.get("url_permanente")?,
            agregado_en: row.get("agregado_en")?,
            ruta_local: row.get("ruta_local")?,
            letra_lrc,
            cover_path,
            local_ok: false,
        })
    }

    pub fn upsert_song(&self, track: &Track) -> Result<Track> {
        Self::upsert_song_on(&self.conn.lock_safe(), track)
    }

    fn upsert_song_on(conn: &Connection, track: &Track) -> Result<Track> {
        Self::validate_permanent_url(&track.url_permanente)?;
        let titulo = {
            let t = track.titulo.trim();
            if t.is_empty() {
                "Sin titulo"
            } else {
                t
            }
        };
        let canal = {
            let c = track.canal.trim();
            if c.is_empty() {
                "Desconocido"
            } else {
                c
            }
        };

        let cover_path = track.cover_path.as_deref().filter(|p| !p.is_empty());

        // Los marcadores "Sin titulo"/"Desconocido" no sustituyen datos reales.
        conn.execute(
            r#"
            INSERT INTO canciones (
                youtube_id, titulo, canal, duracion, url_permanente, ruta_local, letra_lrc, cover_path
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            ON CONFLICT(youtube_id) DO UPDATE SET
                titulo = CASE
                    WHEN excluded.titulo = 'Sin titulo' THEN canciones.titulo
                    ELSE excluded.titulo
                END,
                canal = CASE
                    WHEN excluded.canal = 'Desconocido' THEN canciones.canal
                    ELSE excluded.canal
                END,
                duracion = CASE
                    WHEN excluded.duracion > 0 THEN excluded.duracion
                    ELSE canciones.duracion
                END,
                url_permanente = excluded.url_permanente,
                ruta_local = COALESCE(excluded.ruta_local, canciones.ruta_local),
                letra_lrc = COALESCE(excluded.letra_lrc, canciones.letra_lrc),
                cover_path = COALESCE(excluded.cover_path, canciones.cover_path);
            "#,
            params![
                track.youtube_id,
                titulo,
                canal,
                track.duracion as i64,
                track.url_permanente,
                track.ruta_local,
                track.letra_lrc,
                cover_path,
            ],
        )?;

        let saved = conn.query_row(
            "SELECT * FROM canciones WHERE youtube_id = ?1;",
            params![track.youtube_id],
            Self::row_to_track,
        )?;
        Ok(saved)
    }

    pub fn get_song_by_youtube_id(&self, youtube_id: &str) -> Result<Option<Track>> {
        let conn = self.conn.lock_safe();
        let row = conn
            .query_row(
                "SELECT * FROM canciones WHERE youtube_id = ?1;",
                params![youtube_id],
                Self::row_to_track,
            )
            .optional()?;
        Ok(row)
    }

    /// Letra guardada de una cancion, este o no en la biblioteca.
    pub fn get_song_lyrics(&self, youtube_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock_safe();
        let res = conn
            .query_row(
                "SELECT letra FROM (
                     SELECT letra_lrc AS letra, 0 AS orden FROM canciones WHERE youtube_id = ?1
                     UNION ALL
                     SELECT letra, 1 FROM letras_cache WHERE youtube_id = ?1
                 ) WHERE letra IS NOT NULL AND letra <> '' ORDER BY orden LIMIT 1;",
                params![youtube_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(res)
    }

    /// Hace poco se busco la letra y se confirmo que no tiene.
    pub fn lyrics_known_missing(&self, youtube_id: &str) -> Result<bool> {
        let conn = self.conn.lock_safe();
        let found = conn
            .query_row(
                "SELECT 1 FROM letras_cache
                 WHERE youtube_id = ?1 AND letra = '' AND guardada_en > datetime('now', ?2);",
                params![youtube_id, format!("-{MISSING_LYRICS_DAYS} days")],
                |_| Ok(()),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// De los `youtube_ids` dados, los que tienen letra guardada. Una consulta
    /// por lote, sin leer el texto de las letras.
    pub fn ids_with_lyrics<'a>(
        &self,
        youtube_ids: impl IntoIterator<Item = &'a str>,
    ) -> Result<HashSet<String>> {
        let ids: Vec<&str> = youtube_ids.into_iter().collect();
        let mut found = HashSet::new();
        if ids.is_empty() {
            return Ok(found);
        }
        let conn = self.reader.lock_safe();
        for chunk in ids.chunks(SQL_BATCH) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT youtube_id FROM canciones WHERE youtube_id IN ({placeholders}) AND letra_lrc IS NOT NULL AND letra_lrc <> '';"
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                r.get::<_, String>(0)
            })?;
            for row in rows {
                found.insert(row?);
            }
        }
        Ok(found)
    }

    /// Guarda la letra junto a la cancion o, si no esta en la biblioteca, en la
    /// cache de letras. Una letra vacia anota que la cancion no tiene.
    pub fn save_song_lyrics(&self, youtube_id: &str, raw_lrc: &str) -> Result<()> {
        let conn = self.conn.lock_safe();
        let letra = raw_lrc.trim();
        if !letra.is_empty() {
            let updated = conn.execute(
                "UPDATE canciones SET letra_lrc = ?1 WHERE youtube_id = ?2;",
                params![letra, youtube_id],
            )?;
            if updated > 0 {
                conn.execute(
                    "DELETE FROM letras_cache WHERE youtube_id = ?1;",
                    params![youtube_id],
                )?;
                return Ok(());
            }
        }
        conn.execute(
            "INSERT INTO letras_cache (youtube_id, letra) VALUES (?1, ?2)
             ON CONFLICT(youtube_id) DO UPDATE SET letra = excluded.letra, guardada_en = CURRENT_TIMESTAMP;",
            params![youtube_id, letra],
        )?;
        Ok(())
    }

    pub fn clear_song_lyrics(&self, youtube_id: &str) -> Result<()> {
        let conn = self.conn.lock_safe();
        conn.execute(
            "UPDATE canciones SET letra_lrc = NULL WHERE youtube_id = ?1;",
            params![youtube_id],
        )?;
        conn.execute(
            "DELETE FROM letras_cache WHERE youtube_id = ?1;",
            params![youtube_id],
        )?;
        Ok(())
    }

    /// `false` si la cancion no esta en la biblioteca.
    pub fn set_song_local_path(&self, youtube_id: &str, ruta_local: Option<&str>) -> Result<bool> {
        let conn = self.conn.lock_safe();
        let updated = conn.execute(
            "UPDATE canciones SET ruta_local = ?1 WHERE youtube_id = ?2;",
            params![ruta_local, youtube_id],
        )?;
        Ok(updated > 0)
    }

    /// Completa `ruta_local` desde la biblioteca y recalcula `local_ok`.
    /// Las consultas van por lotes y el disco se revisa sin retener la conexion.
    pub fn hydrate_local_paths(&self, tracks: &mut [Track]) -> Result<()> {
        let ids: Vec<String> = tracks
            .iter()
            .filter(|t| t.ruta_local.is_none())
            .map(|t| t.youtube_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        let mut db_paths: HashMap<String, String> = HashMap::new();
        if !ids.is_empty() {
            let conn = self.reader.lock_safe();
            for chunk in ids.chunks(SQL_BATCH) {
                let placeholders = vec!["?"; chunk.len()].join(",");
                let sql = format!(
                    "SELECT youtube_id, ruta_local FROM canciones WHERE youtube_id IN ({placeholders}) AND ruta_local IS NOT NULL AND ruta_local <> '';"
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (vid, path) = row?;
                    db_paths.insert(vid, path);
                }
            }
        }

        for track in tracks.iter_mut() {
            if track.ruta_local.is_none() {
                if let Some(hit) = db_paths.get(&track.youtube_id) {
                    if Path::new(hit).is_file() {
                        track.ruta_local = Some(hit.clone());
                    }
                }
            }
            track.refresh_local_ok();
        }
        Ok(())
    }

    /// Marca la playlist como offline solo si todas sus canciones tienen
    /// archivo local. Revisa el disco sin retener la conexion.
    fn refresh_playlist_offline_flag(&self, playlist_id: i64) -> Result<()> {
        let paths: Vec<Option<String>> = {
            let conn = self.conn.lock_safe();
            let mut stmt = conn.prepare_cached(
                r#"
                SELECT c.ruta_local
                FROM playlist_canciones pc
                JOIN canciones c ON c.id = pc.cancion_id
                WHERE pc.playlist_id = ?1;
                "#,
            )?;
            let rows = stmt
                .query_map(params![playlist_id], |r| r.get(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            rows
        };
        let is_offline = !paths.is_empty()
            && paths.iter().all(|p| {
                p.as_deref()
                    .map(|s| !s.is_empty() && Path::new(s).is_file())
                    .unwrap_or(false)
            });
        let conn = self.conn.lock_safe();
        conn.execute(
            "UPDATE playlists SET offline = ?1 WHERE id = ?2;",
            params![if is_offline { 1 } else { 0 }, playlist_id],
        )?;
        Ok(())
    }

    pub fn get_all_songs(&self, search_query: &str) -> Result<Vec<Track>> {
        let query = search_query.trim();
        let conn = self.reader.lock_safe();
        let mut tracks = Vec::new();
        if query.is_empty() {
            let sql = format!(
                "SELECT {SONG_LIST_COLS} FROM canciones ORDER BY agregado_en DESC, id DESC;"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], Self::row_to_track)?;
            for row in rows {
                tracks.push(row?);
            }
        } else {
            let pattern = like_pattern(query);
            let sql = format!(
                "SELECT {SONG_LIST_COLS} FROM canciones WHERE fp_norm(titulo) LIKE ?1 ESCAPE '\\' OR fp_norm(canal) LIKE ?1 ESCAPE '\\' ORDER BY agregado_en DESC, id DESC;"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![pattern], Self::row_to_track)?;
            for row in rows {
                tracks.push(row?);
            }
        }
        Ok(tracks)
    }

    /// Las `limit` canciones guardadas mas recientemente.
    pub fn recent_songs(&self, limit: usize) -> Result<Vec<Track>> {
        let conn = self.reader.lock_safe();
        let sql = format!(
            "SELECT {SONG_LIST_COLS} FROM canciones ORDER BY agregado_en DESC, id DESC LIMIT ?1;"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![limit as i64], Self::row_to_track)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Elimina una cancion de la biblioteca (y de sus playlists). Devuelve la
    /// ruta de su portada personalizada, si tenia, para borrarla del disco.
    pub fn delete_song(&self, song_id: i64) -> Result<Option<String>> {
        let (affected, cover_path) = {
            let conn = self.conn.lock_safe();
            let affected: Vec<i64> = {
                let mut stmt = conn
                    .prepare("SELECT playlist_id FROM playlist_canciones WHERE cancion_id = ?1;")?;
                let rows = stmt
                    .query_map(params![song_id], |r| r.get(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                rows
            };
            let cover_path: Option<String> = conn
                .query_row(
                    "SELECT cover_path FROM canciones WHERE id = ?1;",
                    params![song_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten()
                .filter(|p| !p.is_empty());
            conn.execute("DELETE FROM canciones WHERE id = ?1;", params![song_id])?;
            (affected, cover_path)
        };
        for pl_id in affected {
            self.refresh_playlist_offline_flag(pl_id)?;
        }
        Ok(cover_path)
    }

    pub fn create_playlist(&self, nombre: &str) -> Result<Playlist> {
        let clean = nombre.trim();
        if clean.is_empty() {
            bail!("El nombre de la playlist no puede estar vacio.");
        }
        let conn = self.conn.lock_safe();
        conn.execute(
            "INSERT INTO playlists (nombre) VALUES (?1);",
            params![clean],
        )?;
        let id = conn.last_insert_rowid();
        let pl = conn.query_row(
            "SELECT id, nombre, offline, pinned, orden, creada_en, cover_path FROM playlists WHERE id = ?1;",
            params![id],
            |r| {
                Ok(Playlist {
                    id: r.get("id")?,
                    nombre: r.get("nombre")?,
                    creada_en: r.get("creada_en")?,
                    total_canciones: 0,
                    offline: r.get::<_, i64>("offline")? != 0,
                    pinned: r.get::<_, i64>("pinned")? != 0,
                    cover_path: r.get("cover_path")?,
                    orden: PlaylistSort::from_key(&r.get::<_, String>("orden")?),
                })
            },
        )?;
        Ok(pl)
    }

    pub fn get_playlist(&self, playlist_id: i64) -> Result<Option<Playlist>> {
        let conn = self.conn.lock_safe();
        let pl = conn
            .query_row(
                r#"
                SELECT p.id, p.nombre, p.offline, p.pinned, p.orden, p.creada_en, p.cover_path,
                       COUNT(pc.cancion_id) AS total_canciones
                FROM playlists p
                LEFT JOIN playlist_canciones pc ON pc.playlist_id = p.id
                WHERE p.id = ?1
                GROUP BY p.id;
                "#,
                params![playlist_id],
                |r| {
                    let count: i64 = r.get("total_canciones")?;
                    Ok(Playlist {
                        id: r.get("id")?,
                        nombre: r.get("nombre")?,
                        creada_en: r.get("creada_en")?,
                        total_canciones: count.max(0) as usize,
                        offline: r.get::<_, i64>("offline")? != 0,
                        pinned: r.get::<_, i64>("pinned")? != 0,
                        cover_path: r.get("cover_path")?,
                        orden: PlaylistSort::from_key(&r.get::<_, String>("orden")?),
                    })
                },
            )
            .optional()?;
        Ok(pl)
    }

    pub fn set_playlist_offline(&self, playlist_id: i64, offline: bool) -> Result<()> {
        let conn = self.conn.lock_safe();
        conn.execute(
            "UPDATE playlists SET offline = ?1 WHERE id = ?2;",
            params![if offline { 1 } else { 0 }, playlist_id],
        )?;
        Ok(())
    }

    pub fn set_playlist_pinned(&self, playlist_id: i64, pinned: bool) -> Result<()> {
        let conn = self.conn.lock_safe();
        conn.execute(
            "UPDATE playlists SET pinned = ?1 WHERE id = ?2;",
            params![if pinned { 1 } else { 0 }, playlist_id],
        )?;
        Ok(())
    }

    pub fn set_playlist_sort(&self, playlist_id: i64, sort: PlaylistSort) -> Result<()> {
        let conn = self.conn.lock_safe();
        conn.execute(
            "UPDATE playlists SET orden = ?1 WHERE id = ?2;",
            params![sort.key(), playlist_id],
        )?;
        Ok(())
    }

    pub fn rename_playlist(&self, playlist_id: i64, new_name: &str) -> Result<String> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            bail!("El nombre de la playlist no puede estar vacio");
        }
        let conn = self.conn.lock_safe();
        conn.execute(
            "UPDATE playlists SET nombre = ?1 WHERE id = ?2;",
            params![trimmed, playlist_id],
        )?;
        Ok(trimmed.to_string())
    }

    pub fn delete_playlist(&self, playlist_id: i64) -> Result<()> {
        let conn = self.conn.lock_safe();
        conn.execute("DELETE FROM playlists WHERE id = ?1;", params![playlist_id])?;
        Ok(())
    }

    pub fn list_playlists(&self) -> Result<Vec<Playlist>> {
        let conn = self.conn.lock_safe();
        let mut stmt = conn.prepare(
            r#"
            SELECT p.id, p.nombre, p.offline, p.pinned, p.orden, p.creada_en, p.cover_path,
                   COUNT(pc.cancion_id) AS total_canciones
            FROM playlists p
            LEFT JOIN playlist_canciones pc ON pc.playlist_id = p.id
            GROUP BY p.id
            ORDER BY p.pinned DESC, p.nombre COLLATE NOCASE ASC;
            "#,
        )?;
        let rows = stmt.query_map([], |r| {
            let count: i64 = r.get("total_canciones")?;
            Ok(Playlist {
                id: r.get("id")?,
                nombre: r.get("nombre")?,
                creada_en: r.get("creada_en")?,
                total_canciones: count.max(0) as usize,
                offline: r.get::<_, i64>("offline")? != 0,
                pinned: r.get::<_, i64>("pinned")? != 0,
                cover_path: r.get("cover_path")?,
                orden: PlaylistSort::from_key(&r.get::<_, String>("orden")?),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn add_song_to_playlist(&self, playlist_id: i64, track: &Track) -> Result<bool> {
        let added = Self::add_song_on(&self.conn.lock_safe(), playlist_id, track)?;
        if let Some(saved) = &added {
            self.clear_offline_if_missing(playlist_id, std::slice::from_ref(saved))?;
        }
        Ok(added.is_some())
    }

    /// Agrega varias canciones en una sola transaccion y devuelve cuantas no
    /// estaban ya. Las que no se puedan guardar se omiten.
    pub fn add_songs_to_playlist(&self, playlist_id: i64, tracks: &[Track]) -> Result<usize> {
        let added: Vec<Track> = {
            let mut conn = self.conn.lock_safe();
            let tx = conn.transaction()?;
            let added = tracks
                .iter()
                .filter_map(|t| Self::add_song_on(&tx, playlist_id, t).ok().flatten())
                .collect();
            tx.commit()?;
            added
        };
        self.clear_offline_if_missing(playlist_id, &added)?;
        Ok(added.len())
    }

    /// Quita la marca offline si alguna de las canciones agregadas no esta
    /// descargada. Revisa el disco sin retener la conexion.
    fn clear_offline_if_missing(&self, playlist_id: i64, added: &[Track]) -> Result<()> {
        if added.iter().all(Track::tiene_archivo_local) {
            return Ok(());
        }
        self.set_playlist_offline(playlist_id, false)
    }

    /// Guarda la cancion y la pone al final de la playlist. `None` si ya estaba.
    fn add_song_on(conn: &Connection, playlist_id: i64, track: &Track) -> Result<Option<Track>> {
        let saved = Self::upsert_song_on(conn, track)?;
        let saved_id = saved.id.context("La cancion guardada no tiene id")?;
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM playlist_canciones WHERE playlist_id = ?1 AND cancion_id = ?2;",
                params![playlist_id, saved_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Ok(None);
        }

        let next_pos: i64 = conn.query_row(
            "SELECT COALESCE(MAX(posicion), 0) + 1 FROM playlist_canciones WHERE playlist_id = ?1;",
            params![playlist_id],
            |r| r.get(0),
        )?;
        conn.execute(
            "INSERT INTO playlist_canciones (playlist_id, cancion_id, posicion, agregada_en) VALUES (?1, ?2, ?3, CURRENT_TIMESTAMP);",
            params![playlist_id, saved_id, next_pos],
        )?;
        Ok(Some(saved))
    }

    pub fn remove_song_from_playlist(&self, playlist_id: i64, song_id: i64) -> Result<()> {
        {
            let conn = self.conn.lock_safe();
            conn.execute(
                "DELETE FROM playlist_canciones WHERE playlist_id = ?1 AND cancion_id = ?2;",
                params![playlist_id, song_id],
            )?;
        }
        self.refresh_playlist_offline_flag(playlist_id)
    }

    /// Guarda el orden completo de una playlist. Las canciones que no aparezcan
    /// en `song_ids` se quitan de ella.
    pub fn set_playlist_order(&self, playlist_id: i64, song_ids: &[i64]) -> Result<()> {
        self.write_playlist_order(playlist_id, song_ids)?;
        self.refresh_playlist_offline_flag(playlist_id)
    }

    fn write_playlist_order(&self, playlist_id: i64, song_ids: &[i64]) -> Result<()> {
        let mut conn = self.conn.lock_safe();
        let tx = conn.transaction()?;
        let current: Vec<i64> = {
            let mut stmt =
                tx.prepare("SELECT cancion_id FROM playlist_canciones WHERE playlist_id = ?1;")?;
            let rows = stmt.query_map(params![playlist_id], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let keep: HashSet<i64> = song_ids.iter().copied().collect();
        for id in current.iter().filter(|id| !keep.contains(id)) {
            tx.execute(
                "DELETE FROM playlist_canciones WHERE playlist_id = ?1 AND cancion_id = ?2;",
                params![playlist_id, id],
            )?;
        }
        for (pos, id) in song_ids.iter().enumerate() {
            tx.execute(
                "UPDATE playlist_canciones SET posicion = ?1 WHERE playlist_id = ?2 AND cancion_id = ?3;",
                params![pos as i64 + 1, playlist_id, id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_playlist_songs(&self, playlist_id: i64, search_query: &str) -> Result<Vec<Track>> {
        let query = search_query.trim();
        let conn = self.reader.lock_safe();
        let sort = conn
            .query_row(
                "SELECT orden FROM playlists WHERE id = ?1;",
                params![playlist_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .map(|k| PlaylistSort::from_key(&k))
            .unwrap_or_default();
        let order = sort.order_sql();
        let mut out = Vec::new();
        if query.is_empty() {
            let sql = format!(
                "SELECT {PLAYLIST_SONG_COLS} FROM playlist_canciones pc JOIN canciones c ON c.id = pc.cancion_id WHERE pc.playlist_id = ?1 ORDER BY {order};"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![playlist_id], Self::row_to_track)?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let pattern = like_pattern(query);
            let sql = format!(
                "SELECT {PLAYLIST_SONG_COLS} FROM playlist_canciones pc JOIN canciones c ON c.id = pc.cancion_id WHERE pc.playlist_id = ?1 AND (fp_norm(c.titulo) LIKE ?2 ESCAPE '\\' OR fp_norm(c.canal) LIKE ?2 ESCAPE '\\') ORDER BY {order};"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![playlist_id, pattern], Self::row_to_track)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// Canciones de la playlist cuyo titulo contiene `query`, sin distinguir
    /// tildes ni mayusculas y en el orden de la playlist.
    pub fn search_playlist_by_title(&self, playlist_id: i64, query: &str) -> Result<Vec<Track>> {
        let mut tracks = self.get_playlist_songs(playlist_id, "")?;
        let needle = normalize_search_text(query.trim());
        if !needle.is_empty() {
            tracks.retain(|t| normalize_search_text(&t.titulo).contains(&needle));
        }
        Ok(tracks)
    }

    /// Primera cancion de cada playlist, en una sola consulta.
    pub fn playlist_first_tracks(&self) -> Result<HashMap<i64, Track>> {
        let conn = self.conn.lock_safe();
        let sql = format!(
            r#"
            SELECT playlist_id, {SONG_LIST_COLS} FROM (
                SELECT pc.playlist_id, c.*,
                       ROW_NUMBER() OVER (PARTITION BY pc.playlist_id ORDER BY pc.posicion ASC) AS rn
                FROM playlist_canciones pc
                JOIN canciones c ON c.id = pc.cancion_id
            ) WHERE rn = 1;
            "#
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, i64>("playlist_id")?, Self::row_to_track(r)?))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (pl_id, track) = row?;
            out.insert(pl_id, track);
        }
        Ok(out)
    }

    pub fn set_song_cover(&self, youtube_id: &str, cover_path: Option<&str>) -> Result<()> {
        let conn = self.conn.lock_safe();
        conn.execute(
            "UPDATE canciones SET cover_path = ?1 WHERE youtube_id = ?2;",
            params![cover_path, youtube_id],
        )?;
        Ok(())
    }

    pub fn set_playlist_cover(&self, playlist_id: i64, cover_path: Option<&str>) -> Result<()> {
        let conn = self.conn.lock_safe();
        conn.execute(
            "UPDATE playlists SET cover_path = ?1 WHERE id = ?2;",
            params![cover_path, playlist_id],
        )?;
        Ok(())
    }

    /// Mapa `youtube_id -> cover_path` de las canciones con portada personalizada.
    pub fn custom_song_covers(&self) -> Result<HashMap<String, String>> {
        let conn = self.conn.lock_safe();
        let mut stmt = conn.prepare(
            "SELECT youtube_id, cover_path FROM canciones WHERE cover_path IS NOT NULL AND cover_path <> '';",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = HashMap::new();
        for row in rows {
            let (vid, path) = row?;
            out.insert(vid, path);
        }
        Ok(out)
    }

    /// Canciones con archivo de audio local valido (descargadas offline).
    pub fn offline_songs(&self) -> Result<Vec<Track>> {
        let candidates: Vec<Track> = {
            let conn = self.reader.lock_safe();
            let sql = format!(
                "SELECT {SONG_LIST_COLS} FROM canciones WHERE ruta_local IS NOT NULL AND ruta_local <> '' ORDER BY titulo COLLATE NOCASE ASC;"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], Self::row_to_track)?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        Ok(candidates
            .into_iter()
            .filter_map(|mut tr| {
                tr.refresh_local_ok();
                tr.local_ok.then_some(tr)
            })
            .collect())
    }

    /// Registra una escucha: `fraccion` es la parte de la cancion que sono
    /// (0..1) y `segundos` el tiempo efectivo antes de cambiar.
    pub fn record_listen(
        &self,
        youtube_id: &str,
        artista: &str,
        reproducido_en: f64,
        fraccion: f64,
        segundos: f64,
    ) -> Result<()> {
        let conn = self.conn.lock_safe();
        conn.execute(
            "INSERT INTO historial_escucha (youtube_id, artista, reproducido_en, fraccion, segundos)
             VALUES (?1, ?2, ?3, ?4, ?5);",
            params![youtube_id, artista, reproducido_en, fraccion, segundos],
        )?;
        if conn.last_insert_rowid() % 200 == 0 {
            Self::prune_history(&conn)?;
        }
        Ok(())
    }

    /// Estadisticas de las ultimas escuchas para el motor de recomendaciones.
    pub fn listening_stats(&self, limit: usize) -> Result<ListeningStats> {
        let conn = self.reader.lock_safe();
        let mut stmt = conn.prepare(
            "SELECT youtube_id, artista, reproducido_en, fraccion, segundos
             FROM historial_escucha ORDER BY id DESC LIMIT ?1;",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, f64>(3)?,
                r.get::<_, f64>(4)?,
            ))
        })?;
        let mut stats = ListeningStats::default();
        for row in rows {
            let (id, artista, ts, fraccion, segundos) = row?;
            stats.add(&id, &artista, ts, fraccion, segundos);
        }
        Ok(stats)
    }

    pub fn recommender_settings_path(&self) -> PathBuf {
        self.db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("recomendaciones.json")
    }

    /// Suelta las paginas de SQLite en cache que no estan en uso.
    pub fn release_memory(&self) {
        for conn in [&self.conn, &self.reader] {
            let _ = conn.lock_safe().execute_batch("PRAGMA shrink_memory;");
        }
    }

    pub fn preferences_path(&self) -> PathBuf {
        self.db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("preferencias.json")
    }

    pub fn home_feed_path(&self) -> PathBuf {
        self.db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("inicio.json")
    }

    pub fn session_cache_path(&self) -> PathBuf {
        self.db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("session_cache.json")
    }

    /// Prepara la escritura de `state` y devuelve la tarea que la realiza, para
    /// ejecutarla en cualquier hilo. La secuencia se fija aqui: si una tarea
    /// mas nueva ya escribio, la vieja se descarta y nunca pisa la sesion.
    pub fn session_writer(&self, state: SessionState) -> impl FnOnce() + Send + 'static {
        let seq = self.session_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let path = self.session_cache_path();
        let written = self.session_written.clone();
        move || {
            let mut last = written.lock_safe();
            if seq <= *last {
                return;
            }
            *last = seq;
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let tmp = path.with_file_name(".session_cache.json.tmp");
            if let Ok(encoded) = serde_json::to_string(&state) {
                if fs::write(&tmp, encoded).is_ok() {
                    let _ = fs::rename(&tmp, &path);
                } else {
                    let _ = fs::remove_file(&tmp);
                }
            }
        }
    }

    pub fn load_session_state(&self) -> Option<SessionState> {
        let path = self.session_cache_path();
        let raw = fs::read_to_string(path).ok()?;
        serde_json::from_str(&raw).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sqlite_schema_and_crud() {
        let tmp = std::env::temp_dir().join(format!("freeplay_test_{}.db", std::process::id()));
        let _ = fs::remove_file(tmp.with_extension("db-wal"));
        let _ = fs::remove_file(tmp.with_extension("db-shm"));
        let _ = fs::remove_file(&tmp);
        let db = MusicDatabase::new(tmp.clone()).unwrap();

        let bad = Track::new(
            "abc12345678",
            "Bad",
            "Chan",
            100,
            "https://rr1---sn.googlevideo.com/videoplayback",
        );
        assert!(db.upsert_song(&bad).is_err());

        let tr = Track::new(
            "abc12345678",
            "Test Song",
            "Test Artist",
            210,
            "https://www.youtube.com/watch?v=abc12345678",
        );
        let saved = db.upsert_song(&tr).unwrap();
        assert!(saved.id.is_some());

        let pl = db.create_playlist("Favoritas").unwrap();
        assert!(db.add_song_to_playlist(pl.id, &saved).unwrap());
        assert_eq!(db.get_playlist_songs(pl.id, "").unwrap().len(), 1);
        let hits = |q: &str| db.search_playlist_by_title(pl.id, q).unwrap().len();
        assert_eq!(hits(""), 1);
        assert_eq!(hits("  SÓNG "), 1);
        // Solo mira el titulo, no el artista, y `%` no es un comodin.
        assert_eq!(hits("artist"), 0);
        assert_eq!(hits("%"), 0);

        assert!(db.ids_with_lyrics(["abc12345678"]).unwrap().is_empty());
        db.save_song_lyrics("abc12345678", "[00:01.00] hola")
            .unwrap();
        // Fuera de la biblioteca tambien se recuerda, incluso que no tiene letra.
        db.save_song_lyrics("radio123456", "").unwrap();
        assert!(db.lyrics_known_missing("radio123456").unwrap());
        assert_eq!(db.get_song_lyrics("radio123456").unwrap(), None);
        db.save_song_lyrics("radio123456", "[00:01.00] radio")
            .unwrap();
        assert!(!db.lyrics_known_missing("radio123456").unwrap());
        assert_eq!(
            db.get_song_lyrics("radio123456").unwrap().as_deref(),
            Some("[00:01.00] radio")
        );
        db.clear_song_lyrics("radio123456").unwrap();
        assert_eq!(db.get_song_lyrics("radio123456").unwrap(), None);
        let with = db.ids_with_lyrics(["abc12345678", "zzz99999999"]).unwrap();
        assert_eq!(with.len(), 1);
        assert!(with.contains("abc12345678"));

        db.set_song_cover("abc12345678", Some("/tmp/cover.jpg"))
            .unwrap();
        db.set_playlist_cover(pl.id, Some("/tmp/pl.jpg")).unwrap();
        let covers = db.custom_song_covers().unwrap();
        assert_eq!(
            covers.get("abc12345678").map(String::as_str),
            Some("/tmp/cover.jpg")
        );
        let pl2 = db.get_playlist(pl.id).unwrap().unwrap();
        assert_eq!(pl2.cover_path.as_deref(), Some("/tmp/pl.jpg"));
        assert!(!pl2.pinned);

        // Renombrar, fijar y ordenar playlists
        let pl_b = db.create_playlist("Zeta").unwrap();
        assert_eq!(
            db.rename_playlist(pl.id, "  Mis Favoritas  ").unwrap(),
            "Mis Favoritas"
        );
        assert!(db.rename_playlist(pl.id, "   ").is_err());
        db.set_playlist_pinned(pl_b.id, true).unwrap();
        let listed = db.list_playlists().unwrap();
        assert_eq!(listed[0].id, pl_b.id);
        assert!(listed[0].pinned);
        assert_eq!(listed[1].nombre, "Mis Favoritas");

        // Reordenar y quitar canciones en un solo paso
        let ids: Vec<i64> = ["aaa11111111", "bbb22222222", "ccc33333333"]
            .iter()
            .map(|vid| {
                let t = Track::new(
                    *vid,
                    *vid,
                    "Artista",
                    100,
                    format!("https://www.youtube.com/watch?v={vid}"),
                );
                let saved = db.upsert_song(&t).unwrap();
                db.add_song_to_playlist(pl.id, &saved).unwrap();
                saved.id.unwrap()
            })
            .collect();
        let order_of = |db: &MusicDatabase| -> Vec<String> {
            db.get_playlist_songs(pl.id, "")
                .unwrap()
                .into_iter()
                .map(|t| t.youtube_id)
                .collect()
        };

        // Por defecto, las agregadas mas recientemente van primero; las del
        // mismo instante conservan el orden en que se agregaron
        assert_eq!(
            db.get_playlist(pl.id).unwrap().unwrap().orden,
            PlaylistSort::Recent
        );
        {
            let conn = db.conn.lock_safe();
            conn.execute(
                "UPDATE playlist_canciones SET agregada_en = '2020-01-01 00:00:00' WHERE playlist_id = ?1 AND cancion_id = ?2;",
                params![pl.id, saved.id.unwrap()],
            )
            .unwrap();
            conn.execute(
                "UPDATE playlist_canciones SET agregada_en = '2030-01-01 00:00:00' WHERE playlist_id = ?1 AND cancion_id = ?2;",
                params![pl.id, ids[1]],
            )
            .unwrap();
        }
        assert_eq!(
            order_of(&db),
            ["bbb22222222", "aaa11111111", "ccc33333333", "abc12345678"]
        );
        db.set_playlist_sort(pl.id, PlaylistSort::Oldest).unwrap();
        assert_eq!(
            order_of(&db),
            ["abc12345678", "aaa11111111", "ccc33333333", "bbb22222222"]
        );
        db.set_playlist_sort(pl.id, PlaylistSort::Title).unwrap();
        assert_eq!(
            order_of(&db),
            ["aaa11111111", "bbb22222222", "ccc33333333", "abc12345678"]
        );
        db.set_playlist_sort(pl.id, PlaylistSort::Artist).unwrap();
        assert_eq!(
            order_of(&db),
            ["aaa11111111", "bbb22222222", "ccc33333333", "abc12345678"]
        );

        db.set_playlist_sort(pl.id, PlaylistSort::Custom).unwrap();
        assert_eq!(
            db.get_playlist(pl.id).unwrap().unwrap().orden,
            PlaylistSort::Custom
        );
        db.set_playlist_order(pl.id, &[ids[2], saved.id.unwrap(), ids[0]])
            .unwrap();
        assert_eq!(order_of(&db), ["ccc33333333", "abc12345678", "aaa11111111"]);

        // Busqueda insensible a tildes y con comodines literales
        let acento = Track::new(
            "ddd44444444",
            "Canción de Prueba",
            "Árbol",
            100,
            "https://www.youtube.com/watch?v=ddd44444444",
        );
        db.upsert_song(&acento).unwrap();
        assert_eq!(db.get_all_songs("cancion").unwrap().len(), 1);
        assert_eq!(db.get_all_songs("ARBOL").unwrap().len(), 1);
        assert_eq!(db.get_all_songs("%").unwrap().len(), 0);
        assert_eq!(db.get_all_songs("_").unwrap().len(), 0);

        // Los marcadores no pisan metadatos reales
        let placeholder = Track::new(
            "ddd44444444",
            "Sin titulo",
            "Desconocido",
            0,
            "https://www.youtube.com/watch?v=ddd44444444",
        );
        let kept = db.upsert_song(&placeholder).unwrap();
        assert_eq!(kept.titulo, "Canción de Prueba");
        assert_eq!(kept.canal, "Árbol");

        // Primera cancion de cada playlist
        let firsts = db.playlist_first_tracks().unwrap();
        assert_eq!(
            firsts.get(&pl.id).map(|t| t.youtube_id.as_str()),
            Some("ccc33333333")
        );
        assert!(!firsts.contains_key(&pl_b.id));

        // Lote: omite repetidas e invalidas, y la lectura ve lo recien escrito.
        let nueva = Track::new(
            "lote1234567",
            "Lote",
            "Canal",
            10,
            "https://www.youtube.com/watch?v=lote1234567",
        );
        db.set_playlist_offline(pl_b.id, true).unwrap();
        assert_eq!(
            db.add_songs_to_playlist(pl_b.id, &[nueva.clone(), bad.clone(), nueva])
                .unwrap(),
            1
        );
        assert_eq!(db.get_playlist_songs(pl_b.id, "").unwrap().len(), 1);
        assert!(!db.get_playlist(pl_b.id).unwrap().unwrap().offline);
        let all = db.get_all_songs("").unwrap();
        let recent = db.recent_songs(2).unwrap();
        assert_eq!(
            recent.iter().map(|t| t.id).collect::<Vec<_>>(),
            all.iter().take(2).map(|t| t.id).collect::<Vec<_>>()
        );

        db.delete_playlist(pl_b.id).unwrap();
        assert!(db.get_playlist(pl_b.id).unwrap().is_none());

        drop(db);
        // Reabrir no debe fallar: la migracion es idempotente.
        let db = MusicDatabase::new(tmp.clone()).unwrap();
        assert_eq!(
            db.get_song_by_youtube_id("abc12345678")
                .unwrap()
                .unwrap()
                .cover_path
                .as_deref(),
            Some("/tmp/cover.jpg")
        );

        let _ = fs::remove_file(&tmp);
    }
}

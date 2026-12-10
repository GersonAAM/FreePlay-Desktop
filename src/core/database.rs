use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::core::recommender::ListeningStats;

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
    pub eq_gains: Vec<i32>,
    #[serde(default)]
    pub eq_preset: String,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub origin_playlist_id: Option<i64>,
    #[serde(default)]
    pub origin_playlist_name: String,
    #[serde(default)]
    pub last_search_query: String,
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
        }
    }

    pub fn into_track(self) -> Option<(Track, String)> {
        let vid = self.y.trim().to_string();
        let re = Regex::new(r"^[A-Za-z0-9_-]{11}$").ok()?;
        if !re.is_match(&vid) {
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
        let default_path = default_db_path();
        if db_path == default_path && !db_path.exists() {
            let legacy_local = PathBuf::from("musica.db");
            if legacy_local.is_file() {
                let _ = fs::copy(&legacy_local, &db_path);
            }
        }

        let conn = Connection::open(&db_path)
            .with_context(|| format!("No se pudo abrir SQLite en {}", db_path.display()))?;
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")?;
        let db = Self {
            db_path,
            conn: Arc::new(Mutex::new(conn)),
        };
        db.init_db()?;
        Ok(db)
    }

    fn init_db(&self) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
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
                creada_en DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
            );

            CREATE TABLE IF NOT EXISTS playlist_canciones (
                playlist_id INTEGER NOT NULL,
                cancion_id INTEGER NOT NULL,
                posicion INTEGER NOT NULL,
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
            conn.execute("ALTER TABLE canciones ADD COLUMN ruta_local TEXT DEFAULT NULL;", [])?;
        }
        if !song_cols.contains("letra_lrc") {
            conn.execute("ALTER TABLE canciones ADD COLUMN letra_lrc TEXT DEFAULT NULL;", [])?;
        }
        if !song_cols.contains("cover_path") {
            Self::add_column_if_missing(&conn, "canciones", "cover_path TEXT DEFAULT NULL")?;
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
            Self::add_column_if_missing(&conn, "playlists", "cover_path TEXT DEFAULT NULL")?;
        }
        if !pl_cols.contains("pinned") {
            Self::add_column_if_missing(&conn, "playlists", "pinned INTEGER NOT NULL DEFAULT 0")?;
        }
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
        })
    }

    pub fn upsert_song(&self, track: &Track) -> Result<Track> {
        Self::validate_permanent_url(&track.url_permanente)?;
        let titulo = {
            let t = track.titulo.trim();
            if t.is_empty() { "Sin titulo" } else { t }
        };
        let canal = {
            let c = track.canal.trim();
            if c.is_empty() { "Desconocido" } else { c }
        };

        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            r#"
            INSERT INTO canciones (
                youtube_id, titulo, canal, duracion, url_permanente, ruta_local, letra_lrc
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            ON CONFLICT(youtube_id) DO UPDATE SET
                titulo = excluded.titulo,
                canal = excluded.canal,
                duracion = CASE
                    WHEN excluded.duracion > 0 THEN excluded.duracion
                    ELSE canciones.duracion
                END,
                url_permanente = excluded.url_permanente,
                ruta_local = COALESCE(excluded.ruta_local, canciones.ruta_local),
                letra_lrc = COALESCE(excluded.letra_lrc, canciones.letra_lrc);
            "#,
            params![
                track.youtube_id,
                titulo,
                canal,
                track.duracion as i64,
                track.url_permanente,
                track.ruta_local,
                track.letra_lrc,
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
        let conn = self.conn.lock().expect("db mutex poisoned");
        let row = conn
            .query_row(
                "SELECT * FROM canciones WHERE youtube_id = ?1;",
                params![youtube_id],
                Self::row_to_track,
            )
            .optional()?;
        Ok(row)
    }

    pub fn get_song_lyrics(&self, youtube_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let res = conn
            .query_row(
                "SELECT letra_lrc FROM canciones WHERE youtube_id = ?1;",
                params![youtube_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .filter(|s| !s.is_empty());
        Ok(res)
    }

    pub fn save_song_lyrics_if_exists(&self, youtube_id: &str, raw_lrc: &str) -> Result<()> {
        if raw_lrc.trim().is_empty() {
            return Ok(());
        }
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE canciones SET letra_lrc = ?1 WHERE youtube_id = ?2;",
            params![raw_lrc, youtube_id],
        )?;
        Ok(())
    }

    pub fn clear_song_lyrics(&self, youtube_id: &str) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE canciones SET letra_lrc = NULL WHERE youtube_id = ?1;",
            params![youtube_id],
        )?;
        Ok(())
    }

    pub fn set_song_local_path(&self, youtube_id: &str, ruta_local: Option<&str>) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE canciones SET ruta_local = ?1 WHERE youtube_id = ?2;",
            params![ruta_local, youtube_id],
        )?;
        Ok(())
    }

    pub fn hydrate_local_paths(&self, tracks: &mut [Track]) -> Result<()> {
        let ids: Vec<String> = tracks
            .iter()
            .filter(|t| t.ruta_local.is_none())
            .map(|t| t.youtube_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if ids.is_empty() {
            return Ok(());
        }

        let placeholders = vec!["?"; ids.len()].join(",");
        let sql = format!(
            "SELECT youtube_id, ruta_local FROM canciones WHERE youtube_id IN ({placeholders}) AND ruta_local IS NOT NULL;"
        );
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(&sql)?;
        let params_refs: Vec<&dyn rusqlite::ToSql> =
            ids.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        let mut local_map: HashMap<String, String> = HashMap::new();
        let rows = stmt.query_map(params_refs.as_slice(), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        for row in rows {
            let (vid, path_opt) = row?;
            if let Some(p) = path_opt {
                if !p.is_empty() && Path::new(&p).is_file() {
                    local_map.insert(vid, p);
                }
            }
        }
        for track in tracks.iter_mut() {
            if track.ruta_local.is_none() {
                if let Some(hit) = local_map.get(&track.youtube_id) {
                    track.ruta_local = Some(hit.clone());
                }
            }
        }
        Ok(())
    }

    fn sync_playlist_offline_flag(conn: &Connection, playlist_id: i64) -> Result<()> {
        let mut stmt = conn.prepare(
            r#"
            SELECT c.ruta_local
            FROM playlist_canciones pc
            JOIN canciones c ON c.id = pc.cancion_id
            WHERE pc.playlist_id = ?1;
            "#,
        )?;
        let paths: Vec<Option<String>> = stmt
            .query_map(params![playlist_id], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let is_offline = !paths.is_empty()
            && paths.iter().all(|p| {
                p.as_deref()
                    .map(|s| !s.is_empty() && Path::new(s).is_file())
                    .unwrap_or(false)
            });
        conn.execute(
            "UPDATE playlists SET offline = ?1 WHERE id = ?2;",
            params![if is_offline { 1 } else { 0 }, playlist_id],
        )?;
        Ok(())
    }

    pub fn get_all_songs(&self, search_query: &str) -> Result<Vec<Track>> {
        let query = search_query.trim();
        let conn = self.conn.lock().expect("db mutex poisoned");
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
            let pattern = format!("%{query}%");
            let sql = format!(
                "SELECT {SONG_LIST_COLS} FROM canciones WHERE titulo LIKE ?1 COLLATE NOCASE OR canal LIKE ?2 COLLATE NOCASE ORDER BY agregado_en DESC, id DESC;"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![pattern, pattern], Self::row_to_track)?;
            for row in rows {
                tracks.push(row?);
            }
        }
        Ok(tracks)
    }

    pub fn delete_song(&self, song_id: i64) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let affected: Vec<i64> = {
            let mut stmt = conn.prepare(
                "SELECT playlist_id FROM playlist_canciones WHERE cancion_id = ?1;",
            )?;
            let rows = stmt
                .query_map(params![song_id], |r| r.get(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            rows
        };
        conn.execute("DELETE FROM canciones WHERE id = ?1;", params![song_id])?;
        for pl_id in affected {
            Self::sync_playlist_offline_flag(&conn, pl_id)?;
        }
        Ok(())
    }

    pub fn create_playlist(&self, nombre: &str) -> Result<Playlist> {
        let clean = nombre.trim();
        if clean.is_empty() {
            bail!("El nombre de la playlist no puede estar vacio.");
        }
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute("INSERT INTO playlists (nombre) VALUES (?1);", params![clean])?;
        let id = conn.last_insert_rowid();
        let pl = conn.query_row(
            "SELECT id, nombre, offline, pinned, creada_en, cover_path FROM playlists WHERE id = ?1;",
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
                })
            },
        )?;
        Ok(pl)
    }

    pub fn get_playlist(&self, playlist_id: i64) -> Result<Option<Playlist>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let pl = conn
            .query_row(
                r#"
                SELECT p.id, p.nombre, p.offline, p.pinned, p.creada_en, p.cover_path,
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
                    })
                },
            )
            .optional()?;
        Ok(pl)
    }

    pub fn set_playlist_offline(&self, playlist_id: i64, offline: bool) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE playlists SET offline = ?1 WHERE id = ?2;",
            params![if offline { 1 } else { 0 }, playlist_id],
        )?;
        Ok(())
    }

    pub fn set_playlist_pinned(&self, playlist_id: i64, pinned: bool) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE playlists SET pinned = ?1 WHERE id = ?2;",
            params![if pinned { 1 } else { 0 }, playlist_id],
        )?;
        Ok(())
    }

    pub fn rename_playlist(&self, playlist_id: i64, new_name: &str) -> Result<String> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            bail!("El nombre de la playlist no puede estar vacio");
        }
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE playlists SET nombre = ?1 WHERE id = ?2;",
            params![trimmed, playlist_id],
        )?;
        Ok(trimmed.to_string())
    }

    pub fn delete_playlist(&self, playlist_id: i64) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute("DELETE FROM playlists WHERE id = ?1;", params![playlist_id])?;
        Ok(())
    }

    pub fn list_playlists(&self) -> Result<Vec<Playlist>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut stmt = conn.prepare(
            r#"
            SELECT p.id, p.nombre, p.offline, p.pinned, p.creada_en, p.cover_path,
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
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn add_song_to_playlist(&self, playlist_id: i64, track: &Track) -> Result<bool> {
        let saved = self.upsert_song(track)?;
        let saved_id = saved.id.context("La cancion guardada no tiene id")?;
        let conn = self.conn.lock().expect("db mutex poisoned");
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM playlist_canciones WHERE playlist_id = ?1 AND cancion_id = ?2;",
                params![playlist_id, saved_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Ok(false);
        }

        let next_pos: i64 = conn.query_row(
            "SELECT COALESCE(MAX(posicion), 0) + 1 FROM playlist_canciones WHERE playlist_id = ?1;",
            params![playlist_id],
            |r| r.get(0),
        )?;
        conn.execute(
            "INSERT INTO playlist_canciones (playlist_id, cancion_id, posicion) VALUES (?1, ?2, ?3);",
            params![playlist_id, saved_id, next_pos],
        )?;
        if !saved.tiene_archivo_local() {
            conn.execute(
                "UPDATE playlists SET offline = 0 WHERE id = ?1;",
                params![playlist_id],
            )?;
        }
        Ok(true)
    }

    pub fn remove_song_from_playlist(&self, playlist_id: i64, song_id: i64) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "DELETE FROM playlist_canciones WHERE playlist_id = ?1 AND cancion_id = ?2;",
            params![playlist_id, song_id],
        )?;
        Self::sync_playlist_offline_flag(&conn, playlist_id)?;
        Ok(())
    }

    /// Guarda el orden completo de una playlist. Las canciones que no aparezcan
    /// en `song_ids` se quitan de ella.
    pub fn set_playlist_order(&self, playlist_id: i64, song_ids: &[i64]) -> Result<()> {
        let mut conn = self.conn.lock().expect("db mutex poisoned");
        let tx = conn.transaction()?;
        let current: Vec<i64> = {
            let mut stmt = tx.prepare("SELECT cancion_id FROM playlist_canciones WHERE playlist_id = ?1;")?;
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
        Self::sync_playlist_offline_flag(&tx, playlist_id)?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_playlist_songs(&self, playlist_id: i64, search_query: &str) -> Result<Vec<Track>> {
        let query = search_query.trim();
        let conn = self.conn.lock().expect("db mutex poisoned");
        let mut out = Vec::new();
        if query.is_empty() {
            let sql = format!(
                "SELECT {PLAYLIST_SONG_COLS} FROM playlist_canciones pc JOIN canciones c ON c.id = pc.cancion_id WHERE pc.playlist_id = ?1 ORDER BY pc.posicion ASC;"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![playlist_id], Self::row_to_track)?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let pattern = format!("%{query}%");
            let sql = format!(
                "SELECT {PLAYLIST_SONG_COLS} FROM playlist_canciones pc JOIN canciones c ON c.id = pc.cancion_id WHERE pc.playlist_id = ?1 AND (c.titulo LIKE ?2 COLLATE NOCASE OR c.canal LIKE ?3 COLLATE NOCASE) ORDER BY pc.posicion ASC;"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![playlist_id, pattern, pattern], Self::row_to_track)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    pub fn set_song_cover(&self, youtube_id: &str, cover_path: Option<&str>) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE canciones SET cover_path = ?1 WHERE youtube_id = ?2;",
            params![cover_path, youtube_id],
        )?;
        Ok(())
    }

    pub fn set_playlist_cover(&self, playlist_id: i64, cover_path: Option<&str>) -> Result<()> {
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "UPDATE playlists SET cover_path = ?1 WHERE id = ?2;",
            params![cover_path, playlist_id],
        )?;
        Ok(())
    }

    /// Mapa `youtube_id -> cover_path` de las canciones con portada personalizada.
    pub fn custom_song_covers(&self) -> Result<HashMap<String, String>> {
        let conn = self.conn.lock().expect("db mutex poisoned");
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
        let conn = self.conn.lock().expect("db mutex poisoned");
        let sql = format!(
            "SELECT {SONG_LIST_COLS} FROM canciones WHERE ruta_local IS NOT NULL AND ruta_local <> '' ORDER BY titulo COLLATE NOCASE ASC;"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], Self::row_to_track)?;
        let mut out = Vec::new();
        for row in rows {
            let tr = row?;
            if tr.tiene_archivo_local() {
                out.push(tr);
            }
        }
        Ok(out)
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
        let conn = self.conn.lock().expect("db mutex poisoned");
        conn.execute(
            "INSERT INTO historial_escucha (youtube_id, artista, reproducido_en, fraccion, segundos)
             VALUES (?1, ?2, ?3, ?4, ?5);",
            params![youtube_id, artista, reproducido_en, fraccion, segundos],
        )?;
        Ok(())
    }

    /// Estadisticas de las ultimas escuchas para el motor de recomendaciones.
    pub fn listening_stats(&self, limit: usize) -> Result<ListeningStats> {
        let conn = self.conn.lock().expect("db mutex poisoned");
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

    pub fn session_cache_path(&self) -> PathBuf {
        self.db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("session_cache.json")
    }

    pub fn save_session_state(&self, state: &SessionState) {
        let path = self.session_cache_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = path.with_file_name(".session_cache.json.tmp");
        if let Ok(encoded) = serde_json::to_string(state) {
            if fs::write(&tmp, encoded).is_ok() {
                let _ = fs::rename(&tmp, &path);
            } else {
                let _ = fs::remove_file(&tmp);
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

        db.set_song_cover("abc12345678", Some("/tmp/cover.jpg")).unwrap();
        db.set_playlist_cover(pl.id, Some("/tmp/pl.jpg")).unwrap();
        let covers = db.custom_song_covers().unwrap();
        assert_eq!(covers.get("abc12345678").map(String::as_str), Some("/tmp/cover.jpg"));
        let pl2 = db.get_playlist(pl.id).unwrap().unwrap();
        assert_eq!(pl2.cover_path.as_deref(), Some("/tmp/pl.jpg"));
        assert!(!pl2.pinned);

        // Renombrar, fijar y ordenar playlists
        let pl_b = db.create_playlist("Zeta").unwrap();
        assert_eq!(db.rename_playlist(pl.id, "  Mis Favoritas  ").unwrap(), "Mis Favoritas");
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
                let t = Track::new(*vid, *vid, "Artista", 100, format!("https://www.youtube.com/watch?v={vid}"));
                let saved = db.upsert_song(&t).unwrap();
                db.add_song_to_playlist(pl.id, &saved).unwrap();
                saved.id.unwrap()
            })
            .collect();
        db.set_playlist_order(pl.id, &[ids[2], saved.id.unwrap(), ids[0]]).unwrap();
        let order: Vec<String> = db
            .get_playlist_songs(pl.id, "")
            .unwrap()
            .into_iter()
            .map(|t| t.youtube_id)
            .collect();
        assert_eq!(order, ["ccc33333333", "abc12345678", "aaa11111111"]);

        db.delete_playlist(pl_b.id).unwrap();
        assert!(db.get_playlist(pl_b.id).unwrap().is_none());

        drop(db);
        // Reabrir no debe fallar: la migracion es idempotente.
        let db = MusicDatabase::new(tmp.clone()).unwrap();
        assert_eq!(
            db.get_song_by_youtube_id("abc12345678").unwrap().unwrap().cover_path.as_deref(),
            Some("/tmp/cover.jpg")
        );

        let _ = fs::remove_file(&tmp);
    }
}

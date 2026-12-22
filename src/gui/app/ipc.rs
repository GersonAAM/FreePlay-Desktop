//! Control remoto local en Unix: instancia unica y socket IPC con un protocolo
//! JSON sencillo (una peticion por conexion, una respuesta por linea).
//!
//! Comandos: `ping`, `status`, `raise`, `search`, `play`, `enqueue`,
//! `playlist`, `pause`, `resume`, `toggle`, `next`, `prev`, `shuffle`, `loop`,
//! `eq`, `volume`, `duck`, `set_mode`, `save_current` y `quit`. Todas las
//! respuestas llevan `ok` y, si algo falla, `error`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc as std_mpsc;

use rand::seq::SliceRandom;
use serde_json::{json, Value};

use super::*;
use crate::core::library_match::{find_in_library, LibraryMatch, MatchKind};
use crate::core::text::fold;

/// Version del protocolo que anuncia `ping`.
const PROTOCOL_VERSION: i64 = 2;
/// Espera maxima de una respuesta de la interfaz (incluye buscar en YouTube).
const REPLY_TIMEOUT: Duration = Duration::from_secs(20);
/// Volumen relativo mientras otra app pide atenuar la musica (`duck`).
const DUCK_RATIO: i32 = 30;

/// Volumen atenuado: `ratio`% del actual, sin bajar de 2 ni subir nunca.
fn duck_level(volume: i32, ratio: i32) -> i32 {
    (volume * ratio / 100).max(2).min(volume)
}
/// Espera maxima para comprobar que hay internet antes de buscar fuera.
const ONLINE_CHECK_TIMEOUT: Duration = Duration::from_millis(1500);
/// Resultados que se piden a YouTube para elegir la mejor coincidencia.
const PLAY_CANDIDATES: usize = 8;

pub(super) type IpcReply = std_mpsc::Sender<Value>;

/// Ruta del socket: la indicada, `FREEPLAY_IPC_SOCKET` o
/// `$XDG_RUNTIME_DIR/freeplay-desktop.sock`.
pub fn socket_path(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(p) = explicit {
        return p;
    }
    if let Some(p) = std::env::var_os("FREEPLAY_IPC_SOCKET") {
        return PathBuf::from(p);
    }
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) => PathBuf::from(dir).join("freeplay-desktop.sock"),
        None => {
            let user = std::env::var("USER").unwrap_or_default();
            std::env::temp_dir().join(format!("freeplay-desktop-{user}.sock"))
        }
    }
}

fn request(path: &Path, req: &Value, timeout: Duration) -> Option<Value> {
    let mut stream = UnixStream::connect(path).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .ok()?;
    let mut line = serde_json::to_vec(req).ok()?;
    line.push(b'\n');
    stream.write_all(&line).ok()?;
    let mut resp = String::new();
    BufReader::new(stream).read_line(&mut resp).ok()?;
    serde_json::from_str(resp.trim()).ok()
}

/// Si ya hay una instancia escuchando, le pasa la busqueda (o la trae al
/// frente) y devuelve `true`: esta instancia no debe abrir otra ventana.
pub fn forward_to_running(path: &Path, query: Option<&str>) -> bool {
    let req = match query {
        Some(q) => json!({"cmd": "search", "query": q}),
        None => json!({"cmd": "raise"}),
    };
    request(path, &req, Duration::from_secs(3)).is_some()
}

/// Escucha en `path` en un hilo propio. Un socket que queda de una ejecucion
/// anterior se reemplaza (la instancia viva ya se descarto al arrancar).
pub(super) fn start_server(path: &Path, tx: EventTx) -> bool {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::remove_file(path);
    let listener = match UnixListener::bind(path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!(
                "No se pudo abrir el socket de control {}: {e}",
                path.display()
            );
            return false;
        }
    };
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    std::thread::Builder::new()
        .name("freeplay-ipc".into())
        .spawn(move || {
            for conn in listener.incoming().flatten() {
                let tx = tx.clone();
                let _ = std::thread::Builder::new()
                    .name("freeplay-ipc-client".into())
                    .spawn(move || serve(conn, &tx));
            }
        })
        .is_ok()
}

fn serve(conn: UnixStream, tx: &EventTx) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(3)));
    let Ok(mut writer) = conn.try_clone() else {
        return;
    };
    let mut line = String::new();
    if BufReader::new(conn).read_line(&mut line).is_err() {
        return;
    }
    let resp = match serde_json::from_str::<Value>(line.trim()) {
        Err(e) => fail(format!("JSON invalido: {e}")),
        // Se responde aqui mismo: sirve para saber si la app ya esta lista.
        Ok(req) if req["cmd"] == "ping" => {
            json!({"ok": true, "version": PROTOCOL_VERSION, "app": "freeplay-desktop"})
        }
        Ok(req) => {
            let (reply_tx, reply_rx) = std_mpsc::channel();
            if tx
                .send(GuiEvent::Ipc {
                    req,
                    reply: reply_tx,
                })
                .is_err()
            {
                fail("la interfaz se cerro")
            } else {
                reply_rx
                    .recv_timeout(REPLY_TIMEOUT)
                    .unwrap_or_else(|_| fail("la interfaz no respondio a tiempo"))
            }
        }
    };
    let mut out = serde_json::to_vec(&resp).unwrap_or_default();
    out.push(b'\n');
    let _ = writer.write_all(&out);
}

fn ok() -> Value {
    json!({"ok": true})
}

fn fail(msg: impl Into<String>) -> Value {
    json!({"ok": false, "error": msg.into()})
}

/// Fallo por falta de conexion: `code` permite distinguirlo sin leer el texto.
fn fail_offline(query: &str) -> Value {
    json!({
        "ok": false,
        "code": "offline",
        "error": format!("Sin conexión a internet y '{query}' no está en la biblioteca offline"),
    })
}

/// Canciones con las que responder desde la biblioteca, o `None` si hay que
/// buscar fuera. Con internet valen todas las guardadas (primero las
/// descargadas); sin internet, solo las descargadas.
fn library_tracks(
    songs: &[Track],
    offline: &[Track],
    query: &str,
    online: bool,
) -> Option<LibraryMatch> {
    if let Some(found) = find_in_library(offline, query) {
        return Some(found);
    }
    online.then(|| find_in_library(songs, query)).flatten()
}

/// Comprueba en poco tiempo si se puede llegar a YouTube. Se hace antes de
/// lanzar yt-dlp, que sin red tarda y devuelve un error tecnico.
async fn internet_reachable() -> bool {
    if net::is_offline() {
        return false;
    }
    let probe = tokio::task::spawn_blocking(|| {
        use std::net::{TcpStream, ToSocketAddrs};
        ("www.youtube.com", 443)
            .to_socket_addrs()
            .is_ok_and(|mut addrs| {
                addrs.any(|a| TcpStream::connect_timeout(&a, Duration::from_millis(700)).is_ok())
            })
    });
    matches!(
        tokio::time::timeout(ONLINE_CHECK_TIMEOUT, probe).await,
        Ok(Ok(true))
    )
}

/// Palabras de relleno que no forman parte del nombre de una playlist.
const PLAYLIST_FILLER: &[&str] = &[
    "pon",
    "ponme",
    "reproduce",
    "mi",
    "mis",
    "la",
    "las",
    "el",
    "de",
    "en",
    "playlist",
    "lista",
    "canciones",
    "musica",
    "freeplay",
];

/// Puntuacion de una playlist para una peticion hablada (0 = no coincide).
fn playlist_score(name: &str, query: &str) -> u8 {
    let name = fold(name);
    let words: Vec<&str> = query
        .split_whitespace()
        .filter(|w| !PLAYLIST_FILLER.contains(w))
        .collect();
    let q = words.join(" ");
    let english = |s: &str| s.contains("english") || s.contains("ingles");
    let favs = |s: &str| s.contains("favorit") || s.contains("favourite") || s.contains("favorite");
    if q.is_empty() {
        return 0;
    }
    if name == q {
        return 4;
    }
    if (english(&q) && english(&name)) || (favs(&q) && favs(&name)) {
        return 3;
    }
    if name.contains(&q) || q.contains(&name) {
        return 2;
    }
    u8::from(strsim::jaro_winkler(&name, &q) >= 0.88)
}

impl FreePlayGui {
    pub(super) fn handle_ipc(&mut self, req: Value, reply: IpcReply) {
        let cmd = req["cmd"].as_str().unwrap_or("").to_string();
        let text = |key: &str| req[key].as_str().unwrap_or("").trim().to_string();
        let resp = match cmd.as_str() {
            "status" => self.ipc_status(),
            "raise" | "show" => {
                self.leave_mini_player();
                self.show_window();
                ok()
            }
            "search" => {
                let q = text("query");
                if !q.is_empty() {
                    self.leave_mini_player();
                    self.search_input = q.clone();
                    self.trigger_youtube_search(q);
                }
                self.show_window();
                ok()
            }
            "play" | "enqueue" => {
                // "Pon <nombre exacto de una playlist guardada>" es esa playlist
                let q = text("query");
                let is_playlist = cmd == "play"
                    && text("source") != "online"
                    && self.playlists.iter().any(|pl| {
                        pl.total_canciones > 0 && playlist_score(&pl.nombre, &fold(&q)) == 4
                    });
                if is_playlist {
                    if let Some(resp) = self.ipc_playlist(&q, &text("mode")) {
                        let _ = reply.send(resp);
                        return;
                    }
                }
                // `source: "online"`: pidio expresamente buscar en internet
                let online_only = text("source") == "online";
                self.ipc_search_and_play(
                    text("query"),
                    cmd == "enqueue",
                    text("mode"),
                    online_only,
                    reply,
                );
                return;
            }
            "playlist" => {
                let q = text("query");
                if let Some(resp) = self.ipc_playlist(&q, &text("mode")) {
                    resp
                } else if req["fallback_to_song"].as_bool().unwrap_or(false) {
                    self.ipc_search_and_play(q, false, text("mode"), false, reply);
                    return;
                } else {
                    fail(format!("No encontré la playlist '{q}'"))
                }
            }
            "pause" => {
                let st = self.player.get_status();
                if st.current_track.is_none() {
                    fail("No hay música sonando")
                } else {
                    if !st.is_paused {
                        self.player.toggle_pause();
                    }
                    ok()
                }
            }
            "resume" => {
                let st = self.player.get_status();
                if st.current_track.is_none() {
                    fail("No hay música para reanudar")
                } else {
                    if st.is_paused || self.player.has_pending_resume() {
                        self.toggle_pause_or_resume();
                    }
                    ok()
                }
            }
            "toggle" => {
                self.toggle_pause_or_resume();
                ok()
            }
            "next" | "prev" => {
                if self.player.current_track().is_none() {
                    fail("No hay música sonando")
                } else {
                    if cmd == "next" {
                        self.next_track();
                    } else {
                        self.prev_track();
                    }
                    let track = self
                        .player
                        .current_track()
                        .map(|t| t.titulo)
                        .unwrap_or_default();
                    json!({"ok": true, "track": track})
                }
            }
            "shuffle" => {
                self.toggle_shuffle();
                json!({"ok": true, "enabled": self.player.get_status().shuffle})
            }
            "loop" => {
                let wanted = match fold(&text("mode")).as_str() {
                    "off" | "no" | "desactivar" | "apagar" => Some(LoopMode::Off),
                    "cola" | "queue" | "todo" | "playlist" => Some(LoopMode::Queue),
                    "1" | "one" | "una" | "cancion" => Some(LoopMode::One),
                    _ => None,
                };
                let mode = match wanted {
                    Some(m) => {
                        let shuffle = self.player.get_status().shuffle;
                        self.player.set_shuffle_and_loop(shuffle, m);
                        m
                    }
                    None => self.player.cycle_loop(),
                };
                self.eq_save_pending = true;
                json!({"ok": true, "loop_mode": mode.as_str()})
            }
            "eq" => {
                let preset = text("preset");
                let name = EQ_PRESETS
                    .iter()
                    .map(|(n, _)| *n)
                    .find(|n| fold(n) == fold(&preset))
                    .unwrap_or("Plano");
                self.player.apply_eq_preset(name);
                self.eq_save_pending = true;
                json!({"ok": true, "eq_preset": self.player.eq_preset_name()})
            }
            "volume" => {
                let st = self.player.get_status();
                let mut level = st.volume;
                if let Some(l) = req["level"].as_i64() {
                    level = l as i32;
                } else if let Some(d) = req["delta"].as_i64() {
                    level += d as i32;
                }
                self.ipc_duck = None;
                let level = level.clamp(0, 100);
                self.player.set_volume_and_mute(level, false);
                json!({"ok": true, "volume": level})
            }
            "duck" => {
                let st = self.player.get_status();
                let active = req["active"].as_bool().unwrap_or(false);
                // `ratio`: porcentaje del volumen actual mientras dura la atenuación (opcional)
                let ratio = req["ratio"]
                    .as_i64()
                    .map_or(DUCK_RATIO, |r| r.clamp(5, 100) as i32);
                if active {
                    if self.ipc_duck.is_none() && st.is_playing {
                        self.ipc_duck = Some(st.volume);
                        self.player
                            .set_volume_and_mute(duck_level(st.volume, ratio), st.muted);
                    }
                } else if let Some(v) = self.ipc_duck.take() {
                    self.player.set_volume_and_mute(v, st.muted);
                }
                json!({"ok": true, "ducked": self.ipc_duck.is_some()})
            }
            "set_mode" => match self.ipc_apply_mode(&text("mode")) {
                Some(mode) => json!({"ok": true, "mode": mode}),
                None => fail(format!("Modo no disponible: {}", text("mode"))),
            },
            "save_current" => self.ipc_save_current(&text("playlist")),
            "quit" => {
                let _ = reply.send(ok());
                self.quit_app();
                return;
            }
            other => fail(format!("Comando desconocido: {other}")),
        };
        let _ = reply.send(resp);
    }

    fn ipc_status(&self) -> Value {
        let st = self.player.get_status();
        let track = st.current_track.as_deref();
        json!({
            "ok": true,
            "playing": st.is_playing,
            "paused": st.is_paused,
            "track": track.map(|t| t.titulo.clone()),
            "artist": track.map(|t| t.canal.clone()),
            "volume": st.volume,
            "muted": st.muted,
            "shuffle": st.shuffle,
            "loop_mode": st.loop_mode.as_str(),
            "eq_preset": self.player.eq_preset_name(),
            "mini": self.mini.is_some(),
        })
    }

    /// Modos de vista: mini (reproductor flotante), normal, visualizador y cola.
    fn ipc_apply_mode(&mut self, mode: &str) -> Option<&'static str> {
        let m = fold(mode).replace(['-', '_'], " ");
        let target = match m.trim() {
            "" => return None,
            "mini" | "solo visual" | "solo circulo" | "barra" | "solo barra" => "mini",
            "normal" | "completo" | "maximizar" => "normal",
            "visualizador" | "circulo" | "barras" => "visualizador",
            "cola" | "queue" => "cola",
            _ => return None,
        };
        if target == "mini" {
            self.enter_mini_player();
            return Some(target);
        }
        self.leave_mini_player();
        self.show_window();
        match target {
            "visualizador" => self.active_view = ViewKind::Visualizer,
            "cola" => self.load_queue(),
            _ => {}
        }
        Some(target)
    }

    fn ipc_playlist(&mut self, query: &str, mode: &str) -> Option<Value> {
        let q = fold(query);
        let best = self
            .playlists
            .iter()
            .map(|pl| (playlist_score(&pl.nombre, &q), pl))
            .filter(|(score, _)| *score > 0)
            .max_by_key(|(score, pl)| (*score, pl.total_canciones))
            .map(|(_, pl)| pl.clone())?;
        if best.total_canciones == 0 {
            return Some(fail(format!("La playlist '{}' está vacía", best.nombre)));
        }
        self.play_playlist(best.id);
        self.ipc_apply_mode(mode);
        let first = self
            .playlist_first_track
            .get(&best.id)
            .map(|t| t.titulo.clone())
            .unwrap_or_default();
        Some(json!({
            "ok": true,
            "kind": "playlist",
            "playlist": best.nombre,
            "tracks": best.total_canciones,
            "track": first,
        }))
    }

    /// Busca `query` primero en la biblioteca guardada y despues en YouTube, y
    /// reproduce o encola la mejor coincidencia. Responde cuando hay resultado.
    fn ipc_search_and_play(
        &mut self,
        query: String,
        enqueue: bool,
        mode: String,
        online_only: bool,
        reply: IpcReply,
    ) {
        if query.is_empty() {
            let _ = reply.send(fail("Falta la canción a buscar"));
            return;
        }
        let (yt, db, tx) = (self.yt.clone(), self.db.clone(), self.tx.clone());
        self.rt.spawn(async move {
            let is_url = is_youtube_url(&query);
            if !online_only && !is_url {
                let (q, online) = (query.clone(), !net::is_offline());
                let local = db_task(&db, move |db| {
                    let offline = db.offline_songs().unwrap_or_default();
                    let songs = db.get_all_songs("").unwrap_or_default();
                    library_tracks(&songs, &offline, &q, online)
                })
                .await
                .flatten();
                // Una cancion guardada pero sin descargar tambien necesita internet
                let playable = match &local {
                    Some(m) => {
                        m.tracks.iter().any(Track::tiene_archivo_local)
                            || internet_reachable().await
                    }
                    None => false,
                };
                if let Some(mut found) = local.filter(|_| playable) {
                    if found.kind == MatchKind::Artist {
                        // Variar el orden: pedir un artista no debe empezar siempre igual
                        found.tracks.shuffle(&mut rand::rng());
                    } else if enqueue {
                        found.tracks.truncate(1);
                    }
                    let _ = tx.send(GuiEvent::IpcFound {
                        tracks: found.tracks,
                        enqueue,
                        mode,
                        query,
                        source: "library",
                        reply,
                    });
                    return;
                }
            }
            if !internet_reachable().await {
                let _ = reply.send(fail_offline(&query));
                return;
            }
            let result = if is_url {
                yt.search_or_extract(&query, PLAY_CANDIDATES)
                    .await
                    .map(|(_, t)| t)
            } else {
                match yt.search_candidates(&query, 0, PLAY_CANDIDATES).await {
                    Ok(cands) => Ok(rank_task(&db, &query, cands).await),
                    Err(e) => Err(e),
                }
            };
            match result {
                Ok(tracks) => {
                    let mut tracks = hydrate_task(&db, tracks).await;
                    tracks.truncate(1);
                    let _ = tx.send(GuiEvent::IpcFound {
                        tracks,
                        enqueue,
                        mode,
                        query,
                        source: "online",
                        reply,
                    });
                }
                Err(e) => {
                    eprintln!("Busqueda de '{query}' fallida: {e:#}");
                    let _ = reply.send(if internet_reachable().await {
                        fail(format!("No pude buscar '{query}' en YouTube"))
                    } else {
                        fail_offline(&query)
                    });
                }
            }
        });
    }

    pub(super) fn ipc_found(
        &mut self,
        tracks: Vec<Track>,
        enqueue: bool,
        mode: String,
        query: String,
        source: &'static str,
        reply: IpcReply,
    ) {
        let Some(track) = tracks.first().cloned() else {
            let _ = reply.send(fail(format!("No encontré resultados para '{query}'")));
            return;
        };
        if enqueue {
            let (_, started) = self.player.enqueue_user(track.clone());
            if started {
                self.start_playback(track.clone(), 0.0);
            }
            if self.active_view == ViewKind::Queue {
                self.load_queue();
            }
        } else {
            self.play_tracks_at(tracks, 0);
        }
        self.ipc_apply_mode(&mode);
        let _ = reply.send(json!({
            "ok": true,
            "track": track.titulo,
            "artist": track.canal,
            "source": source,
        }));
    }

    fn ipc_save_current(&mut self, playlist: &str) -> Value {
        let Some(track) = self.player.current_track() else {
            return fail("No hay ninguna canción sonando");
        };
        let wanted = if playlist.is_empty() {
            "favoritas"
        } else {
            playlist
        };
        let q = fold(wanted);
        let target = self
            .playlists
            .iter()
            .map(|pl| (playlist_score(&pl.nombre, &q), pl))
            .filter(|(score, _)| *score > 0)
            .max_by_key(|(score, _)| *score)
            .map(|(_, pl)| pl.clone());
        let Some(pl) = target else {
            return fail(format!("No encontré la playlist '{wanted}'"));
        };
        match self
            .db
            .upsert_song(&track)
            .and_then(|t| self.db.add_song_to_playlist(pl.id, &t))
        {
            Ok(added) => {
                self.refresh_playlists();
                json!({"ok": true, "track": track.titulo, "target": pl.nombre, "added": added})
            }
            Err(e) => fail(format!("No pude guardar la canción: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duck_levels() {
        assert_eq!(duck_level(86, 30), 25);
        assert_eq!(duck_level(86, 15), 12);
        assert_eq!(duck_level(10, 15), 2);
        assert_eq!(duck_level(1, 30), 1, "nunca sube el volumen");
    }

    fn song(id: &str, titulo: &str, canal: &str) -> Track {
        Track::new(id, titulo, canal, 180, "")
    }

    #[test]
    fn biblioteca_antes_que_internet() {
        let downloaded = vec![
            song("a", "Baby", "Eslabon Armado"),
            song("b", "Atención", "Ivan Cornejo"),
        ];
        let mut all = downloaded.clone();
        all.push(song("c", "Te Marqué", "Eslabon Armado"));
        all.push(song("d", "BICICLETA", "Dillom"));
        let ids = |q: &str, online: bool| {
            library_tracks(&all, &downloaded, q, online).map(|m| {
                m.tracks
                    .into_iter()
                    .map(|t| t.youtube_id)
                    .collect::<Vec<_>>()
            })
        };
        // Lo descargado gana aunque haya internet y aunque Whisper se equivoque
        for q in ["eslabón armado", "es la buen armado", "la bonarmada"] {
            for online in [true, false] {
                assert_eq!(
                    ids(q, online),
                    Some(vec!["a".to_string()]),
                    "{q:?} online={online}"
                );
            }
        }
        // Guardada sin descargar: solo sirve con internet
        assert_eq!(ids("bicicleta", true), Some(vec!["d".to_string()]));
        assert_eq!(ids("bicicleta", false), None);
        // Nada parecido en la biblioteca: toca buscar fuera
        assert_eq!(ids("bad bunny", true), None);
    }

    #[test]
    fn fallo_sin_conexion_es_claro() {
        let r = fail_offline("bad bunny");
        assert_eq!(r["code"], "offline");
        assert!(r["error"]
            .as_str()
            .unwrap()
            .contains("Sin conexión a internet"));
    }

    #[test]
    fn playlist_matching() {
        assert_eq!(playlist_score("English", "pon mi playlist en ingles"), 3);
        assert_eq!(playlist_score("Favourite Songs", "mis favoritas"), 3);
        assert_eq!(playlist_score("Gym", "gym"), 4);
        assert_eq!(playlist_score("Rock Clasico", "rock"), 2);
        assert_eq!(playlist_score("Gym", "playlist"), 0);
    }

    #[test]
    fn single_instance_roundtrip() {
        let dir = std::env::temp_dir().join(format!("freeplay-ipc-test-{}", std::process::id()));
        let path = dir.join("control.sock");
        assert!(
            !forward_to_running(&path, None),
            "sin instancia no hay a quien reenviar"
        );
        std::fs::create_dir_all(&dir).unwrap();
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (conn, _) = listener.accept().unwrap();
            let mut writer = conn.try_clone().unwrap();
            let mut line = String::new();
            BufReader::new(conn).read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(line.trim()).unwrap();
            writer.write_all(b"{\"ok\": true}\n").unwrap();
            req
        });
        assert!(forward_to_running(&path, Some("eslabon armado")));
        let req = server.join().unwrap();
        assert_eq!(req["cmd"], "search");
        assert_eq!(req["query"], "eslabon armado");
        let _ = std::fs::remove_dir_all(dir);
    }
}

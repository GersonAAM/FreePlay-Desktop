//! Cache de texturas de portadas: decodifica en segundo plano, sube a la GPU
//! y descarga miniaturas de YouTube bajo demanda.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions};
use tokio::sync::{mpsc, Semaphore};

use crate::core::covers::{
    build_http_client, decode_cover, fetch_youtube_cover, youtube_cover_path, DecodedCover,
};
use crate::core::database::Track;
use crate::core::net;

/// Texturas listas que se conservan como maximo (politica LRU).
const MAX_TEXTURES: usize = 220;
/// Rutas fallidas que se recuerdan para no reintentarlas en cada frame.
const MAX_FAILED: usize = 1000;
/// Tiempo antes de reintentar una portada que fallo.
const FAILED_RETRY_AFTER: Duration = Duration::from_secs(60);
/// Una textura usada hace menos de esto se considera en pantalla.
const RECENTLY_USED: Duration = Duration::from_secs(1);
/// Estados de miniaturas de YouTube que se recuerdan.
const MAX_YT_STATUS: usize = 2000;
const MAX_PARALLEL_DOWNLOADS: usize = 4;
const MAX_PARALLEL_DECODES: usize = 4;

#[derive(Clone)]
pub struct CoverArt {
    pub texture: TextureHandle,
    pub primary: Color32,
    pub secondary: Color32,
}

enum Slot {
    Loading,
    Ready(CoverArt, Instant),
    Failed(Instant),
}

enum CoverMsg {
    Decoded(String, Option<DecodedCover>),
    Downloaded(String, bool),
}

pub struct CoverCache {
    rt: tokio::runtime::Handle,
    http: reqwest::Client,
    downloads: Arc<Semaphore>,
    decodes: Arc<Semaphore>,
    textures: HashMap<String, Slot>,
    /// youtube_id -> clave de textura de la miniatura en disco (Some) o
    /// descarga fallida (None).
    yt_status: HashMap<String, Option<String>>,
    yt_order: VecDeque<String>,
    yt_pending: HashSet<String>,
    tx: mpsc::UnboundedSender<CoverMsg>,
    rx: mpsc::UnboundedReceiver<CoverMsg>,
    /// Contexto de egui para despertar la interfaz cuando termina una tarea.
    ctx: Arc<OnceLock<egui::Context>>,
}

impl CoverCache {
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            rt,
            http: build_http_client(),
            downloads: Arc::new(Semaphore::new(MAX_PARALLEL_DOWNLOADS)),
            decodes: Arc::new(Semaphore::new(MAX_PARALLEL_DECODES)),
            textures: HashMap::new(),
            yt_status: HashMap::new(),
            yt_order: VecDeque::new(),
            yt_pending: HashSet::new(),
            tx,
            rx,
            ctx: Arc::new(OnceLock::new()),
        }
    }

    /// Procesa resultados de hilos de fondo. Llamar una vez por frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        let _ = self.ctx.set(ctx.clone());
        let mut received = false;
        while let Ok(msg) = self.rx.try_recv() {
            received = true;
            match msg {
                CoverMsg::Decoded(key, Some(dec)) => {
                    let img =
                        ColorImage::from_rgba_unmultiplied([dec.width, dec.height], &dec.rgba);
                    let options = TextureOptions {
                        mipmap_mode: Some(egui::TextureFilter::Linear),
                        ..TextureOptions::LINEAR
                    };
                    let texture = ctx.load_texture(format!("cover:{key}"), img, options);
                    let [p, s] = dec.palette;
                    let art = CoverArt {
                        texture,
                        primary: Color32::from_rgb(p[0], p[1], p[2]),
                        secondary: Color32::from_rgb(s[0], s[1], s[2]),
                    };
                    self.textures.insert(key, Slot::Ready(art, Instant::now()));
                }
                CoverMsg::Decoded(key, None) => {
                    self.textures.insert(key, Slot::Failed(Instant::now()));
                }
                CoverMsg::Downloaded(vid, ok) => {
                    self.yt_pending.remove(&vid);
                    let status = ok.then(|| cover_key(&youtube_cover_path(&vid)));
                    self.set_yt_status(vid, status);
                }
            }
        }
        // Solo los mensajes agregan texturas listas o fallidas.
        if received {
            self.evict();
        }
    }

    fn set_yt_status(&mut self, vid: String, status: Option<String>) {
        if self.yt_status.insert(vid.clone(), status).is_none() {
            self.yt_order.push_back(vid);
        }
        while self.yt_status.len() > MAX_YT_STATUS {
            let Some(old) = self.yt_order.pop_front() else {
                break;
            };
            self.yt_status.remove(&old);
        }
    }

    /// Expulsa las texturas menos usadas recientemente hasta respetar
    /// `MAX_TEXTURES`, y limita el registro de portadas fallidas.
    fn evict(&mut self) {
        let ready = self
            .textures
            .values()
            .filter(|s| matches!(s, Slot::Ready(..)))
            .count();
        if ready > MAX_TEXTURES {
            let mut by_use: Vec<(Instant, String)> = self
                .textures
                .iter()
                .filter_map(|(k, s)| match s {
                    Slot::Ready(_, used) => Some((*used, k.clone())),
                    _ => None,
                })
                .collect();
            by_use.sort_unstable_by_key(|(used, _)| *used);
            for (_, key) in by_use.into_iter().take(ready - MAX_TEXTURES) {
                self.textures.remove(&key);
            }
        }

        let failed = self
            .textures
            .values()
            .filter(|s| matches!(s, Slot::Failed(_)))
            .count();
        if failed > MAX_FAILED {
            let mut by_age: Vec<(Instant, String)> = self
                .textures
                .iter()
                .filter_map(|(k, s)| match s {
                    Slot::Failed(at) => Some((*at, k.clone())),
                    _ => None,
                })
                .collect();
            by_age.sort_unstable_by_key(|(at, _)| *at);
            for (_, key) in by_age.into_iter().take(failed - MAX_FAILED) {
                self.textures.remove(&key);
            }
        }
    }

    fn is_failed(&self, path: &str) -> bool {
        matches!(self.textures.get(path), Some(Slot::Failed(at)) if at.elapsed() < FAILED_RETRY_AFTER)
    }

    /// Textura para una ruta de imagen en disco (la decodifica si hace falta).
    pub fn from_path(&mut self, path: &str) -> Option<CoverArt> {
        if path.is_empty() {
            return None;
        }
        match self.textures.get_mut(path) {
            Some(Slot::Ready(art, used)) => {
                *used = Instant::now();
                return Some(art.clone());
            }
            Some(Slot::Loading) => return None,
            Some(Slot::Failed(at)) if at.elapsed() < FAILED_RETRY_AFTER => return None,
            _ => {}
        }
        self.textures.insert(path.to_string(), Slot::Loading);
        let key = path.to_string();
        let tx = self.tx.clone();
        let sem = self.decodes.clone();
        let ctx = self.ctx.clone();
        self.rt.spawn(async move {
            let decoded = match sem.acquire_owned().await {
                Ok(_permit) => {
                    let k = key.clone();
                    tokio::task::spawn_blocking(move || decode_cover(Path::new(&k)).ok())
                        .await
                        .ok()
                        .flatten()
                }
                Err(_) => None,
            };
            let _ = tx.send(CoverMsg::Decoded(key, decoded));
            if let Some(ctx) = ctx.get() {
                ctx.request_repaint();
            }
        });
        None
    }

    /// Asegura que la miniatura de YouTube este en la cache de disco.
    pub fn ensure_youtube(&mut self, youtube_id: &str) {
        if youtube_id.is_empty()
            || self.yt_status.contains_key(youtube_id)
            || self.yt_pending.contains(youtube_id)
        {
            return;
        }
        let local = youtube_cover_path(youtube_id);
        if local.is_file() {
            self.set_yt_status(youtube_id.to_string(), Some(cover_key(&local)));
            return;
        }
        if net::is_offline() {
            // Sin descarga: se anota como ausente para no revisar el disco en
            // cada frame. `retry_failed_youtube` lo limpia al volver la red.
            self.set_yt_status(youtube_id.to_string(), None);
            return;
        }
        self.yt_pending.insert(youtube_id.to_string());
        let http = self.http.clone();
        let sem = self.downloads.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        let vid = youtube_id.to_string();
        self.rt.spawn(async move {
            let ok = match sem.acquire_owned().await {
                Ok(_permit) => fetch_youtube_cover(&http, &vid).await.is_ok(),
                Err(_) => false,
            };
            let _ = tx.send(CoverMsg::Downloaded(vid, ok));
            if let Some(ctx) = ctx.get() {
                ctx.request_repaint();
            }
        });
    }

    /// Olvida las miniaturas marcadas como ausentes para volver a pedirlas.
    pub fn retry_failed_youtube(&mut self) {
        self.yt_status.retain(|_, status| status.is_some());
        let status = &self.yt_status;
        self.yt_order.retain(|vid| status.contains_key(vid));
    }

    /// Portada de una cancion: prioriza la personalizada sobre la de YouTube.
    pub fn for_track(&mut self, track: &Track, custom: Option<&str>) -> Option<CoverArt> {
        let custom = custom.filter(|p| !p.is_empty());
        if let Some(path) = custom {
            if !self.is_failed(path) {
                if let Some(art) = self.from_path(path) {
                    return Some(art);
                }
                // Mientras se decodifica la personalizada no mostramos la de YouTube
                // para evitar un parpadeo entre portadas.
                if matches!(self.textures.get(path), Some(Slot::Loading)) {
                    return None;
                }
            }
        }
        self.ensure_youtube(&track.youtube_id);
        let key = self.yt_status.get(&track.youtube_id)?.as_deref()?;
        // Camino de cada frame: textura ya lista, sin copiar la clave.
        if let Some(Slot::Ready(art, used)) = self.textures.get_mut(key) {
            *used = Instant::now();
            return Some(art.clone());
        }
        let key = key.to_string();
        self.from_path(&key)
    }

    /// Descarta las texturas que no se han pintado hace poco y los fallos
    /// anotados. Las visibles se conservan para que no parpadeen.
    pub fn release_unused(&mut self) {
        self.textures.retain(|_, slot| match slot {
            Slot::Loading => true,
            Slot::Ready(_, used) => used.elapsed() < RECENTLY_USED,
            Slot::Failed(_) => false,
        });
        self.textures.shrink_to_fit();
    }

    /// Olvida una ruta (p. ej. tras reemplazar o borrar una portada propia).
    pub fn invalidate(&mut self, path: &str) {
        self.textures.remove(path);
    }
}

/// Clave de textura de una ruta en disco.
fn cover_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

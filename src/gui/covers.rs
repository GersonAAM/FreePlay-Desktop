//! Cache de texturas de portadas: decodifica en segundo plano, sube a la GPU
//! y descarga miniaturas de YouTube bajo demanda.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions};
use tokio::sync::{mpsc, Semaphore};

use crate::core::covers::{
    build_http_client, decode_cover, fetch_youtube_cover, youtube_cover_path, DecodedCover,
};
use crate::core::database::Track;

const MAX_TEXTURES: usize = 220;
const EVICT_AFTER: Duration = Duration::from_secs(25);
const MAX_PARALLEL_DOWNLOADS: usize = 4;

#[derive(Clone)]
pub struct CoverArt {
    pub texture: TextureHandle,
    pub primary: Color32,
    pub secondary: Color32,
}

enum Slot {
    Loading,
    Ready(CoverArt, Instant),
    Failed,
}

enum CoverMsg {
    Decoded(String, Option<DecodedCover>),
    Downloaded(String, bool),
}

pub struct CoverCache {
    rt: tokio::runtime::Handle,
    http: reqwest::Client,
    downloads: Arc<Semaphore>,
    textures: HashMap<String, Slot>,
    /// youtube_id -> miniatura disponible en disco (Some) o fallida (None).
    yt_status: HashMap<String, Option<PathBuf>>,
    yt_pending: HashSet<String>,
    tx: mpsc::UnboundedSender<CoverMsg>,
    rx: mpsc::UnboundedReceiver<CoverMsg>,
}

impl CoverCache {
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            rt,
            http: build_http_client(),
            downloads: Arc::new(Semaphore::new(MAX_PARALLEL_DOWNLOADS)),
            textures: HashMap::new(),
            yt_status: HashMap::new(),
            yt_pending: HashSet::new(),
            tx,
            rx,
        }
    }

    /// Procesa resultados de hilos de fondo. Llamar una vez por frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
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
                    ctx.request_repaint();
                }
                CoverMsg::Decoded(key, None) => {
                    self.textures.insert(key, Slot::Failed);
                }
                CoverMsg::Downloaded(vid, ok) => {
                    self.yt_pending.remove(&vid);
                    let status = ok.then(|| youtube_cover_path(&vid));
                    self.yt_status.insert(vid, status);
                    ctx.request_repaint();
                }
            }
        }
        self.evict_stale();
    }

    fn evict_stale(&mut self) {
        if self.textures.len() <= MAX_TEXTURES {
            return;
        }
        let now = Instant::now();
        self.textures.retain(|_, slot| match slot {
            Slot::Ready(_, used) => now.duration_since(*used) < EVICT_AFTER,
            Slot::Loading => true,
            Slot::Failed => false,
        });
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
            Some(_) => return None,
            None => {}
        }
        self.textures.insert(path.to_string(), Slot::Loading);
        let key = path.to_string();
        let tx = self.tx.clone();
        self.rt.spawn_blocking(move || {
            let decoded = decode_cover(Path::new(&key)).ok();
            let _ = tx.send(CoverMsg::Decoded(key, decoded));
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
            self.yt_status.insert(youtube_id.to_string(), Some(local));
            return;
        }
        self.yt_pending.insert(youtube_id.to_string());
        let http = self.http.clone();
        let sem = self.downloads.clone();
        let tx = self.tx.clone();
        let vid = youtube_id.to_string();
        self.rt.spawn(async move {
            let ok = match sem.acquire_owned().await {
                Ok(_permit) => fetch_youtube_cover(&http, &vid).await.is_ok(),
                Err(_) => false,
            };
            let _ = tx.send(CoverMsg::Downloaded(vid, ok));
        });
    }

    /// Portada de una cancion: prioriza la personalizada sobre la de YouTube.
    pub fn for_track(&mut self, track: &Track, custom: Option<&str>) -> Option<CoverArt> {
        let custom = custom.filter(|p| !p.is_empty());
        if let Some(path) = custom {
            if !matches!(self.textures.get(path), Some(Slot::Failed)) {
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
        let path = self
            .yt_status
            .get(&track.youtube_id)
            .cloned()
            .flatten()?;
        let key = path.to_string_lossy().to_string();
        self.from_path(&key)
    }

    /// Olvida una ruta (p. ej. tras reemplazar o borrar una portada propia).
    pub fn invalidate(&mut self, path: &str) {
        self.textures.remove(path);
    }
}

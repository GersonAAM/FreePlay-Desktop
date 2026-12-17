//! Cache de texturas de portadas: decodifica en segundo plano, sube a la GPU
//! y descarga miniaturas de YouTube bajo demanda.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions};
use tokio::sync::{mpsc, Semaphore};

use crate::core::covers::{
    decode_cover, fetch_youtube_cover, upgrade_youtube_cover, youtube_cover_path, DecodedCover,
};
use crate::core::database::Track;
use crate::core::net;

/// Memoria de video para portadas; al superarla se sueltan las menos usadas.
const MAX_TEXTURE_BYTES: usize = 64 * 1024 * 1024;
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

/// Tamano de textura. Cada portada se sube al menor que cubra lo que ocupa en
/// pantalla: casi todas se ven en filas de 40 px.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Tier {
    /// Filas, barra lateral y reproductor.
    Small,
    /// Tarjetas y cabeceras.
    Medium,
    /// «Ahora suena».
    Large,
}

impl Tier {
    const ALL: [Tier; 3] = [Tier::Small, Tier::Medium, Tier::Large];

    fn side(self) -> u32 {
        match self {
            Tier::Small => 128,
            Tier::Medium => 288,
            Tier::Large => 512,
        }
    }

    fn for_pixels(px: f32) -> Self {
        Self::ALL
            .into_iter()
            .find(|t| px <= t.side() as f32)
            .unwrap_or(Tier::Large)
    }
}

struct Ready {
    art: CoverArt,
    used: Instant,
}

impl Ready {
    fn bytes(&self) -> usize {
        let [w, h] = self.art.texture.size();
        // RGBA mas un tercio de mipmaps.
        w * h * 4 * 4 / 3
    }
}

/// Texturas de una imagen, una por tamano (indexadas por `Tier`).
#[derive(Default)]
struct Cover {
    ready: [Option<Ready>; 3],
    loading: [bool; 3],
    failed: Option<Instant>,
}

impl Cover {
    /// Textura que cubre `tier` o, si no hay, la mayor de las pequenas.
    fn best(&mut self, tier: Tier) -> Option<(bool, CoverArt)> {
        let t = tier as usize;
        let idx = (t..3)
            .chain((0..t).rev())
            .find(|i| self.ready[*i].is_some())?;
        let hit = self.ready[idx].as_mut()?;
        hit.used = Instant::now();
        Some((idx >= t, hit.art.clone()))
    }

    fn is_loading(&self) -> bool {
        self.loading.contains(&true)
    }

    fn recently_failed(&self) -> bool {
        self.failed
            .is_some_and(|at| at.elapsed() < FAILED_RETRY_AFTER)
    }
}

/// Pixeles y paleta, ya convertidos fuera del hilo de la interfaz.
struct Texels {
    image: ColorImage,
    palette: [Color32; 2],
}

impl From<DecodedCover> for Texels {
    fn from(dec: DecodedCover) -> Self {
        Self {
            image: ColorImage::from_rgb([dec.width, dec.height], &dec.rgb),
            palette: dec.palette.map(|[r, g, b]| Color32::from_rgb(r, g, b)),
        }
    }
}

enum CoverMsg {
    Decoded(String, Tier, Option<Texels>),
    /// Miniatura en disco. Trae la textura si se acaba de descargar.
    Downloaded(String, Tier, Option<Texels>),
    DownloadFailed(String),
}

pub struct CoverCache {
    rt: tokio::runtime::Handle,
    downloads: Arc<Semaphore>,
    decodes: Arc<Semaphore>,
    textures: HashMap<String, Cover>,
    /// youtube_id -> clave de textura de la miniatura en disco (Some) o
    /// descarga fallida (None).
    yt_status: HashMap<String, Option<String>>,
    yt_order: VecDeque<String>,
    yt_pending: HashSet<String>,
    /// Miniaturas cuya version grande ya se pidio.
    yt_upgraded: HashSet<String>,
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
            downloads: Arc::new(Semaphore::new(MAX_PARALLEL_DOWNLOADS)),
            decodes: Arc::new(Semaphore::new(MAX_PARALLEL_DECODES)),
            textures: HashMap::new(),
            yt_status: HashMap::new(),
            yt_order: VecDeque::new(),
            yt_pending: HashSet::new(),
            yt_upgraded: HashSet::new(),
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
                CoverMsg::Decoded(key, tier, Some(texels)) => self.store(ctx, key, tier, texels),
                CoverMsg::Decoded(key, tier, None) => {
                    let cover = self.textures.entry(key).or_default();
                    cover.loading[tier as usize] = false;
                    cover.failed = Some(Instant::now());
                }
                CoverMsg::Downloaded(vid, tier, texels) => {
                    self.yt_pending.remove(&vid);
                    let key = cover_key(&youtube_cover_path(&vid));
                    self.set_yt_status(vid, Some(key.clone()));
                    if let Some(texels) = texels {
                        self.store(ctx, key, tier, texels);
                    }
                }
                CoverMsg::DownloadFailed(vid) => {
                    self.yt_pending.remove(&vid);
                    self.set_yt_status(vid, None);
                }
            }
        }
        // Solo los mensajes agregan texturas listas o fallidas.
        if received {
            self.evict();
        }
    }

    /// Sube una portada a la GPU.
    fn store(&mut self, ctx: &egui::Context, key: String, tier: Tier, texels: Texels) {
        let cover = self.textures.entry(key).or_default();
        cover.loading[tier as usize] = false;
        cover.failed = None;
        let slot = &mut cover.ready[tier as usize];
        // Una lectura del disco que llega tarde no pisa la version grande.
        if slot
            .as_ref()
            .is_some_and(|r| r.art.texture.size()[0] > texels.image.width())
        {
            return;
        }
        let options = TextureOptions {
            mipmap_mode: Some(egui::TextureFilter::Linear),
            ..TextureOptions::LINEAR
        };
        let [primary, secondary] = texels.palette;
        let art = CoverArt {
            texture: ctx.load_texture("cover", texels.image, options),
            primary,
            secondary,
        };
        *slot = Some(Ready {
            art,
            used: Instant::now(),
        });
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

    /// Suelta las texturas menos usadas hasta respetar `MAX_TEXTURE_BYTES`, y
    /// limita el registro de portadas fallidas.
    fn evict(&mut self) {
        let mut total: usize = self
            .textures
            .values()
            .flat_map(|c| &c.ready)
            .flatten()
            .map(Ready::bytes)
            .sum();
        if total > MAX_TEXTURE_BYTES {
            let mut by_use: Vec<(Instant, String, usize)> = self
                .textures
                .iter()
                .flat_map(|(key, cover)| {
                    cover
                        .ready
                        .iter()
                        .enumerate()
                        .filter_map(move |(i, r)| r.as_ref().map(|r| (r.used, key.clone(), i)))
                })
                // Las que estan en pantalla no se tocan aunque no quepan.
                .filter(|(used, ..)| used.elapsed() >= RECENTLY_USED)
                .collect();
            by_use.sort_unstable_by_key(|(used, ..)| *used);
            for (_, key, i) in by_use {
                if total <= MAX_TEXTURE_BYTES {
                    break;
                }
                let old = self.textures.get_mut(&key).and_then(|c| c.ready[i].take());
                total -= old.map_or(0, |r| r.bytes());
            }
            self.drop_empty();
        }

        let failed = self
            .textures
            .values()
            .filter(|c| c.failed.is_some())
            .count();
        if failed > MAX_FAILED {
            let mut by_age: Vec<(Instant, String)> = self
                .textures
                .iter()
                .filter_map(|(k, c)| c.failed.map(|at| (at, k.clone())))
                .collect();
            by_age.sort_unstable_by_key(|(at, _)| *at);
            for (_, key) in by_age.into_iter().take(failed - MAX_FAILED) {
                self.textures.remove(&key);
            }
        }
    }

    fn drop_empty(&mut self) {
        self.textures.retain(|_, c| {
            c.is_loading() || c.failed.is_some() || c.ready.iter().any(Option::is_some)
        });
    }

    /// Tamano de textura para una portada de `side` puntos por lado.
    fn tier_for(&self, side: f32) -> Tier {
        let scale = self.ctx.get().map_or(1.0, |ctx| ctx.pixels_per_point());
        Tier::for_pixels(side * scale)
    }

    /// Portada de una ruta en disco para pintarla a `side` puntos por lado.
    pub fn from_path(&mut self, path: &str, side: f32) -> Option<CoverArt> {
        self.load(path, self.tier_for(side))
    }

    /// Textura de una ruta; la decodifica si hace falta. Mientras llega la del
    /// tamano pedido devuelve otra mas pequena, si la hay.
    fn load(&mut self, path: &str, tier: Tier) -> Option<CoverArt> {
        if path.is_empty() {
            return None;
        }
        let mut fallback = None;
        // Camino de cada frame: textura ya lista, sin copiar la clave.
        if let Some(cover) = self.textures.get_mut(path) {
            match cover.best(tier) {
                Some((true, art)) => return Some(art),
                other => fallback = other.map(|(_, art)| art),
            }
            if cover.loading[tier as usize] || cover.recently_failed() {
                return fallback;
            }
        }
        self.textures.entry(path.to_string()).or_default().loading[tier as usize] = true;
        let key = path.to_string();
        let tx = self.tx.clone();
        let sem = self.decodes.clone();
        let ctx = self.ctx.clone();
        self.rt.spawn(async move {
            let decoded = match sem.acquire_owned().await {
                Ok(_permit) => {
                    let k = key.clone();
                    tokio::task::spawn_blocking(move || {
                        decode_cover(Path::new(&k), tier.side())
                            .ok()
                            .map(Texels::from)
                    })
                    .await
                    .ok()
                    .flatten()
                }
                Err(_) => None,
            };
            let _ = tx.send(CoverMsg::Decoded(key, tier, decoded));
            if let Some(ctx) = ctx.get() {
                ctx.request_repaint();
            }
        });
        fallback
    }

    /// Asegura que la miniatura de YouTube este en la cache de disco. Si hay que
    /// descargarla, deja lista la textura para `side` puntos por lado.
    pub fn ensure_youtube(&mut self, youtube_id: &str, side: f32) {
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
        let tier = self.tier_for(side);
        let vid = youtube_id.to_string();
        self.spawn_download(async move {
            match fetch_youtube_cover(&vid, Some(tier.side())).await {
                Ok(dec) => Some(CoverMsg::Downloaded(vid, tier, dec.map(Texels::from))),
                Err(_) => Some(CoverMsg::DownloadFailed(vid)),
            }
        });
    }

    /// Pide una vez la miniatura de maxima resolucion, para verla en grande.
    fn upgrade_youtube(&mut self, youtube_id: &str) {
        if net::is_offline() || !self.yt_upgraded.insert(youtube_id.to_string()) {
            return;
        }
        let vid = youtube_id.to_string();
        self.spawn_download(async move {
            let tier = Tier::Large;
            let dec = upgrade_youtube_cover(&vid, Some(tier.side()))
                .await
                .ok()??;
            Some(CoverMsg::Downloaded(vid, tier, Some(dec.into())))
        });
    }

    /// Ejecuta una descarga respetando el limite de simultaneas y entrega su
    /// resultado a la interfaz.
    fn spawn_download(&self, task: impl Future<Output = Option<CoverMsg>> + Send + 'static) {
        let sem = self.downloads.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.rt.spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return;
            };
            if let Some(msg) = task.await {
                let _ = tx.send(msg);
                if let Some(ctx) = ctx.get() {
                    ctx.request_repaint();
                }
            }
        });
    }

    /// Olvida las miniaturas marcadas como ausentes para volver a pedirlas.
    pub fn retry_failed_youtube(&mut self) {
        self.yt_status.retain(|_, status| status.is_some());
        let status = &self.yt_status;
        self.yt_order.retain(|vid| status.contains_key(vid));
        self.yt_upgraded.clear();
    }

    /// Portada de una cancion para pintarla a `side` puntos por lado: prioriza
    /// la personalizada sobre la de YouTube.
    pub fn for_track(
        &mut self,
        track: &Track,
        custom: Option<&str>,
        side: f32,
    ) -> Option<CoverArt> {
        if let Some(path) = custom.filter(|p| !p.is_empty()) {
            if let Some(art) = self.from_path(path, side) {
                return Some(art);
            }
            // Mientras se decodifica la personalizada no mostramos la de YouTube
            // para evitar un parpadeo entre portadas.
            if self.textures.get(path).is_some_and(Cover::is_loading) {
                return None;
            }
        }
        self.ensure_youtube(&track.youtube_id, side);
        let tier = self.tier_for(side);
        let key = self.yt_status.get(&track.youtube_id)?.clone()?;
        if tier == Tier::Large {
            self.upgrade_youtube(&track.youtube_id);
        }
        self.load(&key, tier)
    }

    /// Descarta las texturas que no se han pintado hace poco y los fallos
    /// anotados. Las visibles se conservan para que no parpadeen.
    pub fn release_unused(&mut self) {
        for cover in self.textures.values_mut() {
            cover.failed = None;
            for slot in &mut cover.ready {
                if slot
                    .as_ref()
                    .is_some_and(|r| r.used.elapsed() >= RECENTLY_USED)
                {
                    *slot = None;
                }
            }
        }
        self.drop_empty();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cada_tamano_usa_la_textura_justa() {
        assert_eq!(Tier::for_pixels(0.0), Tier::Small);
        assert_eq!(Tier::for_pixels(40.0 * 2.0), Tier::Small);
        assert_eq!(Tier::for_pixels(132.0), Tier::Medium);
        assert_eq!(Tier::for_pixels(132.0 * 2.0), Tier::Medium);
        assert_eq!(Tier::for_pixels(320.0), Tier::Large);
        assert_eq!(Tier::for_pixels(4000.0), Tier::Large);
    }

    fn texels(side: usize) -> Texels {
        Texels {
            image: ColorImage::filled([side, side], Color32::RED),
            palette: [Color32::RED, Color32::BLUE],
        }
    }

    #[tokio::test]
    async fn la_memoria_de_texturas_esta_acotada() {
        let ctx = egui::Context::default();
        let mut cache = CoverCache::new(tokio::runtime::Handle::current());
        let old = Instant::now() - RECENTLY_USED * 2;
        for i in 0..80 {
            cache.store(&ctx, format!("p{i}"), Tier::Large, texels(512));
            if i > 0 {
                cache.textures.get_mut(&format!("p{i}")).unwrap().ready[2]
                    .as_mut()
                    .unwrap()
                    .used = old;
            }
        }
        cache.evict();
        let total: usize = cache
            .textures
            .values()
            .flat_map(|c| &c.ready)
            .flatten()
            .map(Ready::bytes)
            .sum();
        assert!(total <= MAX_TEXTURE_BYTES && total > MAX_TEXTURE_BYTES / 2);
        assert!(
            cache.textures.contains_key("p0"),
            "la usada hace poco se conserva"
        );
    }

    #[tokio::test]
    async fn reutiliza_otros_tamanos_y_conserva_la_mejor() {
        let ctx = egui::Context::default();
        let mut cache = CoverCache::new(tokio::runtime::Handle::current());
        cache.store(&ctx, "a".into(), Tier::Large, texels(512));
        // La grande sirve para la pequena, sin cargar nada.
        assert!(cache.load("a", Tier::Small).is_some());
        assert!(!cache.textures["a"].is_loading());
        // Una version peor que llega tarde no la sustituye.
        cache.store(&ctx, "a".into(), Tier::Large, texels(270));
        assert_eq!(
            cache.load("a", Tier::Large).unwrap().texture.size(),
            [512, 512]
        );
        // Con solo la pequena se muestra mientras carga la grande.
        cache.store(&ctx, "b".into(), Tier::Small, texels(128));
        assert!(cache.load("b", Tier::Large).is_some());
        assert!(cache.textures["b"].loading[Tier::Large as usize]);
    }
}

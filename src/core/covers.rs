//! Gestion de portadas: miniaturas de YouTube cacheadas en disco y portadas
//! personalizadas elegidas por el usuario.
//!
//! - Miniaturas automaticas: `cache_dir()/freeplay/covers/{youtube_id}.jpg`
//! - Portadas propias:       `data_dir()/freeplay/custom_covers/`

use std::collections::HashMap;
use std::fs;
use std::io::{BufReader, Cursor};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use image::imageops::{self, FilterType};
use image::{DynamicImage, ImageReader, Limits, RgbImage};

use crate::core::database::app_data_dir;
use crate::core::net;
use crate::core::youtube::is_valid_youtube_id;

/// Lado maximo (px) de las portadas que se guardan en disco.
const MAX_COVER_SIDE: u32 = 512;
const JPEG_QUALITY: u8 = 90;
/// Tamano maximo de una miniatura descargada.
const MAX_THUMBNAIL_BYTES: usize = 4 * 1024 * 1024;
/// Tamano maximo de una imagen elegida por el usuario.
const MAX_IMAGE_FILE_BYTES: u64 = 40 * 1024 * 1024;
/// Dimensiones y memoria maximas al decodificar cualquier imagen.
const MAX_DECODE_SIDE: u32 = 8192;
const MAX_DECODE_ALLOC: u64 = 256 * 1024 * 1024;

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_SIDE);
    limits.max_image_height = Some(MAX_DECODE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits
}

/// Decodifica una imagen en memoria con limites de dimensiones y memoria.
fn decode_bytes_limited(bytes: &[u8]) -> Result<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    reader.limits(decode_limits());
    Ok(reader.decode()?)
}

/// Abre y decodifica una imagen de disco con limites de tamano y memoria.
fn decode_file_limited(path: &Path) -> Result<DynamicImage> {
    let meta = fs::metadata(path)?;
    if meta.len() > MAX_IMAGE_FILE_BYTES {
        bail!("La imagen supera el tamano maximo permitido");
    }
    let file = fs::File::open(path)?;
    let mut reader = ImageReader::new(BufReader::new(file)).with_guessed_format()?;
    reader.limits(decode_limits());
    Ok(reader.decode()?)
}

pub fn covers_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("freeplay")
        .join("covers")
}

pub fn custom_covers_dir() -> PathBuf {
    app_data_dir().join("custom_covers")
}

pub fn youtube_cover_path(youtube_id: &str) -> PathBuf {
    covers_cache_dir().join(format!("{youtube_id}.jpg"))
}

pub fn build_http_client() -> reqwest::Client {
    net::build_http_client(
        "Mozilla/5.0 (X11; Linux x86_64) FreePlayDesktop",
        Duration::from_secs(15),
    )
}

/// Descarga (si hace falta) la miniatura de YouTube, la recorta a un cuadrado
/// sin franjas negras y la guarda en la cache local.
///
/// Pide la version estandar, que existe para todos los videos y basta para
/// listas y tarjetas; `upgrade_youtube_cover` trae la grande. Con `side`
/// devuelve ademas la portada lista para usar, sin releerla del disco. `None`
/// si ya estaba guardada.
pub async fn fetch_youtube_cover(
    http: &reqwest::Client,
    youtube_id: &str,
    side: Option<u32>,
) -> Result<Option<DecodedCover>> {
    if !is_valid_youtube_id(youtube_id) {
        bail!("ID de YouTube invalido: {youtube_id}");
    }
    if youtube_cover_path(youtube_id).is_file() {
        return Ok(None);
    }
    match download_thumbnail(http, youtube_id, "hqdefault", side).await {
        Ok(cover) => Ok(cover),
        Err(_) => download_thumbnail(http, youtube_id, "maxresdefault", side).await,
    }
}

/// Sustituye la miniatura guardada por la de maxima resolucion, si el video la
/// tiene. `None` si la guardada ya es la grande.
pub async fn upgrade_youtube_cover(
    http: &reqwest::Client,
    youtube_id: &str,
    side: Option<u32>,
) -> Result<Option<DecodedCover>> {
    if !is_valid_youtube_id(youtube_id) {
        bail!("ID de YouTube invalido: {youtube_id}");
    }
    let saved = youtube_cover_path(youtube_id);
    if image::image_dimensions(&saved).is_ok_and(|(w, _)| w >= MAX_COVER_SIDE) {
        return Ok(None);
    }
    download_thumbnail(http, youtube_id, "maxresdefault", side).await
}

async fn download_thumbnail(
    http: &reqwest::Client,
    youtube_id: &str,
    variant: &str,
    side: Option<u32>,
) -> Result<Option<DecodedCover>> {
    let url = format!("https://i.ytimg.com/vi/{youtube_id}/{variant}.jpg");
    let resp = net::send(http.get(&url)).await?;
    if !resp.status().is_success() {
        bail!("HTTP {} en {variant}", resp.status());
    }
    let bytes = net::read_limited(resp, MAX_THUMBNAIL_BYTES).await?;
    let dest = youtube_cover_path(youtube_id);
    tokio::task::spawn_blocking(move || {
        let img = decode_bytes_limited(&bytes)
            .context("Miniatura con formato no soportado")?
            .into_rgb8();
        let square = square_crop(&img, content_rows(&img));
        save_jpeg_atomic(&square, &dest)?;
        Ok(side.map(|side| prepare_cover(square, side)))
    })
    .await?
}

/// Copia una imagen elegida por el usuario a `custom_covers/`, normalizada a
/// un cuadrado. `key` identifica el destino (p. ej. `song_<id>` o `playlist_<id>`).
pub fn import_custom_cover(src: &Path, key: &str) -> Result<PathBuf> {
    let img = decode_file_limited(src)
        .with_context(|| format!("No se pudo abrir la imagen {}", src.display()))?
        .into_rgb8();
    let square = square_crop(&img, 0..img.height());
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let safe_key: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let dest = custom_covers_dir().join(format!("{safe_key}_{stamp}.jpg"));
    save_jpeg_atomic(&square, &dest)?;
    Ok(dest)
}

/// `true` si `path` es un archivo regular (no un enlace simbolico) que vive
/// realmente dentro de `custom_covers/`, una vez resueltos `..` y enlaces.
fn is_inside_dir(base: &Path, path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    let (Ok(base), Ok(target)) = (fs::canonicalize(base), fs::canonicalize(path)) else {
        return false;
    };
    target.parent() == Some(base.as_path())
}

/// Borra una portada personalizada solo si vive dentro de `custom_covers/`.
pub fn remove_custom_cover_file(path: &str) {
    remove_file_inside(&custom_covers_dir(), Path::new(path));
}

fn remove_file_inside(base: &Path, path: &Path) {
    if is_inside_dir(base, path) {
        let _ = fs::remove_file(path);
    }
}

/// Filas con imagen, sin las franjas negras superiores/inferiores que YouTube
/// agrega en las miniaturas 4:3 de videos 16:9.
fn content_rows(img: &RgbImage) -> Range<u32> {
    let (w, h) = img.dimensions();
    if w == 0 || h < 8 {
        return 0..h;
    }
    let row_is_dark = |y: u32| -> bool {
        let mut sum = 0u64;
        for x in (0..w).step_by(4) {
            let p = img.get_pixel(x, y);
            sum += p[0] as u64 + p[1] as u64 + p[2] as u64;
        }
        let samples = w.div_ceil(4) as u64;
        sum / (samples * 3) < 14
    };
    let mut top = 0;
    while top < h / 3 && row_is_dark(top) {
        top += 1;
    }
    let mut bottom = h;
    while bottom > h - h / 3 && row_is_dark(bottom - 1) {
        bottom -= 1;
    }
    // Solo recorta si las franjas son simetricas (letterbox real, no un video oscuro).
    let (bar_top, bar_bottom) = (top, h - bottom);
    if bar_top > 4 && bar_bottom > 4 && bar_top.abs_diff(bar_bottom) <= 4 && bottom > top {
        top..bottom
    } else {
        0..h
    }
}

/// Cuadrado central de las filas dadas, reducido a `MAX_COVER_SIDE`.
fn square_crop(img: &RgbImage, rows: Range<u32>) -> RgbImage {
    let (w, h) = (img.width(), rows.end - rows.start);
    let side = w.min(h).max(1);
    let view = imageops::crop_imm(img, (w - w.min(side)) / 2, rows.start + (h - h.min(side)) / 2, side, side);
    if side > MAX_COVER_SIDE {
        imageops::resize(&*view, MAX_COVER_SIDE, MAX_COVER_SIDE, FilterType::Lanczos3)
    } else {
        view.to_image()
    }
}

fn save_jpeg_atomic(img: &RgbImage, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("No se pudo crear {}", parent.display()))?;
    }
    // Nombre temporal unico por operacion: dos descargas simultaneas de la
    // misma portada no deben pisarse el archivo parcial.
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dest.with_extension(format!("{}.{n}.part", std::process::id()));
    let write = || -> Result<()> {
        let file = fs::File::create(&tmp)?;
        let mut writer = std::io::BufWriter::new(file);
        let mut enc =
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, JPEG_QUALITY);
        enc.encode_image(img)?;
        std::io::Write::flush(&mut writer)?;
        Ok(())
    };
    if let Err(e) = write() {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        if !dest.is_file() {
            return Err(e.into());
        }
    }
    Ok(())
}

/// Portada decodificada lista para subir como textura.
pub struct DecodedCover {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
    /// Color dominante y color secundario (para fondos ambientales).
    pub palette: [[u8; 3]; 2],
}

/// Lee una portada de disco, reducida a `side` pixeles por lado como maximo.
pub fn decode_cover(path: &Path, side: u32) -> Result<DecodedCover> {
    let img = decode_file_limited(path)
        .with_context(|| format!("No se pudo decodificar {}", path.display()))?;
    Ok(prepare_cover(img.into_rgb8(), side))
}

fn prepare_cover(img: RgbImage, side: u32) -> DecodedCover {
    let palette = dominant_palette(&img);
    let (w, h) = img.dimensions();
    let longest = w.max(h);
    let img = if longest > side {
        let scaled = |v: u32| ((v as u64 * side as u64 / longest as u64) as u32).max(1);
        imageops::resize(&img, scaled(w), scaled(h), FilterType::Triangle)
    } else {
        img
    };
    DecodedCover {
        width: img.width() as usize,
        height: img.height() as usize,
        rgb: img.into_raw(),
        palette,
    }
}

/// Calcula dos colores representativos agrupando pixeles en un histograma
/// RGB de 4 bits por canal, ponderado por saturacion.
fn dominant_palette(img: &RgbImage) -> [[u8; 3]; 2] {
    let small = imageops::resize(img, 32, 32, FilterType::Triangle);
    // Solo los grupos presentes: como mucho uno por pixel de los 32x32.
    let mut buckets: HashMap<u16, (f64, [f64; 3])> = HashMap::new();
    for p in small.pixels() {
        let [r, g, b] = p.0;
        let max = r.max(g).max(b) as f64;
        let min = r.min(g).min(b) as f64;
        let sat = if max > 0.0 { (max - min) / max } else { 0.0 };
        let lum = max / 255.0;
        // Penaliza negros y blancos casi puros para evitar fondos grises.
        let weight = (0.15 + sat) * if lum < 0.12 || (sat < 0.08 && lum > 0.92) { 0.15 } else { 1.0 };
        let idx = ((r as u16 >> 4) << 8) | ((g as u16 >> 4) << 4) | (b as u16 >> 4);
        let bucket = buckets.entry(idx).or_default();
        bucket.0 += weight;
        bucket.1[0] += r as f64 * weight;
        bucket.1[1] += g as f64 * weight;
        bucket.1[2] += b as f64 * weight;
    }
    let mut ranked: Vec<(f64, [u8; 3])> = buckets
        .into_values()
        .map(|(w, c)| {
            (
                w,
                [
                    (c[0] / w).round() as u8,
                    (c[1] / w).round() as u8,
                    (c[2] / w).round() as u8,
                ],
            )
        })
        .collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));

    let primary = ranked.first().map(|r| r.1).unwrap_or([0x3a, 0x2a, 0x4a]);
    let dist = |a: [u8; 3], b: [u8; 3]| -> i32 {
        (0..3).map(|i| (a[i] as i32 - b[i] as i32).abs()).sum()
    };
    let secondary = ranked
        .iter()
        .skip(1)
        .find(|r| dist(r.1, primary) > 90)
        .map(|r| r.1)
        .unwrap_or([
            primary[0] / 3,
            primary[1] / 3,
            primary[2] / 3,
        ]);
    [primary, secondary]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn square_crop_and_trim_letterbox() {
        // 480x360 con franjas negras de 45px arriba y abajo (16:9 dentro de 4:3).
        let mut img = RgbImage::new(480, 360);
        for (_, y, p) in img.enumerate_pixels_mut() {
            *p = if (45..315).contains(&y) {
                image::Rgb([200, 40, 60])
            } else {
                image::Rgb([0, 0, 0])
            };
        }
        let rows = content_rows(&img);
        assert_eq!(rows, 45..315);
        let sq = square_crop(&img, rows);
        assert_eq!(sq.dimensions(), (270, 270));
        assert_eq!(sq.get_pixel(0, 0).0, [200, 40, 60]);
        assert_eq!(sq.get_pixel(269, 269).0, [200, 40, 60]);

        let big = square_crop(&RgbImage::new(1280, 720), 0..720);
        assert_eq!(big.dimensions(), (MAX_COVER_SIDE, MAX_COVER_SIDE));
    }

    #[test]
    fn prepare_reduce_sin_ampliar() {
        let cover = prepare_cover(RgbImage::new(512, 256), 128);
        assert_eq!((cover.width, cover.height), (128, 64));
        assert_eq!(cover.rgb.len(), 128 * 64 * 3);
        let cover = prepare_cover(RgbImage::new(90, 90), 128);
        assert_eq!((cover.width, cover.height), (90, 90));
    }

    #[test]
    fn remove_rechaza_rutas_fuera_de_custom_covers() {
        let root = std::env::temp_dir().join(format!("fp_covers_test_{}", std::process::id()));
        let base = root.join("custom_covers");
        fs::create_dir_all(&base).unwrap();
        let name = "fp_outside.txt";
        let outside = root.join(name);
        fs::write(&outside, b"x").unwrap();
        // Lexicamente empieza por custom_covers/, pero apunta fuera.
        let sneaky = base.join("..").join(name);
        assert!(sneaky.starts_with(&base));
        remove_file_inside(&base, &sneaky);
        assert!(outside.is_file());

        let inside = base.join("fp_test.jpg");
        fs::write(&inside, b"x").unwrap();
        remove_file_inside(&base, &inside);
        assert!(!inside.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn palette_prefers_saturated_color() {
        let mut img = RgbImage::new(64, 64);
        for (x, _, p) in img.enumerate_pixels_mut() {
            *p = if x < 40 { image::Rgb([20, 120, 230]) } else { image::Rgb([10, 10, 10]) };
        }
        let pal = dominant_palette(&img);
        assert!(pal[0][2] > 180, "{:?}", pal);
    }
}

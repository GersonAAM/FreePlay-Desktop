//! Gestion de portadas: miniaturas de YouTube cacheadas en disco y portadas
//! personalizadas elegidas por el usuario.
//!
//! - Miniaturas automaticas: `cache_dir()/freeplay/covers/{youtube_id}.jpg`
//! - Portadas propias:       `data_dir()/freeplay/custom_covers/`

use std::fs;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageReader, Limits, RgbImage};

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
/// sin franjas negras y la guarda en la cache local. Devuelve la ruta en disco.
pub async fn fetch_youtube_cover(http: &reqwest::Client, youtube_id: &str) -> Result<PathBuf> {
    if !is_valid_youtube_id(youtube_id) {
        bail!("ID de YouTube invalido: {youtube_id}");
    }
    let dest = youtube_cover_path(youtube_id);
    if dest.is_file() {
        return Ok(dest);
    }

    let mut last_err = None;
    for variant in ["maxresdefault", "hqdefault"] {
        let url = format!("https://i.ytimg.com/vi/{youtube_id}/{variant}.jpg");
        match net::send(http.get(&url)).await {
            Ok(resp) if resp.status().is_success() => {
                let bytes = match net::read_limited(resp, MAX_THUMBNAIL_BYTES).await {
                    Ok(b) => b,
                    Err(e) => {
                        last_err = Some(e);
                        continue;
                    }
                };
                let dest_clone = dest.clone();
                let res = tokio::task::spawn_blocking(move || -> Result<PathBuf> {
                    let img = decode_bytes_limited(&bytes)
                        .context("Miniatura con formato no soportado")?;
                    let square = square_crop(trim_letterbox(img));
                    save_jpeg_atomic(&square, &dest_clone)?;
                    Ok(dest_clone)
                })
                .await?;
                match res {
                    Ok(p) => return Ok(p),
                    Err(e) => last_err = Some(e),
                }
            }
            Ok(resp) => last_err = Some(anyhow::anyhow!("HTTP {} en {variant}", resp.status())),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("No se pudo descargar la miniatura")))
}

/// Copia una imagen elegida por el usuario a `custom_covers/`, normalizada a
/// un cuadrado. `key` identifica el destino (p. ej. `song_<id>` o `playlist_<id>`).
pub fn import_custom_cover(src: &Path, key: &str) -> Result<PathBuf> {
    let img = decode_file_limited(src)
        .with_context(|| format!("No se pudo abrir la imagen {}", src.display()))?;
    let square = square_crop(img);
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

/// Elimina las franjas negras superiores/inferiores que YouTube agrega
/// en las miniaturas 4:3 de videos 16:9.
fn trim_letterbox(img: DynamicImage) -> DynamicImage {
    let rgb = img.to_rgb8();
    let (w, h) = rgb.dimensions();
    if w == 0 || h < 8 {
        return img;
    }
    let row_is_dark = |y: u32| -> bool {
        let mut sum = 0u64;
        for x in (0..w).step_by(4) {
            let p = rgb.get_pixel(x, y);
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
        img.crop_imm(0, top, w, bottom - top)
    } else {
        img
    }
}

fn square_crop(img: DynamicImage) -> RgbImage {
    let (w, h) = img.dimensions();
    let side = w.min(h).max(1);
    let x = (w - side) / 2;
    let y = (h - side) / 2;
    let cropped = img.crop_imm(x, y, side, side);
    let target = side.min(MAX_COVER_SIDE);
    let resized = if target != side {
        cropped.resize_exact(target, target, FilterType::Lanczos3)
    } else {
        cropped
    };
    resized.to_rgb8()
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
    pub rgba: Vec<u8>,
    /// Color dominante y color secundario (para fondos ambientales).
    pub palette: [[u8; 3]; 2],
}

pub fn decode_cover(path: &Path) -> Result<DecodedCover> {
    let img = decode_file_limited(path)
        .with_context(|| format!("No se pudo decodificar {}", path.display()))?;
    let img = if img.width() > MAX_COVER_SIDE || img.height() > MAX_COVER_SIDE {
        img.resize(MAX_COVER_SIDE, MAX_COVER_SIDE, FilterType::Triangle)
    } else {
        img
    };
    let palette = dominant_palette(&img);
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Ok(DecodedCover {
        width: w as usize,
        height: h as usize,
        rgba: rgba.into_raw(),
        palette,
    })
}

/// Calcula dos colores representativos agrupando pixeles en un histograma
/// RGB de 4 bits por canal, ponderado por saturacion.
fn dominant_palette(img: &DynamicImage) -> [[u8; 3]; 2] {
    let small = img.resize_exact(32, 32, FilterType::Triangle).to_rgb8();
    let mut buckets = vec![(0f64, [0f64; 3]); 4096];
    for p in small.pixels() {
        let [r, g, b] = p.0;
        let max = r.max(g).max(b) as f64;
        let min = r.min(g).min(b) as f64;
        let sat = if max > 0.0 { (max - min) / max } else { 0.0 };
        let lum = max / 255.0;
        // Penaliza negros y blancos casi puros para evitar fondos grises.
        let weight = (0.15 + sat) * if lum < 0.12 || (sat < 0.08 && lum > 0.92) { 0.15 } else { 1.0 };
        let idx = ((r as usize >> 4) << 8) | ((g as usize >> 4) << 4) | (b as usize >> 4);
        let bucket = &mut buckets[idx];
        bucket.0 += weight;
        bucket.1[0] += r as f64 * weight;
        bucket.1[1] += g as f64 * weight;
        bucket.1[2] += b as f64 * weight;
    }
    let mut ranked: Vec<(f64, [u8; 3])> = buckets
        .into_iter()
        .filter(|(w, _)| *w > 0.0)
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
    ranked.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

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
        let trimmed = trim_letterbox(DynamicImage::ImageRgb8(img));
        assert_eq!(trimmed.height(), 270);
        let sq = square_crop(trimmed);
        assert_eq!(sq.width(), sq.height());
        assert_eq!(sq.get_pixel(0, 0).0, [200, 40, 60]);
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
        let pal = dominant_palette(&DynamicImage::ImageRgb8(img));
        assert!(pal[0][2] > 180, "{:?}", pal);
    }
}

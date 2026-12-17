//! Codigos para compartir playlists: el nombre y los enlaces de sus canciones
//! comprimidos en un texto que se pega en «Importar playlist». Importar un
//! codigo no necesita conexion.

use std::io::{Read, Write};

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};

use crate::core::database::Track;
use crate::core::youtube::{canonical_video_url, is_valid_youtube_id};

/// Prefijo que identifica un codigo de FreePlay.
pub const PREFIX: &str = "freeplay:";
const VERSION: u8 = 1;
/// Limites al importar un codigo ajeno.
const MAX_CODE_LEN: usize = 2 * 1024 * 1024;
const MAX_JSON_BYTES: u64 = 8 * 1024 * 1024;
const MAX_TRACKS: usize = 5000;
const MAX_TEXT_CHARS: usize = 200;

/// Contenido del codigo. Cada cancion va como `[id, titulo, canal, duracion]`:
/// el enlace se reconstruye a partir del ID de YouTube.
#[derive(Serialize, Deserialize)]
struct Payload {
    v: u8,
    n: String,
    t: Vec<(String, String, String, u64)>,
}

pub fn is_share_code(raw: &str) -> bool {
    raw.trim()
        .get(..PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
}

/// Genera el codigo de una playlist.
pub fn encode(name: &str, tracks: &[Track]) -> Result<String> {
    let payload = Payload {
        v: VERSION,
        n: name.to_string(),
        t: tracks
            .iter()
            .filter(|t| is_valid_youtube_id(&t.youtube_id))
            .map(|t| {
                (
                    t.youtube_id.clone(),
                    t.titulo.clone(),
                    t.canal.clone(),
                    t.duracion,
                )
            })
            .collect(),
    };
    if payload.t.is_empty() {
        bail!("La playlist no tiene canciones para compartir");
    }
    let json = serde_json::to_vec(&payload)?;
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
    enc.write_all(&json)?;
    Ok(format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(enc.finish()?)))
}

/// Lee un codigo y devuelve el nombre de la playlist y sus canciones.
pub fn decode(raw: &str) -> Result<(String, Vec<Track>)> {
    let raw = raw.trim();
    if !is_share_code(raw) {
        bail!("No es un codigo de playlist de FreePlay");
    }
    if raw.len() > MAX_CODE_LEN {
        bail!("El codigo es demasiado largo");
    }
    // Al copiar y pegar se pueden colar saltos de linea o espacios.
    let body: String = raw[PREFIX.len()..]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let compressed = URL_SAFE_NO_PAD
        .decode(body.as_bytes())
        .context("El codigo esta incompleto o dañado")?;
    let mut json = Vec::new();
    DeflateDecoder::new(compressed.as_slice())
        .take(MAX_JSON_BYTES + 1)
        .read_to_end(&mut json)
        .context("El codigo esta incompleto o dañado")?;
    if json.len() as u64 > MAX_JSON_BYTES {
        bail!("El codigo es demasiado grande");
    }
    let payload: Payload = serde_json::from_slice(&json).context("El codigo esta dañado")?;
    if payload.v != VERSION {
        bail!("Codigo de una version de FreePlay no compatible");
    }

    let mut seen = std::collections::HashSet::new();
    let tracks: Vec<Track> = payload
        .t
        .into_iter()
        .filter(|(id, ..)| seen.insert(id.clone()))
        .filter_map(|(id, title, channel, dur)| {
            let url = canonical_video_url(&id).ok()?;
            let title = clean_text(&title);
            Some(Track::new(
                id,
                if title.is_empty() {
                    "Sin titulo".to_string()
                } else {
                    title
                },
                clean_text(&channel),
                dur.min(24 * 3600),
                url,
            ))
        })
        .take(MAX_TRACKS)
        .collect();
    if tracks.is_empty() {
        bail!("El codigo no contiene canciones validas");
    }
    Ok((clean_text(&payload.n), tracks))
}

/// Texto recortado y sin caracteres de control.
fn clean_text(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str, title: &str) -> Track {
        Track::new(
            id,
            title,
            "Canal",
            200,
            format!("https://www.youtube.com/watch?v={id}"),
        )
    }

    #[test]
    fn codigo_ida_y_vuelta() {
        let tracks = vec![
            track("dQw4w9WgXcQ", "Canción uno"),
            track("abc12345678", "Dos"),
        ];
        let code = encode("Mis favoritas", &tracks).unwrap();
        assert!(is_share_code(&code));
        // Tolera espacios y saltos de linea al pegar.
        let pasted = format!("  {}\n{}  ", &code[..20], &code[20..]);
        let (name, out) = decode(&pasted).unwrap();
        assert_eq!(name, "Mis favoritas");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].titulo, "Canción uno");
        assert_eq!(
            out[1].url_permanente,
            "https://www.youtube.com/watch?v=abc12345678"
        );
    }

    #[test]
    fn rechaza_codigos_invalidos() {
        assert!(decode("freeplay:@@@").is_err());
        assert!(decode("https://open.spotify.com/playlist/x").is_err());
        assert!(encode("Vacia", &[]).is_err());
    }
}

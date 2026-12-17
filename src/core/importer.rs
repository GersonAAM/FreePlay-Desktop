//! Importacion de playlists publicas de YouTube Music, Spotify y Apple Music
//! a partir de su enlace, sin iniciar sesion en ninguna plataforma, y de
//! codigos para compartir generados por FreePlay.

use std::sync::OnceLock;

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde_json::Value;
use url::Url;

use crate::core::database::Track;
use crate::core::net;
use crate::core::share;
use crate::core::youtube::{
    canonical_playlist_url, is_youtube_url, normalize_youtube_url, youtube_playlist_param,
    TargetKind, YouTubeService,
};

/// Tamano maximo de una pagina HTML descargada al importar.
const MAX_HTML_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportSource {
    YouTube,
    Spotify,
    AppleMusic,
    /// Codigo para compartir generado por FreePlay.
    FreePlay,
}

impl ImportSource {
    pub fn label(self) -> &'static str {
        match self {
            ImportSource::YouTube => "YouTube Music",
            ImportSource::Spotify => "Spotify",
            ImportSource::AppleMusic => "Apple Music",
            ImportSource::FreePlay => "código de FreePlay",
        }
    }
}

/// Cancion leida de otra plataforma, pendiente de buscar en YouTube.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalTrack {
    pub title: String,
    pub artist: String,
    pub duration_secs: u64,
}

pub enum ImportedTracks {
    /// Ya son videos de YouTube.
    Resolved(Vec<Track>),
    /// Hay que buscar cada una en YouTube.
    External(Vec<ExternalTrack>),
}

pub struct ImportedPlaylist {
    pub name: String,
    pub source: ImportSource,
    pub tracks: ImportedTracks,
}

const PRIVATE_HINT: &str = "Verifica que la playlist sea publica y que el enlace este completo.";

pub fn detect_source(raw: &str) -> Option<ImportSource> {
    let raw = raw.trim();
    if share::is_share_code(raw) {
        return Some(ImportSource::FreePlay);
    }
    if raw.starts_with("spotify:playlist:") {
        return Some(ImportSource::Spotify);
    }
    if is_youtube_url(raw) {
        return Some(ImportSource::YouTube);
    }
    let host = parse_url(raw)?.host_str()?.to_lowercase();
    if host == "open.spotify.com" || host == "play.spotify.com" {
        Some(ImportSource::Spotify)
    } else if host == "music.apple.com" || host == "itunes.apple.com" {
        Some(ImportSource::AppleMusic)
    } else {
        None
    }
}

pub async fn fetch_playlist(yt: &YouTubeService, raw_url: &str) -> Result<ImportedPlaylist> {
    let raw = raw_url.trim();
    let source = detect_source(raw).context(
        "Enlace no reconocido. Pega un enlace de playlist de Spotify, YouTube Music o Apple Music.",
    )?;

    match source {
        ImportSource::FreePlay => {
            let (name, tracks) = share::decode(raw)?;
            Ok(ImportedPlaylist {
                name,
                source,
                tracks: ImportedTracks::Resolved(tracks),
            })
        }
        ImportSource::YouTube => {
            // Un enlace "watch?v=...&list=PL..." apunta a una cancion dentro de una
            // playlist: para importar interesa la playlist.
            let playlist_url = match youtube_playlist_param(raw) {
                Some(list_id) if list_id.starts_with("RD") => {
                    bail!("Los mix automaticos de YouTube no se pueden importar; usa una playlist guardada.")
                }
                Some(list_id) => canonical_playlist_url(&list_id)?,
                None => {
                    let target = normalize_youtube_url(raw)?;
                    if target.kind != TargetKind::Playlist {
                        bail!("El enlace es de un video, no de una playlist.");
                    }
                    target.canonical_url
                }
            };
            let (label, tracks) =
                yt.search_or_extract(&playlist_url, 0)
                    .await
                    .with_context(|| {
                        format!("No se pudo leer la playlist de YouTube. {PRIVATE_HINT}")
                    })?;
            let name = label.trim_start_matches("Playlist YT:").trim().to_string();
            Ok(ImportedPlaylist {
                name,
                source,
                tracks: ImportedTracks::Resolved(tracks),
            })
        }
        ImportSource::Spotify => {
            let id =
                spotify_playlist_id(raw).context("El enlace de Spotify no es de una playlist.")?;
            let html = fetch_html(&format!("https://open.spotify.com/embed/playlist/{id}")).await?;
            let (name, tracks) = parse_spotify_embed(&html)?;
            Ok(ImportedPlaylist {
                name,
                source,
                tracks: ImportedTracks::External(tracks),
            })
        }
        ImportSource::AppleMusic => {
            let url = parse_url(raw).context("Enlace de Apple Music invalido.")?;
            if !net::is_safe_https_url(&url, &["music.apple.com", "itunes.apple.com"]) {
                bail!("El enlace de Apple Music debe usar https y el dominio oficial.");
            }
            if !url.path().contains("/playlist/") {
                bail!("El enlace de Apple Music no es de una playlist.");
            }
            let html = fetch_html(url.as_str()).await?;
            let (name, tracks) = parse_apple_music(&html)?;
            Ok(ImportedPlaylist {
                name,
                source,
                tracks: ImportedTracks::External(tracks),
            })
        }
    }
}

async fn fetch_html(url: &str) -> Result<String> {
    net::ensure_online()?;
    let resp = net::send(
        net::http()?
            .get(url)
            .header("Accept-Language", "es,en;q=0.8"),
    )
    .await
    .context("No se pudo conectar. Revisa tu conexion a internet.")?;
    if !resp.status().is_success() {
        bail!("La plataforma respondio {}. {PRIVATE_HINT}", resp.status());
    }
    net::read_text_limited(resp, MAX_HTML_BYTES)
        .await
        .context("No se pudo leer la respuesta")
}

fn parse_url(raw: &str) -> Option<Url> {
    let with_scheme = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    Url::parse(&with_scheme).ok()
}

pub fn spotify_playlist_id(raw: &str) -> Option<String> {
    static ID_RE: OnceLock<Regex> = OnceLock::new();
    let id_re = ID_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9]{22}$").unwrap());

    let raw = raw.trim();
    let candidate = if let Some(rest) = raw.strip_prefix("spotify:playlist:") {
        rest.to_string()
    } else {
        let url = parse_url(raw)?;
        let segs: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
        let pos = segs.iter().position(|s| *s == "playlist")?;
        segs.get(pos + 1)?.to_string()
    };
    id_re.is_match(&candidate).then_some(candidate)
}

fn script_content<'a>(html: &'a str, open_tag_re: &Regex) -> Vec<&'a str> {
    open_tag_re
        .find_iter(html)
        .filter_map(|m| {
            let rest = &html[m.end()..];
            rest.find("</script>").map(|end| &rest[..end])
        })
        .collect()
}

pub fn parse_spotify_embed(html: &str) -> Result<(String, Vec<ExternalTrack>)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<script[^>]*id="__NEXT_DATA__"[^>]*>"#).unwrap());
    let raw = script_content(html, re)
        .into_iter()
        .next()
        .with_context(|| format!("Spotify no devolvio la playlist. {PRIVATE_HINT}"))?;
    let data: Value = serde_json::from_str(raw).context("Formato de Spotify no reconocido")?;
    let entity = data
        .pointer("/props/pageProps/state/data/entity")
        .with_context(|| format!("Spotify no devolvio la playlist. {PRIVATE_HINT}"))?;

    let name = entity
        .get("name")
        .or_else(|| entity.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("Playlist de Spotify")
        .trim()
        .to_string();

    let tracks: Vec<ExternalTrack> = entity
        .get("trackList")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|t| {
                    let title = t.get("title")?.as_str()?.trim().to_string();
                    if title.is_empty() {
                        return None;
                    }
                    Some(ExternalTrack {
                        title,
                        artist: t
                            .get("subtitle")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string(),
                        duration_secs: t.get("duration").and_then(Value::as_u64).unwrap_or(0)
                            / 1000,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    if tracks.is_empty() {
        bail!("La playlist de Spotify esta vacia o no es publica.");
    }
    Ok((name, tracks))
}

pub fn parse_apple_music(html: &str) -> Result<(String, Vec<ExternalTrack>)> {
    static LD_RE: OnceLock<Regex> = OnceLock::new();
    static SERVER_RE: OnceLock<Regex> = OnceLock::new();
    let ld_re = LD_RE
        .get_or_init(|| Regex::new(r#"<script[^>]*type="application/ld\+json"[^>]*>"#).unwrap());
    let server_re = SERVER_RE
        .get_or_init(|| Regex::new(r#"<script[^>]*id="serialized-server-data"[^>]*>"#).unwrap());

    // El ld+json trae nombre y canciones pero no los artistas.
    let mut name = String::new();
    let mut ld_tracks = Vec::new();
    for raw in script_content(html, ld_re) {
        let Ok(v) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if v.get("@type").and_then(Value::as_str) != Some("MusicPlaylist") {
            continue;
        }
        name = v
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if let Some(list) = v.get("track").and_then(Value::as_array) {
            ld_tracks = list
                .iter()
                .filter_map(|t| {
                    Some(ExternalTrack {
                        title: t.get("name")?.as_str()?.trim().to_string(),
                        artist: t
                            .pointer("/byArtist/name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string(),
                        duration_secs: t
                            .get("duration")
                            .and_then(Value::as_str)
                            .map(parse_iso8601_duration)
                            .unwrap_or(0),
                    })
                })
                .collect();
        }
        break;
    }

    // Los datos serializados de la pagina si incluyen el artista de cada cancion.
    let mut server_tracks = Vec::new();
    if let Some(raw) = script_content(html, server_re).into_iter().next() {
        if let Ok(v) = serde_json::from_str::<Value>(raw) {
            collect_apple_track_lockups(&v, &mut server_tracks);
        }
    }

    let tracks = if server_tracks.is_empty() {
        ld_tracks
    } else {
        server_tracks
    };
    if tracks.is_empty() {
        bail!("No se encontraron canciones en la playlist de Apple Music. {PRIVATE_HINT}");
    }
    if name.is_empty() {
        name = "Playlist de Apple Music".to_string();
    }
    Ok((name, tracks))
}

fn collect_apple_track_lockups(v: &Value, out: &mut Vec<ExternalTrack>) {
    match v {
        Value::Object(map) => {
            if map.get("itemKind").and_then(Value::as_str) == Some("trackLockup") {
                if let Some(items) = map.get("items").and_then(Value::as_array) {
                    out.extend(items.iter().filter_map(|it| {
                        let title = it.get("title")?.as_str()?.trim().to_string();
                        if title.is_empty() {
                            return None;
                        }
                        Some(ExternalTrack {
                            title,
                            artist: it
                                .get("artistName")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .trim()
                                .to_string(),
                            duration_secs: it.get("duration").and_then(Value::as_u64).unwrap_or(0)
                                / 1000,
                        })
                    }));
                }
                return;
            }
            for child in map.values() {
                collect_apple_track_lockups(child, out);
            }
        }
        Value::Array(arr) => {
            for child in arr {
                collect_apple_track_lockups(child, out);
            }
        }
        _ => {}
    }
}

/// Convierte duraciones ISO 8601 como `PT3M45S`, `PT1H2M3S` o `PT3M45.5S`
/// a segundos (redondeados).
pub fn parse_iso8601_duration(raw: &str) -> u64 {
    let Some(rest) = raw.trim().strip_prefix("PT") else {
        return 0;
    };
    let mut total = 0f64;
    let mut num = String::new();
    for c in rest.chars() {
        if c.is_ascii_digit() || c == '.' || c == ',' {
            num.push(if c == ',' { '.' } else { c });
            continue;
        }
        let n: f64 = num.parse().unwrap_or(0.0);
        num.clear();
        if !n.is_finite() || n < 0.0 {
            return 0;
        }
        total += match c {
            'H' => n * 3600.0,
            'M' => n * 60.0,
            'S' => n,
            _ => 0.0,
        };
    }
    if !total.is_finite() || total <= 0.0 {
        return 0;
    }
    // `as` satura en u64::MAX si el valor es enorme.
    total.round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detecta_plataformas() {
        assert_eq!(
            detect_source("https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M?si=abc"),
            Some(ImportSource::Spotify)
        );
        assert_eq!(
            detect_source(
                "https://music.youtube.com/playlist?list=PLx0sYbCqOb8TBPRdmBHs5Iftvv9TPboYG"
            ),
            Some(ImportSource::YouTube)
        );
        assert_eq!(
            detect_source("https://music.apple.com/us/playlist/todays-hits/pl.f4d106fed2bd41149aaacabb233eb5eb"),
            Some(ImportSource::AppleMusic)
        );
        assert_eq!(detect_source("https://example.com/playlist/1"), None);
        assert_eq!(
            detect_source("  FreePlay:abc"),
            Some(ImportSource::FreePlay)
        );
    }

    #[test]
    fn importa_codigo_de_freeplay_sin_red() {
        let tracks = vec![Track::new(
            "dQw4w9WgXcQ",
            "Uno",
            "Canal",
            213,
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        )];
        let code = share::encode("Compartida", &tracks).unwrap();
        crate::core::net::set_offline(true);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pl = rt
            .block_on(fetch_playlist(&YouTubeService::default_service(), &code))
            .unwrap();
        crate::core::net::set_offline(false);
        assert_eq!(pl.name, "Compartida");
        assert_eq!(pl.source, ImportSource::FreePlay);
        let ImportedTracks::Resolved(list) = pl.tracks else {
            panic!("se esperaban pistas resueltas")
        };
        assert_eq!(list[0].youtube_id, "dQw4w9WgXcQ");
    }

    #[test]
    fn extrae_id_de_spotify() {
        let id = "37i9dQZF1DXcBWIGoYBM5M";
        assert_eq!(
            spotify_playlist_id(&format!("https://open.spotify.com/playlist/{id}?si=x")).as_deref(),
            Some(id)
        );
        assert_eq!(
            spotify_playlist_id(&format!("open.spotify.com/intl-es/playlist/{id}")).as_deref(),
            Some(id)
        );
        assert_eq!(
            spotify_playlist_id(&format!("spotify:playlist:{id}")).as_deref(),
            Some(id)
        );
        assert_eq!(
            spotify_playlist_id("https://open.spotify.com/track/37i9dQZF1DXcBWIGoYBM5M"),
            None
        );
    }

    #[test]
    fn duracion_iso() {
        assert_eq!(parse_iso8601_duration("PT3M45S"), 225);
        assert_eq!(parse_iso8601_duration("PT1H2M3S"), 3723);
        assert_eq!(parse_iso8601_duration("PT58S"), 58);
        assert_eq!(parse_iso8601_duration("bad"), 0);
        assert_eq!(parse_iso8601_duration("PT3M45.5S"), 226);
        assert_eq!(parse_iso8601_duration("PT0.4S"), 0);
        assert_eq!(parse_iso8601_duration("PT99999999999999999999H"), u64::MAX);
    }

    #[test]
    fn lee_embed_de_spotify() {
        let html = r#"<html><script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"state":{"data":{"entity":{"name":"Mix","trackList":[{"title":"DtMF","subtitle":"Bad Bunny","duration":237117},{"title":"","subtitle":"x","duration":1}]}}}}}}</script></html>"#;
        let (name, tracks) = parse_spotify_embed(html).unwrap();
        assert_eq!(name, "Mix");
        assert_eq!(
            tracks,
            vec![ExternalTrack {
                title: "DtMF".into(),
                artist: "Bad Bunny".into(),
                duration_secs: 237
            }]
        );
    }

    #[test]
    fn lee_apple_music_con_artistas() {
        let html = r#"<script type="application/ld+json">{"@type":"MusicPlaylist","name":"Hits","track":[{"@type":"MusicRecording","name":"BbY WOW","duration":"PT3M45S"}]}</script>
<script type="application/json" id="serialized-server-data">{"data":[{"sections":[{"itemKind":"trackLockup","items":[{"title":"BbY WOW","artistName":"KAROL G","duration":225835}]}]}]}</script>"#;
        let (name, tracks) = parse_apple_music(html).unwrap();
        assert_eq!(name, "Hits");
        assert_eq!(tracks[0].artist, "KAROL G");
        assert_eq!(tracks[0].duration_secs, 225);
    }

    #[test]
    fn apple_music_usa_ld_json_como_respaldo() {
        let html = r#"<script type="application/ld+json">{"@type":"MusicPlaylist","name":"Hits","track":[{"@type":"MusicRecording","name":"Housewife","duration":"PT3M28S"}]}</script>"#;
        let (_, tracks) = parse_apple_music(html).unwrap();
        assert_eq!(tracks[0].title, "Housewife");
        assert_eq!(tracks[0].duration_secs, 208);
    }
}

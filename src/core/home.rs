//! Contenido personalizado de la pantalla de Inicio: lo nuevo de los artistas
//! que mas escuchas y sus albumes, guardado en disco para mostrarlo al instante.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::core::database::Track;
use crate::core::recommender::{artist_key, ListeningStats};
use crate::core::youtube::YouTubeService;

/// Artistas que alimentan el Inicio.
pub const HOME_ARTISTS: usize = 6;
/// Lanzamientos recientes que se consultan por artista.
const RELEASES_PER_ARTIST: usize = 3;
/// Canciones nuevas que se toman de cada artista y en total.
const NEW_TRACKS_PER_ARTIST: usize = 4;
const NEW_TRACKS_MAX: usize = 24;
/// Consultas a yt-dlp en paralelo.
const MAX_CONCURRENT: usize = 2;
/// Antiguedad a partir de la cual el contenido se vuelve a pedir.
pub const FEED_TTL_SECS: f64 = 6.0 * 3600.0;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistChannel {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeAlbum {
    /// ID de la playlist de YouTube del lanzamiento.
    pub id: String,
    pub title: String,
    pub artist: String,
    pub tracks: Vec<Track>,
}

impl HomeAlbum {
    pub fn kind_label(&self) -> &'static str {
        match self.tracks.len() {
            0..=3 => "Sencillo",
            4..=6 => "EP",
            _ => "Álbum",
        }
    }

    pub fn total_secs(&self) -> u64 {
        self.tracks.iter().map(|t| t.duracion).sum()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HomeFeed {
    /// Momento (unix) en que se armo el contenido.
    pub updated_at: f64,
    /// Artistas con los que se armo, para saber si cambiaron.
    pub artist_keys: Vec<String>,
    pub new_tracks: Vec<Track>,
    pub albums: Vec<HomeAlbum>,
    /// Canales ya resueltos por artista, para no buscarlos otra vez.
    #[serde(default)]
    pub channels: HashMap<String, ArtistChannel>,
}

impl HomeFeed {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(encoded) = serde_json::to_string(self) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, encoded).is_ok() {
                let _ = fs::rename(&tmp, path);
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.new_tracks.is_empty() && self.albums.is_empty()
    }

    /// Hay que volver a pedirlo: es viejo o los artistas principales cambiaron.
    pub fn is_stale(&self, keys: &[String], now: f64) -> bool {
        if now - self.updated_at > FEED_TTL_SECS {
            return true;
        }
        let current: HashSet<&String> = self.artist_keys.iter().collect();
        let wanted: HashSet<&String> = keys.iter().collect();
        current != wanted
    }
}

/// Artistas mas afines: escuchas completas pesan mas, los saltos restan y
/// cada cancion guardada en la biblioteca suma.
pub fn top_artists(stats: &ListeningStats, library: &[Track], n: usize) -> Vec<String> {
    let mut score: HashMap<String, f64> = HashMap::new();
    for (key, a) in &stats.artists {
        let s = a.completes as f64 * 3.0 + a.partials as f64 + a.plays as f64 * 0.5
            - a.skips as f64 * 2.0;
        *score.entry(key.clone()).or_default() += s;
    }
    for track in library {
        *score.entry(artist_key(track)).or_default() += 2.0;
    }
    let mut ranked: Vec<(String, f64)> = score
        .into_iter()
        .filter(|(k, s)| *s > 0.0 && !k.trim().is_empty() && k != "desconocido")
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.into_iter().take(n).map(|(k, _)| k).collect()
}

/// Arma el contenido del Inicio para los artistas dados (en orden de afinidad).
/// Los artistas sin canal o sin lanzamientos simplemente no aparecen.
pub async fn build_feed(
    yt: &YouTubeService,
    keys: Vec<String>,
    mut channels: HashMap<String, ArtistChannel>,
    now: f64,
) -> HomeFeed {
    let limit = Arc::new(Semaphore::new(MAX_CONCURRENT));

    // 1. Canal oficial de cada artista que aun no conocemos.
    let mut set = JoinSet::new();
    for key in keys.iter().filter(|k| !channels.contains_key(*k)) {
        let (yt, key, limit) = (yt.clone(), key.clone(), limit.clone());
        set.spawn(async move {
            let _permit = limit.acquire_owned().await.ok()?;
            let found = yt.find_artist_channel(&key).await;
            found.map(|(id, name)| (key, ArtistChannel { id, name }))
        });
    }
    while let Some(res) = set.join_next().await {
        if let Ok(Some((key, ch))) = res {
            channels.insert(key, ch);
        }
    }

    // 2. Lanzamientos recientes de cada artista.
    let mut set = JoinSet::new();
    for (idx, key) in keys.iter().enumerate() {
        let Some(ch) = channels.get(key).cloned() else {
            continue;
        };
        let (yt, limit) = (yt.clone(), limit.clone());
        set.spawn(async move {
            let _permit = limit.acquire_owned().await.ok()?;
            let releases = yt
                .channel_releases(&ch.id, RELEASES_PER_ARTIST)
                .await
                .ok()?;
            Some((idx, ch.name, releases))
        });
    }
    let mut releases: Vec<(usize, usize, String, String, String)> = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok(Some((idx, artist, list))) = res {
            for (rank, (id, title)) in list.into_iter().enumerate() {
                releases.push((idx, rank, id, title, artist.clone()));
            }
        }
    }

    // 3. Canciones de cada lanzamiento.
    let mut set = JoinSet::new();
    for (idx, rank, id, title, artist) in releases {
        let (yt, limit) = (yt.clone(), limit.clone());
        set.spawn(async move {
            let _permit = limit.acquire_owned().await.ok()?;
            let tracks = yt.playlist_tracks(&id).await.ok()?;
            (!tracks.is_empty()).then_some((
                idx,
                rank,
                HomeAlbum {
                    id,
                    title,
                    artist,
                    tracks,
                },
            ))
        });
    }
    let mut found: Vec<(usize, usize, HomeAlbum)> = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok(Some(item)) = res {
            found.push(item);
        }
    }

    // Lo mas nuevo de cada artista primero, alternando entre artistas.
    found.sort_by_key(|(idx, rank, _)| (*rank, *idx));
    let new_tracks = interleave_new_tracks(&found);
    HomeFeed {
        updated_at: now,
        artist_keys: keys,
        new_tracks,
        albums: found.into_iter().map(|(_, _, album)| album).collect(),
        channels,
    }
}

/// Toma las canciones mas recientes de cada artista y las alterna para que
/// ninguno acapare la seccion.
fn interleave_new_tracks(found: &[(usize, usize, HomeAlbum)]) -> Vec<Track> {
    let mut per_artist: Vec<(usize, Vec<&Track>)> = Vec::new();
    let mut by_artist: Vec<&(usize, usize, HomeAlbum)> = found.iter().collect();
    by_artist.sort_by_key(|(idx, rank, _)| (*idx, *rank));
    for (idx, _, album) in by_artist {
        let found = per_artist.iter().position(|(i, _)| i == idx);
        let pos = found.unwrap_or_else(|| {
            per_artist.push((*idx, Vec::new()));
            per_artist.len() - 1
        });
        let slot = &mut per_artist[pos].1;
        for t in &album.tracks {
            if slot.len() < NEW_TRACKS_PER_ARTIST {
                slot.push(t);
            }
        }
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for round in 0..NEW_TRACKS_PER_ARTIST {
        for (_, tracks) in &per_artist {
            if let Some(t) = tracks.get(round) {
                if out.len() < NEW_TRACKS_MAX && seen.insert(t.youtube_id.clone()) {
                    out.push((*t).clone());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::recommender::ArtistStats;

    fn track(id: &str, title: &str, canal: &str) -> Track {
        Track::new(
            id,
            title,
            canal,
            200,
            format!("https://www.youtube.com/watch?v={id}"),
        )
    }

    fn album(id: &str, artist: &str, ids: &[&str]) -> HomeAlbum {
        HomeAlbum {
            id: id.to_string(),
            title: id.to_string(),
            artist: artist.to_string(),
            tracks: ids.iter().map(|v| track(v, v, artist)).collect(),
        }
    }

    #[test]
    fn top_artists_prefers_completed_listens() {
        let mut stats = ListeningStats::default();
        stats.artists.insert(
            "artista a".into(),
            ArtistStats {
                plays: 10,
                completes: 9,
                partials: 0,
                skips: 0,
            },
        );
        stats.artists.insert(
            "artista b".into(),
            ArtistStats {
                plays: 10,
                completes: 0,
                partials: 0,
                skips: 10,
            },
        );
        let library = vec![track("aaaaaaaaaaa", "Cancion", "Artista C")];
        let top = top_artists(&stats, &library, 5);
        assert_eq!(top, ["artista a", "artista c"]);
    }

    #[test]
    fn new_tracks_alternate_between_artists() {
        let found = vec![
            (0, 0, album("A1", "A", &["a1", "a2", "a3", "a4", "a5"])),
            (1, 0, album("B1", "B", &["b1"])),
            (1, 1, album("B2", "B", &["b2", "b3"])),
        ];
        let ids: Vec<String> = interleave_new_tracks(&found)
            .into_iter()
            .map(|t| t.youtube_id)
            .collect();
        assert_eq!(ids, ["a1", "b1", "a2", "b2", "a3", "b3", "a4"]);
    }

    #[test]
    fn feed_is_stale_when_artists_change() {
        let feed = HomeFeed {
            updated_at: 1000.0,
            artist_keys: vec!["a".into(), "b".into()],
            ..Default::default()
        };
        assert!(!feed.is_stale(&["b".into(), "a".into()], 1001.0));
        assert!(feed.is_stale(&["a".into(), "c".into()], 1001.0));
        assert!(feed.is_stale(&["a".into(), "b".into()], 1000.0 + FEED_TTL_SECS + 1.0));
    }
}

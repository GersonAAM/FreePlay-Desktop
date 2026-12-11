use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use regex::Regex;
use serde_json::Value;
use strsim::jaro_winkler;
use tokio::process::Command;
use tokio::sync::Mutex;

use url::Url;

use crate::core::database::Track;
use crate::core::net;
use crate::core::text::{brackets_re as bracket_noise_re, collapse_spaces, multi_space_re, strip_accents as strip_combining_accents, TITLE_SEPARATORS};
use crate::core::youtube::{
    canonical_video_url, configure_tokio_cmd, normalize_youtube_url, resolve_tool_bin,
    TargetKind, YTDLP_QUERY_TIMEOUT,
};

/// Tamano maximo de una respuesta JSON de letras o subtitulos.
const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;

const USER_AGENT: &str = "FreePlay/2.0.0 (https://github.com/GersonAAM/freeplay)";
pub const LYRICS_CACHE_TAG: &str = "[fp_ver:2]";
const MAX_LYRICS_CACHE: usize = 32;

fn lrc_multi_ts_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[(\d{1,3}):(\d{2}(?:\.\d{1,3})?)\]").unwrap())
}

fn lrc_meta_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\[[a-zA-Z_]{2,14}:[^\]]*\]$").unwrap())
}

fn lrc_offset_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^\[offset:\s*([+-]?\d+)\s*\]$").unwrap())
}

fn enhanced_word_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"<(\d{1,3}):(\d{2}(?:\.\d{1,3})?)>\s*([^<]+)").unwrap())
}

fn music_symbol_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\u2669-\u266f]+").unwrap())
}

fn feat_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\s*[\(\[]?\b(?:feat|ft|featuring)\.?\b[^\)\]]*[\)\]]?").unwrap()
    })
}

fn feat_extract_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b(?:feat|ft|featuring)\.?\s+([^\)\]\n]+)").unwrap())
}

fn video_noise_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:official\s+music\s+video|official\s+lyric\s+video|official\s+video|video\s+oficial|music\s+video|visual\s+video|visualizer|official\s+audio|audio\s+oficial|lyric\s+video|lyrics|lyric|letra\s+completa|con\s+letra|letra|audio|videoclip|oficial|remastered|remaster|bonus\s+track|hd|4k|8k|hq|1080p|720p|mv)\b"
        ).unwrap()
    })
}

fn artist_split_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\s*(?:&|,|;|/|\bx\b|\by\b|\band\b|\bfeat\.?\b|\bft\.?\b|\bfeaturing\b|\bcon\b|\bwith\b)\s*"
        ).unwrap()
    })
}

fn channel_suffix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:\s*-\s*topic\b|\bvevo\b|\bofficial\b|\boficial\b)").unwrap()
    })
}

fn label_word_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b(?:music|records)\b").unwrap())
}

fn non_word_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[^\p{L}\p{N}_\s]+").unwrap())
}

fn version_mods() -> &'static [(&'static str, Regex)] {
    static MODS: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    MODS.get_or_init(|| {
        vec![
            ("live", Regex::new(r"(?i)\b(?:en\s+vivo|live)\b").unwrap()),
            ("remix", Regex::new(r"(?i)\bremix\b").unwrap()),
            ("sped_up", Regex::new(r"(?i)\bsped\s+up\b").unwrap()),
            ("slowed", Regex::new(r"(?i)\bslowed\b").unwrap()),
            ("nightcore", Regex::new(r"(?i)\bnightcore\b").unwrap()),
            (
                "acoustic",
                Regex::new(r"(?i)\b(?:acoustic|acustico|unplugged)\b").unwrap(),
            ),
            ("instrumental", Regex::new(r"(?i)\binstrumental\b").unwrap()),
            (
                "karaoke",
                Regex::new(r"(?i)\b(?:karaoke|tribute)\b").unwrap(),
            ),
            ("cover", Regex::new(r"(?i)\bcover\b").unwrap()),
        ]
    })
}

#[derive(Debug, Clone)]
pub struct LyricWord {
    pub text: String,
    pub start_sec: f64,
    pub end_sec: f64,
}

#[derive(Debug, Clone)]
pub struct LyricLine {
    pub start_sec: f64,
    pub text: String,
    pub words: Vec<LyricWord>,
}

#[derive(Debug, Clone)]
pub struct LyricsDocument {
    pub youtube_id: String,
    pub synced: bool,
    pub source: String,
    pub lines: Vec<LyricLine>,
    pub raw_text: String,
    pub network_verified: bool,
}

pub fn is_verified_lyrics_payload(raw_text: Option<&str>) -> bool {
    raw_text
        .unwrap_or("")
        .trim_start()
        .starts_with(LYRICS_CACHE_TAG)
}

pub fn tag_verified_lyrics(raw_text: &str) -> String {
    let cleaned = raw_text.trim();
    if cleaned.is_empty() {
        return String::new();
    }
    if cleaned.starts_with(LYRICS_CACHE_TAG) {
        return cleaned.to_string();
    }
    format!("{LYRICS_CACHE_TAG}\n{cleaned}")
}

fn ts_to_seconds(mins: &str, secs: &str) -> f64 {
    let m: f64 = mins.parse().unwrap_or(0.0);
    let s: f64 = secs.parse().unwrap_or(0.0);
    m * 60.0 + s
}

fn format_lrc_ts(seconds: f64) -> String {
    let sec = seconds.max(0.0);
    let mins = (sec / 60.0).floor() as u64;
    let rem = sec - (mins as f64) * 60.0;
    format!("{mins:02}:{rem:05.2}")
}

pub fn max_lrc_timestamp(raw_text: &str) -> f64 {
    let mut best = 0.0_f64;
    for cap in lrc_multi_ts_re().captures_iter(raw_text) {
        let ts = ts_to_seconds(&cap[1], &cap[2]);
        if ts > best {
            best = ts;
        }
    }
    best
}

fn extract_version_flags(raw_text: &str) -> HashSet<&'static str> {
    let lowered = strip_combining_accents(&raw_text.to_lowercase());
    version_mods()
        .iter()
        .filter(|(_, pat)| pat.is_match(&lowered))
        .map(|(flag, _)| *flag)
        .collect()
}

fn norm_song_title(raw: &str, strip_brackets: bool) -> String {
    let mut text = strip_combining_accents(&raw.to_lowercase());
    text = feat_re().replace_all(&text, " ").into_owned();
    if strip_brackets {
        text = bracket_noise_re().replace_all(&text, " ").into_owned();
    }
    text = video_noise_re().replace_all(&text, " ").into_owned();
    text = non_word_re().replace_all(&text, " ").into_owned();
    let cleaned = collapse_spaces(&text);
    if !cleaned.is_empty() {
        return cleaned;
    }
    let fb = strip_combining_accents(&raw.to_lowercase());
    let fb2 = non_word_re().replace_all(&fb, " ");
    collapse_spaces(&fb2)
}

fn norm_artist_name(raw: &str) -> String {
    let text = strip_combining_accents(&raw.to_lowercase());
    let text = channel_suffix_re().replace_all(&text, " ");
    let text = non_word_re().replace_all(&text, " ");
    collapse_spaces(&text)
}

fn extract_artists(raw_artist: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for part in artist_split_re().split(raw_artist) {
        let norm = norm_artist_name(part);
        if !norm.is_empty() && seen.insert(norm.clone()) {
            result.push(norm.clone());
        }
        let trimmed = multi_space_re()
            .replace_all(&label_word_re().replace_all(&norm, " "), " ")
            .trim()
            .to_string();
        if !trimmed.is_empty() && seen.insert(trimmed.clone()) {
            result.push(trimmed);
        }
    }
    result
}

fn extract_feat_artists(raw_title: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for cap in feat_extract_re().captures_iter(raw_title) {
        for art in extract_artists(&cap[1]) {
            if seen.insert(art.clone()) {
                found.push(art);
            }
        }
    }
    found
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SearchSpec {
    song_query: String,
    alt_song_query: String,
    query_artist: String,
    allowed_artists: Vec<String>,
}

fn artist_similarity(allowed_artists: &[String], cand_artist_raw: &str) -> f64 {
    if allowed_artists.is_empty() || cand_artist_raw.trim().is_empty() {
        return 0.0;
    }
    let cand_full = norm_artist_name(cand_artist_raw);
    if cand_full.is_empty() {
        return 0.0;
    }
    let mut cand_list = extract_artists(cand_artist_raw);
    if !cand_list.contains(&cand_full) {
        cand_list.push(cand_full.clone());
    }

    let mut best = 0.0_f64;
    for ea in allowed_artists {
        if ea.is_empty() {
            continue;
        }
        if ea == &cand_full {
            return 1.0;
        }
        for ca in &cand_list {
            if ca.is_empty() {
                continue;
            }
            if ea == ca {
                return 1.0;
            }
            if ea.len() >= 6 && cand_full.contains(ea.as_str()) {
                best = best.max(0.94);
                continue;
            }
            if ca.len() >= 6 && ea.contains(ca.as_str()) {
                best = best.max(0.92);
                continue;
            }
            let ratio = jaro_winkler(ea, ca);
            if ea.len().max(ca.len()) <= 5 {
                if ratio >= 0.88 {
                    best = best.max(ratio);
                }
            } else {
                best = best.max(ratio);
            }
        }
    }
    best
}

fn clean_lyric_text(raw: &str) -> String {
    let no_sym = music_symbol_re().replace_all(raw, "");
    let no_zw = no_sym.replace('\u{200b}', "");
    collapse_spaces(no_zw.trim())
}

fn interpolate_words(text: &str, start_sec: f64, next_start: f64) -> Vec<LyricWord> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.is_empty() {
        return Vec::new();
    }
    // Se cuentan caracteres, no bytes: "canción" pesa 7, no 8.
    let natural_span: f64 = tokens
        .iter()
        .map(|w| 0.14 + 0.068 * (w.chars().count() as f64))
        .sum();
    let available = (next_start - start_sec - 0.08).max(0.35);
    let sung_span = available.min((natural_span * 1.45).max(1.1));

    let weights: Vec<f64> = tokens
        .iter()
        .map(|w| {
            let base = (w.chars().count() as f64).max(1.5);
            let pause = if w.ends_with([',', '.', ';', '?', '!']) {
                1.1
            } else {
                0.0
            };
            base + pause
        })
        .collect();
    let total_w: f64 = weights.iter().sum::<f64>().max(1.0);

    let mut words = Vec::with_capacity(tokens.len());
    let mut cursor = start_sec;
    for (tok, w) in tokens.iter().zip(weights.iter()) {
        let dur = sung_span * (w / total_w);
        let end = cursor + dur.max(0.06);
        words.push(LyricWord {
            text: (*tok).to_string(),
            start_sec: cursor,
            end_sec: end,
        });
        cursor = end;
    }
    words
}

pub fn parse_lyrics_payload(
    youtube_id: &str,
    raw_text: &str,
    duration: f64,
    source: &str,
) -> LyricsDocument {
    let cleaned_payload = raw_text.trim();
    if cleaned_payload.is_empty() {
        return LyricsDocument {
            youtube_id: youtube_id.to_string(),
            synced: false,
            source: "Sin letra".to_string(),
            lines: Vec::new(),
            raw_text: String::new(),
            network_verified: true,
        };
    }

    let mut offset_sec = 0.0_f64;
    let raw_lines: Vec<&str> = cleaned_payload.lines().collect();
    for raw_line in &raw_lines {
        if let Some(cap) = lrc_offset_re().captures(raw_line.trim()) {
            if let Ok(ms) = cap[1].parse::<i64>() {
                offset_sec = (ms as f64) / 1000.0;
            }
            break;
        }
    }

    let mut timed_entries: Vec<(f64, String)> = Vec::new();
    for raw_line in &raw_lines {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let matches: Vec<regex::Captures<'_>> = lrc_multi_ts_re().captures_iter(line).collect();
        if matches.is_empty() {
            continue;
        }
        let content_start = matches.last().unwrap().get(0).unwrap().end();
        let body = line[content_start..].trim().to_string();
        for cap in &matches {
            let ts = (ts_to_seconds(&cap[1], &cap[2]) - offset_sec).max(0.0);
            timed_entries.push((ts, body.clone()));
        }
    }

    if !timed_entries.is_empty() {
        timed_entries.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut lines: Vec<LyricLine> = Vec::with_capacity(timed_entries.len());
        let total = timed_entries.len();

        for (idx, (start_sec, raw_body)) in timed_entries.iter().enumerate() {
            let start_sec = *start_sec;
            let next_start = if idx + 1 < total {
                (start_sec + 0.35).max(timed_entries[idx + 1].0)
            } else {
                duration.max(start_sec + 5.0)
            };

            let enh_matches: Vec<regex::Captures<'_>> =
                enhanced_word_re().captures_iter(raw_body).collect();
            if !enh_matches.is_empty() {
                let mut words = Vec::new();
                let mut text_parts = Vec::new();
                for (w_idx, wm) in enh_matches.iter().enumerate() {
                    let w_start = (ts_to_seconds(&wm[1], &wm[2]) - offset_sec).max(0.0);
                    let w_text = clean_lyric_text(&wm[3]);
                    if w_text.is_empty() {
                        continue;
                    }
                    let w_end = if w_idx + 1 < enh_matches.len() {
                        let nxt = &enh_matches[w_idx + 1];
                        let next_w_ts = (ts_to_seconds(&nxt[1], &nxt[2]) - offset_sec).max(0.0);
                        (w_start + 0.08).max(next_w_ts)
                    } else {
                        (w_start + 0.25).max(next_start.min(w_start + 1.2))
                    };
                    for sub_tok in w_text.split_whitespace() {
                        text_parts.push(sub_tok.to_string());
                        words.push(LyricWord {
                            text: sub_tok.to_string(),
                            start_sec: w_start,
                            end_sec: w_end,
                        });
                    }
                }
                let full_text = if text_parts.is_empty() {
                    words.clear();
                    "[ ~ ~ ~ ]".to_string()
                } else {
                    text_parts.join(" ")
                };
                lines.push(LyricLine {
                    start_sec,
                    text: full_text,
                    words,
                });
            } else {
                let text = clean_lyric_text(raw_body);
                if text.is_empty() {
                    if lines
                        .last()
                        .map(|l| l.text == "[ ~ ~ ~ ]")
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    lines.push(LyricLine {
                        start_sec,
                        text: "[ ~ ~ ~ ]".to_string(),
                        words: Vec::new(),
                    });
                    continue;
                }
                let words = interpolate_words(&text, start_sec, next_start);
                lines.push(LyricLine {
                    start_sec,
                    text,
                    words,
                });
            }
        }

        return LyricsDocument {
            youtube_id: youtube_id.to_string(),
            synced: true,
            source: source.to_string(),
            lines,
            raw_text: cleaned_payload.to_string(),
            network_verified: true,
        };
    }

    let plain_rows: Vec<String> = raw_lines
        .iter()
        .filter(|ln| !lrc_meta_tag_re().is_match(ln.trim()))
        .map(|ln| clean_lyric_text(ln))
        .filter(|s| !s.is_empty())
        .collect();

    if plain_rows.is_empty() {
        return LyricsDocument {
            youtube_id: youtube_id.to_string(),
            synced: false,
            source: "Sin letra".to_string(),
            lines: Vec::new(),
            raw_text: String::new(),
            network_verified: true,
        };
    }

    let span_dur = duration.max(180.0);
    let t_begin = span_dur * 0.05;
    let t_end = (t_begin + 15.0).max(span_dur * 0.94);
    let step = (t_end - t_begin) / (plain_rows.len().max(1) as f64);

    let plain_lines = plain_rows
        .into_iter()
        .enumerate()
        .map(|(i, ln)| LyricLine {
            start_sec: t_begin + (i as f64) * step,
            text: ln,
            words: Vec::new(),
        })
        .collect();

    LyricsDocument {
        youtube_id: youtube_id.to_string(),
        synced: false,
        source: if source == "Offline" {
            "Offline".to_string()
        } else {
            "Texto".to_string()
        },
        lines: plain_lines,
        raw_text: cleaned_payload.to_string(),
        network_verified: true,
    }
}

pub fn find_active_line_index(doc: &LyricsDocument, time_pos: f64) -> isize {
    if doc.lines.is_empty() {
        return -1;
    }
    if time_pos + 0.08 < doc.lines[0].start_sec {
        return -1;
    }
    let mut lo = 0isize;
    let mut hi = (doc.lines.len() as isize) - 1;
    let mut ans = 0isize;
    while lo <= hi {
        let mid = (lo + hi) / 2;
        if doc.lines[mid as usize].start_sec <= time_pos + 0.08 {
            ans = mid;
            lo = mid + 1;
        } else {
            hi = mid - 1;
        }
    }
    ans
}

#[derive(Default)]
struct LyricsCache {
    map: HashMap<String, LyricsDocument>,
    order: VecDeque<String>,
}

impl LyricsCache {
    fn get(&mut self, vid: &str) -> Option<LyricsDocument> {
        let hit = self.map.get(vid)?.clone();
        self.order.retain(|id| id != vid);
        self.order.push_back(vid.to_string());
        Some(hit)
    }

    fn insert(&mut self, doc: LyricsDocument) {
        let vid = doc.youtube_id.clone();
        self.map.insert(vid.clone(), doc);
        self.order.retain(|id| id != &vid);
        self.order.push_back(vid);
        while self.order.len() > MAX_LYRICS_CACHE {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
    }

    fn remove(&mut self, vid: &str) {
        self.map.remove(vid);
        self.order.retain(|id| id != vid);
    }
}

#[derive(Clone)]
pub struct LyricsService {
    cache: Arc<Mutex<LyricsCache>>,
    /// Busquedas en curso por video, para no repetir la misma en paralelo.
    inflight: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    http: reqwest::Client,
}

impl LyricsService {
    pub fn new() -> Self {
        Self {
            cache: Arc::new(Mutex::new(LyricsCache::default())),
            inflight: Arc::new(Mutex::new(HashMap::new())),
            http: net::build_http_client(USER_AGENT, Duration::from_secs(5)),
        }
    }

    pub async fn get_cached(&self, youtube_id: &str) -> Option<LyricsDocument> {
        self.cache.lock().await.get(youtube_id)
    }

    pub async fn put_cached(&self, doc: LyricsDocument) {
        self.cache.lock().await.insert(doc);
    }

    pub async fn invalidate(&self, youtube_id: &str) {
        self.cache.lock().await.remove(youtube_id);
    }

    fn build_search_specs(
        track: &Track,
        extra_artist: Option<&str>,
        extra_track: Option<&str>,
    ) -> Vec<SearchSpec> {
        let raw_title = track.titulo.trim();
        let feat_artists = extract_feat_artists(raw_title);
        let mut specs = Vec::new();

        let mut append_spec = |song_raw: &str, artist_raw: &str| {
            let song_q = norm_song_title(song_raw, true);
            let mut alt_q = norm_song_title(song_raw, false);
            if alt_q.is_empty() {
                alt_q = song_q.clone();
            }
            if song_q.is_empty() {
                return;
            }
            let extracted = extract_artists(artist_raw);
            let full_artist = norm_artist_name(artist_raw);
            let mut allowed = Vec::new();
            for cand in std::iter::once(full_artist.clone())
                .chain(extracted.iter().cloned())
                .chain(feat_artists.iter().cloned())
            {
                if !cand.is_empty() && !allowed.contains(&cand) {
                    allowed.push(cand);
                }
            }
            if allowed.is_empty() {
                return;
            }
            let mut query_candidates = vec![extracted
                .first()
                .cloned()
                .unwrap_or_else(|| allowed[0].clone())];
            if !full_artist.is_empty() && !query_candidates.contains(&full_artist) {
                query_candidates.push(full_artist);
            }
            for q_art in query_candidates {
                specs.push(SearchSpec {
                    song_query: song_q.clone(),
                    alt_song_query: alt_q.clone(),
                    query_artist: q_art,
                    allowed_artists: allowed.clone(),
                });
            }
        };

        if let Some(ea) = extra_artist {
            append_spec(extra_track.unwrap_or(raw_title), ea);
            if let Some(et) = extra_track {
                if norm_song_title(et, true) != norm_song_title(raw_title, true) {
                    append_spec(raw_title, ea);
                }
            }
        }

        let title_no_brackets = bracket_noise_re().replace_all(raw_title, " ");
        for sep in TITLE_SEPARATORS {
            if let Some((left, right)) = title_no_brackets.split_once(sep) {
                let n_left = norm_song_title(left, true);
                let n_right = norm_song_title(right, true);
                if !n_left.is_empty() && !n_right.is_empty() && n_left != n_right {
                    append_spec(right, left);
                    append_spec(left, right);
                }
                break;
            }
        }

        if !track.canal.trim().is_empty() && track.canal.trim().to_lowercase() != "desconocido" {
            append_spec(raw_title, &track.canal);
        }

        let mut deduped = Vec::new();
        let mut seen = HashSet::new();
        for sp in specs {
            if seen.insert(sp.clone()) {
                deduped.push(sp);
                if deduped.len() >= 6 {
                    break;
                }
            }
        }
        deduped
    }

    fn score_lrclib_item(
        item: &Value,
        spec: &SearchSpec,
        track_flags: &HashSet<&'static str>,
        target_dur: f64,
    ) -> Option<(f64, Option<String>, Option<String>, f64)> {
        let obj = item.as_object()?;
        if obj.get("instrumental").and_then(|v| v.as_bool()) == Some(true)
            && !track_flags.contains("instrumental")
        {
            return None;
        }
        let cand_title_raw = obj.get("trackName").and_then(|v| v.as_str()).unwrap_or("");
        let cand_artist_raw = obj.get("artistName").and_then(|v| v.as_str()).unwrap_or("");
        let cand_album_raw = obj.get("albumName").and_then(|v| v.as_str()).unwrap_or("");
        let mut synced_txt = obj
            .get("syncedLyrics")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let mut plain_txt = obj
            .get("plainLyrics")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if synced_txt.is_empty() && plain_txt.is_empty() {
            return None;
        }

        let cand_flags = extract_version_flags(&format!("{cand_title_raw} {cand_album_raw}"));
        if cand_flags.difference(track_flags).next().is_some() {
            return None;
        }

        let cand_title = norm_song_title(cand_title_raw, true);
        let mut cand_title_full = norm_song_title(cand_title_raw, false);
        if cand_title_full.is_empty() {
            cand_title_full = cand_title.clone();
        }
        if cand_title.is_empty() {
            return None;
        }

        let title_sim = if spec.song_query.len() <= 4 {
            if cand_title != spec.song_query {
                return None;
            }
            1.0
        } else {
            let sim = jaro_winkler(&spec.song_query, &cand_title)
                .max(jaro_winkler(&spec.alt_song_query, &cand_title_full));
            if sim < 0.80 {
                return None;
            }
            sim
        };

        let artist_sim = artist_similarity(&spec.allowed_artists, cand_artist_raw);
        if artist_sim < 0.78 {
            return None;
        }

        let cand_dur = obj.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let diff = if target_dur > 0.0 && cand_dur > 0.0 {
            let d = (cand_dur - target_dur).abs();
            if d > 12.0 {
                synced_txt.clear();
            }
            if d > 45.0 {
                plain_txt.clear();
            }
            d
        } else {
            -1.0
        };

        if !synced_txt.is_empty()
            && target_dur > 0.0
            && max_lrc_timestamp(&synced_txt) > target_dur + 12.0
        {
            synced_txt.clear();
        }

        if synced_txt.is_empty() && plain_txt.is_empty() {
            return None;
        }

        let dur_bonus = if diff >= 0.0 {
            (35.0 - diff * 3.0).max(0.0)
        } else {
            0.0
        };
        let score = title_sim * 60.0 + artist_sim * 40.0 + dur_bonus;
        Some((
            score,
            if synced_txt.is_empty() {
                None
            } else {
                Some(synced_txt)
            },
            if plain_txt.is_empty() {
                None
            } else {
                Some(plain_txt)
            },
            diff,
        ))
    }

    async fn http_get_json(&self, url: &str) -> Option<Value> {
        let resp = net::send(self.http.get(url).header("Accept", "application/json"))
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let bytes = net::read_limited(resp, MAX_JSON_BYTES).await.ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    async fn search_lrclib(
        &self,
        track: &Track,
        duration_hint: f64,
        extra_artist: Option<&str>,
        extra_track: Option<&str>,
    ) -> (Option<String>, Option<String>, bool, f64) {
        let specs = Self::build_search_specs(track, extra_artist, extra_track);
        if specs.is_empty() {
            return (None, None, true, -1.0);
        }

        let target_dur = if duration_hint > 0.0 {
            duration_hint
        } else {
            track.duracion as f64
        };
        let track_flags = extract_version_flags(extra_track.unwrap_or(&track.titulo));
        let mut best_synced: Option<(f64, String, f64)> = None;
        let mut best_plain: Option<(f64, String)> = None;
        let mut network_ok = false;

        for spec in &specs {
            let u1 = reqwest::Url::parse_with_params(
                "https://lrclib.net/api/search",
                &[
                    ("track_name", spec.song_query.as_str()),
                    ("artist_name", spec.query_artist.as_str()),
                ],
            )
            .map(|u| u.to_string())
            .unwrap_or_default();
            let q = format!("{} {}", spec.song_query, spec.query_artist);
            let u2 = reqwest::Url::parse_with_params("https://lrclib.net/api/search", &[("q", &q)])
                .map(|u| u.to_string())
                .unwrap_or_default();

            // Las dos consultas de cada variante van en paralelo.
            let fetch = |url: String| async move {
                if url.is_empty() {
                    None
                } else {
                    self.http_get_json(&url).await
                }
            };
            let (r1, r2) = tokio::join!(fetch(u1), fetch(u2));
            for payload in [r1, r2] {
                let Some(payload) = payload else {
                    continue;
                };
                network_ok = true;
                let Some(arr) = payload.as_array() else {
                    continue;
                };
                for item in arr.iter().take(15) {
                    let Some((score, s_opt, p_opt, diff)) =
                        Self::score_lrclib_item(item, spec, &track_flags, target_dur)
                    else {
                        continue;
                    };
                    if let Some(s) = s_opt {
                        if best_synced.as_ref().map(|b| score > b.0).unwrap_or(true) {
                            best_synced = Some((score, s, diff));
                        }
                    }
                    if let Some(p) = p_opt {
                        if best_plain.as_ref().map(|b| score > b.0).unwrap_or(true) {
                            best_plain = Some((score, p));
                        }
                    }
                }
                if let Some((sc, ref s, diff)) = best_synced {
                    if sc >= 125.0 && (diff < 0.0 || diff <= 3.0) {
                        return (
                            Some(s.clone()),
                            best_plain.map(|(_, p)| p),
                            network_ok,
                            diff,
                        );
                    }
                }
            }
        }

        let (s_out, d_out) = match best_synced {
            Some((_, s, d)) => (Some(s), d),
            None => (None, -1.0),
        };
        (s_out, best_plain.map(|(_, p)| p), network_ok, d_out)
    }

    async fn inspect_youtube_video(
        &self,
        track: &Track,
    ) -> (Option<String>, Option<String>, Option<String>, bool) {
        // Nunca se pasa la URL guardada tal cual: se reconstruye la canonica a
        // partir de un ID validado y va despues de `--`.
        let video_url = match normalize_youtube_url(&track.url_permanente) {
            Ok(n) if n.kind == TargetKind::Video => n.canonical_url,
            _ => match canonical_video_url(&track.youtube_id) {
                Ok(u) => u,
                Err(_) => return (None, None, None, false),
            },
        };
        let mut cmd = Command::new(resolve_tool_bin("yt-dlp"));
        cmd.args([
            "--dump-single-json",
            "--skip-download",
            "--quiet",
            "--no-warnings",
            "--no-playlist",
            "--",
            &video_url,
        ]);
        configure_tokio_cmd(&mut cmd);
        let output = match net::run_online_cmd(&mut cmd, YTDLP_QUERY_TIMEOUT).await {
            Ok(o) if o.status.success() => o,
            _ => return (None, None, None, false),
        };

        let Ok(info) = serde_json::from_slice::<Value>(&output.stdout) else {
            return (None, None, None, true);
        };
        let yt_artist = info
            .get("artist")
            .and_then(|v| v.as_str())
            .or_else(|| info.get("creator").and_then(|v| v.as_str()))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let yt_track = info
            .get("track")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let Some(subtitles) = info.get("subtitles").and_then(|v| v.as_object()) else {
            return (yt_artist, yt_track, None, true);
        };

        let mut preferred: Vec<&String> = subtitles
            .keys()
            .filter(|l| {
                (l.starts_with("es") || l.starts_with("en"))
                    && *l != "live_chat"
                    && *l != "rechat"
            })
            .collect();
        let others: Vec<&String> = subtitles
            .keys()
            .filter(|l| !preferred.contains(l) && *l != "live_chat" && *l != "rechat")
            .collect();
        preferred.extend(others);

        let mut json3_url: Option<String> = None;
        for lang in preferred {
            if let Some(fmts) = subtitles.get(lang).and_then(|v| v.as_array()) {
                for fmt in fmts {
                    if fmt.get("ext").and_then(|v| v.as_str()) == Some("json3") {
                        if let Some(u) = fmt.get("url").and_then(|v| v.as_str()) {
                            if is_trusted_subtitle_url(u) {
                                json3_url = Some(u.to_string());
                                break;
                            }
                        }
                    }
                }
            }
            if json3_url.is_some() {
                break;
            }
        }

        let Some(j_url) = json3_url else {
            return (yt_artist, yt_track, None, true);
        };
        let Some(data) = self.http_get_json(&j_url).await else {
            return (yt_artist, yt_track, None, true);
        };

        let mut lrc_lines = Vec::new();
        if let Some(events) = data.get("events").and_then(|v| v.as_array()) {
            for ev in events {
                let Some(t_start_ms) = ev.get("tStartMs").and_then(|v| v.as_f64()) else {
                    continue;
                };
                let Some(segs) = ev.get("segs").and_then(|v| v.as_array()) else {
                    continue;
                };
                let base_sec = t_start_ms / 1000.0;
                let mut word_chunks = Vec::new();
                for seg in segs {
                    let word_txt = clean_lyric_text(
                        seg.get("utf8").and_then(|v| v.as_str()).unwrap_or(""),
                    );
                    if word_txt.is_empty() {
                        continue;
                    }
                    let offset_ms = seg.get("tOffsetMs").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let w_sec = base_sec + offset_ms / 1000.0;
                    word_chunks.push(format!("<{}>{word_txt}", format_lrc_ts(w_sec)));
                }
                if !word_chunks.is_empty() {
                    lrc_lines.push(format!(
                        "[{}] {}",
                        format_lrc_ts(base_sec),
                        word_chunks.join(" ")
                    ));
                }
            }
        }

        let yt_lrc = if lrc_lines.len() >= 3 {
            Some(lrc_lines.join("\n"))
        } else {
            None
        };
        (yt_artist, yt_track, yt_lrc, true)
    }

    pub async fn fetch_lyrics(
        &self,
        track: &Track,
        duration_hint: f64,
        force_refresh: bool,
    ) -> LyricsDocument {
        let vid = track.youtube_id.clone();
        let lock = {
            let mut map = self.inflight.lock().await;
            map.entry(vid.clone())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let doc = {
            let _guard = lock.lock().await;
            // Tras esperar a otra peticion del mismo video, su resultado ya esta
            // en la cache y se reutiliza.
            let fresh = if force_refresh {
                self.invalidate(&vid).await;
                None
            } else {
                self.get_cached(&vid).await
            };
            match fresh {
                Some(cached) => cached,
                None => self.fetch_lyrics_uncached(track, duration_hint).await,
            }
        };
        {
            let mut map = self.inflight.lock().await;
            if Arc::strong_count(&lock) <= 2 {
                map.remove(&vid);
            }
        }
        doc
    }

    async fn fetch_lyrics_uncached(&self, track: &Track, duration_hint: f64) -> LyricsDocument {

        let dur = if duration_hint > 0.0 {
            duration_hint
        } else {
            track.duracion as f64
        };

        let (mut synced_lrc, mut plain_txt, mut lrclib_ok, mut synced_diff) =
            self.search_lrclib(track, dur, None, None).await;

        if let Some(ref s) = synced_lrc {
            if dur <= 0.0 || synced_diff < 0.0 || synced_diff <= 6.0 {
                let tagged = tag_verified_lyrics(s);
                let doc = parse_lyrics_payload(&track.youtube_id, &tagged, dur, "LRCLIB");
                self.put_cached(doc.clone()).await;
                return doc;
            }
        }

        let (yt_artist, yt_track, yt_lrc, yt_ok) = self.inspect_youtube_video(track).await;
        if let Some(ref artist) = yt_artist {
            let chan_artists = extract_artists(&track.canal);
            if artist_similarity(&chan_artists, artist) < 0.78 {
                let (s2, p2, ok2, d2) = self
                    .search_lrclib(track, dur, Some(artist), yt_track.as_deref())
                    .await;
                lrclib_ok = lrclib_ok || ok2;
                if let Some(s2_val) = s2 {
                    if synced_lrc.is_none()
                        || (d2 >= 0.0 && (synced_diff < 0.0 || d2 < synced_diff))
                    {
                        synced_lrc = Some(s2_val);
                        synced_diff = d2;
                    }
                }
                if plain_txt.is_none() {
                    plain_txt = p2;
                }
            }
        }

        if let Some(ref yl) = yt_lrc {
            if synced_lrc.is_none() || synced_diff > 6.0 {
                let tagged = tag_verified_lyrics(yl);
                let doc = parse_lyrics_payload(&track.youtube_id, &tagged, dur, "YouTube");
                self.put_cached(doc.clone()).await;
                return doc;
            }
        }

        if let Some(ref s) = synced_lrc {
            let tagged = tag_verified_lyrics(s);
            let doc = parse_lyrics_payload(&track.youtube_id, &tagged, dur, "LRCLIB");
            self.put_cached(doc.clone()).await;
            return doc;
        }

        if let Some(ref p) = plain_txt {
            let tagged = tag_verified_lyrics(p);
            let doc = parse_lyrics_payload(&track.youtube_id, &tagged, dur, "Texto");
            self.put_cached(doc.clone()).await;
            return doc;
        }

        let verified_net = lrclib_ok || yt_ok;
        let empty = LyricsDocument {
            youtube_id: track.youtube_id.clone(),
            synced: false,
            source: "Sin letra".to_string(),
            lines: Vec::new(),
            raw_text: String::new(),
            network_verified: verified_net,
        };
        if verified_net {
            self.put_cached(empty.clone()).await;
        }
        empty
    }
}

/// URL de subtitulos de YouTube: https, sin credenciales y en un dominio oficial.
fn is_trusted_subtitle_url(raw: &str) -> bool {
    Url::parse(raw)
        .map(|u| net::is_safe_https_url(&u, &["youtube.com"]))
        .unwrap_or(false)
}

impl Default for LyricsService {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_lrc_and_active_line() {
        let raw = "[00:10.00] Primera linea\n[00:20.50] <00:20.50>Hola <00:21.00>mundo";
        let doc = parse_lyrics_payload("dQw4w9WgXcQ", raw, 180.0, "LRCLIB");
        assert!(doc.synced);
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(find_active_line_index(&doc, 2.0), -1);
        assert_eq!(find_active_line_index(&doc, 10.5), 0);
        assert_eq!(find_active_line_index(&doc, 21.0), 1);
        assert_eq!(doc.lines[1].words.len(), 2);
    }

    #[test]
    fn test_interpolacion_cuenta_caracteres() {
        let a = interpolate_words("canción ab", 0.0, 10.0);
        let b = interpolate_words("cancion ab", 0.0, 10.0);
        assert!((a[0].end_sec - b[0].end_sec).abs() < 1e-9);
    }

    #[test]
    fn test_url_subtitulos() {
        assert!(is_trusted_subtitle_url("https://www.youtube.com/api/timedtext?v=x&fmt=json3"));
        assert!(!is_trusted_subtitle_url("http://www.youtube.com/api/timedtext"));
        assert!(!is_trusted_subtitle_url("https://evil.example/api/timedtext"));
        assert!(!is_trusted_subtitle_url("file:///etc/passwd"));
    }
}

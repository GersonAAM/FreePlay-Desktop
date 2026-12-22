//! Busqueda tolerante en la biblioteca guardada para peticiones habladas.
//!
//! El texto llega de un reconocedor de voz, asi que se compara sin tildes, sin
//! espacios y con una reduccion fonetica del español ("es la buen armado" y
//! "la bonarmada" encuentran a "Eslabon Armado").

use std::collections::HashSet;

use super::database::Track;
use super::text::{brackets_re, fold, normalize, normalize_title, video_noise_re};

/// Parecido minimo con un artista de nombre largo (8 letras o mas).
const ARTIST_MIN: f64 = 0.72;
/// Parecido minimo con un titulo o con un artista de nombre corto.
const STRICT_MIN: f64 = 0.84;
/// Letras a partir de las que un nombre admite mas errores.
const LONG_NAME: usize = 8;

/// Que coincidio con la peticion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    Song,
    Artist,
}

/// Canciones guardadas que responden a la peticion, la mejor primero.
#[derive(Debug, Clone)]
pub struct LibraryMatch {
    pub kind: MatchKind,
    pub tracks: Vec<Track>,
}

/// Clave fonetica sin espacios: letras que suenan igual en español latino
/// quedan iguales y se eliminan la "h" muda y las letras repetidas.
fn phonetic(text: &str) -> String {
    let words = normalize(text, &[]);
    let chars: Vec<char> = words.chars().filter(|c| !c.is_whitespace()).collect();
    let mut out = String::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        let next = chars.get(i + 1).copied();
        let mut step = 1;
        let c = match chars[i] {
            'h' => None,
            'v' => Some('b'),
            'z' => Some('s'),
            'c' if matches!(next, Some('e' | 'i')) => Some('s'),
            'c' if next == Some('h') => {
                step = 2;
                Some('x')
            }
            'c' => Some('k'),
            'q' => {
                step = if next == Some('u') { 2 } else { 1 };
                Some('k')
            }
            'g' if matches!(next, Some('e' | 'i')) => Some('j'),
            'l' if next == Some('l') => {
                step = 2;
                Some('y')
            }
            'w' => Some('u'),
            other => Some(other),
        };
        if let Some(c) = c {
            if !out.ends_with(c) {
                out.push(c);
            }
        }
        i += step;
    }
    out
}

/// Claves de una peticion. "la ..." tambien se prueba como "es la ...": al
/// hablar, "de Eslabon" suena "desde la bon" y se pierde la primera silaba.
fn query_keys(text: &str) -> Vec<String> {
    let mut keys = vec![phonetic(text)];
    if fold(text).trim_start().starts_with("la ") {
        keys.push(phonetic(&format!("es {text}")));
    }
    keys.retain(|k| !k.is_empty());
    keys
}

fn similarity(keys: &[String], name: &str) -> f64 {
    let name = phonetic(name);
    if name.is_empty() {
        return 0.0;
    }
    keys.iter()
        .map(|k| strsim::normalized_levenshtein(k, &name))
        .fold(0.0, f64::max)
}

/// Artistas de una pista ("Junior H, Gael Valenzuela & Peso Pluma").
fn artists(canal: &str) -> Vec<String> {
    canal
        .split([',', '&'])
        .flat_map(|p| p.split(" feat. "))
        .map(|p| p.trim().trim_end_matches(" - Topic").to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

fn artist_score(keys: &[String], canal: &str) -> f64 {
    let mut names = artists(canal);
    if names.len() > 1 {
        names.push(canal.to_string());
    }
    names
        .iter()
        .map(|name| {
            let score = similarity(keys, name);
            let min = if phonetic(name).chars().count() >= LONG_NAME {
                ARTIST_MIN
            } else {
                STRICT_MIN
            };
            if score >= min {
                score
            } else {
                0.0
            }
        })
        .fold(0.0, f64::max)
}

fn clean_title(titulo: &str) -> String {
    normalize_title(titulo, &[brackets_re(), video_noise_re()])
}

fn title_score(keys: &[String], titulo: &str) -> f64 {
    let score = similarity(keys, &clean_title(titulo));
    if score >= STRICT_MIN {
        score
    } else {
        0.0
    }
}

/// Todas las formas de leer "cancion de artista" (el titulo puede llevar "de").
fn title_artist_splits(query: &str) -> Vec<(String, String)> {
    let words: Vec<&str> = query.split_whitespace().collect();
    (1..words.len().saturating_sub(1))
        .filter(|&i| matches!(fold(words[i]).as_str(), "de" | "del" | "by"))
        .map(|i| (words[..i].join(" "), words[i + 1..].join(" ")))
        .collect()
}

fn sorted_by_score(mut scored: Vec<(f64, Track)>) -> Vec<Track> {
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut seen = HashSet::new();
    scored
        .into_iter()
        .map(|(_, t)| t)
        .filter(|t| seen.insert(t.youtube_id.clone()))
        .collect()
}

/// Busca `query` entre las canciones guardadas. Devuelve `None` si nada se
/// parece lo suficiente: "otra cancion de Eslabon Armado" que no esta guardada
/// no se cambia por cualquiera del mismo artista.
pub fn find_in_library(songs: &[Track], query: &str) -> Option<LibraryMatch> {
    let keys = query_keys(query);
    if keys.is_empty() {
        return None;
    }

    let by_artist: Vec<(f64, Track)> = songs
        .iter()
        .map(|t| (artist_score(&keys, &t.canal), t))
        .filter(|(s, _)| *s > 0.0)
        .map(|(s, t)| (s, t.clone()))
        .collect();
    let mut by_title: Vec<(f64, Track)> = songs
        .iter()
        .map(|t| (title_score(&keys, &t.titulo), t))
        .filter(|(s, _)| *s > 0.0)
        .map(|(s, t)| (s, t.clone()))
        .collect();
    for (title, artist) in title_artist_splits(query) {
        let (tk, ak) = (query_keys(&title), query_keys(&artist));
        by_title.extend(songs.iter().filter_map(|t| {
            let (ts, ars) = (title_score(&tk, &t.titulo), artist_score(&ak, &t.canal));
            (ts > 0.0 && ars > 0.0).then(|| ((ts + ars) / 2.0, t.clone()))
        }));
    }

    let best = |v: &[(f64, Track)]| v.iter().map(|(s, _)| *s).fold(0.0, f64::max);
    let (artist_best, title_best) = (best(&by_artist), best(&by_title));
    if artist_best == 0.0 && title_best == 0.0 {
        return None;
    }
    if artist_best >= title_best {
        // Solo el artista mas parecido, no todos los que superan el minimo.
        let tracks = by_artist
            .into_iter()
            .filter(|(s, _)| *s >= artist_best - 1e-9)
            .collect();
        return Some(LibraryMatch {
            kind: MatchKind::Artist,
            tracks: sorted_by_score(tracks),
        });
    }
    Some(LibraryMatch {
        kind: MatchKind::Song,
        tracks: sorted_by_score(by_title),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library() -> Vec<Track> {
        [
            ("Baby", "Eslabon Armado"),
            ("LA TROKA", "Tito Double P & Eslabon Armado"),
            ("Te Marqué", "Eslabon Armado"),
            ("Tú Con Él", "Frankie Ruiz"),
            ("Hotline Bling", "Drake"),
            ("BELANOVA", "Peso Pluma & Tito Double P"),
            ("Ella Baila Sola", "Fuerza Regida"),
            ("Sola", "LOS DOS DE TAMAULIPAS"),
            ("Lucha de gigantes", "Nacha Pop"),
            ("El Próximo Viernes", "Espinoza Paz"),
            ("La Piel Rayada", "Junior H"),
        ]
        .iter()
        .enumerate()
        .map(|(i, (t, c))| Track::new(format!("id{i}"), *t, *c, 180, ""))
        .collect()
    }

    fn find(q: &str) -> Option<(MatchKind, Vec<String>)> {
        find_in_library(&library(), q).map(|m| {
            let titles = m.tracks.into_iter().map(|t| t.titulo).collect();
            (m.kind, titles)
        })
    }

    #[test]
    fn artista_con_errores_del_reconocedor() {
        // Transcripciones reales de "Eslabón Armado".
        for q in [
            "eslabón armado",
            "Eslabon Armado",
            "es la buen armado",
            "la bonarmada",
            "la buena armada",
            "la bon armado",
            "la bonarama",
            "deslabun armado",
            "slabón armado",
        ] {
            let (kind, titles) = find(q).unwrap_or_else(|| panic!("sin coincidencia: {q:?}"));
            assert_eq!(kind, MatchKind::Artist, "{q:?}");
            assert_eq!(titles, ["Baby", "LA TROKA", "Te Marqué"], "{q:?}");
        }
        assert_eq!(find("peso plumas").unwrap().1, ["BELANOVA"]);
        assert_eq!(find("los dos de tamaulipas").unwrap().1, ["Sola"]);
    }

    #[test]
    fn cancion_sola_o_con_artista() {
        assert_eq!(
            find("te marque"),
            Some((MatchKind::Song, vec!["Te Marqué".into()]))
        );
        assert_eq!(find("la troca").unwrap().1, ["LA TROKA"]);
        assert_eq!(find("baby de eslabón armado").unwrap().1, ["Baby"]);
        assert_eq!(find("lucha de gigantes").unwrap().1, ["Lucha de gigantes"]);
        assert_eq!(
            find("lucha de gigantes de nacha pop").unwrap().1,
            ["Lucha de gigantes"]
        );
    }

    #[test]
    fn sin_coincidencia_suficiente() {
        for q in [
            "",
            "bad bunny",
            "jugaste y sufrí de eslabón armado",
            "ojitos rojos de grupo frontera",
            "la bamba",
            "lofi",
            "jazz",
            "la musica en 75",
        ] {
            assert_eq!(find(q), None, "{q:?}");
        }
    }
}

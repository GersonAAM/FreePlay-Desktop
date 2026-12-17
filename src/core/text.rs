//! Normalizacion de texto compartida por la busqueda, las letras, el
//! recomendador y la biblioteca.

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

/// Quita tildes y diacriticos latinos ("Canción" -> "Cancion"). Solo elimina
/// las marcas diacriticas generales (U+0300..U+036F) y luego recompone, para
/// no romper escrituras donde la marca forma parte de la letra (el dakuten
/// japones de "ド" o las silabas coreanas).
pub fn strip_accents(text: &str) -> String {
    text.nfkd()
        .filter(|c| !('\u{0300}'..='\u{036F}').contains(c))
        .nfc()
        .collect()
}

/// Minusculas y sin tildes, para comparar o buscar.
pub fn fold(text: &str) -> String {
    strip_accents(&text.to_lowercase())
}

/// Une espacios repetidos y recorta los extremos.
pub fn collapse_spaces(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Texto entre parentesis, corchetes, llaves, 【】 o «».
pub fn brackets_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(\([^)]*\)|\[[^\]]*\]|\{[^}]*\}|【[^】]*】|«[^»]*»)").unwrap())
}

/// Coletillas de los titulos de video que no forman parte de la cancion.
pub fn video_noise_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\b(?:official\s+music\s+video|official\s+lyric\s+video|official\s+video|video\s+oficial|music\s+video|visual\s+video|visualizer|official\s+audio|audio\s+oficial|lyric\s+video|lyrics|lyric|letra\s+completa|con\s+letra|letra|audio|videoclip|oficial|remastered|remaster|bonus\s+track|hd|4k|8k|hq|1080p|720p|mv)\b"
        ).unwrap()
    })
}

/// Sufijos de los canales de artista ("Artista - Topic", "Artista Oficial").
pub fn channel_suffix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:\s*-\s*topic\b|\bvevo\b|\bofficial\b|\boficial\b)").unwrap())
}

/// Palabras de sello discografico en el nombre de un canal.
pub fn label_word_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(?:music|records)\b").unwrap())
}

fn non_alnum_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // Conserva letras y numeros de cualquier alfabeto (japones, cirilico, etc.).
    RE.get_or_init(|| Regex::new(r"[^\p{L}\p{N}\s]+").unwrap())
}

/// Deja `raw` en minusculas, sin tildes ni signos y sin nada de lo que
/// coincida con `noise`, que se aplica en orden sobre el texto ya plegado.
pub fn normalize(raw: &str, noise: &[&Regex]) -> String {
    let mut text = fold(raw);
    for re in noise {
        text = re.replace_all(&text, " ").into_owned();
    }
    collapse_spaces(&non_alnum_re().replace_all(&text, " "))
}

/// Como `normalize`, pero si todo era ruido (una cancion llamada "Letra")
/// conserva el titulo entero.
pub fn normalize_title(raw: &str, noise: &[&Regex]) -> String {
    let cleaned = normalize(raw, noise);
    if cleaned.is_empty() {
        normalize(raw, &[])
    } else {
        cleaned
    }
}

/// Etiquetas de version alternativa ("live", "cover", ...) presentes en un
/// titulo, comparando palabras completas para no confundir "Alive" con "live".
pub fn variant_tags(title: &str) -> HashSet<&'static str> {
    static RES: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    let res = RES.get_or_init(|| {
        const VARIANTS: &[(&str, &str)] = &[
            ("live", r"live|en\s+vivo"),
            ("cover", "cover"),
            ("karaoke", "karaoke|tribute"),
            ("remix", "remix"),
            ("instrumental", "instrumental"),
            ("acoustic", "acoustic|acustico|unplugged"),
            ("sped up", r"sped\s+up"),
            ("slowed", "slowed"),
            ("nightcore", "nightcore"),
            ("8d", "8d"),
            ("reverb", "reverb"),
        ];
        VARIANTS
            .iter()
            .map(|(tag, words)| (*tag, Regex::new(&format!(r"\b(?:{words})\b")).unwrap()))
            .collect()
    });
    let folded = fold(title);
    res.iter()
        .filter(|(_, re)| re.is_match(&folded))
        .map(|(tag, _)| *tag)
        .collect()
}

/// Separadores habituales entre artista y cancion en titulos de YouTube.
pub const TITLE_SEPARATORS: [&str; 4] = [" - ", " – ", " — ", " | "];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quita_tildes_sin_romper_otras_escrituras() {
        assert_eq!(strip_accents("Canción Pingüino"), "Cancion Pinguino");
        assert_eq!(strip_accents("アイドル"), "アイドル");
        assert_eq!(strip_accents("아이유"), "아이유");
        assert_eq!(fold("ÁRBOL"), "arbol");
    }

    #[test]
    fn normaliza_titulos() {
        let noise = [brackets_re(), video_noise_re()];
        assert_eq!(
            normalize_title("Canción (Remix) [4K] Video Oficial", &noise),
            "cancion"
        );
        assert_eq!(normalize_title("Letra", &noise), "letra");
        assert_eq!(normalize_title("Кино!", &noise), "кино");
    }

    #[test]
    fn variantes_con_limites_de_palabra() {
        assert!(variant_tags("Alive (Official Video)").is_empty());
        assert!(variant_tags("Believe - Discover Oliver").is_empty());
        assert!(variant_tags("Track - Sped   Up").contains("sped up"));
        // Los sinonimos son la misma version, no dos distintas.
        assert_eq!(
            variant_tags("Canción (Acústico)"),
            variant_tags("Song (Acoustic)")
        );
        assert_eq!(
            variant_tags("Canción (En Vivo)"),
            variant_tags("Song (Live at Wembley)")
        );
    }
}

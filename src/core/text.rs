//! Normalizacion de texto compartida por la busqueda, las letras, el
//! recomendador y la biblioteca.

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

pub fn multi_space_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").unwrap())
}

/// Une espacios repetidos y recorta los extremos.
pub fn collapse_spaces(text: &str) -> String {
    multi_space_re().replace_all(text, " ").trim().to_string()
}

/// Texto entre parentesis, corchetes, llaves, 【】 o «».
pub fn brackets_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(\([^)]*\)|\[[^\]]*\]|\{[^}]*\}|【[^】]*】|«[^»]*»)").unwrap()
    })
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
}

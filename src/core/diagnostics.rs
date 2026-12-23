//! Estado de las herramientas externas, prueba de los servicios que usa la app
//! y registro de los errores recientes.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::process::Command;

use crate::core::clock::unix_now;
use crate::core::net;
use crate::core::sync::LockExt;
use crate::core::youtube::{
    configure_tokio_cmd, resolve_tool_bin, run_with_timeout, system_tool_bin,
};
use crate::core::ytdlp_update;

const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const EXTRACT_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_ERRORS: usize = 20;
const MAX_MESSAGE: usize = 300;
/// El primer video de YouTube: corto y siempre disponible.
const PROBE_VIDEO: &str = "https://www.youtube.com/watch?v=jNQXAC9IVRw";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolInfo {
    pub name: &'static str,
    pub path: PathBuf,
    /// `None`: no esta instalada o no se pudo ejecutar.
    pub version: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ToolReport {
    pub tools: Vec<ToolInfo>,
    /// yt-dlp en uso es la copia que mantiene la app.
    pub managed_ytdlp: bool,
    /// Version del yt-dlp instalado aparte, si se usa la copia de la app.
    pub system_ytdlp: Option<String>,
}

impl ToolReport {
    pub fn version(&self, name: &str) -> Option<&str> {
        self.tools
            .iter()
            .find(|t| t.name == name)?
            .version
            .as_deref()
    }
}

/// Resultado de probar un servicio.
#[derive(Clone, Debug)]
pub struct Check {
    pub name: &'static str,
    pub result: Result<Duration, String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ErrorEntry {
    pub at: f64,
    pub source: &'static str,
    pub message: String,
    /// Veces seguidas que se repitio.
    pub count: u32,
}

static ERRORS: Mutex<VecDeque<ErrorEntry>> = Mutex::new(VecDeque::new());

/// Anota un error para mostrarlo en el diagnostico.
pub fn record_error(source: &'static str, message: &str) {
    if !message.contains(net::OFFLINE_MSG) {
        push_error(&mut ERRORS.lock_safe(), source, message);
    }
}

fn push_error(log: &mut VecDeque<ErrorEntry>, source: &'static str, message: &str) {
    let message = summarize(message);
    if let Some(last) = log.back_mut() {
        if last.source == source && last.message == message {
            last.count += 1;
            last.at = unix_now();
            return;
        }
    }
    if log.len() >= MAX_ERRORS {
        log.pop_front();
    }
    log.push_back(ErrorEntry {
        at: unix_now(),
        source,
        message,
        count: 1,
    });
}

/// Errores de esta sesion, del mas reciente al mas antiguo.
pub fn recent_errors() -> Vec<ErrorEntry> {
    ERRORS.lock_safe().iter().rev().cloned().collect()
}

pub fn clear_errors() {
    ERRORS.lock_safe().clear();
}

/// La linea que explica el fallo: yt-dlp escribe avisos antes del error.
fn summarize(raw: &str) -> String {
    let line = raw
        .lines()
        .rev()
        .find_map(|l| l.find("ERROR:").map(|i| &l[i + "ERROR:".len()..]))
        .or_else(|| raw.lines().find(|l| !l.trim().is_empty()))
        .unwrap_or("Error desconocido")
        .trim();
    if line.chars().count() <= MAX_MESSAGE {
        return line.to_string();
    }
    let cut: String = line.chars().take(MAX_MESSAGE).collect();
    format!("{}…", cut.trim_end())
}

/// Que puede hacer el usuario ante un error conocido.
pub fn advice(message: &str) -> Option<&'static str> {
    let m = message.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| m.contains(n));
    if has(&["not a bot", "http error 429", "too many requests"]) {
        Some("YouTube está limitando esta conexión. Suele pasar solo: espera un rato o prueba con otra red.")
    } else if has(&[
        "video unavailable",
        "private video",
        "has been removed",
        "in your country",
        "confirm your age",
        "members-only",
    ]) {
        Some("El problema es de este video, no de la app.")
    } else if has(&[
        "failed to resolve",
        "name resolution",
        "network is unreachable",
        "timed out",
        "connection refused",
        "connection reset",
        "tiempo maximo",
    ]) {
        Some("Parece un problema de conexión a internet.")
    } else if has(&[
        "nsig",
        "signature",
        "requested format is not available",
        "http error 403",
        "unable to extract",
        "failed to extract",
        "please report this issue",
    ]) {
        Some("Suele arreglarse actualizando yt-dlp.")
    } else if has(&["no se pudo ejecutar", "no such file"]) {
        Some("Comprueba que la herramienta esté instalada.")
    } else {
        None
    }
}

/// Extrae la version de la primera linea de `--version`.
fn parse_version(output: &str) -> Option<String> {
    let mut words = output.lines().next()?.split_whitespace();
    let first = words.next()?;
    let version = match first {
        // "mpv v0.41.0 Copyright…", "ffmpeg version 9.0.1 Copyright…"
        "mpv" => words.next()?.trim_start_matches('v'),
        "ffmpeg" => words.nth(1)?,
        other => other,
    };
    Some(version.to_string())
}

/// Version de un ejecutable, o `None` si no existe o falla.
pub async fn tool_version(bin: &std::path::Path, flag: &str) -> Option<String> {
    let mut cmd = Command::new(bin);
    cmd.arg(flag);
    configure_tokio_cmd(&mut cmd);
    let out = run_with_timeout(&mut cmd, VERSION_TIMEOUT).await.ok()?;
    if !out.status.success() {
        return None;
    }
    parse_version(&String::from_utf8_lossy(&out.stdout))
}

/// Versiones de las herramientas que usa la app. No necesita red.
pub async fn detect_tools() -> ToolReport {
    let info = |name: &'static str, flag: &'static str| async move {
        let path = resolve_tool_bin(name);
        let version = tool_version(&path, flag).await;
        ToolInfo {
            name,
            path: locate(path),
            version,
        }
    };
    let managed_ytdlp = ytdlp_update::managed_bin().is_file();
    let system = async {
        if managed_ytdlp {
            tool_version(&system_tool_bin("yt-dlp"), "--version").await
        } else {
            None
        }
    };
    let (mpv, ytdlp, ffmpeg, system_ytdlp) = tokio::join!(
        info("mpv", "--version"),
        info("yt-dlp", "--version"),
        info("ffmpeg", "-version"),
        system
    );
    ToolReport {
        tools: vec![mpv, ytdlp, ffmpeg],
        managed_ytdlp,
        system_ytdlp,
    }
}

/// Ruta completa de un ejecutable que se busca en `PATH`.
fn locate(bin: PathBuf) -> PathBuf {
    if bin.is_absolute() {
        return bin;
    }
    std::env::var_os("PATH")
        .and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(&bin))
                .find(|p| p.is_file())
        })
        .unwrap_or(bin)
}

async fn check_http(name: &'static str, url: &str) -> Check {
    let started = Instant::now();
    let result = async {
        let resp = net::send(net::http()?.get(url)).await?;
        anyhow::ensure!(
            resp.status().is_success(),
            "Respondió con el código {}",
            resp.status().as_u16()
        );
        Ok(started.elapsed())
    }
    .await;
    Check {
        name,
        result: result.map_err(|e: anyhow::Error| summarize(&format!("{e:#}"))),
    }
}

/// Pide a yt-dlp el audio de un video, como al reproducir una cancion.
async fn check_extraction() -> Check {
    let started = Instant::now();
    let result = async {
        let mut cmd = Command::new(resolve_tool_bin("yt-dlp"));
        cmd.args(["-f", "bestaudio/best", "--print", "url"])
            .args(["--no-playlist", "--quiet", "--no-warnings", "--"])
            .arg(PROBE_VIDEO);
        configure_tokio_cmd(&mut cmd);
        let out = net::run_online_cmd(&mut cmd, EXTRACT_TIMEOUT).await?;
        anyhow::ensure!(
            out.status.success() && !out.stdout.is_empty(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(started.elapsed())
    }
    .await;
    Check {
        name: "Extracción de audio",
        result: result.map_err(|e: anyhow::Error| summarize(&format!("{e:#}"))),
    }
}

/// Prueba los servicios de los que depende la app.
pub async fn check_services() -> Vec<Check> {
    let (youtube, covers, audio, lyrics) = tokio::join!(
        check_http("YouTube", "https://www.youtube.com/generate_204"),
        check_http("Portadas", "https://i.ytimg.com/vi/jNQXAC9IVRw/default.jpg"),
        check_extraction(),
        check_http("Letras (LRCLIB)", "https://lrclib.net/api/search?q=test"),
    );
    vec![youtube, audio, covers, lyrics]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versiones_de_cada_herramienta() {
        let v = |s: &str| parse_version(s).unwrap();
        assert_eq!(v("mpv v0.41.0 Copyright © 2000-2025\nx"), "0.41.0");
        assert_eq!(v("ffmpeg version 9.0.1 Copyright (c)"), "9.0.1");
        assert_eq!(v("2026.12.12\n"), "2026.12.12");
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn el_registro_agrupa_repetidos_y_no_crece_sin_limite() {
        let mut log = VecDeque::new();
        let raw = "WARNING: algo\nERROR: [youtube] abc: Video unavailable\n";
        push_error(&mut log, "yt-dlp", raw);
        push_error(&mut log, "yt-dlp", raw);
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].count, 2);
        assert_eq!(log[0].message, "[youtube] abc: Video unavailable");
        for i in 0..50 {
            push_error(&mut log, "yt-dlp", &format!("fallo {i}"));
        }
        assert_eq!(log.len(), MAX_ERRORS);
        assert_eq!(log.back().unwrap().message, "fallo 49");
        assert!(summarize(&"ñ".repeat(900)).chars().count() <= MAX_MESSAGE + 1);
    }

    #[test]
    fn cada_error_conocido_tiene_su_consejo() {
        let has = |msg: &str, word: &str| advice(msg).is_some_and(|a| a.contains(word));
        assert!(has("Sign in to confirm you’re not a bot", "limitando"));
        assert!(has("[youtube] x: nsig extraction failed", "actualizando"));
        assert!(has("HTTP Error 403: Forbidden", "actualizando"));
        assert!(has("[youtube] x: Video unavailable", "este video"));
        assert!(has("Failed to resolve 'www.youtube.com'", "internet"));
        assert_eq!(advice("algo raro"), None);
    }
}

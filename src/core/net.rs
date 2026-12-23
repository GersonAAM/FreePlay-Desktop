//! Cliente HTTP y lectura acotada de respuestas.

use std::process::Output;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use tokio::process::Command;
use tokio::sync::watch;
use url::Url;

/// Mensaje de error comun para todo lo bloqueado por el modo sin conexion.
pub const OFFLINE_MSG: &str = "Modo sin conexion activo";

static OFFLINE: AtomicBool = AtomicBool::new(false);

fn offline_signal() -> &'static watch::Sender<bool> {
    static TX: OnceLock<watch::Sender<bool>> = OnceLock::new();
    TX.get_or_init(|| watch::channel(false).0)
}

/// Activa o desactiva el modo sin conexion. Al activarlo se cancelan las
/// descargas y procesos de red en curso.
pub fn set_offline(on: bool) {
    OFFLINE.store(on, Ordering::SeqCst);
    offline_signal().send_replace(on);
}

pub fn is_offline() -> bool {
    OFFLINE.load(Ordering::SeqCst)
}

pub fn ensure_online() -> Result<()> {
    if is_offline() {
        bail!(OFFLINE_MSG);
    }
    Ok(())
}

/// Termina cuando se activa el modo sin conexion.
async fn until_offline() {
    let mut rx = offline_signal().subscribe();
    let _ = rx.wait_for(|on| *on).await;
}

/// Envia una peticion HTTP salvo en modo sin conexion; si el modo se activa
/// mientras espera, la peticion se abandona.
pub async fn send(req: reqwest::RequestBuilder) -> Result<reqwest::Response> {
    ensure_online()?;
    tokio::select! {
        res = req.send() => Ok(res?),
        _ = until_offline() => bail!(OFFLINE_MSG),
    }
}

/// Ejecuta un proceso que usa la red (yt-dlp) con plazo maximo. En modo sin
/// conexion no se inicia, y si el modo se activa durante la ejecucion el
/// proceso se termina (`kill_on_drop`).
pub async fn run_online_cmd(cmd: &mut Command, timeout: Duration) -> Result<Output> {
    ensure_online()?;
    tokio::select! {
        res = tokio::time::timeout(timeout, cmd.output()) => match res {
            Ok(out) => out.context("No se pudo ejecutar el proceso"),
            Err(_) => bail!("El proceso excedio el tiempo maximo de {} s", timeout.as_secs()),
        },
        _ = until_offline() => bail!(OFFLINE_MSG),
    }
}

const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) FreePlayDesktop";
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// GitHub y el almacen al que redirige las descargas.
const UPDATE_DOMAINS: &[&str] = &["github.com", "githubusercontent.com"];

/// Dominios a los que se permite llegar (incluidas redirecciones).
const ALLOWED_DOMAINS: &[&str] = &[
    "ytimg.com",
    "youtube.com",
    "spotify.com",
    "apple.com",
    "lrclib.net",
];

/// `true` si la URL usa https, sin credenciales, puerto estandar y un host
/// que pertenece a uno de `domains` (el propio dominio o un subdominio).
pub fn is_safe_https_url(url: &Url, domains: &[&str]) -> bool {
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    if url.port().is_some_and(|p| p != 443) {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    domains
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

fn redirect_policy(domains: &'static [&str]) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 5 {
            attempt.error("demasiadas redirecciones")
        } else if is_safe_https_url(attempt.url(), domains) {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

/// Cliente HTTP de toda la aplicacion. Es uno solo para que las peticiones al
/// mismo servidor reutilicen conexiones ya abiertas.
pub fn http() -> Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<reqwest::Result<reqwest::Client>> = OnceLock::new();
    let client = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(HTTP_TIMEOUT)
            .redirect(redirect_policy(ALLOWED_DOMAINS))
            .build()
    });
    // Sin plazo ni control de redirecciones no se usa ningun otro cliente.
    client
        .as_ref()
        .map_err(|e| anyhow!("No se pudo preparar la conexion HTTP: {e}"))
}

/// Cliente para descargar yt-dlp de GitHub. Va aparte para no ampliar los
/// dominios a los que puede llegar el resto de la app.
pub fn updates_http() -> Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<reqwest::Result<reqwest::Client>> = OnceLock::new();
    let client = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(HTTP_TIMEOUT)
            .timeout(DOWNLOAD_TIMEOUT)
            .redirect(redirect_policy(UPDATE_DOMAINS))
            .build()
    });
    client
        .as_ref()
        .map_err(|e| anyhow!("No se pudo preparar la conexion HTTP: {e}"))
}

/// Lee el cuerpo de la respuesta sin superar `max_bytes`.
pub async fn read_limited(mut resp: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>> {
    if resp
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        bail!("Respuesta demasiado grande");
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if buf.len() + chunk.len() > max_bytes {
            bail!("Respuesta demasiado grande");
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

pub async fn read_text_limited(resp: reqwest::Response, max_bytes: usize) -> Result<String> {
    let bytes = read_limited(resp, max_bytes).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valida_urls_https() {
        let ok = |s: &str| is_safe_https_url(&Url::parse(s).unwrap(), &["apple.com"]);
        assert!(ok("https://music.apple.com/us/playlist/x"));
        assert!(!ok("http://music.apple.com/us/playlist/x"));
        assert!(!ok("https://user:pw@music.apple.com/x"));
        assert!(!ok("https://music.apple.com:8443/x"));
        assert!(!ok("https://evilapple.com/x"));
        assert!(ok("https://music.apple.com:443/x"));
    }
}

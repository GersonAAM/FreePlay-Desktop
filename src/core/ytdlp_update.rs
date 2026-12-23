//! Copia propia de yt-dlp, para poder actualizarlo sin depender del paquete del
//! sistema ni modificarlo.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use tokio::process::Command;

use crate::core::database::app_data_dir;
use crate::core::diagnostics::tool_version;
use crate::core::net;
use crate::core::youtube::{configure_tokio_cmd, run_with_timeout};

const RELEASES: &str = "https://github.com/yt-dlp/yt-dlp/releases";
const MAX_BINARY: usize = 120 * 1024 * 1024;
const MAX_SUMS: usize = 64 * 1024;
const PYTHON_TIMEOUT: Duration = Duration::from_secs(5);

fn managed_dir() -> PathBuf {
    app_data_dir().join("bin")
}

/// Donde se guarda la copia de la app, exista o no.
pub fn managed_bin() -> PathBuf {
    managed_dir().join(if cfg!(windows) {
        "yt-dlp.exe"
    } else {
        "yt-dlp"
    })
}

/// `true` si `candidate` es posterior a `current`. Son fechas: "2026.12.12".
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let parts = |v: &str| -> Vec<u32> {
        v.split('.')
            .map(|p| p.parse().unwrap_or(0))
            .collect::<Vec<_>>()
    };
    parts(candidate) > parts(current)
}

/// Version estable mas reciente publicada.
pub async fn latest_version() -> Result<String> {
    let resp = net::send(net::updates_http()?.get(format!("{RELEASES}/latest"))).await?;
    ensure!(
        resp.status().is_success(),
        "GitHub respondió con el código {}",
        resp.status().as_u16()
    );
    // La pagina redirige a `/releases/tag/<version>`.
    let tag = resp
        .url()
        .path_segments()
        .and_then(|mut s| s.next_back())
        .unwrap_or_default();
    ensure!(is_version(tag), "GitHub no indicó la última versión");
    Ok(tag.to_string())
}

fn is_version(tag: &str) -> bool {
    tag.contains('.') && tag.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// Archivo publicado que corresponde a este equipo. El ligero necesita Python
/// y arranca antes que el autonomo.
fn asset_name(has_python: bool) -> Option<&'static str> {
    let arch = std::env::consts::ARCH;
    if cfg!(windows) {
        return match arch {
            "aarch64" => Some("yt-dlp_arm64.exe"),
            "x86" => Some("yt-dlp_x86.exe"),
            _ => Some("yt-dlp.exe"),
        };
    }
    match arch {
        _ if has_python => Some("yt-dlp"),
        "x86_64" => Some("yt-dlp_linux"),
        "aarch64" => Some("yt-dlp_linux_aarch64"),
        _ => None,
    }
}

async fn has_python() -> bool {
    if cfg!(windows) {
        return false;
    }
    let mut cmd = Command::new("python3");
    cmd.args(["-c", "import sys; sys.exit(sys.version_info < (3, 10))"]);
    configure_tokio_cmd(&mut cmd);
    run_with_timeout(&mut cmd, PYTHON_TIMEOUT)
        .await
        .is_ok_and(|out| out.status.success())
}

/// Suma publicada para `asset` en el archivo `SHA2-256SUMS`.
fn find_sum<'a>(sums: &'a str, asset: &str) -> Option<&'a str> {
    sums.lines().find_map(|line| {
        let (sum, name) = line.split_once(char::is_whitespace)?;
        (name.trim_start().trim_start_matches('*') == asset && sum.len() == 64).then_some(sum)
    })
}

fn verify(bytes: &[u8], sums: &str, asset: &str) -> Result<()> {
    let expected = find_sum(sums, asset).context("Falta la suma de verificación publicada")?;
    let actual: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    ensure!(
        actual.eq_ignore_ascii_case(expected),
        "La descarga no coincide con la suma publicada: se ha descartado"
    );
    Ok(())
}

/// Descarga la version `tag`, la verifica, comprueba que funciona y la deja como
/// yt-dlp de la app. Ante cualquier fallo se conserva el que habia.
pub async fn install(tag: &str) -> Result<String> {
    ensure!(is_version(tag), "Versión no válida");
    let asset = asset_name(has_python().await).context(
        "No hay una versión de yt-dlp para este equipo: instala Python 3.10 o posterior",
    )?;
    let base = format!("{RELEASES}/download/{tag}");
    let fetch = |name: &str, limit: usize| {
        let url = format!("{base}/{name}");
        async move {
            let resp = net::send(net::updates_http()?.get(url)).await?;
            if !resp.status().is_success() {
                bail!("GitHub respondió con el código {}", resp.status().as_u16());
            }
            net::read_limited(resp, limit).await
        }
    };
    let (sums, binary) =
        tokio::try_join!(fetch("SHA2-256SUMS", MAX_SUMS), fetch(asset, MAX_BINARY))
            .context("No se pudo descargar yt-dlp")?;
    verify(&binary, &String::from_utf8_lossy(&sums), asset)?;

    let dir = managed_dir();
    // En Windows el nombre debe conservar la extension para poder ejecutarlo.
    let staged = dir.join(if cfg!(windows) {
        "yt-dlp.new.exe"
    } else {
        "yt-dlp.new"
    });
    let target = staged.clone();
    tokio::task::spawn_blocking(move || write_executable(&target, &binary))
        .await?
        .with_context(|| format!("No se pudo guardar yt-dlp en {}", dir.display()))?;

    let version = tool_version(&staged, "--version").await;
    let installed = match version.as_deref() {
        Some(v) if v == tag => {
            replace(&staged, &managed_bin()).context("No se pudo reemplazar yt-dlp")
        }
        _ => Err(anyhow::anyhow!(
            "La versión descargada no se puede ejecutar en este equipo"
        )),
    };
    if installed.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    installed.map(|()| tag.to_string())
}

fn write_executable(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn replace(staged: &Path, target: &Path) -> std::io::Result<()> {
    // Windows no deja pisar un ejecutable en uso, pero si renombrarlo.
    #[cfg(windows)]
    if target.is_file() {
        let old = target.with_extension("old");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(target, &old)?;
        if let Err(e) = std::fs::rename(staged, target) {
            let _ = std::fs::rename(&old, target);
            return Err(e);
        }
        let _ = std::fs::remove_file(&old);
        return Ok(());
    }
    std::fs::rename(staged, target)
}

/// Quita la copia de la app: vuelve a usarse el yt-dlp del sistema.
pub fn remove_managed() -> std::io::Result<()> {
    std::fs::remove_file(managed_bin())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn las_versiones_se_comparan_por_fecha() {
        assert!(is_newer("2026.12.12", "2026.10.21"));
        assert!(is_newer("2026.12.12.1", "2026.12.12"));
        assert!(is_newer("2026.10.01", "2026.9.30"));
        assert!(!is_newer("2026.10.21", "2026.10.21"));
        assert!(is_version("2026.12.12") && !is_version("latest") && !is_version("../x"));
    }

    #[test]
    fn solo_se_acepta_una_descarga_que_coincide_con_su_suma() {
        // SHA-256 de "hola".
        let sum = "b221d9dbb083a7f33428d7c2a3c3198ae925614d70210e28716ccaa7cd4ddb79";
        let sums = format!("{}  yt-dlp.exe\n{sum}  yt-dlp\n", "0".repeat(64));
        assert!(verify(b"hola", &sums, "yt-dlp").is_ok());
        assert!(verify(b"hola!", &sums, "yt-dlp").is_err());
        assert!(verify(b"hola", &sums, "yt-dlp.exe").is_err());
        assert!(verify(b"hola", &sums, "yt-dlp_linux").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn la_copia_nueva_queda_ejecutable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("fp_ytdlp_{}", std::process::id()));
        let (staged, target) = (dir.join("yt-dlp.new"), dir.join("yt-dlp"));
        write_executable(&target, b"vieja").unwrap();
        write_executable(&staged, b"nueva").unwrap();
        replace(&staged, &target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"nueva");
        let mode = std::fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111);
        assert!(!staged.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! Registro en disco de arranques, cierres y fallos graves. Un arranque sin su
//! cierre indica que la aplicacion o el equipo se detuvieron de golpe.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::panic;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::core::database::app_data_dir;

/// Tamano a partir del cual se empieza un archivo nuevo, conservando el anterior.
const MAX_SIZE: u64 = 256 * 1024;

pub fn path() -> PathBuf {
    app_data_dir().join("registro.log")
}

/// Anota una linea. Si no se puede escribir no hay nada mejor que hacer.
pub fn note(message: &str) {
    let _ = append(&path(), message);
}

/// Anota tambien los panicos, de cualquier hilo, ademas de mostrarlos.
pub fn record_panics() {
    let show = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        note(&format!(
            "PANICO en el hilo «{}»: {info}\n{}",
            thread.name().unwrap_or("sin nombre"),
            std::backtrace::Backtrace::force_capture()
        ));
        show(info);
    }));
}

fn append(path: &Path, message: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::metadata(path).is_ok_and(|m| m.len() > MAX_SIZE) {
        fs::rename(path, path.with_extension("log.1"))?;
    }
    let line = format!(
        "{} [{}] {}\n",
        utc_timestamp(SystemTime::now()),
        std::process::id(),
        message.trim_end()
    );
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    // Si el equipo se apaga de golpe, la linea ya esta en el disco.
    file.sync_data()
}

/// Fecha y hora UTC en formato ISO 8601.
fn utc_timestamp(at: SystemTime) -> String {
    let secs = at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Calendario civil a partir de los dias, con el ano empezando en marzo.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn la_fecha_sale_en_utc() {
        let at = |secs| utc_timestamp(UNIX_EPOCH + Duration::from_secs(secs));
        assert_eq!(at(0), "1970-01-01T00:00:00Z");
        assert_eq!(at(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(at(1_798_761_599), "2026-12-31T23:59:59Z");
        assert_eq!(at(1_798_761_600), "2027-01-01T00:00:00Z");
    }

    #[test]
    fn se_anade_y_rota_al_crecer() {
        let dir = std::env::temp_dir().join(format!("fp_registro_{}", std::process::id()));
        let log = dir.join("registro.log");
        append(&log, "uno").unwrap();
        append(&log, "dos\n").unwrap();
        let text = fs::read_to_string(&log).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.ends_with("dos\n"));

        fs::write(&log, vec![b'x'; MAX_SIZE as usize + 1]).unwrap();
        append(&log, "tres").unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
        assert!(dir.join("registro.log.1").is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}

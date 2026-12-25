//! Medicion de la RAM que usan la app y el motor de audio, y devolucion al
//! sistema de la memoria que el asignador conserva sin usar.

/// RAM residente en bytes. `None` si el sistema no permite leerla.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryUsage {
    pub app: Option<u64>,
    /// Procesos de mpv: dos con el fundido cruzado activado.
    pub engine: Option<u64>,
}

impl MemoryUsage {
    pub fn measure(engine_pids: &[u32]) -> Self {
        Self {
            app: process_memory(std::process::id()),
            engine: engine_pids
                .iter()
                .filter_map(|pid| process_memory(*pid))
                .reduce(|a, b| a + b),
        }
    }

    /// Suma de todos los procesos; `None` si no se pudo medir la app.
    pub fn total(&self) -> Option<u64> {
        self.app.map(|app| app + self.engine.unwrap_or(0))
    }
}

/// "512 MB" o "1.25 GB".
pub fn format_bytes(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        format!("{:.2} GB", mb / 1024.0)
    } else {
        format!("{mb:.0} MB")
    }
}

#[cfg(target_os = "linux")]
fn process_memory(pid: u32) -> Option<u64> {
    parse_vm_rss(&std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?)
}

#[cfg(target_os = "linux")]
fn parse_vm_rss(status: &str) -> Option<u64> {
    let line = status.lines().find_map(|l| l.strip_prefix("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().next()?.parse().ok()?;
    Some(kb * 1024)
}

#[cfg(windows)]
fn process_memory(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    // SAFETY: el handle se comprueba antes de usarse y se cierra siempre; la
    // estructura es de datos planos y se pasa con su tamano real.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        counters.cb = size;
        let ok = K32GetProcessMemoryInfo(handle, &mut counters, size);
        CloseHandle(handle);
        (ok != 0).then_some(counters.WorkingSetSize as u64)
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn process_memory(_pid: u32) -> Option<u64> {
    None
}

/// Hace que los bloques grandes (imagenes, respuestas JSON) vuelvan al sistema
/// al liberarse. Por defecto glibc sube ese umbral sobre la marcha y acaba
/// reteniendolos. Se llama una vez, antes de crear otros hilos.
pub fn limit_retained_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        const THRESHOLD: libc::c_int = 1024 * 1024;
        // SAFETY: mallopt solo cambia parametros del asignador; un valor que no
        // acepte lo ignora.
        unsafe {
            libc::mallopt(libc::M_MMAP_THRESHOLD, THRESHOLD);
            libc::mallopt(libc::M_TRIM_THRESHOLD, THRESHOLD);
        }
    }
}

/// Devuelve al sistema la memoria libre que retiene el asignador. Puede tardar
/// unos milisegundos: conviene llamarla fuera del hilo de la interfaz.
pub fn release_free_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim es segura entre hilos y no invalida punteros vivos.
    unsafe {
        libc::malloc_trim(0);
    }
    #[cfg(windows)]
    // SAFETY: con handle nulo la optimizacion se aplica a todos los heaps del
    // proceso, y la estructura se pasa con su tamano real.
    unsafe {
        use windows_sys::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
        use windows_sys::Win32::System::SystemServices::{
            HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION, HEAP_OPTIMIZE_RESOURCES_INFORMATION,
        };
        let info = HEAP_OPTIMIZE_RESOURCES_INFORMATION {
            Version: HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION,
            Flags: 0,
        };
        HeapSetInformation(
            std::ptr::null_mut(),
            HeapOptimizeResources,
            (&info as *const HEAP_OPTIMIZE_RESOURCES_INFORMATION).cast(),
            std::mem::size_of::<HEAP_OPTIMIZE_RESOURCES_INFORMATION>(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatea_tamanos() {
        assert_eq!(format_bytes(0), "0 MB");
        assert_eq!(format_bytes(215 * 1024 * 1024), "215 MB");
        assert_eq!(format_bytes(1280 * 1024 * 1024), "1.25 GB");
    }

    #[test]
    fn total_sin_motor_cuenta_solo_la_app() {
        let solo_app = MemoryUsage {
            app: Some(10),
            engine: None,
        };
        assert_eq!(solo_app.total(), Some(10));
        let ambos = MemoryUsage {
            app: Some(10),
            engine: Some(5),
        };
        assert_eq!(ambos.total(), Some(15));
        assert_eq!(MemoryUsage::default().total(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lee_la_memoria_residente() {
        assert_eq!(
            parse_vm_rss("Name:\tx\nVmRSS:\t    2048 kB\n"),
            Some(2048 * 1024)
        );
        assert_eq!(parse_vm_rss("Name:\tx\n"), None);
        assert!(MemoryUsage::measure(&[]).app.is_some_and(|b| b > 0));
        release_free_memory();
    }
}

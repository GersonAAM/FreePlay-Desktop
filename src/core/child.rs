//! Ata la vida de los procesos hijos (mpv, parec, yt-dlp) a la de la
//! aplicacion: si esta muere sin poder cerrarlos, el sistema los termina.

#[cfg(windows)]
use std::process::Child;
#[cfg(target_os = "linux")]
use std::process::Command;

/// El kernel envia SIGTERM al hijo cuando muere el hilo que lo lanzo. Por eso
/// debe lanzarse desde un hilo que dure al menos tanto como el hijo.
#[cfg(target_os = "linux")]
pub fn die_with_app(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;

    let parent = std::process::id();
    // SAFETY: entre fork y exec solo se llama a funciones seguras en ese punto
    // (`prctl`, `getppid`) y no se reserva memoria.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // La aplicacion pudo morir antes de que la orden tuviera efecto.
            if libc::getppid() as u32 != parent {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

/// Mete el proceso en un Job Object que Windows cierra, con todo lo que
/// contiene, al desaparecer la aplicacion.
#[cfg(windows)]
pub fn die_with_app(child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    // El handle no se cierra nunca: lo hace Windows al terminar el proceso.
    static JOB: OnceLock<usize> = OnceLock::new();
    let job = *JOB.get_or_init(|| {
        // SAFETY: `info` es una estructura C valida a cero y el tamano que se
        // pasa es el suyo.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of_val(&info) as u32,
            );
            job as usize
        }
    });
    if job != 0 {
        // SAFETY: ambos handles siguen abiertos durante la llamada.
        unsafe {
            AssignProcessToJobObject(job as _, child.as_raw_handle() as _);
        }
    }
}

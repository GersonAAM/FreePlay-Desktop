//! Notificaciones del escritorio al cambiar de cancion con la ventana en
//! segundo plano.

use std::sync::atomic::AtomicU32;
#[cfg(all(unix, not(target_os = "macos")))]
use std::sync::atomic::Ordering;

use super::*;
use crate::core::covers::youtube_cover_path;

/// Recuerda la ultima pista anunciada y la notificacion abierta, para
/// reemplazarla en vez de apilar una por cancion.
#[derive(Default)]
pub(super) struct TrackNotifier {
    last_track: Option<String>,
    replace_id: Arc<AtomicU32>,
}

impl FreePlayGui {
    /// La ventana no esta a la vista: oculta en la bandeja, minimizada o sin foco.
    pub(super) fn in_background(&self) -> bool {
        if self.window_hidden {
            return true;
        }
        let Some(ctx) = self.ui_ctx.get() else {
            return false;
        };
        ctx.input(|i| {
            let vp = i.viewport();
            vp.minimized == Some(true) || vp.focused == Some(false)
        })
    }

    pub(super) fn notify_track_change(&mut self) {
        let status = &self.cached_status;
        let Some(track) = status.current_track.as_ref() else {
            return;
        };
        if !status.is_playing || self.notifier.last_track.as_deref() == Some(&track.youtube_id) {
            return;
        }
        self.notifier.last_track = Some(track.youtube_id.clone());
        if !self.prefs.notify_track_change || !self.in_background() {
            return;
        }
        let track = Arc::clone(track);
        let cover = self
            .custom_song_covers
            .get(&track.youtube_id)
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(|| Some(youtube_cover_path(&track.youtube_id)).filter(|p| p.is_file()));
        self.show_desktop_notification(&track.titulo, &track.canal, cover);
    }

    pub(super) fn show_desktop_notification(
        &self,
        summary: &str,
        body: &str,
        image: Option<PathBuf>,
    ) {
        let mut n = notify_rust::Notification::new();
        n.appname("FreePlay Desktop").summary(summary).body(body);
        if let Some(path) = image.as_deref().and_then(|p| p.to_str()) {
            n.image_path(path);
        }
        let replace_id = self.notifier.replace_id.clone();

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            n.hint(notify_rust::Hint::Category("x-gnome.music".to_string()))
                .hint(notify_rust::Hint::Transient(true));
            let prev = replace_id.load(Ordering::Relaxed);
            if prev != 0 {
                n.id(prev);
            }
            self.rt.spawn(async move {
                match n.show_async().await {
                    Ok(handle) => replace_id.store(handle.id(), Ordering::Relaxed),
                    Err(e) => eprintln!("No se pudo mostrar la notificacion: {e}"),
                }
            });
        }

        #[cfg(not(all(unix, not(target_os = "macos"))))]
        {
            let _ = replace_id;
            self.rt.spawn_blocking(move || {
                if let Err(e) = n.show() {
                    eprintln!("No se pudo mostrar la notificacion: {e}");
                }
            });
        }
    }
}

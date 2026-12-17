//! Integracion con los controles multimedia del sistema: MPRIS2 en Linux y
//! SMTC en Windows. Permite usar las teclas multimedia, el panel del sistema y
//! la pantalla de bloqueo, y muestra titulo, artista y caratula fuera de la app.

use std::ffi::c_void;

use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
    SeekDirection,
};

use super::*;
use crate::core::covers::youtube_cover_path;

/// Salto usado por los botones de adelantar/retroceder sin duracion explicita.
const SEEK_STEP: Duration = Duration::from_secs(10);
/// Cada cuanto se reenvia la posicion aunque no haya saltos, para que el
/// sistema no acumule desfase en reproducciones largas.
const POSITION_RESYNC: Duration = Duration::from_secs(5);
/// Diferencia entre la posicion esperada y la real a partir de la cual se
/// considera que hubo un salto (seek) y se avisa de inmediato.
const SEEK_TOLERANCE_SEC: f64 = 1.5;

#[derive(Clone, Copy, PartialEq)]
enum PlaybackState {
    Stopped,
    Paused,
    Playing,
}

pub(super) struct OsMediaControls {
    controls: MediaControls,
    track_id: Option<String>,
    state: PlaybackState,
    volume: Option<i32>,
    last_pos: f64,
    last_sync: Instant,
}

impl OsMediaControls {
    /// Registra la app en el sistema. Los eventos recibidos llegan a la GUI como
    /// `GuiEvent::MediaControl`. En Windows `hwnd` es obligatorio.
    pub(super) fn new(hwnd: Option<*mut c_void>, tx: EventTx) -> Option<Self> {
        let config = PlatformConfig {
            display_name: "FreePlay Desktop",
            dbus_name: "freeplay",
            hwnd,
        };
        let mut controls = match MediaControls::new(config) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("Controles multimedia no disponibles: {e:?}");
                return None;
            }
        };
        if let Err(e) = controls.attach(move |ev| {
            let _ = tx.send(GuiEvent::MediaControl(ev));
        }) {
            eprintln!("No se pudieron registrar los controles multimedia: {e:?}");
            return None;
        }
        Some(Self {
            controls,
            track_id: None,
            state: PlaybackState::Stopped,
            volume: None,
            last_pos: 0.0,
            last_sync: Instant::now(),
        })
    }

    /// Refleja en el sistema el estado actual del reproductor. Solo envia
    /// cambios: pista nueva, play/pausa, saltos, volumen o la resincronizacion
    /// periodica de la posicion.
    pub(super) fn sync(&mut self, status: &PlayerStatus, custom_cover: Option<&str>) {
        let track = status.current_track.as_deref();
        let id = track.map(|t| t.youtube_id.clone());
        let track_changed = id != self.track_id;
        if track_changed {
            self.track_id = id;
            match track {
                Some(t) => {
                    let cover = cover_url(t, custom_cover);
                    let duration = (t.duracion > 0).then(|| Duration::from_secs(t.duracion));
                    let _ = self.controls.set_metadata(MediaMetadata {
                        title: Some(&t.titulo),
                        artist: Some(&t.canal),
                        album: None,
                        cover_url: cover.as_deref(),
                        duration,
                    });
                }
                None => {
                    let _ = self.controls.set_metadata(MediaMetadata::default());
                }
            }
        }

        let state = match track {
            None => PlaybackState::Stopped,
            Some(_) if status.is_playing => PlaybackState::Playing,
            Some(_) => PlaybackState::Paused,
        };
        let pos = status.time_pos.max(0.0);
        let elapsed = self.last_sync.elapsed();
        let expected = if self.state == PlaybackState::Playing {
            self.last_pos + elapsed.as_secs_f64()
        } else {
            self.last_pos
        };
        let jumped = (pos - expected).abs() > SEEK_TOLERANCE_SEC;
        let resync = state == PlaybackState::Playing && elapsed >= POSITION_RESYNC;

        if track_changed || state != self.state || jumped || resync {
            let progress = Some(MediaPosition(Duration::from_secs_f64(pos)));
            let playback = match state {
                PlaybackState::Stopped => MediaPlayback::Stopped,
                PlaybackState::Paused => MediaPlayback::Paused { progress },
                PlaybackState::Playing => MediaPlayback::Playing { progress },
            };
            let _ = self.controls.set_playback(playback);
            self.state = state;
            self.last_pos = pos;
            self.last_sync = Instant::now();
        }

        let volume = if status.muted { 0 } else { status.volume };
        if self.volume != Some(volume) {
            self.volume = Some(volume);
            #[cfg(all(unix, not(target_os = "macos")))]
            let _ = self.controls.set_volume(volume as f64 / 100.0);
        }
    }
}

/// Caratula para el sistema: portada personalizada o miniatura en cache como
/// archivo local y, si aun no se descargo, la miniatura remota de YouTube.
fn cover_url(track: &Track, custom_cover: Option<&str>) -> Option<String> {
    let local = custom_cover
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| {
            let p = youtube_cover_path(&track.youtube_id);
            p.is_file().then_some(p)
        });
    if let Some(path) = local {
        return Some(file_url(&path));
    }
    (!track.youtube_id.is_empty())
        .then(|| format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", track.youtube_id))
}

#[cfg(windows)]
fn file_url(path: &std::path::Path) -> String {
    // SMTC espera la ruta tal cual detras de "file://".
    format!("file://{}", path.display())
}

#[cfg(not(windows))]
fn file_url(path: &std::path::Path) -> String {
    url::Url::from_file_path(path)
        .map(String::from)
        .unwrap_or_else(|_| format!("file://{}", path.display()))
}

impl FreePlayGui {
    pub(super) fn sync_media_controls(&mut self) {
        let Some(media) = self.media_controls.as_mut() else {
            return;
        };
        let custom = self
            .cached_status
            .current_track
            .as_ref()
            .and_then(|t| self.custom_song_covers.get(&t.youtube_id))
            .map(String::as_str);
        media.sync(&self.cached_status, custom);
    }

    pub(super) fn handle_media_control(&mut self, ev: MediaControlEvent) {
        let playing = self.cached_status.is_playing;
        match ev {
            MediaControlEvent::Play if !playing => self.toggle_pause_or_resume(),
            MediaControlEvent::Pause | MediaControlEvent::Stop if playing => {
                self.player.toggle_pause();
            }
            MediaControlEvent::Toggle => self.toggle_pause_or_resume(),
            MediaControlEvent::Next => self.next_track(),
            MediaControlEvent::Previous => self.prev_track(),
            MediaControlEvent::Seek(dir) => self.seek_relative(dir, SEEK_STEP),
            MediaControlEvent::SeekBy(dir, step) => self.seek_relative(dir, step),
            MediaControlEvent::SetPosition(MediaPosition(pos)) => {
                if self.cached_status.current_track.is_some() {
                    self.player.seek_to_seconds(pos.as_secs_f64());
                }
            }
            MediaControlEvent::SetVolume(v) => {
                let volume = (v.clamp(0.0, 1.0) * 100.0).round() as i32;
                self.player.set_volume_and_mute(volume, false);
            }
            MediaControlEvent::SetShuffle(on) if on != self.cached_status.shuffle => {
                self.toggle_shuffle();
            }
            MediaControlEvent::Raise => self.show_window(),
            MediaControlEvent::Quit => self.quit_app(),
            _ => {}
        }
        self.cached_status = self.player.get_status();
    }

    fn seek_relative(&mut self, dir: SeekDirection, step: Duration) {
        let status = &self.cached_status;
        if status.current_track.is_none() {
            return;
        }
        let delta = step.as_secs_f64();
        let target = match dir {
            SeekDirection::Forward => status.time_pos + delta,
            SeekDirection::Backward => status.time_pos - delta,
        };
        let max = if status.duration > 0.0 {
            status.duration
        } else {
            f64::MAX
        };
        self.player.seek_to_seconds(target.clamp(0.0, max));
    }
}

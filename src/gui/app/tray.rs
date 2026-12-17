//! Icono en la bandeja del sistema: StatusNotifierItem por D-Bus en Linux
//! (KDE, XFCE, Cinnamon, GNOME con la extension AppIndicator...) y el area de
//! notificacion de Windows.

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

/// Ordenes enviadas desde el icono o su menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TrayCommand {
    ToggleWindow,
    ShowWindow,
    PlayPause,
    Next,
    Previous,
    Quit,
}

/// Estado mostrado en el icono: tooltip y texto del boton de reproduccion.
#[derive(Clone, Default, PartialEq)]
struct TrayState {
    now_playing: Option<String>,
    playing: bool,
}

pub(super) struct SystemTray {
    available: Arc<AtomicBool>,
    state: TrayState,
    inner: platform::TrayImpl,
}

impl SystemTray {
    pub(super) fn new(
        rt: &tokio::runtime::Handle,
        tx: EventTx,
        logo: Option<&image::RgbaImage>,
    ) -> Option<Self> {
        let available = Arc::new(AtomicBool::new(true));
        let inner = platform::TrayImpl::new(rt, tx, logo, available.clone())?;
        Some(Self {
            available,
            state: TrayState::default(),
            inner,
        })
    }

    /// Hay un area de bandeja que muestra el icono. Sin ella no se puede
    /// ocultar la ventana, porque no habria forma de recuperarla.
    pub(super) fn is_available(&self) -> bool {
        self.available.load(Ordering::Relaxed)
    }

    pub(super) fn sync(&mut self, status: &PlayerStatus) {
        let state = TrayState {
            now_playing: status
                .current_track
                .as_ref()
                .map(|t| format!("{} — {}", t.titulo, t.canal)),
            playing: status.is_playing,
        };
        if state != self.state {
            self.inner.update(&state);
            self.state = state;
        }
    }
}

fn tooltip_text(state: &TrayState) -> String {
    state
        .now_playing
        .clone()
        .unwrap_or_else(|| "Sin reproducción".to_string())
}

fn play_label(state: &TrayState) -> &'static str {
    if state.playing {
        "Pausar"
    } else {
        "Reproducir"
    }
}

/// Reduce el logo a un tamano apropiado para la bandeja.
fn tray_icon_image(logo: &image::RgbaImage, size: u32) -> image::RgbaImage {
    image::imageops::resize(logo, size, size, image::imageops::FilterType::Lanczos3)
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use ksni::menu::StandardItem;
    use ksni::{MenuItem, OfflineReason, TrayMethods};

    struct FreePlayTray {
        tx: EventTx,
        icons: Vec<ksni::Icon>,
        state: TrayState,
        available: Arc<AtomicBool>,
    }

    impl FreePlayTray {
        fn send(&self, cmd: TrayCommand) {
            let _ = self.tx.send(GuiEvent::Tray(cmd));
        }

        fn item(label: &str, cmd: TrayCommand) -> MenuItem<Self> {
            StandardItem {
                label: label.to_string(),
                activate: Box::new(move |tray: &mut Self| tray.send(cmd)),
                ..Default::default()
            }
            .into()
        }
    }

    impl ksni::Tray for FreePlayTray {
        fn id(&self) -> String {
            "freeplay-desktop".to_string()
        }

        fn title(&self) -> String {
            "FreePlay Desktop".to_string()
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            self.icons.clone()
        }

        fn icon_name(&self) -> String {
            if self.icons.is_empty() {
                "audio-x-generic".to_string()
            } else {
                String::new()
            }
        }

        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip {
                title: "FreePlay Desktop".to_string(),
                description: tooltip_text(&self.state),
                ..Default::default()
            }
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            self.send(TrayCommand::ToggleWindow);
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            vec![
                Self::item("Mostrar FreePlay", TrayCommand::ShowWindow),
                MenuItem::Separator,
                Self::item(play_label(&self.state), TrayCommand::PlayPause),
                Self::item("Siguiente", TrayCommand::Next),
                Self::item("Anterior", TrayCommand::Previous),
                MenuItem::Separator,
                Self::item("Salir", TrayCommand::Quit),
            ]
        }

        fn watcher_online(&self) {
            self.available.store(true, Ordering::Relaxed);
        }

        fn watcher_offline(&self, _reason: OfflineReason) -> bool {
            // Se mantiene el servicio para reaparecer si se activa una bandeja.
            self.available.store(false, Ordering::Relaxed);
            true
        }
    }

    /// Convierte RGBA a ARGB32 en orden de red, el formato de StatusNotifierItem.
    fn to_sni_icon(img: &image::RgbaImage) -> ksni::Icon {
        let data = img
            .pixels()
            .flat_map(|p| [p[3], p[0], p[1], p[2]])
            .collect();
        ksni::Icon {
            width: img.width() as i32,
            height: img.height() as i32,
            data,
        }
    }

    pub(super) struct TrayImpl {
        rt: tokio::runtime::Handle,
        handle: ksni::Handle<FreePlayTray>,
    }

    impl TrayImpl {
        pub(super) fn new(
            rt: &tokio::runtime::Handle,
            tx: EventTx,
            logo: Option<&image::RgbaImage>,
            available: Arc<AtomicBool>,
        ) -> Option<Self> {
            let icons = logo
                .map(|l| {
                    [32, 64, 128]
                        .iter()
                        .map(|&s| to_sni_icon(&tray_icon_image(l, s)))
                        .collect()
                })
                .unwrap_or_default();
            let tray = FreePlayTray {
                tx,
                icons,
                state: TrayState::default(),
                available,
            };
            // Sin bandeja activa el servicio sigue esperando a que aparezca una
            // (`watcher_online`) en lugar de fallar. El hilo de la interfaz ya
            // esta dentro del runtime, asi que el registro corre en el y aqui
            // solo se espera su resultado.
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            rt.spawn(async move {
                let _ = done_tx.send(tray.assume_sni_available(true).spawn().await);
            });
            match done_rx.recv_timeout(Duration::from_secs(3)) {
                Ok(Ok(handle)) => Some(Self {
                    rt: rt.clone(),
                    handle,
                }),
                Ok(Err(e)) => {
                    eprintln!("Bandeja del sistema no disponible: {e}");
                    None
                }
                Err(_) => {
                    eprintln!("Bandeja del sistema no disponible: sin respuesta de D-Bus");
                    None
                }
            }
        }

        pub(super) fn update(&mut self, state: &TrayState) {
            let handle = self.handle.clone();
            let state = state.clone();
            self.rt.spawn(async move {
                handle.update(|tray| tray.state = state).await;
            });
        }
    }

    impl Drop for TrayImpl {
        fn drop(&mut self) {
            // La orden de cierre se envia al llamar; no hace falta esperarla.
            drop(self.handle.shutdown());
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    pub(super) struct TrayImpl {
        icon: TrayIcon,
        play_item: MenuItem,
    }

    impl TrayImpl {
        pub(super) fn new(
            _rt: &tokio::runtime::Handle,
            tx: EventTx,
            logo: Option<&image::RgbaImage>,
            _available: Arc<AtomicBool>,
        ) -> Option<Self> {
            let show = MenuItem::new("Mostrar FreePlay", true, None);
            let play_item = MenuItem::new("Reproducir", true, None);
            let next = MenuItem::new("Siguiente", true, None);
            let prev = MenuItem::new("Anterior", true, None);
            let quit = MenuItem::new("Salir", true, None);
            let menu = Menu::new();
            let built = menu.append_items(&[
                &show,
                &PredefinedMenuItem::separator(),
                &play_item,
                &next,
                &prev,
                &PredefinedMenuItem::separator(),
                &quit,
            ]);
            if let Err(e) = built {
                eprintln!("No se pudo crear el menu de la bandeja: {e}");
                return None;
            }

            let ids: Vec<(MenuId, TrayCommand)> = vec![
                (show.id().clone(), TrayCommand::ShowWindow),
                (play_item.id().clone(), TrayCommand::PlayPause),
                (next.id().clone(), TrayCommand::Next),
                (prev.id().clone(), TrayCommand::Previous),
                (quit.id().clone(), TrayCommand::Quit),
            ];
            let menu_tx = tx.clone();
            MenuEvent::set_event_handler(Some(Arc::new(move |ev: MenuEvent| {
                if let Some((_, cmd)) = ids.iter().find(|(id, _)| *id == ev.id) {
                    let _ = menu_tx.send(GuiEvent::Tray(*cmd));
                }
            })));
            TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = ev
                {
                    let _ = tx.send(GuiEvent::Tray(TrayCommand::ToggleWindow));
                }
            }));

            let mut builder = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .with_tooltip("FreePlay Desktop");
            if let Some(img) = logo.map(|l| tray_icon_image(l, 32)) {
                let (w, h) = img.dimensions();
                if let Ok(icon) = Icon::from_rgba(img.into_raw(), w, h) {
                    builder = builder.with_icon(icon);
                }
            }
            match builder.build() {
                Ok(icon) => Some(Self { icon, play_item }),
                Err(e) => {
                    eprintln!("Bandeja del sistema no disponible: {e}");
                    None
                }
            }
        }

        pub(super) fn update(&mut self, state: &TrayState) {
            // El tooltip del area de notificacion admite como maximo 127 caracteres.
            let tip: String = format!("FreePlay Desktop\n{}", tooltip_text(state))
                .chars()
                .take(127)
                .collect();
            let _ = self.icon.set_tooltip(Some(tip));
            self.play_item.set_text(play_label(state));
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    use super::*;

    pub(super) struct TrayImpl;

    impl TrayImpl {
        pub(super) fn new(
            _rt: &tokio::runtime::Handle,
            _tx: EventTx,
            _logo: Option<&image::RgbaImage>,
            _available: Arc<AtomicBool>,
        ) -> Option<Self> {
            None
        }

        pub(super) fn update(&mut self, _state: &TrayState) {}
    }
}

impl FreePlayGui {
    pub(super) fn tray_available(&self) -> bool {
        self.tray.as_ref().is_some_and(SystemTray::is_available)
    }

    pub(super) fn handle_tray_command(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::ToggleWindow => {
                let focused = self
                    .ui_ctx
                    .get()
                    .and_then(|ctx| ctx.input(|i| i.viewport().focused))
                    .unwrap_or(false);
                if self.window_hidden || !focused {
                    self.show_window();
                } else {
                    self.hide_window();
                }
            }
            TrayCommand::ShowWindow => self.show_window(),
            TrayCommand::PlayPause => self.toggle_pause_or_resume(),
            TrayCommand::Next => self.next_track(),
            TrayCommand::Previous => self.prev_track(),
            TrayCommand::Quit => self.quit_app(),
        }
        self.cached_status = self.player.get_status();
    }

    pub(super) fn sync_tray(&mut self) {
        if let Some(tray) = self.tray.as_mut() {
            tray.sync(&self.cached_status);
        }
    }

    /// Lleva la ventana a la bandeja. En Wayland la ventana no se puede ocultar
    /// (el compositor no lo permite), asi que se minimiza.
    pub(super) fn hide_window(&mut self) {
        if !self.tray_available() {
            return;
        }
        let Some(ctx) = self.ui_ctx.get() else {
            return;
        };
        if self.is_wayland {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        self.window_hidden = true;
        if !self.tray_hint_shown {
            self.tray_hint_shown = true;
            self.show_desktop_notification(
                "FreePlay sigue sonando",
                "La música continúa en segundo plano. Usa el icono de la bandeja para volver.",
                None,
            );
        }
    }

    pub(super) fn show_window(&mut self) {
        if let Some(ctx) = self.ui_ctx.get() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
        }
        self.window_hidden = false;
    }

    /// Cierra la app de verdad, sin pasar por la bandeja.
    pub(super) fn quit_app(&mut self) {
        self.quitting = true;
        if let Some(ctx) = self.ui_ctx.get() {
            if self.window_hidden {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// La ventana no se ve: oculta en la bandeja o minimizada.
    pub(super) fn window_invisible(&self, ctx: &egui::Context) -> bool {
        self.window_hidden || ctx.input(|i| i.viewport().minimized == Some(true))
    }

    /// En Wayland la ventana se puede restaurar desde el escritorio, sin pasar
    /// por la bandeja: recibir el foco indica que vuelve a estar a la vista.
    pub(super) fn detect_window_restored(&mut self, ctx: &egui::Context) {
        if self.window_hidden
            && ctx.input(|i| {
                i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::WindowFocused(true)))
            })
        {
            self.window_hidden = false;
        }
    }

    /// Intercepta el cierre de la ventana para seguir en la bandeja.
    pub(super) fn handle_close_request(&mut self, ctx: &egui::Context) {
        if self.quitting || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if self.prefs.close_to_tray && self.tray_available() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_window();
        }
    }
}

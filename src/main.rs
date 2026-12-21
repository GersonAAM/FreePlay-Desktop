#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod core;
mod gui;

use anyhow::Result;
use clap::Parser;

#[derive(Parser, Debug)]
#[command(
    name = "freeplay-desktop",
    version,
    about = "FreePlay Desktop :: Reproductor de musica nativo multiplataforma"
)]
struct Cli {
    /// Busqueda opcional en YouTube o enlace directo para abrir al iniciar
    query: Vec<String>,
    /// Socket de control local (por defecto $XDG_RUNTIME_DIR/freeplay-desktop.sock)
    #[cfg(unix)]
    #[arg(long, value_name = "RUTA")]
    ipc_socket: Option<std::path::PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let initial_query = {
        let joined = cli.query.join(" ").trim().to_string();
        if joined.is_empty() {
            None
        } else {
            Some(joined)
        }
    };

    // Instancia unica: si ya hay una abierta, ella atiende la peticion.
    #[cfg(unix)]
    let ipc_socket = {
        let path = gui::app::ipc_socket_path(cli.ipc_socket);
        if gui::app::forward_to_running(&path, initial_query.as_deref()) {
            return Ok(());
        }
        Some(path)
    };
    #[cfg(not(unix))]
    let ipc_socket = None;

    let rt = tokio::runtime::Handle::current();
    gui::app::run_gui(rt, initial_query, ipc_socket)
}

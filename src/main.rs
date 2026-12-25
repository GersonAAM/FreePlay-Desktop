#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod core;
mod gui;

use anyhow::Result;
use clap::Parser;

use crate::core::{journal, memory};

#[derive(Parser, Debug)]
#[command(
    name = "freeplay-desktop",
    version,
    about = "FreePlay Desktop :: Reproductor de musica nativo multiplataforma"
)]
struct Cli {
    /// Busqueda opcional en YouTube o enlace directo para abrir al iniciar
    query: Vec<String>,
}

fn main() -> Result<()> {
    memory::limit_retained_memory();
    run()
}

#[tokio::main]
async fn run() -> Result<()> {
    let cli = Cli::parse();
    let initial_query = {
        let joined = cli.query.join(" ").trim().to_string();
        if joined.is_empty() {
            None
        } else {
            Some(joined)
        }
    };

    journal::record_panics();
    journal::note(concat!("Inicio de FreePlay ", env!("CARGO_PKG_VERSION")));
    #[cfg(unix)]
    exit_on_sigterm()?;
    let rt = tokio::runtime::Handle::current();
    let result = gui::app::run_gui(rt, initial_query);
    match &result {
        Ok(()) => journal::note("Cierre normal"),
        Err(e) => journal::note(&format!("Cierre por error: {e:#}")),
    }
    result
}

/// Al cerrar la sesion o apagar, el sistema envia SIGTERM: se anota para que no
/// parezca un cierre inesperado.
#[cfg(unix)]
fn exit_on_sigterm() -> Result<()> {
    use tokio::signal::unix::{signal, SignalKind};

    let mut sigterm = signal(SignalKind::terminate())?;
    tokio::spawn(async move {
        sigterm.recv().await;
        journal::note("Cierre pedido por el sistema (SIGTERM)");
        std::process::exit(128 + 15);
    });
    Ok(())
}

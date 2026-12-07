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

    let rt = tokio::runtime::Handle::current();
    gui::app::run_gui(rt, initial_query)
}

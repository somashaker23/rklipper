//! rklipper daemon entry point.
//!
//! Serves `org.rklipper.Manager` on the session bus and, when built with the
//! `gui` feature (default), runs the GTK4 popup loop.

use std::path::PathBuf;
use std::sync::Arc;

#[cfg(not(feature = "gui"))]
use rklipper_app::dbus_service::{self, PopupState};
use rklipper_core::{Actions, Config, Store};

/// Resolve the history database location:
/// `$XDG_DATA_HOME/rklipper/history.db` (default `~/.local/share/...`).
fn db_path() -> Result<PathBuf, String> {
    let base = match std::env::var("XDG_DATA_HOME") {
        Ok(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => {
            let home = std::env::var("HOME").map_err(|_| "HOME not set")?;
            PathBuf::from(home).join(".local").join("share")
        }
    };
    Ok(base.join("rklipper").join("history.db"))
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--version" | "-V") => {
            println!("rklipper {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some("--help" | "-h") => {
            println!(
                "rklipper {} — Klipper-style clipboard manager for GNOME 42+",
                env!("CARGO_PKG_VERSION")
            );
            println!("\nUsage: rklipper [--version]");
            println!("\nThe daemon serves org.rklipper.Manager on the session bus and shows");
            println!("the history popup on ShowAtCursor requests (see README.md).");
            return;
        }
        Some(other) => {
            eprintln!("rklipper: unknown argument '{other}' (try --help)");
            std::process::exit(2);
        }
        None => {}
    }

    if let Err(err) = run() {
        eprintln!("rklipper: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::load_default();

    let path = db_path().map_err(Box::<dyn std::error::Error>::from)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let store = Store::open(&path)?;
    store.set_max_history(config.max_history);
    let actions = Arc::new(Actions::new(config.actions)?);

    #[cfg(feature = "gui")]
    return gui_main(store, actions);

    #[cfg(not(feature = "gui"))]
    headless_main(store, actions)
}

#[cfg(not(feature = "gui"))]
fn headless_main(store: Store, actions: Arc<Actions>) -> Result<(), Box<dyn std::error::Error>> {
    // Native X11 clipboard watch also works in headless builds (D-Bus-only
    // daemon); the hotkey and positioning are popup concerns, so they are
    // GUI-only.
    #[cfg(feature = "x11")]
    if rklipper_app::x11_native::session_is_x11() {
        rklipper_app::x11_native::spawn_watch(store.clone());
    }

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async move {
        let state = Arc::new(PopupState::default());
        let hook = dbus_service::recording_hook(Arc::clone(&state));
        let _conn = dbus_service::serve(store, actions, hook, dbus_service::BUS_NAME).await?;
        println!("rklipper: serving {} (headless)", dbus_service::BUS_NAME);
        let _ = tokio::signal::ctrl_c().await;
        Ok::<(), zbus::Error>(())
    })?;
    Ok(())
}

#[cfg(feature = "gui")]
fn gui_main(store: Store, actions: Arc<Actions>) -> Result<(), Box<dyn std::error::Error>> {
    rklipper_app::popup::run(store, actions)
}

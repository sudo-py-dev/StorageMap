//! StorageMap: a fast, multilingual disk space analyzer.

// Release builds are GUI-subsystem on Windows (no console window); the CLI
// re-attaches to the parent console instead.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod bridge;
mod bulk;
mod cli;
mod clipboard;
mod filetype;
mod fmt;
mod glyph;
mod i18n;
mod model;
mod platform;
mod rows;
mod scan_job;
mod settings;
mod tabs;
mod update;
mod wake;

/// The window and its state, compiled from `ui/` by the build script.
/// The generated code is Slint's, not ours: our lints don't apply to it.
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used
)]
mod ui {
    slint::include_modules!();
}

use std::process::ExitCode;

use slint::ComponentHandle;

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("STORAGEMAP_LOG")
                .unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let args = match cli::Args::parse(std::env::args_os().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            platform::attach_console();
            eprintln!("error: {e}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };
    if args.help || args.version || args.cli {
        platform::attach_console();
        if args.help {
            println!("{}", cli::USAGE);
            return ExitCode::SUCCESS;
        }
        if args.version {
            println!("storagemap {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        return cli::run(&args);
    }

    match run(args.path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(%e, "cannot start the window");
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Opens the window and runs until it closes.
fn run(initial: Option<std::path::PathBuf>) -> Result<(), slint::PlatformError> {
    // A settings file that cannot be read is left alone (not overwritten
    // with defaults) and the problem is shown once the window is up.
    let path = settings::settings_path();
    let (loaded, problem) = match path.as_deref().map(settings::load) {
        Some(Ok(s)) => (s, None),
        Some(Err(e)) => (settings::Settings::default(), Some(e.to_string())),
        None => (settings::Settings::default(), None),
    };
    let save_to = if problem.is_some() { None } else { path };

    let ui = ui::AppWindow::new()?;
    let mut app = app::App::new(loaded, initial, bridge::waker());
    if let Some(e) = problem {
        let text = app.i18n.v(&e);
        app.notify(text, true);
    }
    let bridge = bridge::install(&ui, app, save_to);
    ui.run()?;
    bridge.borrow_mut().app.exit();
    Ok(())
}

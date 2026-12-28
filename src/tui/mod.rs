//! The interactive explorer.
//!
//! - `app`: state and key handling
//! - `ui`: rendering (`theme` for colours, `text` for fitting text into cells)
//! - `scanner`, `search`, `delete`: background work, polled by the event loop
//! - `input`: the text field and path completion
//! - `model`: shared data types

mod app;
mod delete;
mod input;
mod model;
mod scanner;
mod search;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) mod testutil;
mod text;
mod theme;
mod ui;

use std::io::{self, stdout};
use std::panic;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::execute;

pub struct TuiOptions {
    pub root: PathBuf,
    pub min_size: u64,
    pub follow_links: bool,
    /// Don't cross into other file systems while scanning.
    pub one_file_system: bool,
}

/// Set by the panic hook. The hook gives the terminal back whichever thread
/// panicked, so the event loop must not carry on drawing afterwards.
static PANICKED: AtomicBool = AtomicBool::new(false);

/// Undoes the terminal setup however `run` is left.
struct RestoreTerminal;

impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        let _ = execute!(stdout(), DisableMouseCapture);
        ratatui::restore();
    }
}

pub fn run(opts: TuiOptions) -> io::Result<()> {
    if let Err(err) = std::fs::read_dir(&opts.root) {
        let message = format!("cannot open {}: {err}", opts.root.display());
        return Err(io::Error::new(err.kind(), message));
    }

    let _restore = RestoreTerminal;
    let mut terminal = ratatui::try_init()?;
    let restore_and_report = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        PANICKED.store(true, Ordering::Relaxed);
        let _ = execute!(stdout(), DisableMouseCapture);
        restore_and_report(info);
    }));
    execute!(stdout(), EnableMouseCapture)?;
    app::App::new(opts).run(&mut terminal)
}

mod app;
mod ui;

use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{self, Event};
use crossterm::execute;
use crossterm::terminal::{
	EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::config::Config;
use crate::sysfs::CardHandle;

use self::app::App;

const REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const POLL_INTERVAL: Duration = Duration::from_millis(150);

struct TerminalGuard;

impl TerminalGuard {
	fn enter() -> io::Result<Self> {
		enable_raw_mode()?;
		let mut stdout = io::stdout();
		execute!(stdout, EnterAlternateScreen)?;
		Ok(Self)
	}
}

impl Drop for TerminalGuard {
	fn drop(&mut self) {
		let _ = disable_raw_mode();
		let mut stdout = io::stdout();
		let _ = execute!(stdout, LeaveAlternateScreen);
	}
}

pub(crate) fn run_tui(
	config_path: PathBuf, config: Config, handles: Vec<CardHandle>,
) -> Result<()> {
	let _guard = TerminalGuard::enter()?;
	let backend = CrosstermBackend::new(io::stdout());
	let mut terminal = Terminal::new(backend)?;

	let mut app = App::new(config_path, config, handles)?;
	let mut last_refresh = Instant::now();

	while !app.should_quit {
		terminal.draw(|frame| ui::draw(frame, &app))?;

		if event::poll(POLL_INTERVAL)?
			&& let Event::Key(key) = event::read()?
		{
			app.handle_key(key);
		}

		if last_refresh.elapsed() >= REFRESH_INTERVAL {
			app.refresh_or_report();
			last_refresh = Instant::now();
		}
	}

	Ok(())
}

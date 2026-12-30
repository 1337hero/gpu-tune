use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table};

use crate::config::summarize_fleet_profile;
use crate::sysfs::{CardLimits, CardSnapshot, bytes_to_gib};

use super::app::{App, FocusMode, TargetScope, TuneDraft, TuneField};

pub(super) fn draw(frame: &mut Frame<'_>, app: &App) {
	let area = frame.area();
	let tune_height = match app.mode {
		FocusMode::Profiles => 3,
		FocusMode::Tune => 9,
		FocusMode::SavePrompt => 11,
	};

	let chunks = Layout::default()
		.direction(Direction::Vertical)
		.constraints([
			Constraint::Length(3),
			Constraint::Min(6),
			Constraint::Length(tune_height),
			Constraint::Length(2),
		])
		.split(area);

	draw_header(frame, chunks[0], app);
	draw_cards_table(frame, chunks[1], app);
	draw_controls(frame, chunks[2], app);
	draw_footer(frame, chunks[3], app);
}

fn draw_header(frame: &mut Frame<'_>, area: Rect, app: &App) {
	let fleet = summarize_fleet_profile(&app.card_profiles);
	let target_label = match app.scope {
		TargetScope::All => format!("ALL ({} cards)", app.handles.len()),
		TargetScope::Single(idx) => {
			app.handles.get(idx).map_or_else(|| format!("Card {idx}"), |h| format!("Card {idx} ({})", h.pci))
		}
	};
	let access_span = if app.all_writable() {
		Span::styled("WRITABLE", Style::default().fg(Color::Green))
	} else {
		Span::styled("READ-ONLY", Style::default().fg(Color::Yellow))
	};

	let line = Line::from(vec![
		Span::styled(" gpu-tune ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
		Span::raw(" | Profile: "),
		Span::styled(fleet, Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)),
		Span::raw(" | Target: "),
		Span::styled(target_label, Style::default().fg(Color::White)),
		Span::raw(" | "),
		access_span,
	]);

	let block = Block::default().borders(Borders::ALL);
	frame.render_widget(Paragraph::new(line).block(block), area);
}

fn draw_cards_table(frame: &mut Frame<'_>, area: Rect, app: &App) {
	let header = Row::new([
		"#",
		"PCI",
		"Profile",
		"Power (Now/Cap)",
		"UV",
		"SCLK Off",
		"MCLK (Live/OD)",
		"Fan",
		"Junc / Mem",
		"VRAM",
	])
	.style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD));

	let rows: Vec<Row<'_>> =
		app.snapshots.iter().enumerate().map(|(idx, snap)| build_card_row(idx, snap, app)).collect();

	let widths = [
		Constraint::Length(2),
		Constraint::Length(13),
		Constraint::Length(9),
		Constraint::Length(16),
		Constraint::Length(7),
		Constraint::Length(10),
		Constraint::Length(15),
		Constraint::Length(10),
		Constraint::Length(12),
		Constraint::Min(10),
	];

	let table = Table::new(rows, widths)
		.header(header)
		.block(Block::default().title(" GPUs ").borders(Borders::ALL));
	frame.render_widget(table, area);
}

fn build_card_row<'a>(idx: usize, snap: &CardSnapshot, app: &App) -> Row<'a> {
	let selected = match app.scope {
		TargetScope::All => true,
		TargetScope::Single(s) => s == idx,
	};
	let row_style = if selected { Style::default() } else { Style::default().fg(Color::DarkGray) };

	let profile = app.card_profiles.get(idx).map_or("custom", String::as_str);
	let uv = snap.settings.uv_mv.map_or_else(|| "-".to_owned(), |v| format!("{v}mV"));
	let sclk_off =
		snap.settings.sclk_offset_mhz.map_or_else(|| "-".to_owned(), |v| format!("{v:+}MHz"));
	let mclk = format!(
		"{}/{}",
		snap.telemetry.mclk_mhz.map_or_else(|| "-".to_owned(), |v| v.to_string()),
		snap.settings.mclk_mhz.map_or_else(|| "-".to_owned(), |v| format!("{v}MHz"))
	);
	let fan = format!(
		"{}/{}",
		snap.telemetry.fan_pwm_pct.map_or_else(|| "-".to_owned(), |v| format!("{v}%")),
		snap.settings.fan_target_c.map_or_else(|| "-".to_owned(), |v| format!("{v}°C"))
	);
	let temps = format!(
		"{} / {}",
		snap.telemetry.temp_junction_c.map_or_else(|| "-".to_owned(), |t| format!("{t:.0}°C")),
		snap.telemetry.temp_memory_c.map_or_else(|| "-".to_owned(), |t| format!("{t:.0}°C"))
	);
	let vram = match (snap.telemetry.vram_used_bytes, snap.telemetry.vram_total_bytes) {
		(Some(used), Some(total)) => {
			format!("{:.1}/{:.0}G", bytes_to_gib(used), bytes_to_gib(total))
		}
		_ => "-".to_owned(),
	};

	Row::new([
		Cell::from(snap.index.to_string()),
		Cell::from(snap.pci.clone()),
		Cell::from(profile.to_owned()),
		Cell::from(format!("{:5.1}W / {}W", snap.telemetry.power_now_w, snap.settings.power_cap_w)),
		Cell::from(uv),
		Cell::from(sclk_off),
		Cell::from(mclk),
		Cell::from(fan),
		Cell::from(temps),
		Cell::from(vram),
	])
	.style(row_style)
}

fn draw_controls(frame: &mut Frame<'_>, area: Rect, app: &App) {
	if app.mode == FocusMode::Profiles {
		draw_profile_bar(frame, area, app);
	} else {
		draw_tune_panel(frame, area, app);
	}
}

fn draw_profile_bar(frame: &mut Frame<'_>, area: Rect, app: &App) {
	let mut spans = Vec::new();
	for (idx, name) in app.profile_names.iter().enumerate() {
		let num = idx + 1;
		let label = if num <= 9 { format!(" [{num}] {name} ") } else { format!(" {name} ") };
		let style = if idx == app.selected_profile {
			Style::default().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD)
		} else {
			Style::default().fg(Color::White)
		};
		spans.push(Span::styled(label, style));
		spans.push(Span::raw(" "));
	}
	let widget = Paragraph::new(Line::from(spans))
		.block(Block::default().title(" Profiles (1-9 or ←/→ + Enter) ").borders(Borders::ALL));
	frame.render_widget(widget, area);
}

fn tune_panel_rows(
	draft: &TuneDraft, limits: &CardLimits,
) -> [(TuneField, &'static str, String, String); 5] {
	[
		(
			TuneField::PowerCap,
			"Power Cap",
			format!("{} W", draft.power_cap_w),
			format!(
				"{}..={} W (default {} W)",
				limits.power_cap_w.min, limits.power_cap_w.max, limits.power_cap_default_w
			),
		),
		(
			TuneField::Undervolt,
			"Undervolt",
			format!("{} mV", draft.uv_mv),
			limits.uv_mv.map_or_else(|| "unsupported".to_owned(), |r| format!("{}..={} mV", r.min, r.max)),
		),
		(
			TuneField::SclkOffset,
			"SCLK Offset",
			format!("{:+} MHz", draft.sclk_offset_mhz),
			limits
				.sclk_offset_mhz
				.map_or_else(|| "unsupported".to_owned(), |r| format!("{}..={} MHz", r.min, r.max)),
		),
		(
			TuneField::Mclk,
			"MCLK Ceiling",
			draft.mclk_mhz.map_or_else(|| "stock".to_owned(), |v| format!("{v} MHz")),
			limits
				.mclk_mhz
				.map_or_else(|| "unsupported".to_owned(), |r| format!("{}..={} MHz", r.min, r.max)),
		),
		(
			TuneField::FanTarget,
			"Fan Target",
			draft.fan_target_c.map_or_else(|| "stock".to_owned(), |v| format!("{v} °C")),
			limits
				.fan_target_c
				.map_or_else(|| "unsupported".to_owned(), |r| format!("{}..={} °C", r.min, r.max)),
		),
	]
}

fn draw_tune_panel(frame: &mut Frame<'_>, area: Rect, app: &App) {
	let Some(snap) = app.reference_snapshot() else {
		return;
	};
	let Some(draft) = app.tune_draft.as_ref() else {
		return;
	};

	let rows = tune_panel_rows(draft, &snap.limits);
	let mut lines: Vec<Line<'_>> = rows
		.into_iter()
		.map(|(field, label, value, range)| {
			let active = field == app.tune_field && app.mode == FocusMode::Tune;
			let marker = if active { "> " } else { "  " };
			let style = if active {
				Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
			} else {
				Style::default().fg(Color::White)
			};
			Line::from(vec![
				Span::styled(format!("{marker}{label:<14}"), style),
				Span::styled(format!("{value:<12}"), style),
				Span::styled(format!("  driver range: {range}"), Style::default().fg(Color::DarkGray)),
			])
		})
		.collect();

	if app.mode == FocusMode::SavePrompt {
		lines.push(Line::from(""));
		lines.push(Line::from(vec![
			Span::styled(
				" Save profile as: ",
				Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
			),
			Span::styled(format!("{}_", app.save_input), Style::default().fg(Color::White)),
		]));
	}

	let widget = Paragraph::new(lines).block(
		Block::default()
			.title(" Tune (↑/↓ select, ←/→ adjust, [/] 5×, d stock, Enter apply, s save) ")
			.borders(Borders::ALL),
	);
	frame.render_widget(widget, area);
}

fn draw_footer(frame: &mut Frame<'_>, area: Rect, app: &App) {
	let status_style = if app.status_is_error {
		Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
	} else {
		Style::default().fg(Color::Green)
	};
	let help = match app.mode {
		FocusMode::Profiles => "1-9/Enter: apply | t: tune | r: stock reset | Tab: target card | q: quit",
		FocusMode::Tune => {
			"↑/↓: field | ←/→: step | [/]: 5× | d: stock | Enter: apply | s: save | Esc/q: back"
		}
		FocusMode::SavePrompt => "Enter: save to config | Esc: cancel",
	};

	let lines = vec![
		Line::from(Span::styled(format!(" {}", app.status_message), status_style)),
		Line::from(Span::styled(format!(" {help}"), Style::default().fg(Color::DarkGray))),
	];
	frame.render_widget(Paragraph::new(lines), area);
}

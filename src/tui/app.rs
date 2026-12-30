use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::apply::{ApplyMode, build_plans, execute_plans};
use crate::boot::BootGuard;
use crate::config::{
	Config, PowerCapSpec, Profile, ProfileOverrides, ResolvedTarget, resolve_profile_for_card,
};
use crate::sysfs::{AccessMode, CardHandle, CardSnapshot, Sysfs};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StepSize {
	Fine,
	Coarse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TargetScope {
	All,
	Single(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FocusMode {
	Profiles,
	Tune,
	SavePrompt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TuneField {
	PowerCap,
	Undervolt,
	SclkOffset,
	Mclk,
	FanTarget,
}

impl TuneField {
	const ALL: [Self; 5] =
		[Self::PowerCap, Self::Undervolt, Self::SclkOffset, Self::Mclk, Self::FanTarget];

	fn next(self) -> Self {
		let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
		Self::ALL[(idx + 1) % Self::ALL.len()]
	}

	fn prev(self) -> Self {
		let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
		Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
	}
}

#[derive(Debug, Clone)]
pub(super) struct TuneDraft {
	pub(super) power_cap_w: u32,
	pub(super) uv_mv: i32,
	pub(super) sclk_offset_mhz: i32,
	pub(super) mclk_mhz: Option<u32>,
	pub(super) fan_target_c: Option<u32>,
}

impl TuneDraft {
	fn from_snapshot(snap: &CardSnapshot) -> Self {
		Self {
			power_cap_w: snap.settings.power_cap_w,
			uv_mv: snap.settings.uv_mv.unwrap_or(0),
			sclk_offset_mhz: snap.settings.sclk_offset_mhz.unwrap_or(0),
			mclk_mhz: snap.settings.mclk_mhz,
			fan_target_c: snap.settings.fan_target_c,
		}
	}

	fn to_target(&self) -> ResolvedTarget {
		ResolvedTarget {
			reset: false,
			power_cap_w: self.power_cap_w,
			uv_mv: Some(self.uv_mv),
			sclk_offset_mhz: Some(self.sclk_offset_mhz),
			mclk_mhz: self.mclk_mhz,
			fan_target_c: self.fan_target_c,
		}
	}
}

pub(super) struct App {
	config_path: PathBuf,
	config: Config,
	boot_guard: BootGuard,
	pub(super) handles: Vec<CardHandle>,
	pub(super) snapshots: Vec<CardSnapshot>,
	pub(super) card_profiles: Vec<String>,
	pub(super) profile_names: Vec<String>,
	pub(super) selected_profile: usize,
	pub(super) scope: TargetScope,
	pub(super) mode: FocusMode,
	pub(super) tune_field: TuneField,
	pub(super) tune_draft: Option<TuneDraft>,
	pub(super) save_input: String,
	pub(super) status_message: String,
	pub(super) status_is_error: bool,
	pub(super) should_quit: bool,
}

impl App {
	pub(super) fn new(config_path: PathBuf, config: Config, handles: Vec<CardHandle>) -> Result<Self> {
		let profile_names = ordered_profile_names(&config);
		let mut app = Self {
			config_path,
			config,
			boot_guard: BootGuard::default(),
			handles,
			snapshots: Vec::new(),
			card_profiles: Vec::new(),
			profile_names,
			selected_profile: 0,
			scope: TargetScope::All,
			mode: FocusMode::Profiles,
			tune_field: TuneField::PowerCap,
			tune_draft: None,
			save_input: String::new(),
			status_message: String::from("Ready"),
			status_is_error: false,
			should_quit: false,
		};
		app.refresh()?;
		if let Some(reason) = app.boot_guard.paused_reason() {
			app.set_error(format!("Boot guard paused: {reason}"));
		} else if !app.all_writable() {
			app.set_info("Read-only mode (add user to 'video' group or run with sudo to apply)");
		}
		Ok(app)
	}

	pub(super) fn refresh(&mut self) -> Result<()> {
		let mut snapshots = Vec::with_capacity(self.handles.len());
		let mut profiles = Vec::with_capacity(self.handles.len());
		for handle in &self.handles {
			let snap = Sysfs::read_snapshot(handle)?;
			profiles.push(self.config.match_card_profile(&snap));
			snapshots.push(snap);
		}
		self.snapshots = snapshots;
		self.card_profiles = profiles;
		Ok(())
	}

	pub(super) fn refresh_or_report(&mut self) {
		if let Err(err) = self.refresh() {
			self.set_error(format!("Refresh failed: {err}"));
		}
	}

	pub(super) fn all_writable(&self) -> bool {
		self.snapshots.iter().all(|s| s.access == AccessMode::Writable)
	}

	pub(super) fn reference_snapshot(&self) -> Option<&CardSnapshot> {
		match self.scope {
			TargetScope::All => self.snapshots.first(),
			TargetScope::Single(idx) => self.snapshots.get(idx),
		}
	}

	fn set_info(&mut self, msg: impl Into<String>) {
		self.status_message = msg.into();
		self.status_is_error = false;
	}

	fn set_error(&mut self, msg: impl Into<String>) {
		self.status_message = msg.into();
		self.status_is_error = true;
	}

	fn target_indices(&self) -> Vec<usize> {
		match self.scope {
			TargetScope::All => (0..self.handles.len()).collect(),
			TargetScope::Single(idx) if idx < self.handles.len() => vec![idx],
			TargetScope::Single(_) => Vec::new(),
		}
	}

	fn cycle_scope(&mut self) {
		if self.handles.len() <= 1 {
			return;
		}
		self.scope = match self.scope {
			TargetScope::All => TargetScope::Single(0),
			TargetScope::Single(idx) if idx + 1 < self.handles.len() => TargetScope::Single(idx + 1),
			TargetScope::Single(_) => TargetScope::All,
		};
		if self.mode == FocusMode::Tune
			&& let Some(snap) = self.reference_snapshot()
		{
			self.tune_draft = Some(TuneDraft::from_snapshot(snap));
		}
	}

	fn apply_targets(
		&mut self, build_target: impl Fn(&CardHandle, &CardSnapshot) -> ResolvedTarget, ok_label: &str,
	) {
		let indices = self.target_indices();
		let entries: Vec<(CardHandle, CardSnapshot, ResolvedTarget)> = indices
			.iter()
			.filter_map(|&idx| {
				let handle = self.handles.get(idx)?.clone();
				let snap = self.snapshots.get(idx)?.clone();
				let target = build_target(&handle, &snap);
				Some((handle, snap, target))
			})
			.collect();

		match build_plans(&entries, ApplyMode::Live).and_then(|plans| execute_plans(&plans)) {
			Ok(reports) => {
				self.boot_guard.clear_paused();
				match self.refresh() {
					Ok(()) => self.set_info(format!("Applied {ok_label} to {} card(s)", reports.len())),
					Err(err) => self.set_error(format!("Applied {ok_label}, but refresh failed: {err}")),
				}
			}
			Err(err) => {
				let apply_msg = err.to_string().replace('\n', " | ");
				if let Err(refresh_err) = self.refresh() {
					self.set_error(format!("{apply_msg} | refresh failed: {refresh_err}"));
				} else {
					self.set_error(apply_msg);
				}
			}
		}
	}

	fn apply_named_profile(&mut self, name: &str) {
		let Ok(profile) = self.config.profile(name).cloned() else {
			self.set_error(format!("Unknown profile '{name}'"));
			return;
		};
		self.apply_targets(
			|handle, snap| {
				resolve_profile_for_card(&profile, &handle.pci, &snap.limits, &ProfileOverrides::default())
			},
			&format!("'{name}'"),
		);
	}

	fn apply_tune_draft(&mut self) {
		let Some(draft) = self.tune_draft.clone() else {
			return;
		};
		let target = draft.to_target();
		self.apply_targets(|_, _| target.clone(), "custom settings");
	}

	fn adjust_tune(&mut self, delta_dir: i32, step_size: StepSize) {
		let Some(limits) = self.reference_snapshot().map(|s| s.limits.clone()) else {
			return;
		};
		let Some(draft) = self.tune_draft.as_mut() else {
			return;
		};

		let mult = match step_size {
			StepSize::Fine => 1,
			StepSize::Coarse => 5,
		};
		match self.tune_field {
			TuneField::PowerCap => {
				let step = 5 * mult * delta_dir;
				let next = i64::from(draft.power_cap_w) + i64::from(step);
				let clamped = next.clamp(i64::from(limits.power_cap_w.min), i64::from(limits.power_cap_w.max));
				if let Ok(val) = u32::try_from(clamped) {
					draft.power_cap_w = val;
				}
			}
			TuneField::Undervolt => {
				if let Some(range) = limits.uv_mv {
					let step = 5 * mult * delta_dir;
					draft.uv_mv = range.clamp(draft.uv_mv.saturating_add(step));
				}
			}
			TuneField::SclkOffset => {
				if let Some(range) = limits.sclk_offset_mhz {
					let step = 25 * mult * delta_dir;
					draft.sclk_offset_mhz = range.clamp(draft.sclk_offset_mhz.saturating_add(step));
				}
			}
			TuneField::Mclk => {
				if let Some(range) = limits.mclk_mhz {
					let cur = draft.mclk_mhz.unwrap_or(range.min);
					let step = 10 * mult * delta_dir;
					let next = i64::from(cur) + i64::from(step);
					let clamped = next.clamp(i64::from(range.min), i64::from(range.max));
					if let Ok(val) = u32::try_from(clamped) {
						draft.mclk_mhz = Some(val);
					}
				}
			}
			TuneField::FanTarget => {
				if let Some(range) = limits.fan_target_c {
					let cur = draft.fan_target_c.unwrap_or(70);
					let step = mult * delta_dir;
					let next = i64::from(cur) + i64::from(step);
					let clamped = next.clamp(i64::from(range.min), i64::from(range.max));
					if let Ok(val) = u32::try_from(clamped) {
						draft.fan_target_c = Some(val);
					}
				}
			}
		}
	}

	fn reset_tune_field(&mut self) {
		let Some(limits) = self.reference_snapshot().map(|s| s.limits.clone()) else {
			return;
		};
		let Some(draft) = self.tune_draft.as_mut() else {
			return;
		};

		match self.tune_field {
			TuneField::PowerCap => draft.power_cap_w = limits.power_cap_default_w,
			TuneField::Undervolt => draft.uv_mv = 0,
			TuneField::SclkOffset => draft.sclk_offset_mhz = 0,
			TuneField::Mclk => draft.mclk_mhz = None,
			TuneField::FanTarget => draft.fan_target_c = None,
		}
	}

	fn save_draft_as_profile(&mut self) {
		let name = self.save_input.trim().to_owned();
		if name.is_empty() {
			self.set_error("Profile name cannot be empty");
			self.mode = FocusMode::Tune;
			return;
		}
		let Some(draft) = self.tune_draft.as_ref() else {
			self.mode = FocusMode::Profiles;
			return;
		};

		let profile = Profile {
			description: Some("Saved from gpu-tune TUI".to_owned()),
			reset: false,
			power_cap: Some(PowerCapSpec::Watts(draft.power_cap_w)),
			uv_mv: Some(draft.uv_mv),
			sclk_offset_mhz: Some(draft.sclk_offset_mhz),
			mclk_mhz: draft.mclk_mhz,
			fan_target_c: draft.fan_target_c,
			cards: BTreeMap::new(),
		};

		match self.config.save_profile(&self.config_path, name.clone(), profile) {
			Ok(()) => {
				self.profile_names = ordered_profile_names(&self.config);
				self.mode = FocusMode::Profiles;
				match self.refresh() {
					Ok(()) => self.set_info(format!("Saved profile '{name}' to {}", self.config_path.display())),
					Err(err) => self.set_error(format!("Saved '{name}', refresh failed: {err}")),
				}
			}
			Err(err) => {
				self.set_error(format!("Save failed: {err}"));
				self.mode = FocusMode::Tune;
			}
		}
	}

	pub(super) fn handle_key(&mut self, key: KeyEvent) {
		if key.kind != KeyEventKind::Press {
			return;
		}

		if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
			self.should_quit = true;
			return;
		}

		match self.mode {
			FocusMode::SavePrompt => self.handle_save_key(key),
			FocusMode::Tune => self.handle_tune_key(key),
			FocusMode::Profiles => self.handle_profile_key(key),
		}
	}

	fn handle_save_key(&mut self, key: KeyEvent) {
		match key.code {
			KeyCode::Esc => {
				self.mode = FocusMode::Tune;
				self.set_info("Cancelled save");
			}
			KeyCode::Enter => self.save_draft_as_profile(),
			KeyCode::Backspace => {
				self.save_input.pop();
			}
			KeyCode::Char(c)
				if (c.is_ascii_alphanumeric() || c == '-' || c == '_') && self.save_input.len() < 32 =>
			{
				self.save_input.push(c);
			}
			_ => {}
		}
	}

	fn handle_profile_key(&mut self, key: KeyEvent) {
		match key.code {
			KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
			KeyCode::Tab => self.cycle_scope(),
			KeyCode::Left | KeyCode::Char('h') => {
				if !self.profile_names.is_empty() {
					self.selected_profile =
						(self.selected_profile + self.profile_names.len() - 1) % self.profile_names.len();
				}
			}
			KeyCode::Right | KeyCode::Char('l') => {
				if !self.profile_names.is_empty() {
					self.selected_profile = (self.selected_profile + 1) % self.profile_names.len();
				}
			}
			KeyCode::Enter => {
				if let Some(name) = self.profile_names.get(self.selected_profile).cloned() {
					self.apply_named_profile(&name);
				}
			}
			KeyCode::Char('r') => self.apply_named_profile("stock"),
			KeyCode::Char('t') => {
				if let Some(snap) = self.reference_snapshot() {
					self.tune_draft = Some(TuneDraft::from_snapshot(snap));
					self.mode = FocusMode::Tune;
					self.set_info("Tune mode: ←/→ adjust ([/] 5×), Enter apply, s save, Esc/q back");
				}
			}
			KeyCode::Char(c @ '1'..='9') => {
				if let Some(idx) =
					c.to_digit(10).and_then(|d| d.checked_sub(1)).and_then(|d| usize::try_from(d).ok())
					&& let Some(name) = self.profile_names.get(idx).cloned()
				{
					self.selected_profile = idx;
					self.apply_named_profile(&name);
				}
			}
			_ => {}
		}
	}

	fn handle_tune_key(&mut self, key: KeyEvent) {
		let step_size =
			if key.modifiers.contains(KeyModifiers::SHIFT) { StepSize::Coarse } else { StepSize::Fine };
		match key.code {
			KeyCode::Esc | KeyCode::Char('t' | 'q') => {
				self.mode = FocusMode::Profiles;
				self.set_info("Tune draft discarded (press q again to quit)");
			}
			KeyCode::Tab => self.cycle_scope(),
			KeyCode::Up | KeyCode::Char('k') => self.tune_field = self.tune_field.prev(),
			KeyCode::Down | KeyCode::Char('j') => self.tune_field = self.tune_field.next(),
			KeyCode::Left | KeyCode::Char('h') => self.adjust_tune(-1, step_size),
			KeyCode::Right | KeyCode::Char('l') => self.adjust_tune(1, step_size),
			KeyCode::Char('[') => self.adjust_tune(-1, StepSize::Coarse),
			KeyCode::Char(']') => self.adjust_tune(1, StepSize::Coarse),
			KeyCode::Backspace | KeyCode::Char('d') => self.reset_tune_field(),
			KeyCode::Enter => self.apply_tune_draft(),
			KeyCode::Char('s') => {
				self.save_input.clear();
				self.mode = FocusMode::SavePrompt;
				self.set_info("Type a profile name and press Enter to save");
			}
			_ => {}
		}
	}
}

fn ordered_profile_names(config: &Config) -> Vec<String> {
	let preferred = ["min", "eco", "max", "stock"];
	let mut names = Vec::with_capacity(config.profiles.len());
	for name in preferred {
		if config.profiles.contains_key(name) {
			names.push(name.to_owned());
		}
	}
	for name in config.profiles.keys() {
		if !preferred.contains(&name.as_str()) {
			names.push(name.clone());
		}
	}
	names
}

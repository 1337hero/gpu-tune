mod apply;
mod boot;
mod cli;
mod config;
mod sysfs;
mod tui;

use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Context, Result, bail};
use clap::Parser;
use serde::Serialize;

use crate::apply::{ApplyMode, CardPlan, build_plans, execute_plans};
use crate::boot::{BootGuard, BootStartDecision};
use crate::cli::{ApplyArgs, BootArgs, BootStage, Cli, Command, ResetArgs, StatusArgs};
use crate::config::{
	Config, DEFAULT_CONFIG_PATH, PowerCapSpec, Profile, ProfileOverrides, ResolvedTarget,
	resolve_profile_for_card, summarize_fleet_profile,
};
use crate::sysfs::{CardHandle, CardSnapshot, Sysfs};

#[derive(Debug, Serialize)]
struct StatusCardOutput {
	index: usize,
	pci: String,
	name: String,
	profile: String,
	overdrive: crate::sysfs::OverdriveState,
	access: crate::sysfs::AccessMode,
	settings: crate::sysfs::CardSettings,
	limits: crate::sysfs::CardLimits,
	telemetry: crate::sysfs::CardTelemetry,
}

#[derive(Debug, Serialize)]
struct StatusOutput {
	profile: String,
	boot_guard_paused: Option<String>,
	cards: Vec<StatusCardOutput>,
}

fn main() -> Result<()> {
	let cli = Cli::parse();
	let sysfs = Sysfs::new();
	let config = load_config(&cli.config)?;
	let handles = sysfs.select_cards(&cli.cards)?;

	match cli.command {
		None => {
			if std::io::stdout().is_terminal() {
				tui::run_tui(cli.config, config, handles)
			} else {
				cmd_status(&config, &handles, &StatusArgs { json: false })
			}
		}
		Some(Command::Status(args)) => cmd_status(&config, &handles, &args),
		Some(Command::Apply(args)) => cmd_apply(&config, &handles, &args),
		Some(Command::Reset(args)) => cmd_reset(&handles, &args),
		Some(Command::Profiles) => cmd_profiles(&config, &handles),
		Some(Command::Tui) => tui::run_tui(cli.config, config, handles),
		Some(Command::Boot(args)) => cmd_boot(&config, &handles, &args),
	}
}

fn load_config(path: &Path) -> Result<Config> {
	if path == Path::new(DEFAULT_CONFIG_PATH) {
		Ok(Config::load(path)?)
	} else {
		Ok(Config::load_strict(path)?)
	}
}

fn cmd_status(config: &Config, handles: &[CardHandle], args: &StatusArgs) -> Result<()> {
	let boot_guard = BootGuard::default();
	let mut cards = Vec::with_capacity(handles.len());
	let mut profile_names = Vec::with_capacity(handles.len());

	for handle in handles {
		let snap = Sysfs::read_snapshot(handle)?;
		let matched = config.match_card_profile(&snap);
		profile_names.push(matched.clone());
		cards.push(StatusCardOutput {
			index: snap.index,
			pci: snap.pci,
			name: snap.name,
			profile: matched,
			overdrive: snap.overdrive,
			access: snap.access,
			settings: snap.settings,
			limits: snap.limits,
			telemetry: snap.telemetry,
		});
	}

	let output = StatusOutput {
		profile: summarize_fleet_profile(&profile_names),
		boot_guard_paused: boot_guard.paused_reason(),
		cards,
	};

	if args.json {
		println!("{}", serde_json::to_string_pretty(&output)?);
		return Ok(());
	}

	if let Some(reason) = &output.boot_guard_paused {
		eprintln!("warning: boot guard paused: {reason}");
	}

	println!("profile: {}", output.profile);
	for card in &output.cards {
		let uv = card.settings.uv_mv.map_or_else(|| "-".to_owned(), |v| format!("{v}mV"));
		let sclk = card.settings.sclk_offset_mhz.map_or_else(|| "-".to_owned(), |v| format!("{v:+}MHz"));
		let live_mclk = card.telemetry.mclk_mhz.map_or_else(|| "-".to_owned(), |v| v.to_string());
		let od_mclk = card.settings.mclk_mhz.map_or_else(|| "-".to_owned(), |v| v.to_string());
		let fan_pwm = card.telemetry.fan_pwm_pct.map_or_else(|| "-".to_owned(), |v| format!("{v}%"));
		let fan_tgt = card.settings.fan_target_c.map_or_else(|| "-".to_owned(), |v| format!("{v}°C"));
		let junc = card.telemetry.temp_junction_c.map_or_else(|| "-".to_owned(), |t| format!("{t:.0}°C"));
		let mem = card.telemetry.temp_memory_c.map_or_else(|| "-".to_owned(), |t| format!("{t:.0}°C"));

		println!(
			"[{}] {}  ({:<6})  cap={:>3}W  uv={:<6}  sclk={:<7}  mclk={:>4}/{:<4}MHz  fan={:>4}/{:<4}  perf={:<4}  now={:>5.1}W  junc={:<4}  mem={:<4}",
			card.index,
			card.pci,
			card.profile,
			card.settings.power_cap_w,
			uv,
			sclk,
			live_mclk,
			od_mclk,
			fan_pwm,
			fan_tgt,
			card.telemetry.perf_level,
			card.telemetry.power_now_w,
			junc,
			mem
		);
	}

	Ok(())
}

fn cmd_apply(config: &Config, handles: &[CardHandle], args: &ApplyArgs) -> Result<()> {
	let profile = config.profile(&args.profile)?;
	let overrides = args.overrides();
	let mode = if args.dry_run { ApplyMode::DryRun } else { ApplyMode::Live };

	let entries = collect_targets(handles, profile, &overrides)?;
	let plans = build_plans(&entries, mode)?;

	if args.dry_run {
		print_dry_run(&args.profile, &plans);
		return Ok(());
	}

	let reports = execute_plans(&plans)?;
	BootGuard::default().clear_paused();
	println!("applied: {} ({} card(s))", args.profile, reports.len());
	Ok(())
}

fn cmd_reset(handles: &[CardHandle], args: &ResetArgs) -> Result<()> {
	let stock = Profile {
		description: Some("Hardware factory defaults".to_owned()),
		reset: true,
		power_cap: Some(PowerCapSpec::Default),
		..Profile::default()
	};
	let mode = if args.dry_run { ApplyMode::DryRun } else { ApplyMode::Live };

	let entries = collect_targets(handles, &stock, &ProfileOverrides::default())?;
	let plans = build_plans(&entries, mode)?;

	if args.dry_run {
		print_dry_run("reset", &plans);
		return Ok(());
	}

	let reports = execute_plans(&plans)?;
	BootGuard::default().clear_paused();
	println!("reset: {} card(s) restored to stock", reports.len());
	Ok(())
}

fn cmd_profiles(config: &Config, handles: &[CardHandle]) -> Result<()> {
	let first = handles.first().context("no cards detected to preview resolved profile limits")?;
	let snap = Sysfs::read_snapshot(first)?;

	println!("Profiles (resolved against card 0: {} — {}):", snap.pci, snap.name);
	if let Some(default_name) = &config.default_profile {
		println!("boot default: {default_name}");
	}
	println!();

	for (name, profile) in &config.profiles {
		let target =
			resolve_profile_for_card(profile, &snap.pci, &snap.limits, &ProfileOverrides::default());
		let desc = profile.description.as_deref().unwrap_or("");
		let uv = target.uv_mv.unwrap_or(0);
		let sclk = target.sclk_offset_mhz.unwrap_or(0);
		let mclk = target.mclk_mhz.map_or_else(|| "stock".to_owned(), |v| format!("{v}MHz"));
		let fan = target.fan_target_c.map_or_else(|| "stock".to_owned(), |v| format!("{v}°C"));
		let mode_tag = if target.reset { " [reset]" } else { "" };

		println!(
			"  {:<10} cap={:>3}W  uv={:>4}mV  sclk={:>+5}MHz  mclk={:<7}  fan={:<6}{mode_tag}  {desc}",
			name, target.power_cap_w, uv, sclk, mclk, fan
		);
	}

	Ok(())
}

fn cmd_boot(config: &Config, handles: &[CardHandle], args: &BootArgs) -> Result<()> {
	let guard = BootGuard::default();
	match args.stage {
		BootStage::End => {
			guard.finish_shutdown()?;
			Ok(())
		}
		BootStage::Start => {
			let profile_name = args.profile.as_deref().or(config.default_profile.as_deref());
			let Some(profile_name) = profile_name else {
				println!("gpu-tune boot: no default_profile configured, nothing to apply");
				return Ok(());
			};

			match guard.begin_boot(profile_name)? {
				BootStartDecision::Paused(reason) => {
					eprintln!("gpu-tune boot: {reason}");
					Ok(())
				}
				BootStartDecision::Proceed => {
					let profile = match config.profile(profile_name) {
						Ok(p) => p,
						Err(err) => {
							guard.abort_boot();
							bail!(err);
						}
					};
					let result =
						collect_targets(handles, profile, &ProfileOverrides::default()).and_then(|entries| {
							let plans = build_plans(&entries, ApplyMode::Live)?;
							Ok(execute_plans(&plans)?)
						});
					match result {
						Ok(reports) => {
							println!("gpu-tune boot: applied '{profile_name}' to {} card(s)", reports.len());
							Ok(())
						}
						Err(err) => {
							guard.abort_boot();
							Err(err)
						}
					}
				}
			}
		}
	}
}

fn collect_targets(
	handles: &[CardHandle], profile: &Profile, overrides: &ProfileOverrides,
) -> Result<Vec<(CardHandle, CardSnapshot, ResolvedTarget)>> {
	let mut entries = Vec::with_capacity(handles.len());
	for handle in handles {
		let snap = Sysfs::read_snapshot(handle)?;
		let target = resolve_profile_for_card(profile, &handle.pci, &snap.limits, overrides);
		entries.push((handle.clone(), snap, target));
	}
	Ok(entries)
}

fn print_dry_run(label: &str, plans: &[CardPlan]) {
	println!("dry-run: {label} ({} card(s))", plans.len());
	for plan in plans {
		println!("\n[{}] {}:", plan.pci, plan.name);
		println!(
			"  target: cap={}W uv={}mV sclk={:+}MHz mclk={} fan={} reset={}",
			plan.target.power_cap_w,
			plan.target.uv_mv.unwrap_or(0),
			plan.target.sclk_offset_mhz.unwrap_or(0),
			plan.target.mclk_mhz.map_or_else(|| "stock".to_owned(), |v| format!("{v}MHz")),
			plan.target.fan_target_c.map_or_else(|| "stock".to_owned(), |v| format!("{v}°C")),
			plan.target.reset,
		);
		for write in &plan.writes {
			println!("  write {} <- {:?}", write.path.display(), write.value);
		}
	}
}

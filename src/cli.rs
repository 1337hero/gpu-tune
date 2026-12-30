use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::config::{DEFAULT_CONFIG_PATH, PowerCapSpec, ProfileOverrides};

#[derive(Debug, Parser)]
#[command(
	name = "gpu-tune",
	version,
	about = "AMD GPU power, voltage, clock, and fan profile manager"
)]
pub(crate) struct Cli {
	/// Target specific GPU(s) by index (0), short PCI (06:00.0), or full PCI (0000:06:00.0)
	#[arg(long = "card", short = 'C', global = true, value_delimiter = ',')]
	pub(crate) cards: Vec<String>,

	/// Path to TOML profile configuration file
	#[arg(
        long,
        short = 'c',
        global = true,
        env = "GPU_TUNE_CONFIG",
        default_value = DEFAULT_CONFIG_PATH
    )]
	pub(crate) config: PathBuf,

	#[command(subcommand)]
	pub(crate) command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
	/// Show live card telemetry, active profile, and driver limits
	Status(StatusArgs),
	/// Apply a named profile (with optional one-off tuning overrides)
	Apply(ApplyArgs),
	/// Reset card(s) to hardware factory defaults
	Reset(ResetArgs),
	/// List available profiles and their resolved values
	Profiles,
	/// Open interactive terminal UI
	Tui,
	/// Internal systemd hook with unclean-shutdown boot guard
	#[command(hide = true)]
	Boot(BootArgs),
}

#[derive(Debug, Args)]
pub(crate) struct StatusArgs {
	/// Emit machine-readable JSON
	#[arg(long)]
	pub(crate) json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct ApplyArgs {
	/// Profile name from config (e.g. min, eco, max, stock)
	pub(crate) profile: String,

	/// Override power cap (watts, 'min', 'default', 'max', or '<pct>%')
	#[arg(long)]
	pub(crate) power_cap: Option<PowerCapSpec>,

	/// Override voltage offset in mV (negative to undervolt, e.g. -50)
	#[arg(long, allow_hyphen_values = true)]
	pub(crate) uv: Option<i32>,

	/// Override core clock offset in MHz (e.g. -200)
	#[arg(long, allow_hyphen_values = true)]
	pub(crate) sclk_offset: Option<i32>,

	/// Override max memory clock in MHz (sysfs MHz, e.g. 1380)
	#[arg(long)]
	pub(crate) mclk: Option<u32>,

	/// Override fan target temperature in °C
	#[arg(long)]
	pub(crate) fan_target: Option<u32>,

	/// Validate and print planned sysfs writes without modifying hardware
	#[arg(long)]
	pub(crate) dry_run: bool,
}

impl ApplyArgs {
	pub(crate) fn overrides(&self) -> ProfileOverrides {
		ProfileOverrides {
			power_cap: self.power_cap,
			uv_mv: self.uv,
			sclk_offset_mhz: self.sclk_offset,
			mclk_mhz: self.mclk,
			fan_target_c: self.fan_target,
		}
	}
}

#[derive(Debug, Args)]
pub(crate) struct ResetArgs {
	/// Validate and print planned sysfs writes without modifying hardware
	#[arg(long)]
	pub(crate) dry_run: bool,
}

#[derive(Debug, Args)]
pub(crate) struct BootArgs {
	pub(crate) stage: BootStage,
	/// Optional profile override (otherwise reads `default_profile` from config)
	pub(crate) profile: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum BootStage {
	Start,
	End,
}

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use thiserror::Error;

use crate::sysfs::{CardLimits, CardSnapshot};

pub(crate) const DEFAULT_CONFIG_PATH: &str = "/etc/gpu-tune/config.toml";

#[derive(Debug, Error)]
pub(crate) enum ConfigError {
	#[error("failed to read config {path}: {source}")]
	Read {
		path: PathBuf,
		#[source]
		source: std::io::Error,
	},
	#[error("failed to parse config {path}: {source}")]
	Parse {
		path: PathBuf,
		#[source]
		source: toml::de::Error,
	},
	#[error("failed to write config {path}: {source}")]
	Write {
		path: PathBuf,
		#[source]
		source: std::io::Error,
	},
	#[error("failed to serialize config: {0}")]
	Serialize(#[from] toml::ser::Error),
	#[error("unknown profile '{name}' (available: {available})")]
	UnknownProfile { name: String, available: String },
	#[error("invalid power_cap '{0}': expected watts, 'min', 'default', 'max', or '<1-200>%'")]
	InvalidPowerCap(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PowerCapSpec {
	Watts(u32),
	Min,
	Default,
	Max,
	Percent(u16),
}

impl PowerCapSpec {
	pub(crate) fn resolve(self, limits: &CardLimits) -> u32 {
		match self {
			Self::Watts(w) => w,
			Self::Min => limits.power_cap_w.min,
			Self::Default => limits.power_cap_default_w,
			Self::Max => limits.power_cap_w.max,
			Self::Percent(pct) => {
				let raw = (u64::from(limits.power_cap_default_w) * u64::from(pct) + 50) / 100;
				let watts = u32::try_from(raw).unwrap_or(limits.power_cap_w.max);
				limits.power_cap_w.clamp(watts)
			}
		}
	}
}

impl fmt::Display for PowerCapSpec {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Watts(w) => write!(f, "{w}W"),
			Self::Min => f.write_str("min"),
			Self::Default => f.write_str("default"),
			Self::Max => f.write_str("max"),
			Self::Percent(p) => write!(f, "{p}%"),
		}
	}
}

impl FromStr for PowerCapSpec {
	type Err = ConfigError;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		let trimmed = s.trim();
		let lower = trimmed.to_ascii_lowercase();
		match lower.as_str() {
			"min" => Ok(Self::Min),
			"default" | "stock" => Ok(Self::Default),
			"max" => Ok(Self::Max),
			_ => {
				if let Some(pct_str) = lower.strip_suffix('%') {
					let pct: u16 =
						pct_str.trim().parse().map_err(|_| ConfigError::InvalidPowerCap(trimmed.to_owned()))?;
					if (1..=200).contains(&pct) {
						return Ok(Self::Percent(pct));
					}
					return Err(ConfigError::InvalidPowerCap(trimmed.to_owned()));
				}
				let digits = lower.strip_suffix('w').unwrap_or(&lower).trim();
				let watts: u32 =
					digits.parse().map_err(|_| ConfigError::InvalidPowerCap(trimmed.to_owned()))?;
				Ok(Self::Watts(watts))
			}
		}
	}
}

impl Serialize for PowerCapSpec {
	fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
		match self {
			Self::Watts(w) => serializer.serialize_u32(*w),
			Self::Min => serializer.serialize_str("min"),
			Self::Default => serializer.serialize_str("default"),
			Self::Max => serializer.serialize_str("max"),
			Self::Percent(p) => serializer.serialize_str(&format!("{p}%")),
		}
	}
}

impl<'de> Deserialize<'de> for PowerCapSpec {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		struct Visitor;

		impl de::Visitor<'_> for Visitor {
			type Value = PowerCapSpec;

			fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
				formatter.write_str("wattage integer or string ('min', 'default', 'max', '85%')")
			}

			fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
				u32::try_from(v).map(PowerCapSpec::Watts).map_err(|_| E::custom("power_cap out of range"))
			}

			fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
				u32::try_from(v).map(PowerCapSpec::Watts).map_err(|_| E::custom("power_cap must be positive"))
			}

			fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
				v.parse().map_err(E::custom)
			}
		}

		deserializer.deserialize_any(Visitor)
	}
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProfileOverrides {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) power_cap: Option<PowerCapSpec>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) uv_mv: Option<i32>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) sclk_offset_mhz: Option<i32>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) mclk_mhz: Option<u32>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) fan_target_c: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) description: Option<String>,
	#[serde(default, skip_serializing_if = "is_false")]
	pub(crate) reset: bool,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) power_cap: Option<PowerCapSpec>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) uv_mv: Option<i32>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) sclk_offset_mhz: Option<i32>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) mclk_mhz: Option<u32>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub(crate) fan_target_c: Option<u32>,
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	pub(crate) cards: BTreeMap<String, ProfileOverrides>,
}

#[expect(
	clippy::trivially_copy_pass_by_ref,
	reason = "serde skip_serializing_if requires fn(&T) -> bool"
)]
fn is_false(value: &bool) -> bool {
	!*value
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	default_profile: Option<String>,
	#[serde(default)]
	profiles: BTreeMap<String, Profile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Config {
	pub(crate) default_profile: Option<String>,
	pub(crate) profiles: BTreeMap<String, Profile>,
	user_profiles: BTreeMap<String, Profile>,
}

impl Default for Config {
	fn default() -> Self {
		Self::builtin()
	}
}

impl Config {
	pub(crate) fn builtin() -> Self {
		let mut profiles = BTreeMap::new();
		profiles.insert(
			"min".to_owned(),
			Profile {
				description: Some("Minimum driver power cap (no undervolt)".to_owned()),
				power_cap: Some(PowerCapSpec::Min),
				uv_mv: Some(0),
				sclk_offset_mhz: Some(0),
				..Profile::default()
			},
		);
		profiles.insert(
			"eco".to_owned(),
			Profile {
				description: Some("Balanced efficiency (~85% of default cap)".to_owned()),
				power_cap: Some(PowerCapSpec::Percent(85)),
				uv_mv: Some(0),
				sclk_offset_mhz: Some(0),
				..Profile::default()
			},
		);
		profiles.insert(
			"max".to_owned(),
			Profile {
				description: Some("Maximum driver power cap (no undervolt)".to_owned()),
				power_cap: Some(PowerCapSpec::Max),
				uv_mv: Some(0),
				sclk_offset_mhz: Some(0),
				..Profile::default()
			},
		);
		profiles.insert(
			"stock".to_owned(),
			Profile {
				description: Some("Hardware factory defaults (resets overdrive)".to_owned()),
				reset: true,
				power_cap: Some(PowerCapSpec::Default),
				..Profile::default()
			},
		);
		Self { default_profile: None, profiles, user_profiles: BTreeMap::new() }
	}

	pub(crate) fn load(path: &Path) -> Result<Self, ConfigError> {
		let mut config = Self::builtin();
		if !path.exists() {
			return Ok(config);
		}
		let raw = fs::read_to_string(path)
			.map_err(|source| ConfigError::Read { path: path.to_path_buf(), source })?;
		let user: ConfigFile = toml::from_str(&raw)
			.map_err(|source| ConfigError::Parse { path: path.to_path_buf(), source })?;
		config.default_profile = user.default_profile;
		for (name, profile) in user.profiles {
			config.profiles.insert(name.clone(), profile.clone());
			config.user_profiles.insert(name, profile);
		}
		Ok(config)
	}

	pub(crate) fn load_strict(path: &Path) -> Result<Self, ConfigError> {
		if !path.exists() {
			return Err(ConfigError::Read {
				path: path.to_path_buf(),
				source: std::io::Error::new(std::io::ErrorKind::NotFound, "config file does not exist"),
			});
		}
		Self::load(path)
	}

	pub(crate) fn save_profile(
		&mut self, path: &Path, name: String, profile: Profile,
	) -> Result<(), ConfigError> {
		let mut next_user = self.user_profiles.clone();
		next_user.insert(name.clone(), profile.clone());

		let on_disk =
			ConfigFile { default_profile: self.default_profile.clone(), profiles: next_user.clone() };
		let serialized = toml::to_string_pretty(&on_disk)?;

		if let Some(parent) = path.parent()
			&& !parent.as_os_str().is_empty()
		{
			fs::create_dir_all(parent)
				.map_err(|source| ConfigError::Write { path: parent.to_path_buf(), source })?;
		}

		let tmp_name = format!(
			".{}.{}.tmp",
			path.file_name().and_then(|n| n.to_str()).unwrap_or("config.toml"),
			std::process::id()
		);
		let tmp_path = path.with_file_name(tmp_name);
		fs::write(&tmp_path, serialized)
			.map_err(|source| ConfigError::Write { path: tmp_path.clone(), source })?;
		if let Err(source) = fs::rename(&tmp_path, path) {
			let _ = fs::remove_file(&tmp_path);
			return Err(ConfigError::Write { path: path.to_path_buf(), source });
		}

		self.user_profiles = next_user;
		self.profiles.insert(name, profile);
		Ok(())
	}

	pub(crate) fn profile(&self, name: &str) -> Result<&Profile, ConfigError> {
		self.profiles.get(name).ok_or_else(|| ConfigError::UnknownProfile {
			name: name.to_owned(),
			available: self.profiles.keys().cloned().collect::<Vec<_>>().join(", "),
		})
	}

	pub(crate) fn match_card_profile(&self, card: &CardSnapshot) -> String {
		let mut best: Option<(&str, u8)> = None;

		for (name, profile) in &self.profiles {
			let resolved =
				resolve_profile_for_card(profile, &card.pci, &card.limits, &ProfileOverrides::default());

			if card.settings.power_cap_w != resolved.power_cap_w {
				continue;
			}
			if let Some(live_uv) = card.settings.uv_mv
				&& live_uv != resolved.uv_mv.unwrap_or(0)
			{
				continue;
			}
			if let Some(live_sclk) = card.settings.sclk_offset_mhz
				&& live_sclk != resolved.sclk_offset_mhz.unwrap_or(0)
			{
				continue;
			}
			if let (Some(want_mclk), Some(live_mclk)) = (resolved.mclk_mhz, card.settings.mclk_mhz)
				&& live_mclk != want_mclk
			{
				continue;
			}
			if let (Some(want_fan), Some(live_fan)) = (resolved.fan_target_c, card.settings.fan_target_c)
				&& live_fan != want_fan
			{
				continue;
			}

			let mut specificity: u8 = u8::from(!resolved.reset);
			if resolved.mclk_mhz.is_some() {
				specificity += 2;
			}
			if resolved.fan_target_c.is_some() {
				specificity += 2;
			}
			if resolved.uv_mv.is_some_and(|v| v != 0) {
				specificity += 1;
			}
			if resolved.sclk_offset_mhz.is_some_and(|v| v != 0) {
				specificity += 1;
			}

			let replace = match best {
				None => true,
				Some((_, best_score)) => specificity > best_score,
			};
			if replace {
				best = Some((name.as_str(), specificity));
			}
		}

		best.map_or_else(|| "custom".to_owned(), |(name, _)| name.to_owned())
	}
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ResolvedTarget {
	pub(crate) reset: bool,
	pub(crate) power_cap_w: u32,
	pub(crate) uv_mv: Option<i32>,
	pub(crate) sclk_offset_mhz: Option<i32>,
	pub(crate) mclk_mhz: Option<u32>,
	pub(crate) fan_target_c: Option<u32>,
}

pub(crate) fn resolve_profile_for_card(
	profile: &Profile, pci: &str, limits: &CardLimits, cli_overrides: &ProfileOverrides,
) -> ResolvedTarget {
	let card_override = profile
		.cards
		.get(pci)
		.or_else(|| pci.strip_prefix("0000:").and_then(|short| profile.cards.get(short)));

	let power_cap_spec = cli_overrides
		.power_cap
		.or_else(|| card_override.and_then(|o| o.power_cap))
		.or(profile.power_cap)
		.unwrap_or(PowerCapSpec::Default);

	let uv_mv = cli_overrides.uv_mv.or_else(|| card_override.and_then(|o| o.uv_mv)).or(profile.uv_mv);

	let sclk_offset_mhz = cli_overrides
		.sclk_offset_mhz
		.or_else(|| card_override.and_then(|o| o.sclk_offset_mhz))
		.or(profile.sclk_offset_mhz);

	let mclk_mhz =
		cli_overrides.mclk_mhz.or_else(|| card_override.and_then(|o| o.mclk_mhz)).or(profile.mclk_mhz);

	let fan_target_c = cli_overrides
		.fan_target_c
		.or_else(|| card_override.and_then(|o| o.fan_target_c))
		.or(profile.fan_target_c);

	let has_explicit_tuning = uv_mv.is_some_and(|v| v != 0)
		|| sclk_offset_mhz.is_some_and(|v| v != 0)
		|| mclk_mhz.is_some()
		|| fan_target_c.is_some();

	let reset = profile.reset && !has_explicit_tuning;

	ResolvedTarget {
		reset,
		power_cap_w: power_cap_spec.resolve(limits),
		uv_mv: if reset { Some(0) } else { uv_mv },
		sclk_offset_mhz: if reset { Some(0) } else { sclk_offset_mhz },
		mclk_mhz: if reset { None } else { mclk_mhz },
		fan_target_c: if reset { None } else { fan_target_c },
	}
}

pub(crate) fn summarize_fleet_profile(card_profiles: &[String]) -> String {
	let Some(first) = card_profiles.first() else {
		return "none".to_owned();
	};
	if card_profiles.iter().all(|p| p == first) { first.clone() } else { "mixed".to_owned() }
}

#[cfg(test)]
mod tests {
	use tempfile::TempDir;

	use super::*;
	use crate::sysfs::{AccessMode, CardSettings, CardTelemetry, InclusiveRange, OverdriveState};

	fn sample_limits() -> CardLimits {
		CardLimits {
			power_cap_w: InclusiveRange { min: 210, max: 330 },
			power_cap_default_w: 300,
			uv_mv: Some(InclusiveRange { min: -200, max: 0 }),
			sclk_offset_mhz: Some(InclusiveRange { min: -500, max: 1000 }),
			mclk_mhz: Some(InclusiveRange { min: 97, max: 1500 }),
			fan_target_c: Some(InclusiveRange { min: 25, max: 105 }),
		}
	}

	fn sample_snapshot(settings: CardSettings) -> CardSnapshot {
		CardSnapshot {
			index: 0,
			pci: "0000:06:00.0".to_owned(),
			name: "Navi 48".to_owned(),
			overdrive: OverdriveState::Enabled,
			access: AccessMode::Writable,
			settings,
			limits: sample_limits(),
			telemetry: CardTelemetry {
				power_now_w: 20.0,
				sclk_mhz: Some(400),
				mclk_mhz: Some(96),
				fan_pwm_pct: Some(20),
				temp_edge_c: Some(32.0),
				temp_junction_c: Some(33.0),
				temp_memory_c: Some(36.0),
				vram_used_bytes: Some(0),
				vram_total_bytes: Some(34_359_738_368),
				perf_level: "auto".to_owned(),
			},
		}
	}

	#[test]
	fn resolves_power_cap_specs_from_driver_limits() {
		let limits = sample_limits();
		assert_eq!(PowerCapSpec::Min.resolve(&limits), 210);
		assert_eq!(PowerCapSpec::Default.resolve(&limits), 300);
		assert_eq!(PowerCapSpec::Max.resolve(&limits), 330);
		assert_eq!(PowerCapSpec::Percent(85).resolve(&limits), 255);
		assert_eq!(PowerCapSpec::Percent(10).resolve(&limits), 210);
		assert_eq!(PowerCapSpec::Watts(250).resolve(&limits), 250);
	}

	#[test]
	fn matches_custom_undervolt_profile_over_defaults() {
		let mut config = Config::builtin();
		config.profiles.insert(
			"min".to_owned(),
			Profile {
				power_cap: Some(PowerCapSpec::Min),
				uv_mv: Some(-75),
				sclk_offset_mhz: Some(0),
				mclk_mhz: Some(1380),
				fan_target_c: Some(60),
				..Profile::default()
			},
		);

		let snap = sample_snapshot(CardSettings {
			power_cap_w: 210,
			uv_mv: Some(-75),
			sclk_offset_mhz: Some(0),
			mclk_mhz: Some(1380),
			fan_target_c: Some(60),
		});
		assert_eq!(config.match_card_profile(&snap), "min");

		let drifted = sample_snapshot(CardSettings {
			power_cap_w: 210,
			uv_mv: Some(-50),
			sclk_offset_mhz: Some(0),
			mclk_mhz: Some(1380),
			fan_target_c: Some(60),
		});
		assert_eq!(config.match_card_profile(&drifted), "custom");
	}

	#[test]
	fn parses_toml_with_numeric_and_symbolic_power_caps() {
		let toml_src = r#"
default_profile = "eco"

[profiles.min]
power_cap = "min"
uv_mv = -75
mclk_mhz = 1380
fan_target_c = 60

[profiles.eco]
power_cap = 250
uv_mv = -75
"#;
		let parsed: ConfigFile = toml::from_str(toml_src).unwrap();
		assert_eq!(parsed.default_profile.as_deref(), Some("eco"));
		assert_eq!(parsed.profiles["min"].power_cap, Some(PowerCapSpec::Min));
		assert_eq!(parsed.profiles["eco"].power_cap, Some(PowerCapSpec::Watts(250)));
	}

	#[test]
	fn rejects_unknown_keys_in_config_file() {
		let dir = TempDir::new().unwrap();
		let cfg_path = dir.path().join("config.toml");
		fs::write(&cfg_path, "[profiles.eco]\npower_capp = 250\n").unwrap();

		let err = Config::load(&cfg_path).unwrap_err();
		assert!(matches!(err, ConfigError::Parse { .. }));
	}

	#[test]
	fn save_profile_writes_only_user_profiles_atomically() {
		let dir = TempDir::new().unwrap();
		let cfg_path = dir.path().join("config.toml");
		let mut config = Config::load(&cfg_path).unwrap();

		config
			.save_profile(
				&cfg_path,
				"custom-uv".to_owned(),
				Profile { power_cap: Some(PowerCapSpec::Watts(240)), uv_mv: Some(-50), ..Profile::default() },
			)
			.unwrap();

		let on_disk = fs::read_to_string(&cfg_path).unwrap();
		assert!(on_disk.contains("[profiles.custom-uv]"));
		assert!(!on_disk.contains("[profiles.min]"));
		assert!(!on_disk.contains("[profiles.stock]"));

		// Reloading still includes builtins + the newly saved user profile.
		let reloaded = Config::load(&cfg_path).unwrap();
		assert!(reloaded.profiles.contains_key("min"));
		assert!(reloaded.profiles.contains_key("custom-uv"));
	}
}

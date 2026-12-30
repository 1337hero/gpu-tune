use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

const AMD_VENDOR_ID: &str = "0x1002";
const DISPLAY_CLASS_PREFIX: &str = "0x03";
const MICROWATTS_PER_WATT: u64 = 1_000_000;
const HZ_PER_MHZ: u64 = 1_000_000;
const MILLIDEGREES_PER_DEGREE: f64 = 1000.0;
const BYTES_PER_GIB: f64 = 1_073_741_824.0;

#[derive(Debug, Error)]
pub(crate) enum SysfsError {
	#[error("failed to read {path}: {source}")]
	Read {
		path: PathBuf,
		#[source]
		source: std::io::Error,
	},
	#[error("failed to write {path}: {source}")]
	Write {
		path: PathBuf,
		#[source]
		source: std::io::Error,
	},
	#[error("failed to parse {path}: {message}")]
	Parse { path: PathBuf, message: String },
	#[error("no hwmon directory found under {pci_dir}")]
	MissingHwmon { pci_dir: PathBuf },
	#[error("card {pci} not found")]
	CardNotFound { pci: String },
	#[error("no AMD GPUs managed by amdgpu were detected")]
	NoCardsDetected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct InclusiveRange<T> {
	pub(crate) min: T,
	pub(crate) max: T,
}

impl<T: Ord + Copy> InclusiveRange<T> {
	pub(crate) fn contains(&self, value: T) -> bool {
		value >= self.min && value <= self.max
	}

	pub(crate) fn clamp(&self, value: T) -> T {
		value.clamp(self.min, self.max)
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OverdriveState {
	Enabled,
	Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AccessMode {
	Writable,
	ReadOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CardLimits {
	pub(crate) power_cap_w: InclusiveRange<u32>,
	pub(crate) power_cap_default_w: u32,
	pub(crate) uv_mv: Option<InclusiveRange<i32>>,
	pub(crate) sclk_offset_mhz: Option<InclusiveRange<i32>>,
	pub(crate) mclk_mhz: Option<InclusiveRange<u32>>,
	pub(crate) fan_target_c: Option<InclusiveRange<u32>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CardSettings {
	pub(crate) power_cap_w: u32,
	pub(crate) uv_mv: Option<i32>,
	pub(crate) sclk_offset_mhz: Option<i32>,
	pub(crate) mclk_mhz: Option<u32>,
	pub(crate) fan_target_c: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CardTelemetry {
	pub(crate) power_now_w: f64,
	pub(crate) sclk_mhz: Option<u32>,
	pub(crate) mclk_mhz: Option<u32>,
	pub(crate) fan_pwm_pct: Option<u32>,
	pub(crate) temp_edge_c: Option<f64>,
	pub(crate) temp_junction_c: Option<f64>,
	pub(crate) temp_memory_c: Option<f64>,
	pub(crate) vram_used_bytes: Option<u64>,
	pub(crate) vram_total_bytes: Option<u64>,
	pub(crate) perf_level: String,
}

#[derive(Debug, Clone)]
pub(crate) struct CardHandle {
	pub(crate) index: usize,
	pub(crate) pci: String,
	pub(crate) name: String,
	pub(crate) pci_dir: PathBuf,
	pub(crate) hwmon_dir: PathBuf,
}

impl CardHandle {
	pub(crate) fn power_control_path(&self) -> PathBuf {
		self.pci_dir.join("power/control")
	}

	pub(crate) fn perf_level_path(&self) -> PathBuf {
		self.pci_dir.join("power_dpm_force_performance_level")
	}

	pub(crate) fn power_cap_path(&self) -> PathBuf {
		self.hwmon_dir.join("power1_cap")
	}

	pub(crate) fn od_clk_voltage_path(&self) -> PathBuf {
		self.pci_dir.join("pp_od_clk_voltage")
	}

	pub(crate) fn fan_target_path(&self) -> PathBuf {
		self.pci_dir.join("gpu_od/fan_ctrl/fan_target_temperature")
	}
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CardSnapshot {
	pub(crate) index: usize,
	pub(crate) pci: String,
	pub(crate) name: String,
	pub(crate) overdrive: OverdriveState,
	pub(crate) access: AccessMode,
	pub(crate) settings: CardSettings,
	pub(crate) limits: CardLimits,
	pub(crate) telemetry: CardTelemetry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PerfLevel {
	High,
	Manual,
	Auto,
}

impl PerfLevel {
	pub(crate) const fn as_str(self) -> &'static str {
		match self {
			Self::High => "high",
			Self::Manual => "manual",
			Self::Auto => "auto",
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WriteKind {
	Raw,
	PerfLevel(PerfLevel),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SysfsWrite {
	pub(crate) path: PathBuf,
	pub(crate) value: String,
	pub(crate) kind: WriteKind,
}

impl SysfsWrite {
	pub(crate) fn raw(path: PathBuf, value: impl Into<String>) -> Self {
		Self { path, value: value.into(), kind: WriteKind::Raw }
	}

	pub(crate) fn perf_level(path: PathBuf, level: PerfLevel) -> Self {
		Self { path, value: level.as_str().to_owned(), kind: WriteKind::PerfLevel(level) }
	}
}

#[derive(Debug)]
pub(crate) struct PerfLevelGuard {
	path: PathBuf,
	active: bool,
}

impl PerfLevelGuard {
	pub(crate) fn arm(path: PathBuf) -> Self {
		Self { path, active: true }
	}

	pub(crate) fn restore(mut self) -> Result<(), SysfsError> {
		self.active = false;
		write_sysfs(&self.path, PerfLevel::Auto.as_str())
	}
}

impl Drop for PerfLevelGuard {
	fn drop(&mut self) {
		if !self.active {
			return;
		}
		// Best-effort emergency fallback if a mid-sequence write bails out before restore().
		let _ = write_sysfs(&self.path, PerfLevel::Auto.as_str());
	}
}

#[derive(Debug, Clone)]
pub(crate) struct Sysfs {
	root: PathBuf,
	pci_ids_path: PathBuf,
}

impl Default for Sysfs {
	fn default() -> Self {
		Self::new()
	}
}

impl Sysfs {
	pub(crate) fn new() -> Self {
		Self { root: PathBuf::from("/sys"), pci_ids_path: PathBuf::from("/usr/share/hwdata/pci.ids") }
	}

	#[cfg(test)]
	pub(crate) fn with_root(root: PathBuf) -> Self {
		Self { root, pci_ids_path: PathBuf::from("/usr/share/hwdata/pci.ids") }
	}

	pub(crate) fn discover_cards(&self) -> Result<Vec<CardHandle>, SysfsError> {
		let devices_dir = self.root.join("bus/pci/devices");
		let entries = fs::read_dir(&devices_dir)
			.map_err(|source| SysfsError::Read { path: devices_dir.clone(), source })?;

		let mut pci_dirs = Vec::new();
		for entry in entries {
			let entry = entry.map_err(|source| SysfsError::Read { path: devices_dir.clone(), source })?;
			let path = entry.path();
			if is_amdgpu_display_card(&path) {
				pci_dirs.push(path);
			}
		}

		pci_dirs.sort();
		if pci_dirs.is_empty() {
			return Err(SysfsError::NoCardsDetected);
		}

		let mut cards = Vec::with_capacity(pci_dirs.len());
		for (index, pci_dir) in pci_dirs.into_iter().enumerate() {
			let pci = pci_dir.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
			let hwmon_dir = find_hwmon_dir(&pci_dir)?;
			let name = resolve_card_name(&pci_dir, &self.pci_ids_path);
			cards.push(CardHandle { index, pci, name, pci_dir, hwmon_dir });
		}

		Ok(cards)
	}

	pub(crate) fn select_cards(&self, selectors: &[String]) -> Result<Vec<CardHandle>, SysfsError> {
		let all = self.discover_cards()?;
		if selectors.is_empty() {
			return Ok(all);
		}

		let mut selected = Vec::new();
		for selector in selectors {
			let matched = all
				.iter()
				.find(|card| card_matches_selector(card, selector))
				.cloned()
				.ok_or_else(|| SysfsError::CardNotFound { pci: selector.clone() })?;
			if !selected.iter().any(|c: &CardHandle| c.pci == matched.pci) {
				selected.push(matched);
			}
		}

		Ok(selected)
	}

	pub(crate) fn read_snapshot(card: &CardHandle) -> Result<CardSnapshot, SysfsError> {
		let (overdrive, limits, settings) = read_limits_and_settings(card)?;
		let telemetry = read_telemetry(card);
		let access = check_card_access(card, overdrive);

		Ok(CardSnapshot {
			index: card.index,
			pci: card.pci.clone(),
			name: card.name.clone(),
			overdrive,
			access,
			settings,
			limits,
			telemetry,
		})
	}
}

fn read_limits_and_settings(
	card: &CardHandle,
) -> Result<(OverdriveState, CardLimits, CardSettings), SysfsError> {
	let power_cap_w = read_watts(&card.power_cap_path())?;
	let power_cap_min_w = read_watts(&card.hwmon_dir.join("power1_cap_min"))?;
	let power_cap_max_w = read_watts(&card.hwmon_dir.join("power1_cap_max"))?;
	let power_cap_default_w = read_watts(&card.hwmon_dir.join("power1_cap_default"))?;

	let (overdrive, od_parsed) = match read_optional_string(&card.od_clk_voltage_path()) {
		Some(content) if !content.trim().is_empty() => {
			(OverdriveState::Enabled, parse_od_clk_voltage(&content))
		}
		_ => (OverdriveState::Disabled, ParsedOd::default()),
	};

	let fan_parsed = read_optional_string(&card.fan_target_path())
		.map(|content| parse_fan_target(&content))
		.unwrap_or_default();

	let limits = CardLimits {
		power_cap_w: InclusiveRange { min: power_cap_min_w, max: power_cap_max_w },
		power_cap_default_w,
		uv_mv: od_parsed.uv_range,
		sclk_offset_mhz: od_parsed.sclk_offset_range,
		mclk_mhz: od_parsed.mclk_range,
		fan_target_c: fan_parsed.range,
	};

	let settings = CardSettings {
		power_cap_w,
		uv_mv: od_parsed.uv_mv,
		sclk_offset_mhz: od_parsed.sclk_offset_mhz,
		mclk_mhz: od_parsed.mclk_mhz,
		fan_target_c: fan_parsed.target_c,
	};

	Ok((overdrive, limits, settings))
}

fn read_telemetry(card: &CardHandle) -> CardTelemetry {
	let avg_microwatts = read_optional_u64(&card.hwmon_dir.join("power1_average")).unwrap_or(0);
	let power_now_w = u64_to_f64_telemetry(avg_microwatts) / 1_000_000.0;
	let sclk_mhz = read_optional_u64(&card.hwmon_dir.join("freq1_input"))
		.and_then(|hz| u32::try_from(hz / HZ_PER_MHZ).ok());
	let mclk_mhz = read_optional_u64(&card.hwmon_dir.join("freq2_input"))
		.and_then(|hz| u32::try_from(hz / HZ_PER_MHZ).ok());
	let fan_pwm_pct = read_optional_u64(&card.hwmon_dir.join("pwm1"))
		.and_then(|pwm| u32::try_from(pwm.saturating_mul(100) / 255).ok());
	let temp_edge_c = read_optional_temp_c(&card.hwmon_dir.join("temp1_input"));
	let temp_junction_c = read_optional_temp_c(&card.hwmon_dir.join("temp2_input"));
	let temp_memory_c = read_optional_temp_c(&card.hwmon_dir.join("temp3_input"));
	let vram_used_bytes = read_optional_u64(&card.pci_dir.join("mem_info_vram_used"));
	let vram_total_bytes = read_optional_u64(&card.pci_dir.join("mem_info_vram_total"));
	let perf_level = read_optional_string(&card.perf_level_path())
		.map_or_else(|| "unknown".to_owned(), |s| s.trim().to_owned());

	CardTelemetry {
		power_now_w,
		sclk_mhz,
		mclk_mhz,
		fan_pwm_pct,
		temp_edge_c,
		temp_junction_c,
		temp_memory_c,
		vram_used_bytes,
		vram_total_bytes,
		perf_level,
	}
}

pub(crate) fn bytes_to_gib(bytes: u64) -> f64 {
	u64_to_f64_telemetry(bytes) / BYTES_PER_GIB
}

#[expect(
	clippy::as_conversions,
	reason = "u64 -> f64 has no infallible From impl; precision loss is negligible for telemetry display"
)]
#[expect(
	clippy::cast_precision_loss,
	reason = "telemetry values (microwatts, VRAM bytes) are well within f64 display accuracy"
)]
fn u64_to_f64_telemetry(value: u64) -> f64 {
	value as f64
}

pub(crate) fn write_sysfs(path: &Path, value: &str) -> Result<(), SysfsError> {
	let mut file = OpenOptions::new()
		.write(true)
		.truncate(true)
		.open(path)
		.map_err(|source| SysfsError::Write { path: path.to_path_buf(), source })?;
	file
		.write_all(value.as_bytes())
		.map_err(|source| SysfsError::Write { path: path.to_path_buf(), source })
}

pub(crate) fn is_path_writable(path: &Path) -> bool {
	OpenOptions::new().write(true).open(path).is_ok()
}

fn check_card_access(card: &CardHandle, overdrive: OverdriveState) -> AccessMode {
	let core_writable = is_path_writable(&card.power_control_path())
		&& is_path_writable(&card.perf_level_path())
		&& is_path_writable(&card.power_cap_path());
	if !core_writable {
		return AccessMode::ReadOnly;
	}
	if overdrive == OverdriveState::Enabled && !is_path_writable(&card.od_clk_voltage_path()) {
		return AccessMode::ReadOnly;
	}
	let fan_path = card.fan_target_path();
	if fan_path.exists() && !is_path_writable(&fan_path) {
		return AccessMode::ReadOnly;
	}
	AccessMode::Writable
}

fn card_matches_selector(card: &CardHandle, selector: &str) -> bool {
	if let Ok(idx) = selector.parse::<usize>()
		&& idx == card.index
	{
		return true;
	}
	let normalized = selector.trim().to_ascii_lowercase();
	let pci_lower = card.pci.to_ascii_lowercase();
	pci_lower == normalized || pci_lower.strip_prefix("0000:") == Some(normalized.as_str())
}

fn is_amdgpu_display_card(pci_dir: &Path) -> bool {
	let vendor = read_optional_string(&pci_dir.join("vendor"));
	if vendor.as_deref().map(str::trim) != Some(AMD_VENDOR_ID) {
		return false;
	}

	let class = read_optional_string(&pci_dir.join("class"));
	if !class.as_deref().map(str::trim).is_some_and(|c| c.starts_with(DISPLAY_CLASS_PREFIX)) {
		return false;
	}

	fs::read_link(pci_dir.join("driver"))
		.ok()
		.and_then(|target| target.file_name().map(|n| n.to_string_lossy().into_owned()))
		.as_deref()
		== Some("amdgpu")
}

fn find_hwmon_dir(pci_dir: &Path) -> Result<PathBuf, SysfsError> {
	let hwmon_parent = pci_dir.join("hwmon");
	let entries = fs::read_dir(&hwmon_parent)
		.map_err(|_| SysfsError::MissingHwmon { pci_dir: pci_dir.to_path_buf() })?;

	let mut dirs: Vec<PathBuf> = entries
		.filter_map(Result::ok)
		.map(|e| e.path())
		.filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("hwmon")))
		.collect();
	dirs.sort();
	dirs.into_iter().next().ok_or_else(|| SysfsError::MissingHwmon { pci_dir: pci_dir.to_path_buf() })
}

fn resolve_card_name(pci_dir: &Path, pci_ids_path: &Path) -> String {
	if let Some(product) = read_optional_string(&pci_dir.join("product_name")) {
		let trimmed = product.trim();
		if !trimmed.is_empty() {
			return trimmed.to_owned();
		}
	}

	let device_hex = read_optional_string(&pci_dir.join("device"))
		.map(|s| s.trim().trim_start_matches("0x").to_ascii_lowercase())
		.unwrap_or_default();

	if !device_hex.is_empty()
		&& let Some(name) = lookup_amd_pci_id(pci_ids_path, &device_hex)
	{
		return name;
	}

	if device_hex.is_empty() {
		"AMD Radeon GPU".to_owned()
	} else {
		format!("AMD GPU (0x{device_hex})")
	}
}

fn lookup_amd_pci_id(pci_ids_path: &Path, device_hex: &str) -> Option<String> {
	let content = fs::read_to_string(pci_ids_path).ok()?;
	let mut in_amd_section = false;
	for line in content.lines() {
		if line.is_empty() || line.starts_with('#') {
			continue;
		}
		if !line.starts_with('\t') {
			in_amd_section = line.starts_with("1002 ");
			continue;
		}
		if !in_amd_section || line.starts_with("\t\t") {
			continue;
		}
		let trimmed = line.trim_start_matches('\t');
		if let Some(rest) = trimmed.strip_prefix(device_hex)
			&& rest.starts_with(' ')
		{
			let name = rest.trim();
			if !name.is_empty() {
				return Some(name.to_owned());
			}
		}
	}
	None
}

fn read_watts(path: &Path) -> Result<u32, SysfsError> {
	let text = fs::read_to_string(path)
		.map_err(|source| SysfsError::Read { path: path.to_path_buf(), source })?;
	let microwatts: u64 = text.trim().parse().map_err(|e| SysfsError::Parse {
		path: path.to_path_buf(),
		message: format!("invalid microwatt value: {e}"),
	})?;
	u32::try_from(microwatts / MICROWATTS_PER_WATT).map_err(|e| SysfsError::Parse {
		path: path.to_path_buf(),
		message: format!("watt value out of range: {e}"),
	})
}

fn read_optional_string(path: &Path) -> Option<String> {
	fs::read_to_string(path).ok()
}

fn read_optional_u64(path: &Path) -> Option<u64> {
	read_optional_string(path)?.trim().parse().ok()
}

fn read_optional_temp_c(path: &Path) -> Option<f64> {
	let milli: i64 = read_optional_string(path)?.trim().parse().ok()?;
	let milli_i32 = i32::try_from(milli).ok()?;
	Some(f64::from(milli_i32) / MILLIDEGREES_PER_DEGREE)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedOd {
	pub(crate) uv_mv: Option<i32>,
	pub(crate) sclk_offset_mhz: Option<i32>,
	pub(crate) mclk_mhz: Option<u32>,
	pub(crate) uv_range: Option<InclusiveRange<i32>>,
	pub(crate) sclk_offset_range: Option<InclusiveRange<i32>>,
	pub(crate) mclk_range: Option<InclusiveRange<u32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OdSection {
	None,
	SclkOffset,
	Mclk,
	VddgfxOffset,
	Range,
}

pub(crate) fn parse_od_clk_voltage(content: &str) -> ParsedOd {
	let mut parsed = ParsedOd::default();
	let mut section = OdSection::None;

	for raw_line in content.lines() {
		let line = raw_line.trim();
		if line.is_empty() {
			continue;
		}
		if let Some(header) = line.strip_suffix(':') {
			section = match header {
				"OD_SCLK_OFFSET" => OdSection::SclkOffset,
				"OD_MCLK" => OdSection::Mclk,
				"OD_VDDGFX_OFFSET" => OdSection::VddgfxOffset,
				"OD_RANGE" => OdSection::Range,
				_ => OdSection::None,
			};
			continue;
		}

		match section {
			OdSection::SclkOffset => {
				if parsed.sclk_offset_mhz.is_none() {
					parsed.sclk_offset_mhz = parse_signed_unit(line);
				}
			}
			OdSection::VddgfxOffset => {
				if parsed.uv_mv.is_none() {
					parsed.uv_mv = parse_signed_unit(line);
				}
			}
			OdSection::Mclk => {
				if let Some(rest) = line.strip_prefix("1:") {
					parsed.mclk_mhz = parse_unsigned_unit(rest.trim());
				}
			}
			OdSection::Range => {
				if let Some((key, rest)) = line.split_once(':') {
					let tokens: Vec<&str> = rest.split_whitespace().collect();
					if tokens.len() >= 2 {
						match key.trim() {
							"SCLK_OFFSET" => {
								if let (Some(min), Some(max)) = (parse_signed_unit(tokens[0]), parse_signed_unit(tokens[1]))
								{
									parsed.sclk_offset_range = Some(InclusiveRange { min, max });
								}
							}
							"MCLK" => {
								if let (Some(min), Some(max)) =
									(parse_unsigned_unit(tokens[0]), parse_unsigned_unit(tokens[1]))
								{
									parsed.mclk_range = Some(InclusiveRange { min, max });
								}
							}
							"VDDGFX_OFFSET" => {
								if let (Some(min), Some(max)) = (parse_signed_unit(tokens[0]), parse_signed_unit(tokens[1]))
								{
									parsed.uv_range = Some(InclusiveRange { min, max });
								}
							}
							_ => {}
						}
					}
				}
			}
			OdSection::None => {}
		}
	}

	parsed
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedFanTarget {
	pub(crate) target_c: Option<u32>,
	pub(crate) range: Option<InclusiveRange<u32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FanSection {
	None,
	Value,
	Range,
}

pub(crate) fn parse_fan_target(content: &str) -> ParsedFanTarget {
	let mut parsed = ParsedFanTarget::default();
	let mut section = FanSection::None;

	for raw_line in content.lines() {
		let line = raw_line.trim();
		if line.is_empty() {
			continue;
		}
		if let Some(header) = line.strip_suffix(':') {
			section = match header {
				"FAN_TARGET_TEMPERATURE" => FanSection::Value,
				"OD_RANGE" => FanSection::Range,
				_ => FanSection::None,
			};
			continue;
		}

		match section {
			FanSection::Value => {
				if parsed.target_c.is_none() {
					parsed.target_c = parse_unsigned_unit(line);
				}
			}
			FanSection::Range => {
				if let Some((key, rest)) = line.split_once(':')
					&& key.trim() == "TARGET_TEMPERATURE"
				{
					let tokens: Vec<&str> = rest.split_whitespace().collect();
					if tokens.len() >= 2
						&& let (Some(min), Some(max)) =
							(parse_unsigned_unit(tokens[0]), parse_unsigned_unit(tokens[1]))
					{
						parsed.range = Some(InclusiveRange { min, max });
					}
				}
			}
			FanSection::None => {}
		}
	}

	parsed
}

fn parse_signed_unit(token: &str) -> Option<i32> {
	let digits: String =
		token.trim().chars().take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '+').collect();
	digits.parse().ok()
}

fn parse_unsigned_unit(token: &str) -> Option<u32> {
	let digits: String = token.trim().chars().take_while(char::is_ascii_digit).collect();
	digits.parse().ok()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_real_rdna4_pp_od_clk_voltage() {
		let sample = "\
OD_SCLK_OFFSET:
-200Mhz
OD_MCLK:
0: 97Mhz
1: 1380MHz
OD_RANGE:
SCLK_OFFSET:    -500Mhz       1000Mhz
MCLK:      97Mhz       1500Mhz
VDDGFX_OFFSET:    -200mv          0mv
OD_VDDGFX_OFFSET:
-75mV
";
		let parsed = parse_od_clk_voltage(sample);
		assert_eq!(parsed.sclk_offset_mhz, Some(-200));
		assert_eq!(parsed.mclk_mhz, Some(1380));
		assert_eq!(parsed.uv_mv, Some(-75));
		assert_eq!(parsed.sclk_offset_range, Some(InclusiveRange { min: -500, max: 1000 }));
		assert_eq!(parsed.mclk_range, Some(InclusiveRange { min: 97, max: 1500 }));
		assert_eq!(parsed.uv_range, Some(InclusiveRange { min: -200, max: 0 }));
	}

	#[test]
	fn parses_real_rdna4_fan_target() {
		let sample = "\
FAN_TARGET_TEMPERATURE:
60
OD_RANGE:
TARGET_TEMPERATURE: 25 105
";
		let parsed = parse_fan_target(sample);
		assert_eq!(parsed.target_c, Some(60));
		assert_eq!(parsed.range, Some(InclusiveRange { min: 25, max: 105 }));
	}

	#[test]
	fn card_selector_matches_index_full_and_short_pci() {
		let card = CardHandle {
			index: 1,
			pci: "0000:0f:00.0".to_owned(),
			name: "Navi 48".to_owned(),
			pci_dir: PathBuf::new(),
			hwmon_dir: PathBuf::new(),
		};
		assert!(card_matches_selector(&card, "1"));
		assert!(card_matches_selector(&card, "0000:0f:00.0"));
		assert!(card_matches_selector(&card, "0000:0F:00.0"));
		assert!(card_matches_selector(&card, "0f:00.0"));
		assert!(!card_matches_selector(&card, "0"));
		assert!(!card_matches_selector(&card, "06:00.0"));
	}
}

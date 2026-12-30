use std::collections::HashSet;
use std::path::PathBuf;

use serde::Serialize;
use thiserror::Error;

use crate::config::ResolvedTarget;
use crate::sysfs::{
	CardHandle, CardLimits, CardSettings, CardSnapshot, OverdriveState, PerfLevel, PerfLevelGuard,
	Sysfs, SysfsError, SysfsWrite, WriteKind, is_path_writable, write_sysfs,
};

const MICROWATTS_PER_WATT: u64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApplyMode {
	Live,
	DryRun,
}

#[derive(Debug, Error)]
pub(crate) enum ApplyError {
	#[error(
		"card {pci}: overdrive is not enabled (missing pp_od_clk_voltage).\n\
         Enable it via kernel parameter or modprobe:\n\
         \x20 options amdgpu ppfeaturemask=0xfff7ffff"
	)]
	OverdriveDisabled { pci: String },

	#[error("card {pci}: {field} is not exposed by this card's driver")]
	Unsupported { pci: String, field: &'static str },

	#[error(
		"card {pci}: no write permission for {path}.\n\
         Run with sudo, or install the udev rule and add your user to the 'video' group."
	)]
	PermissionDenied { pci: String, path: PathBuf },

	#[error("card {pci}: {field} value {value} is outside driver range {min}..={max}")]
	OutOfRange { pci: String, field: &'static str, value: i64, min: i64, max: i64 },

	#[error("card {pci}: readback mismatch for {field}: driver reports {actual}, expected {expected}")]
	ReadbackMismatch { pci: String, field: &'static str, actual: String, expected: String },

	#[error("card {pci}: {source}")]
	Sysfs {
		pci: String,
		#[source]
		source: SysfsError,
	},

	#[error("{cause}\n{rollback_summary}")]
	RolledBack {
		#[source]
		cause: Box<ApplyError>,
		rollback_summary: String,
	},
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CardPlan {
	#[serde(skip)]
	pub(crate) handle: CardHandle,
	#[serde(skip)]
	limits: CardLimits,
	pub(crate) pci: String,
	pub(crate) name: String,
	pub(crate) target: ResolvedTarget,
	pub(crate) writes: Vec<SysfsWrite>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ApplyReport {
	pub(crate) pci: String,
	pub(crate) target: ResolvedTarget,
	pub(crate) verified: CardSettings,
}

pub(crate) fn build_plans(
	cards: &[(CardHandle, CardSnapshot, ResolvedTarget)], mode: ApplyMode,
) -> Result<Vec<CardPlan>, ApplyError> {
	let mut plans = Vec::with_capacity(cards.len());

	for (handle, snapshot, target) in cards {
		validate_ranges(handle, snapshot, target)?;
		let writes = build_sysfs_writes(handle, snapshot, target);
		if mode == ApplyMode::Live {
			validate_write_permissions(handle, &writes)?;
		}
		plans.push(CardPlan {
			handle: handle.clone(),
			limits: snapshot.limits.clone(),
			pci: handle.pci.clone(),
			name: handle.name.clone(),
			target: target.clone(),
			writes,
		});
	}

	Ok(plans)
}

pub(crate) fn execute_plans(plans: &[CardPlan]) -> Result<Vec<ApplyReport>, ApplyError> {
	let mut prior_snapshots = Vec::with_capacity(plans.len());
	for plan in plans {
		let snap = Sysfs::read_snapshot(&plan.handle)
			.map_err(|source| ApplyError::Sysfs { pci: plan.pci.clone(), source })?;
		prior_snapshots.push((plan.handle.clone(), snap));
	}

	let mut reports = Vec::with_capacity(plans.len());
	for (idx, plan) in plans.iter().enumerate() {
		match apply_single_card(plan) {
			Ok(verified) => {
				reports.push(ApplyReport { pci: plan.pci.clone(), target: plan.target.clone(), verified });
			}
			Err(cause) => {
				let rollback_summary = rollback_cards(&prior_snapshots[..=idx]);
				return Err(ApplyError::RolledBack { cause: Box::new(cause), rollback_summary });
			}
		}
	}

	Ok(reports)
}

fn validate_ranges(
	handle: &CardHandle, snapshot: &CardSnapshot, target: &ResolvedTarget,
) -> Result<(), ApplyError> {
	let limits = &snapshot.limits;
	if !limits.power_cap_w.contains(target.power_cap_w) {
		return Err(ApplyError::OutOfRange {
			pci: handle.pci.clone(),
			field: "power_cap_w",
			value: i64::from(target.power_cap_w),
			min: i64::from(limits.power_cap_w.min),
			max: i64::from(limits.power_cap_w.max),
		});
	}

	let needs_od = target.uv_mv.is_some_and(|v| v != 0)
		|| target.sclk_offset_mhz.is_some_and(|v| v != 0)
		|| target.mclk_mhz.is_some();

	if needs_od && snapshot.overdrive == OverdriveState::Disabled {
		return Err(ApplyError::OverdriveDisabled { pci: handle.pci.clone() });
	}

	if let Some(uv) = target.uv_mv {
		match limits.uv_mv {
			Some(range) if !range.contains(uv) => {
				return Err(ApplyError::OutOfRange {
					pci: handle.pci.clone(),
					field: "uv_mv",
					value: i64::from(uv),
					min: i64::from(range.min),
					max: i64::from(range.max),
				});
			}
			None if uv != 0 => {
				return Err(ApplyError::Unsupported { pci: handle.pci.clone(), field: "uv_mv" });
			}
			_ => {}
		}
	}

	if let Some(sclk) = target.sclk_offset_mhz {
		match limits.sclk_offset_mhz {
			Some(range) if !range.contains(sclk) => {
				return Err(ApplyError::OutOfRange {
					pci: handle.pci.clone(),
					field: "sclk_offset_mhz",
					value: i64::from(sclk),
					min: i64::from(range.min),
					max: i64::from(range.max),
				});
			}
			None if sclk != 0 => {
				return Err(ApplyError::Unsupported { pci: handle.pci.clone(), field: "sclk_offset_mhz" });
			}
			_ => {}
		}
	}

	if let Some(mclk) = target.mclk_mhz {
		match limits.mclk_mhz {
			Some(range) if !range.contains(mclk) => {
				return Err(ApplyError::OutOfRange {
					pci: handle.pci.clone(),
					field: "mclk_mhz",
					value: i64::from(mclk),
					min: i64::from(range.min),
					max: i64::from(range.max),
				});
			}
			None => {
				return Err(ApplyError::Unsupported { pci: handle.pci.clone(), field: "mclk_mhz" });
			}
			Some(_) => {}
		}
	}

	if let Some(fan) = target.fan_target_c {
		match limits.fan_target_c {
			Some(range) if !range.contains(fan) => {
				return Err(ApplyError::OutOfRange {
					pci: handle.pci.clone(),
					field: "fan_target_c",
					value: i64::from(fan),
					min: i64::from(range.min),
					max: i64::from(range.max),
				});
			}
			None => {
				return Err(ApplyError::Unsupported { pci: handle.pci.clone(), field: "fan_target_c" });
			}
			Some(_) => {}
		}
	}

	Ok(())
}

fn validate_write_permissions(
	handle: &CardHandle, writes: &[SysfsWrite],
) -> Result<(), ApplyError> {
	let mut checked = HashSet::with_capacity(writes.len());
	for write in writes {
		if checked.insert(&write.path) && !is_path_writable(&write.path) {
			return Err(ApplyError::PermissionDenied { pci: handle.pci.clone(), path: write.path.clone() });
		}
	}
	Ok(())
}

// Commit order matters on RDNA 4 SMU:
//   on -> high -> manual -> power1_cap -> pp_od_clk_voltage -> fan_target -> c -> auto
// Writing power1_cap after OD writes resets live MCLK back to stock.
fn build_sysfs_writes(
	handle: &CardHandle, snapshot: &CardSnapshot, target: &ResolvedTarget,
) -> Vec<SysfsWrite> {
	let mut writes = Vec::with_capacity(12);
	let cap_uw = u64::from(target.power_cap_w) * MICROWATTS_PER_WATT;

	writes.push(SysfsWrite::raw(handle.power_control_path(), "on"));
	writes.push(SysfsWrite::perf_level(handle.perf_level_path(), PerfLevel::High));
	writes.push(SysfsWrite::perf_level(handle.perf_level_path(), PerfLevel::Manual));
	writes.push(SysfsWrite::raw(handle.power_cap_path(), cap_uw.to_string()));

	let od_path = handle.od_clk_voltage_path();
	let fan_path = handle.fan_target_path();
	let has_fan = fan_path.exists() && snapshot.limits.fan_target_c.is_some();

	if snapshot.overdrive == OverdriveState::Enabled {
		if target.reset {
			writes.push(SysfsWrite::raw(od_path.clone(), "r"));
			writes.push(SysfsWrite::raw(od_path, "c"));
		} else {
			let mut od_writes = Vec::new();
			if target.mclk_mhz.is_none() && snapshot.limits.mclk_mhz.is_some() {
				od_writes.push("r".to_owned());
			}
			if snapshot.limits.uv_mv.is_some() {
				let uv = target.uv_mv.unwrap_or(0);
				od_writes.push(format!("vo {uv}"));
			}
			if snapshot.limits.sclk_offset_mhz.is_some() {
				let sclk = target.sclk_offset_mhz.unwrap_or(0);
				od_writes.push(format!("s {sclk}"));
			}
			if let Some(mclk) = target.mclk_mhz
				&& snapshot.limits.mclk_mhz.is_some()
			{
				od_writes.push(format!("m 1 {mclk}"));
			}
			if !od_writes.is_empty() {
				for cmd in od_writes {
					writes.push(SysfsWrite::raw(od_path.clone(), cmd));
				}
				writes.push(SysfsWrite::raw(od_path, "c"));
			}
		}
	}

	if has_fan {
		if target.reset || target.fan_target_c.is_none() {
			writes.push(SysfsWrite::raw(fan_path.clone(), "r"));
			writes.push(SysfsWrite::raw(fan_path, "c"));
		} else if let Some(fan) = target.fan_target_c {
			writes.push(SysfsWrite::raw(fan_path.clone(), fan.to_string()));
			writes.push(SysfsWrite::raw(fan_path, "c"));
		}
	}

	writes.push(SysfsWrite::perf_level(handle.perf_level_path(), PerfLevel::Auto));

	writes
}

fn write_card_plan(plan: &CardPlan) -> Result<(), ApplyError> {
	let mut guard: Option<PerfLevelGuard> = None;

	for write in &plan.writes {
		match write.kind {
			WriteKind::PerfLevel(PerfLevel::Auto) => {
				// Normal checked restore disarms the Drop safety net.
				if let Some(active_guard) = guard.take() {
					active_guard
						.restore()
						.map_err(|source| ApplyError::Sysfs { pci: plan.pci.clone(), source })?;
				} else {
					write_sysfs(&write.path, &write.value)
						.map_err(|source| ApplyError::Sysfs { pci: plan.pci.clone(), source })?;
				}
			}
			WriteKind::PerfLevel(PerfLevel::Manual) => {
				write_sysfs(&write.path, &write.value)
					.map_err(|source| ApplyError::Sysfs { pci: plan.pci.clone(), source })?;
				guard = Some(PerfLevelGuard::arm(write.path.clone()));
			}
			WriteKind::PerfLevel(PerfLevel::High) | WriteKind::Raw => {
				write_sysfs(&write.path, &write.value)
					.map_err(|source| ApplyError::Sysfs { pci: plan.pci.clone(), source })?;
			}
		}
	}

	Ok(())
}

fn apply_single_card(plan: &CardPlan) -> Result<CardSettings, ApplyError> {
	write_card_plan(plan)?;

	let after = Sysfs::read_snapshot(&plan.handle)
		.map_err(|source| ApplyError::Sysfs { pci: plan.pci.clone(), source })?;

	verify_readback(&plan.pci, &plan.limits, &plan.target, &after)?;
	Ok(after.settings)
}

fn verify_readback(
	pci: &str, supported: &CardLimits, target: &ResolvedTarget, after: &CardSnapshot,
) -> Result<(), ApplyError> {
	if after.settings.power_cap_w != target.power_cap_w {
		return Err(ApplyError::ReadbackMismatch {
			pci: pci.to_owned(),
			field: "power_cap_w",
			actual: after.settings.power_cap_w.to_string(),
			expected: target.power_cap_w.to_string(),
		});
	}

	if supported.uv_mv.is_some() {
		let want_uv = target.uv_mv.unwrap_or(0);
		if after.settings.uv_mv != Some(want_uv) {
			return Err(ApplyError::ReadbackMismatch {
				pci: pci.to_owned(),
				field: "uv_mv",
				actual: after.settings.uv_mv.map_or_else(|| "unavailable".to_owned(), |v| v.to_string()),
				expected: want_uv.to_string(),
			});
		}
	}

	if supported.sclk_offset_mhz.is_some() {
		let want_sclk = target.sclk_offset_mhz.unwrap_or(0);
		if after.settings.sclk_offset_mhz != Some(want_sclk) {
			return Err(ApplyError::ReadbackMismatch {
				pci: pci.to_owned(),
				field: "sclk_offset_mhz",
				actual: after
					.settings
					.sclk_offset_mhz
					.map_or_else(|| "unavailable".to_owned(), |v| v.to_string()),
				expected: want_sclk.to_string(),
			});
		}
	}

	if supported.mclk_mhz.is_some()
		&& let Some(want_mclk) = target.mclk_mhz
		&& after.settings.mclk_mhz != Some(want_mclk)
	{
		return Err(ApplyError::ReadbackMismatch {
			pci: pci.to_owned(),
			field: "mclk_mhz",
			actual: after.settings.mclk_mhz.map_or_else(|| "unavailable".to_owned(), |v| v.to_string()),
			expected: want_mclk.to_string(),
		});
	}

	if supported.fan_target_c.is_some()
		&& let Some(want_fan) = target.fan_target_c
		&& after.settings.fan_target_c != Some(want_fan)
	{
		return Err(ApplyError::ReadbackMismatch {
			pci: pci.to_owned(),
			field: "fan_target_c",
			actual: after.settings.fan_target_c.map_or_else(|| "unavailable".to_owned(), |v| v.to_string()),
			expected: want_fan.to_string(),
		});
	}

	Ok(())
}

fn rollback_cards(prior: &[(CardHandle, CardSnapshot)]) -> String {
	let mut notes = Vec::with_capacity(prior.len());
	for (handle, snapshot) in prior.iter().rev() {
		let restore_target = ResolvedTarget {
			reset: false,
			power_cap_w: snapshot.settings.power_cap_w,
			uv_mv: snapshot.settings.uv_mv,
			sclk_offset_mhz: snapshot.settings.sclk_offset_mhz,
			mclk_mhz: snapshot.settings.mclk_mhz,
			fan_target_c: snapshot.settings.fan_target_c,
		};
		let writes = build_sysfs_writes(handle, snapshot, &restore_target);
		let plan = CardPlan {
			handle: handle.clone(),
			limits: snapshot.limits.clone(),
			pci: handle.pci.clone(),
			name: handle.name.clone(),
			target: restore_target,
			writes,
		};
		match write_card_plan(&plan) {
			Err(err) => notes.push(format!("rollback {}: FAILED ({err})", handle.pci)),
			Ok(()) => match Sysfs::read_snapshot(&plan.handle)
				.map_err(|source| ApplyError::Sysfs { pci: plan.pci.clone(), source })
				.and_then(|after| verify_readback(&plan.pci, &plan.limits, &plan.target, &after))
			{
				Ok(()) => notes.push(format!("rollback {}: ok", handle.pci)),
				Err(err) => notes.push(format!("rollback {}: ok (unverified: {err})", handle.pci)),
			},
		}
	}
	notes.join("; ")
}

#[cfg(test)]
mod tests {
	use std::error::Error;
	use std::fs;
	use std::os::unix::fs::symlink;
	use std::path::Path;

	use tempfile::TempDir;

	use super::*;

	fn create_mock_card(root: &Path, pci: &str, cap_w: u32, uv: i32, mclk: u32, fan: u32) {
		let driver_dir = root.join("bus/pci/drivers/amdgpu");
		fs::create_dir_all(&driver_dir).unwrap();

		let pci_dir = root.join("bus/pci/devices").join(pci);
		let hwmon_dir = pci_dir.join("hwmon/hwmon0");
		let power_dir = pci_dir.join("power");
		let fan_dir = pci_dir.join("gpu_od/fan_ctrl");
		fs::create_dir_all(&hwmon_dir).unwrap();
		fs::create_dir_all(&power_dir).unwrap();
		fs::create_dir_all(&fan_dir).unwrap();
		symlink(&driver_dir, pci_dir.join("driver")).unwrap();

		fs::write(pci_dir.join("vendor"), "0x1002\n").unwrap();
		fs::write(pci_dir.join("device"), "0x7551\n").unwrap();
		fs::write(pci_dir.join("class"), "0x030000\n").unwrap();
		fs::write(pci_dir.join("product_name"), "Radeon AI PRO R9700\n").unwrap();
		fs::write(power_dir.join("control"), "auto\n").unwrap();
		fs::write(pci_dir.join("power_dpm_force_performance_level"), "auto\n").unwrap();
		fs::write(
			pci_dir.join("pp_od_clk_voltage"),
			format!(
				"OD_SCLK_OFFSET:\n0Mhz\nOD_MCLK:\n0: 97Mhz\n1: {mclk}MHz\n\
                 OD_RANGE:\nSCLK_OFFSET: -500Mhz 1000Mhz\nMCLK: 97Mhz 1500Mhz\n\
                 VDDGFX_OFFSET: -200mv 0mv\nOD_VDDGFX_OFFSET:\n{uv}mV\n"
			),
		)
		.unwrap();
		fs::write(
			fan_dir.join("fan_target_temperature"),
			format!("FAN_TARGET_TEMPERATURE:\n{fan}\nOD_RANGE:\nTARGET_TEMPERATURE: 25 105\n"),
		)
		.unwrap();

		fs::write(hwmon_dir.join("power1_cap"), format!("{}\n", cap_w * 1_000_000)).unwrap();
		fs::write(hwmon_dir.join("power1_cap_min"), "210000000\n").unwrap();
		fs::write(hwmon_dir.join("power1_cap_max"), "330000000\n").unwrap();
		fs::write(hwmon_dir.join("power1_cap_default"), "300000000\n").unwrap();
		fs::write(hwmon_dir.join("power1_average"), "25000000\n").unwrap();
	}

	#[test]
	fn enforces_rdna4_smu_commit_order() {
		let dir = TempDir::new().unwrap();
		create_mock_card(dir.path(), "0000:06:00.0", 300, 0, 1259, 70);

		let sysfs = Sysfs::with_root(dir.path().to_path_buf());
		let cards = sysfs.discover_cards().unwrap();
		let snap = Sysfs::read_snapshot(&cards[0]).unwrap();

		let target = ResolvedTarget {
			reset: false,
			power_cap_w: 250,
			uv_mv: Some(-75),
			sclk_offset_mhz: Some(-200),
			mclk_mhz: Some(1380),
			fan_target_c: Some(60),
		};

		let plans = build_plans(&[(cards[0].clone(), snap, target)], ApplyMode::DryRun).unwrap();
		let seq: Vec<(&str, &str)> = plans[0]
			.writes
			.iter()
			.map(|w| (w.path.file_name().unwrap().to_str().unwrap(), w.value.as_str()))
			.collect();

		assert_eq!(
			seq,
			vec![
				("control", "on"),
				("power_dpm_force_performance_level", "high"),
				("power_dpm_force_performance_level", "manual"),
				("power1_cap", "250000000"),
				("pp_od_clk_voltage", "vo -75"),
				("pp_od_clk_voltage", "s -200"),
				("pp_od_clk_voltage", "m 1 1380"),
				("pp_od_clk_voltage", "c"),
				("fan_target_temperature", "60"),
				("fan_target_temperature", "c"),
				("power_dpm_force_performance_level", "auto"),
			]
		);
	}

	#[test]
	fn rejects_out_of_range_values_before_writing() {
		let dir = TempDir::new().unwrap();
		create_mock_card(dir.path(), "0000:06:00.0", 300, 0, 1259, 70);

		let sysfs = Sysfs::with_root(dir.path().to_path_buf());
		let cards = sysfs.discover_cards().unwrap();
		let snap = Sysfs::read_snapshot(&cards[0]).unwrap();

		let bad_target = ResolvedTarget {
			reset: false,
			power_cap_w: 500,
			uv_mv: Some(0),
			sclk_offset_mhz: Some(0),
			mclk_mhz: None,
			fan_target_c: None,
		};

		let err = build_plans(&[(cards[0].clone(), snap, bad_target)], ApplyMode::DryRun).unwrap_err();
		assert!(matches!(
			err,
			ApplyError::OutOfRange { field: "power_cap_w", value: 500, min: 210, max: 330, .. }
		));
	}

	#[test]
	fn succeeds_on_card_lacking_uv_and_sclk_offset_fields() {
		let dir = TempDir::new().unwrap();
		create_mock_card(dir.path(), "0000:06:00.0", 300, 0, 1259, 70);

		let sysfs = Sysfs::with_root(dir.path().to_path_buf());
		let cards = sysfs.discover_cards().unwrap();
		// Simulate an older card whose pp_od_clk_voltage only exposes OD_MCLK (no UV / SCLK_OFFSET).
		fs::write(
			cards[0].od_clk_voltage_path(),
			"OD_MCLK:\n0: 97Mhz\n1: 1259MHz\nOD_RANGE:\nMCLK: 97Mhz 1500Mhz\n",
		)
		.unwrap();
		fs::remove_file(cards[0].fan_target_path()).unwrap();

		let snap = Sysfs::read_snapshot(&cards[0]).unwrap();
		assert_eq!(snap.limits.uv_mv, None);
		assert_eq!(snap.limits.sclk_offset_mhz, None);

		// Builtin min profile specifies uv_mv: Some(0), sclk_offset_mhz: Some(0), mclk_mhz: None.
		let target = ResolvedTarget {
			reset: false,
			power_cap_w: 210,
			uv_mv: Some(0),
			sclk_offset_mhz: Some(0),
			mclk_mhz: None,
			fan_target_c: None,
		};
		let plans = build_plans(&[(cards[0].clone(), snap, target)], ApplyMode::Live).unwrap();
		let reports = execute_plans(&plans).unwrap();
		assert_eq!(reports.len(), 1);
		assert_eq!(reports[0].verified.power_cap_w, 210);
	}

	#[test]
	fn reset_succeeds_without_overdrive_while_uv_fails_preflight() {
		let dir = TempDir::new().unwrap();
		create_mock_card(dir.path(), "0000:06:00.0", 250, 0, 1259, 70);

		let sysfs = Sysfs::with_root(dir.path().to_path_buf());
		let cards = sysfs.discover_cards().unwrap();
		fs::remove_file(cards[0].od_clk_voltage_path()).unwrap();
		fs::remove_file(cards[0].fan_target_path()).unwrap();

		let snap = Sysfs::read_snapshot(&cards[0]).unwrap();
		assert_eq!(snap.overdrive, OverdriveState::Disabled);

		let stock_reset = ResolvedTarget {
			reset: true,
			power_cap_w: 300,
			uv_mv: Some(0),
			sclk_offset_mhz: Some(0),
			mclk_mhz: None,
			fan_target_c: None,
		};
		let plans =
			build_plans(&[(cards[0].clone(), snap.clone(), stock_reset)], ApplyMode::Live).unwrap();
		let reports = execute_plans(&plans).unwrap();
		assert_eq!(reports[0].verified.power_cap_w, 300);

		let uv_target = ResolvedTarget {
			reset: false,
			power_cap_w: 250,
			uv_mv: Some(-50),
			sclk_offset_mhz: Some(0),
			mclk_mhz: None,
			fan_target_c: None,
		};
		let err = build_plans(&[(cards[0].clone(), snap, uv_target)], ApplyMode::Live).unwrap_err();
		assert!(matches!(err, ApplyError::OverdriveDisabled { .. }));
	}

	#[test]
	fn rolls_back_first_card_when_second_card_fails_readback() {
		let dir = TempDir::new().unwrap();
		create_mock_card(dir.path(), "0000:06:00.0", 300, 0, 1259, 70);
		create_mock_card(dir.path(), "0000:0f:00.0", 300, 0, 1259, 70);

		let sysfs = Sysfs::with_root(dir.path().to_path_buf());
		let cards = sysfs.discover_cards().unwrap();

		fs::remove_file(cards[0].od_clk_voltage_path()).unwrap();
		fs::remove_file(cards[0].fan_target_path()).unwrap();
		fs::remove_file(cards[1].fan_target_path()).unwrap();

		let snap0 = Sysfs::read_snapshot(&cards[0]).unwrap();
		let snap1 = Sysfs::read_snapshot(&cards[1]).unwrap();

		let target0 = ResolvedTarget {
			reset: false,
			power_cap_w: 250,
			uv_mv: None,
			sclk_offset_mhz: None,
			mclk_mhz: None,
			fan_target_c: None,
		};
		let target1 = ResolvedTarget {
			reset: false,
			power_cap_w: 250,
			uv_mv: Some(-75),
			sclk_offset_mhz: Some(0),
			mclk_mhz: Some(1380),
			fan_target_c: None,
		};

		let plans = build_plans(
			&[(cards[0].clone(), snap0, target0), (cards[1].clone(), snap1, target1)],
			ApplyMode::Live,
		)
		.unwrap();

		let err = execute_plans(&plans).unwrap_err();
		assert!(matches!(err, ApplyError::RolledBack { .. }));
		assert!(err.source().is_some(), "RolledBack must preserve error source");

		let restored0 = Sysfs::read_snapshot(&cards[0]).unwrap();
		assert_eq!(restored0.settings.power_cap_w, 300);
		assert_eq!(restored0.telemetry.perf_level, "auto");
	}
}

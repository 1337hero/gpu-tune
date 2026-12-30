use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

pub(crate) const DEFAULT_STATE_DIR: &str = "/var/lib/gpu-tune";

#[derive(Debug, Error)]
pub(crate) enum BootGuardError {
	#[error("failed to update boot guard state at {path}: {source}")]
	Io {
		path: PathBuf,
		#[source]
		source: std::io::Error,
	},
}

#[derive(Debug, Clone)]
pub(crate) struct BootGuard {
	state_dir: PathBuf,
}

impl Default for BootGuard {
	fn default() -> Self {
		Self::new(PathBuf::from(DEFAULT_STATE_DIR))
	}
}

impl BootGuard {
	pub(crate) fn new(state_dir: PathBuf) -> Self {
		Self { state_dir }
	}

	fn active_path(&self) -> PathBuf {
		self.state_dir.join("active")
	}

	fn paused_path(&self) -> PathBuf {
		self.state_dir.join("paused")
	}

	pub(crate) fn paused_reason(&self) -> Option<String> {
		fs::read_to_string(self.paused_path()).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
	}

	pub(crate) fn clear_paused(&self) {
		let _ = fs::remove_file(self.paused_path());
	}

	pub(crate) fn begin_boot(&self, profile: &str) -> Result<BootStartDecision, BootGuardError> {
		if let Some(reason) = self.paused_reason() {
			return Ok(BootStartDecision::Paused(reason));
		}

		if self.active_path().exists() {
			let previous = fs::read_to_string(self.active_path()).unwrap_or_else(|_| "unknown".to_owned());
			let reason = format!(
				"previous boot with profile '{}' did not shut down cleanly; skipping boot apply",
				previous.trim()
			);
			self.write_file(&self.paused_path(), &reason)?;
			let _ = fs::remove_file(self.active_path());
			return Ok(BootStartDecision::Paused(reason));
		}

		self.write_file(&self.active_path(), profile)?;
		Ok(BootStartDecision::Proceed)
	}

	pub(crate) fn abort_boot(&self) {
		let _ = fs::remove_file(self.active_path());
	}

	pub(crate) fn finish_shutdown(&self) -> Result<(), BootGuardError> {
		let active = self.active_path();
		if active.exists() {
			fs::remove_file(&active).map_err(|source| BootGuardError::Io { path: active, source })?;
		}
		Ok(())
	}

	fn write_file(&self, path: &Path, content: &str) -> Result<(), BootGuardError> {
		fs::create_dir_all(&self.state_dir)
			.map_err(|source| BootGuardError::Io { path: self.state_dir.clone(), source })?;
		fs::write(path, content).map_err(|source| BootGuardError::Io { path: path.to_path_buf(), source })
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BootStartDecision {
	Proceed,
	Paused(String),
}

#[cfg(test)]
mod tests {
	use tempfile::TempDir;

	use super::*;

	#[test]
	fn clean_boot_cycle_allows_next_boot() {
		let dir = TempDir::new().unwrap();
		let guard = BootGuard::new(dir.path().to_path_buf());

		assert_eq!(guard.begin_boot("eco").unwrap(), BootStartDecision::Proceed);
		guard.finish_shutdown().unwrap();
		assert_eq!(guard.begin_boot("eco").unwrap(), BootStartDecision::Proceed);
		assert_eq!(guard.paused_reason(), None);
	}

	#[test]
	fn unclean_shutdown_pauses_next_boot_until_cleared() {
		let dir = TempDir::new().unwrap();
		let guard = BootGuard::new(dir.path().to_path_buf());

		assert_eq!(guard.begin_boot("min").unwrap(), BootStartDecision::Proceed);
		// Simulate crash: finish_shutdown() never ran.
		let decision = guard.begin_boot("min").unwrap();
		assert!(matches!(decision, BootStartDecision::Paused(_)));
		assert!(guard.paused_reason().is_some());

		guard.clear_paused();
		assert_eq!(guard.paused_reason(), None);
		assert_eq!(guard.begin_boot("min").unwrap(), BootStartDecision::Proceed);
	}
}

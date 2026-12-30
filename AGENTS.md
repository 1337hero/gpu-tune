# AGENTS.md — Guide for AI Agents

This file tells an AI agent how to inspect a user's machine, walk them through installing and customizing `gpu-tune`, troubleshoot issues, and safely modify the codebase.

## Hard Safety Rules for Agents

1. **Read before writing.** Always run `gpu-tune status --json` (or build and run `./target/release/gpu-tune status --json`) before recommending wattage, undervolt, or clock values. Never guess hardware limits.
2. **Never apply aggressive undervolts by default.** Start from conservative values (`0 mV` undervolt, stock MCLK) and step down gradually (`-20 mV` at a time) only when the user asks to undervolt and can test stability under load.
3. **Dry-run before live writes.** Show `gpu-tune apply <profile> --dry-run` output before applying a new profile or custom override for the first time.
4. **Ask before privileged system changes.** Confirm with the user before writing to `/etc/modprobe.d/`, `/etc/gpu-tune/config.toml`, `/usr/lib/udev/rules.d/`, `/usr/lib/systemd/system/`, or running `mkinitcpio` / `systemctl enable`.
5. **Preserve the RDNA 4 SMU commit order.** When editing `src/apply.rs`, `power1_cap` **must** be written before `pp_od_clk_voltage` writes. Writing `power1_cap` after OD writes resets live MCLK back to stock on RDNA 4.
6. **Never touch real GPUs in unit tests.** All tests must use temporary mock sysfs trees via `Sysfs::with_root(...)`.

---

## Repository Structure

```text
src/
  main.rs       CLI dispatch, text/JSON status formatting, dry-run output, boot hook
  cli.rs        clap argument & subcommand definitions
  sysfs.rs      amdgpu PCI/hwmon discovery, OD_RANGE & fan parsing, telemetry, PerfLevelGuard
  config.rs     TOML loading (deny_unknown_fields), built-in profiles, atomic user-only save, live profile matching
  apply.rs      Pre-flight validation, RDNA 4 SMU write planner, readback verification, multi-card rollback
  boot.rs       Systemd unclean-shutdown crash-guard (/var/lib/gpu-tune/{active,paused})
  tui/
    mod.rs      Terminal raw-mode guard and 1s refresh event loop
    app.rs      TUI state machine, keybindings, profile apply, clamped live tuning, config save
    ui.rs       ratatui layout (header, GPU table, profile bar, tune panel, footer)
config/
  config.toml.example         Conservative starter config with commented opt-in examples
udev/
  99-gpu-tune.rules           Grants `video` group write access to the 5 amdgpu tuning sysfs files
systemd/
  gpu-tune.service            Boot unit reading `default_profile` from /etc/gpu-tune/config.toml
  gpu-tune@.service           Parameterized boot unit (e.g. gpu-tune@eco.service)
packaging/aur/
  PKGBUILD                    Arch Linux AUR build recipe (uses --locked / --frozen)
  gpu-tune.install            Post-install udev reload + setup reminders
legacy/
  gpu-tune.sh                 Original R9700 bash script kept for historical reference
```

---

## Interactive Setup Walkthrough (Agent Playbook)

When a user says "help me set up gpu-tune", walk through these steps in order, confirming before privileged steps.

### Step 1 — Build and inspect detected hardware (read-only)

```sh
cargo build --release
./target/release/gpu-tune status --json
```

Inspect the JSON output and report back to the user:
- Detected GPUs (`index`, `pci`, `name`)
- Driver-reported `limits` (`power_cap_w`, `power_cap_default_w`, `uv_mv`, `sclk_offset_mhz`, `mclk_mhz`, `fan_target_c`)
- `overdrive`: `"enabled"` or `"disabled"`
- `access`: `"writable"` or `"read_only"`

### Step 2 — Check OverDrive requirement (only if `overdrive` is `"disabled"`)

Power caps (`min`, `eco`, `max`, `stock`) work without OverDrive, but undervolting, SCLK offsets, and MCLK ceilings require `amdgpu` OverDrive.

Check current mask:
```sh
cat /sys/module/amdgpu/parameters/ppfeaturemask
```

If OverDrive is disabled, offer the user their distro's method:
- **Arch Linux (modprobe.d — recommended):**
  ```sh
  echo 'options amdgpu ppfeaturemask=0xfff7ffff' | sudo tee /etc/modprobe.d/99-amdgpu-overdrive.conf
  sudo mkinitcpio -P
  # reboot required
  ```
- **Fedora (`grubby`):**
  ```sh
  sudo grubby --update-kernel=ALL --args="amdgpu.ppfeaturemask=0xfff7ffff"
  # reboot required
  ```
- **Other distros (GRUB / systemd-boot):** add `amdgpu.ppfeaturemask=0xfff7ffff` to the kernel command line, regenerate bootloader config, and reboot.

(`0xfff7ffff` enables OverDrive while leaving bit 19 off to avoid display flicker/stutter on some monitors.)

### Step 3 — Install binary, starter config, and `video` group udev rule

Confirm with the user, then install:

```sh
sudo install -Dm755 target/release/gpu-tune /usr/bin/gpu-tune
sudo install -Dm644 config/config.toml.example /etc/gpu-tune/config.toml
sudo install -Dm644 udev/99-gpu-tune.rules /usr/lib/udev/rules.d/99-gpu-tune.rules
sudo udevadm control --reload-rules
sudo udevadm trigger --subsystem-match=pci --subsystem-match=hwmon
```

If the user wants sudo-less CLI and TUI writes, check `groups`:
```sh
id -nG "$USER"
```
If `video` is missing:
```sh
sudo usermod -aG video "$USER"
```
Remind the user to **log out and back in** (or test in a fresh `newgrp video` shell). Verify with `gpu-tune status --json` that `access` flips to `"writable"`.

### Step 4 — Customize `/etc/gpu-tune/config.toml`

Ask the user what they want (quiet/cool, efficiency, full power, or opt-in undervolting) and build profiles using their card's real `limits` from Step 1:
- `power_cap` accepts watts (`250`) or driver-relative specs (`"min"`, `"default"`, `"max"`, `"85%"`).
- Only include knobs the card reports in `limits` (if `uv_mv` or `fan_target_c` is `null`, omit them).
- For heterogeneous multi-GPU rigs, use `[profiles.<name>.cards."<pci>"]` overrides.
- Unknown keys fail fast (`deny_unknown_fields`), so verify config syntax by running `gpu-tune profiles`.

### Step 5 — Verify with `--dry-run`, then test live

```sh
gpu-tune apply eco --dry-run
gpu-tune apply eco
gpu-tune status
```

To try the interactive TUI:
```sh
gpu-tune
```
Keybindings: `1-9` or `←/→` + `Enter` apply profile, `t` open clamped Tune panel, `s` save tuned profile atomically to config, `r` stock reset, `Tab` switch All vs single card, `q` quit.

### Step 6 — Optional systemd boot autostart (with crash-guard)

Only enable boot autostart **after** the user has tested their chosen profile under real load.

Install units:
```sh
sudo install -Dm644 systemd/gpu-tune.service /usr/lib/systemd/system/gpu-tune.service
sudo install -Dm644 systemd/gpu-tune@.service /usr/lib/systemd/system/gpu-tune@.service
sudo systemctl daemon-reload
```

Enable either:
- **Config-driven:** set `default_profile = "eco"` in `/etc/gpu-tune/config.toml`, then `sudo systemctl enable --now gpu-tune.service`.
- **Parameterized:** `sudo systemctl enable --now gpu-tune@eco.service`.

---

## Q&A and Troubleshooting

### Q: Why does `gpu-tune status` show `profile: custom`?
`status` compares every card's live sysfs settings (`power_cap_w`, `uv_mv`, `sclk_offset_mhz`, `mclk_mhz`, `fan_target_c`) against the loaded profiles in `/etc/gpu-tune/config.toml` plus built-ins. If live settings were applied by another tool (LACT, old script) or carry an undervolt/MCLK not defined in config, it honestly reports `custom`. Add a matching profile to `/etc/gpu-tune/config.toml` (or run `gpu-tune apply <profile>`) and it will report that profile name.

### Q: Why did `apply` fail with `overdrive is not enabled (missing pp_od_clk_voltage)`?
The requested profile sets a non-zero undervolt, SCLK offset, or MCLK ceiling, but the `amdgpu` driver does not expose `pp_od_clk_voltage`. Enable `amdgpu.ppfeaturemask=0xfff7ffff` (Step 2) and reboot. Note: `gpu-tune reset` and pure power-cap profiles (`uv_mv = 0`, no `mclk_mhz`) do **not** require OverDrive.

### Q: Why does the TUI say `READ-ONLY` or `apply` say `PermissionDenied` after installing the udev rule?
Check three things:
1. Rule loaded and triggered:
   ```sh
   sudo udevadm control --reload-rules
   sudo udevadm trigger --subsystem-match=pci --subsystem-match=hwmon
   ```
2. Check actual sysfs group/mode:
   ```sh
   ls -la /sys/bus/pci/devices/*/pp_od_clk_voltage /sys/class/hwmon/hwmon*/power1_cap
   ```
   They should show group `video` and mode `-rw-rw-r--`.
3. Current shell actually has the `video` group (`id -nG`). Adding a user via `usermod -aG video` requires logging out and back in.

### Q: What units does `mclk_mhz` use?
Real sysfs MHz (matching `pp_od_clk_voltage` and `hwmon/freq2_input`, e.g. `1380`), **not** the 2× effective DDR rate (`2760`) shown by some Windows tools or `radeon_timings`. Always check `limits.mclk_mhz` in `gpu-tune status --json`.

### Q: What happened when `status` warns `boot guard paused`?
`gpu-tune boot start` creates `/var/lib/gpu-tune/active` before applying the boot profile, and `gpu-tune boot end` removes it on clean shutdown. If the machine hard-crashed, lost power, or hung from an unstable undervolt, the marker is still present on the next boot, so the boot service skips applying the profile to prevent boot loops.
- Fix: lower the aggressive setting (or switch to a safer profile) and run `gpu-tune apply <profile>` or `gpu-tune reset`, which automatically clears the pause.

### Q: What if one GPU fails mid-apply on a multi-GPU rig?
`execute_plans` snapshots every target card before writing. If card N fails a write or readback verification, it automatically rolls back cards `0..=N` in reverse order and exits non-zero with a per-card rollback summary (`ok`, `ok (unverified: ...)`, or `FAILED`). `PerfLevelGuard` also ensures `power_dpm_force_performance_level` returns to `auto`.

### Q: Does `gpu-tune` work on older AMD GPUs (RDNA 2 / RDNA 3)?
Yes, for every knob the driver exposes. Power caps (`power1_cap`) work across `amdgpu` generations. Cards whose `pp_od_clk_voltage` lacks `OD_VDDGFX_OFFSET` or `OD_SCLK_OFFSET` gracefully skip those fields on built-in profiles (`uv_mv = 0`, `sclk_offset_mhz = 0`) and return `ApplyError::Unsupported` only if the user explicitly requests a non-zero value for an unsupported knob.

### Q: How should external tools (like `loadline` or status bars) integrate with `gpu-tune`?
Poll `gpu-tune status --json` (read-only, no sudo needed). Key fields:
- Top-level: `profile` (fleet summary: profile name, `"mixed"`, or `"custom"`), `boot_guard_paused`, `cards[]`.
- Per-card: `index`, `pci`, `name`, `profile`, `overdrive`, `access`, `settings` (`power_cap_w`, `uv_mv`, `sclk_offset_mhz`, `mclk_mhz`, `fan_target_c`), `limits`, `telemetry` (`power_now_w`, `sclk_mhz`, `mclk_mhz`, `fan_pwm_pct`, `temp_*_c`, `vram_used_bytes`, `vram_total_bytes`, `perf_level`).

### Q: Why did `gpu-tune` reject my `/etc/gpu-tune/config.toml`?
Config structs use `#[serde(deny_unknown_fields)]` so typos like `power_capp = 250` fail loudly instead of silently leaving hardware untouched. Check the exact field names in `config/config.toml.example`.

---

## Development & Verification Checklist

Before committing any code change:

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
```

- Lints are configured in `Cargo.toml` + `clippy.toml` (`pedantic`, `unwrap_used`, `as_conversions`, `max-fn-params-bools = 0`). Fix warnings rather than suppressing them; if a suppression is genuinely required, use `#[expect(clippy::..., reason = "...")]`.
- Formatting is configured in `rustfmt.toml` (hard tabs).
- `Cargo.lock` is tracked in git so `packaging/aur/PKGBUILD` builds cleanly with `--locked` / `--frozen`.

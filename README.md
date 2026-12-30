# GPU-TUNE

AMD RDNA4 GPU power cap, undervolt, clock, and fan target manager for Linux (`amdgpu` sysfs).

- Auto-detects all `amdgpu` GPUs and reads real hardware ranges directly from the driver (`power1_cap_min..max`, `OD_RANGE`, `fan_target_temperature`).
- Conservative public defaults (`min`, `eco`, `max`, `stock` — 0 mV undervolt, stock MCLK/fan). Undervolting and memory overclocking are opt-in in `/etc/gpu-tune/config.toml`.
- Enforces the RDNA 4 SMU commit order (`power1_cap` before OD writes) with readback verification and automatic multi-card rollback if any card fails.
- Machine-readable `status --json` with live profile matching.
- Simple live TUI for monitoring, switching profiles, tuning within driver limits, and saving profiles.
- Systemd boot units with an unclean-shutdown crash-guard to prevent boot loops from unstable undervolts.

## Kernel requirement: amdgpu overdrive

Changing voltage offsets, clock offsets, or memory clocks requires `amdgpu` OverDrive (`pp_od_clk_voltage`). Power caps work without it, but overdrive tuning does not.

Enable it via modprobe (Arch Linux):

```sh
echo 'options amdgpu ppfeaturemask=0xfff7ffff' | sudo tee /etc/modprobe.d/99-amdgpu-overdrive.conf
sudo mkinitcpio -P
sudo reboot
```

On Fedora:

```sh
sudo grubby --update-kernel=ALL --args="amdgpu.ppfeaturemask=0xfff7ffff"
sudo reboot
```

Or add `amdgpu.ppfeaturemask=0xfff7ffff` to your kernel command line (GRUB / systemd-boot) on other distros.

> `0xfff7ffff` enables overdrive while keeping bit 19 (which can cause flicker/stutter on some displays) off. Verify after reboot with `cat /sys/module/amdgpu/parameters/ppfeaturemask`.

## Permissions (`video` group)

Reading telemetry (`status`, `status --json`, read-only TUI) works unprivileged.

To apply profiles without `sudo`, install the udev rule and add your user to `video`:

```sh
sudo install -Dm644 udev/99-gpu-tune.rules /usr/lib/udev/rules.d/99-gpu-tune.rules
sudo udevadm control --reload-rules
sudo udevadm trigger --subsystem-match=pci --subsystem-match=hwmon
sudo usermod -aG video "$USER"
# log out and back in
```

The rule only grants `video` group write access to the five `amdgpu` tuning sysfs attributes (`power/control`, `power_dpm_force_performance_level`, `pp_od_clk_voltage`, `gpu_od/fan_ctrl/fan_target_temperature`, and `hwmon/power1_cap`).

## Usage

```sh
# Launch interactive TUI (when attached to a TTY)
gpu-tune
gpu-tune tui

# Live status & machine-readable JSON
gpu-tune status
gpu-tune status --json

# List profiles resolved against detected card limits
gpu-tune profiles

# Apply a profile (all cards or specific card(s))
gpu-tune apply eco
gpu-tune apply min --card 0
gpu-tune apply eco --card 06:00.0,0f:00.0

# Dry-run: validate ranges and print exact sysfs writes without touching hardware
gpu-tune apply eco --dry-run

# One-off tuning overrides on top of a profile
gpu-tune apply min --uv -50 --sclk-offset -200 --mclk 1350 --fan-target 60

# Reset back to factory stock
gpu-tune reset
gpu-tune reset --dry-run
```

> **Note on memory clock units:** `mclk_mhz` uses real sysfs MHz (matching `pp_od_clk_voltage` and `freq2_input`, e.g. `1380`), not the 2× effective DDR rate.

## Tuning reports

One die's voltage offset means nothing on another, so `docs/tuning/` records what actually held up on real cards — hardware, exact settings, verify results, and the error count. `docs/tuning/verify.sh` repeats an identical perplexity pass and fails if the GPU computes a different answer for the same input. See [`docs/tuning/README.md`](docs/tuning/README.md).

## Configuration (`/etc/gpu-tune/config.toml`)

See [`config/config.toml.example`](config/config.toml.example).

`power_cap` accepts watts (`250`) or driver-relative specs (`"min"`, `"default"`, `"max"`, `"85%"`). Undervolting is opt-in — test stability under load before enabling boot autostart.

## Systemd & crash-guard

Two units are shipped under `systemd/`:

- `gpu-tune.service` — applies `default_profile` from `/etc/gpu-tune/config.toml`.
- `gpu-tune@.service` — applies a specific profile (e.g. `sudo systemctl enable --now gpu-tune@eco.service`).

Both use a boot crash-guard (`/var/lib/gpu-tune/active`). If a boot ends without a clean shutdown (such as a GPU hang from an aggressive undervolt), the next boot automatically skips applying the profile and reports the pause in `gpu-tune status`. Applying any profile or running `gpu-tune reset` clears the pause.

## Build & install from source

```sh
cargo build --release
sudo install -Dm755 target/release/gpu-tune /usr/bin/gpu-tune
sudo install -Dm644 config/config.toml.example /etc/gpu-tune/config.toml
```

An Arch AUR `PKGBUILD` and `.install` script live under `packaging/aur/`.

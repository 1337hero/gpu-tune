# `gpu-tune` tuning report — <card> — <name>

Copy this file to `docs/tuning/reports/<YYYY-MM-DD>-<card>-<name>.md` and fill
it in. Delete nothing; write `not run` where you did not test.

## Hardware

- **Card:** <e.g. Navi 48 [Radeon AI PRO R9700]>
- **PCI:** <0000:06:00.0>
- **VRAM:** <32 GB>
- **Kernel:** <output of `uname -r`>
- **`ppfeaturemask`:** <output of `cat /sys/module/amdgpu/parameters/ppfeaturemask`>
- **Count:** <how many identical cards, and whether they got the same settings>

## Driver limits

Paste the `limits` block from `gpu-tune status --json` for this card. Other
people's limits differ; theirs is not yours.

```json
<paste>
```

## Settings under test

```sh
# the exact command or profile that produced the state below
```

| power W | uv mV | sclk MHz | mclk MHz | fan °C |
|---|---|---|---|---|
| | | | | |

## Test

- **What ran:** <workload, model, batch, duration>
- **Ambient / temps:** <edge °C, hotspot °C, memory °C>
- **Stepping:** <e.g. -20 mV per rung, 30 min per rung>

## Verify results

Paste the `verify.sh` block(s), one per rung. Delete the ones you skipped.

## Errors observed

- **Compute mismatches:** <n> — <copy exact mismatch lines>
- **Kernel errors:** <n> — <copy `journalctl -k` lines, with timestamps>
- **Duration without error:** <n hours/days, and under what load>

## Speed

Only after the above is filled in.

| | prefill pp512 tok/s | decode tg128 tok/s | vs stock |
|---|---|---|---|
| stock | | | — |
| tuned | | | |

## Verdict

- **`stable`** — passed every rung, 0 errors over <duration> of mixed load
- **`marginal`** — passed a short test, failed a longer one (say which)
- **`unstable`** — failed verification; do not ship these settings

<one line: which rung failed, and what you are actually running now>

#!/usr/bin/env bash
# Compute-correctness canary. Repeats an identical perplexity pass and requires
# every run to return the same PPL. Drift means the GPU computed something
# different for identical input — a timing fault, not sampling noise.
set -euo pipefail

die() { printf 'verify: %s\n' "$*" >&2; exit 1; }

RUNS=10
MINUTES=0
BENCH=0
OUT=""
DEVICE=""
MODEL="${MODEL:-}"
HERE="$(cd "$(dirname "$(readlink -f "$0")")" && pwd)"
CORPUS="$HERE/corpus.txt"
PPL_BIN="${LLAMA_PPL:-llama-perplexity}"
BENCH_BIN="${LLAMA_BENCH:-llama-bench}"

usage() {
	cat <<'EOF'
verify.sh — compute-correctness canary for a gpu-tune tuning report

  -m, --model PATH   GGUF model to load (or set MODEL)
  -r, --runs N       consecutive perplexity runs (default 10)
  -t, --minutes N    keep going until N minutes elapsed, instead of hitting a run count
  -c, --corpus PATH  fixed text corpus (default docs/tuning/corpus.txt)
  -d, --device DEV   offload devices, e.g. Vulkan0 (default: llama.cpp picks)
  -b, --bench        also record llama-bench pp512 / tg128 tok/s
  -o, --out PATH     append the markdown block to this report file
  -h, --help

Every run must return the identical PPL. Exit 0 = clean, 1 = compute mismatch.

Environment: LLAMA_PPL / LLAMA_BENCH override the binary paths, MODEL the gguf.
EOF
}

while [[ $# -gt 0 ]]; do
	case "$1" in
	-m | --model) MODEL="${2:?}"; shift 2 ;;
	-r | --runs) RUNS="${2:?}"; shift 2 ;;
	-t | --minutes) MINUTES="${2:?}"; shift 2 ;;
	-c | --corpus) CORPUS="${2:?}"; shift 2 ;;
	-d | --device) DEVICE="${2:?}"; shift 2 ;;
	-b | --bench) BENCH=1; shift ;;
	-o | --out) OUT="${2:?}"; shift 2 ;;
	-h | --help) usage; exit 0 ;;
	*) die "unknown argument: $1 (try --help)" ;;
	esac
done

[[ -n "$MODEL" ]] || { usage >&2; die "no model given (use -m or MODEL=)"; }
[[ -f "$MODEL" ]] || die "model not found: $MODEL"
[[ -f "$CORPUS" ]] || die "corpus not found: $CORPUS"
command -v "$PPL_BIN" >/dev/null 2>&1 ||
	die "$PPL_BIN not found — set LLAMA_PPL=/path/to/llama-perplexity"

dev_args=()
if [[ -n "$DEVICE" ]]; then dev_args=(--device "$DEVICE"); fi

corpus_sha="$(sha256sum "$CORPUS" | awk '{print $1}')"
model_name="$(basename "$MODEL")"
started="$(date +%s)"
stamp="$(date -Iseconds)"

baseline=""
mismatches=0
runs_done=0

printf 'corpus  %s\n' "$corpus_sha"
printf 'model   %s\n' "$model_name"
echo

while :; do
	runs_done=$((runs_done + 1))
	ppl="$("$PPL_BIN" -m "$MODEL" -f "$CORPUS" "${dev_args[@]}" 2>&1 | grep -o 'PPL = [0-9.]*' | tail -1 || true)"
	[[ -n "$ppl" ]] || die "could not parse PPL from run $runs_done"
	if [[ -z "$baseline" ]]; then
		baseline="$ppl"
	elif [[ "$ppl" != "$baseline" ]]; then
		printf 'MISMATCH run %d: %s != %s\n' "$runs_done" "$ppl" "$baseline" >&2
		mismatches=$((mismatches + 1))
	fi
	printf 'run %3d  %s\n' "$runs_done" "$ppl"
	if ((MINUTES > 0)); then
		if (($(date +%s) - started >= MINUTES * 60)); then break; fi
	else
		if ((runs_done >= RUNS)); then break; fi
	fi
done

elapsed=$(($(date +%s) - started))
since="$(date -d "@$started" '+%Y-%m-%d %H:%M:%S')"
kerr="$(journalctl -k --since "$since" 2>/dev/null |
	grep -cE 'amdgpu.*(MES|ring|timeout|reset|failed)' || true)"

settings=""
for gt in "${GPU_TUNE:-}" "$(command -v gpu-tune || true)" "$HERE/../../target/release/gpu-tune"; do
	[[ -n "$gt" && -x "$gt" ]] || continue
	json="$("$gt" status --json 2>/dev/null || true)"
	[[ -n "$json" ]] || continue
	settings="$(printf '%s' "$json" | python3 -c '
import json, sys
try:
    cards = json.load(sys.stdin)["cards"]
except Exception:
    sys.exit(0)
for c in cards:
    s = c["settings"]
    row = [c["pci"], s["power_cap_w"], s["uv_mv"], s["sclk_offset_mhz"],
           s["mclk_mhz"], s["fan_target_c"], c["profile"]]
    print("| " + " | ".join(str(x) for x in row) + " |")
' || true)"
	[[ -n "$settings" ]] && break
done

bench=""
if ((BENCH)); then
	command -v "$BENCH_BIN" >/dev/null 2>&1 ||
		die "$BENCH_BIN not found — set LLAMA_BENCH=/path/to/llama-bench"
	bench="$("$BENCH_BIN" -m "$MODEL" -p 512 -n 128 -r 3 "${dev_args[@]}" 2>/dev/null || true)"
fi

verdict=PASS
if ((mismatches > 0 || kerr > 0)); then verdict=FAIL; fi

block="$(cat <<EOF
### verify.sh — $stamp

corpus \`$corpus_sha\` · model \`$model_name\` · ${DEVICE:-default device} · $runs_done runs · ${elapsed}s

| card | power W | uv mV | sclk MHz | mclk MHz | fan °C | profile |
|---|---|---|---|---|---|---|
${settings:-| (gpu-tune not on PATH) | | | | | | |}

- perplexity: $((runs_done - mismatches))/$runs_done runs bit-identical ($baseline)
- compute mismatches: $mismatches
- amdgpu kernel errors during run: $kerr
- **verdict: $verdict**
EOF
)"

printf '\n%s\n' "$block"
if [[ -n "$OUT" ]]; then
	printf '\n%s\n' "$block" >>"$OUT"
	printf '\nappended to %s\n' "$OUT"
fi
if [[ -n "$bench" ]]; then
	printf '\n%s\n' "$bench"
fi

[[ "$verdict" == PASS ]]

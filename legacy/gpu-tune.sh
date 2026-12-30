#!/bin/bash
# gpu-tune — R9700 fleet power profiles (3x Navi 48)
# Usage: gpu-tune {min|min-<MHz>|eco|max|stock|status} [mclk_MHz]
#   min-<MHz>  = min profile + negative core clock offset, e.g. min-350
#   mclk_MHz   = optional VRAM max clock override (97-1500, default 1380)
set -u
CARDS=(0000:06:00.0 0000:0f:00.0 0000:12:00.0)
STOCK_MCLK=1259
DEFAULT_MCLK=1380
STOCK_FAN_TARGET=70
DEFAULT_FAN_TARGET=60

validate_mclk() {
  local m=$1
  [[ $m =~ ^[0-9]+$ ]] && (( m >= 97 && m <= 1500 )) || {
    echo "mclk must be 97-1500 MHz (got: $m)" >&2
    exit 1
  }
}

# Commit order matters on RDNA 4 SMU:
#   on -> high -> manual -> power1_cap -> pp_od_clk_voltage -> fan_target -> c -> auto
# Writing power1_cap after OD writes resets live MCLK back to stock (1258 MHz).
apply() { # $1=pci $2=uv_mv|reset $3=cap_uw $4=sclk_offset_mhz $5=mclk_mhz $6=fan_target_c
  local P=/sys/bus/pci/devices/$1
  local HW; HW=$(ls -d "$P"/hwmon/hwmon* | head -1)
  local FAN_TGT="$P/gpu_od/fan_ctrl/fan_target_temperature"
  local uv=$2 cap=$3 sclk=$4 mclk=$5 fan_tgt=$6

  echo on     > "$P/power/control"
  echo high   > "$P/power_dpm_force_performance_level"
  echo manual > "$P/power_dpm_force_performance_level"
  echo "$cap" > "$HW/power1_cap"

  if [ "$uv" = reset ]; then
    echo "r" > "$P/pp_od_clk_voltage"
    echo "c" > "$P/pp_od_clk_voltage"
    echo "r" > "$FAN_TGT"
    echo "c" > "$FAN_TGT"
    uv=0; sclk=0; mclk=$STOCK_MCLK; fan_tgt=$STOCK_FAN_TARGET
  else
    echo "vo $uv"     > "$P/pp_od_clk_voltage"
    echo "s $sclk"    > "$P/pp_od_clk_voltage"
    echo "m 1 $mclk"  > "$P/pp_od_clk_voltage"
    echo "c"          > "$P/pp_od_clk_voltage"
    echo "$fan_tgt"   > "$FAN_TGT"
    echo "c"          > "$FAN_TGT"
  fi
  echo auto > "$P/power_dpm_force_performance_level"

  local got_uv got_sclk got_mclk got_fan
  got_uv=$(awk '/^OD_VDDGFX_OFFSET:/{getline; gsub(/[^-0-9]/,"",$1); print $1; exit}' "$P/pp_od_clk_voltage")
  got_sclk=$(awk '/^OD_SCLK_OFFSET:/{getline; gsub(/[^-0-9]/,"",$1); print $1; exit}' "$P/pp_od_clk_voltage")
  got_mclk=$(awk '/^OD_MCLK:/{f=1;next} f && /^1:/{gsub(/[^0-9]/,"",$2); print $2; exit}' "$P/pp_od_clk_voltage")
  got_fan=$(awk '/^FAN_TARGET_TEMPERATURE:/{getline; gsub(/[^0-9]/,"",$1); print $1; exit}' "$FAN_TGT")

  [ "$got_uv"   = "$uv" ]      || { echo "$1: uv is ${got_uv}mV, wanted ${uv}mV" >&2; exit 1; }
  [ "$got_sclk" = "$sclk" ]    || { echo "$1: sclk offset is ${got_sclk}MHz, wanted ${sclk}MHz" >&2; exit 1; }
  [ "$got_mclk" = "$mclk" ]    || { echo "$1: OD mclk is ${got_mclk}MHz, wanted ${mclk}MHz" >&2; exit 1; }
  [ "$got_fan"  = "$fan_tgt" ] || { echo "$1: fan target is ${got_fan}°C, wanted ${fan_tgt}°C" >&2; exit 1; }
}

MCLK=${2:-$DEFAULT_MCLK}

case "${1:-}" in
  min)
    validate_mclk "$MCLK"
    for c in "${CARDS[@]}"; do apply "$c" -75 210000000 0 "$MCLK" "$DEFAULT_FAN_TARGET"; done ;;
  min-[0-9]*)
    off=${1#min-}
    [[ $off =~ ^[0-9]+$ ]] && (( off <= 500 )) || { echo "offset must be 0-500" >&2; exit 1; }
    validate_mclk "$MCLK"
    for c in "${CARDS[@]}"; do apply "$c" -75 210000000 "-$off" "$MCLK" "$DEFAULT_FAN_TARGET"; done ;;
  eco)
    validate_mclk "$MCLK"
    for c in "${CARDS[@]}"; do apply "$c" -75 250000000 0 "$MCLK" "$DEFAULT_FAN_TARGET"; done ;;
  max)
    validate_mclk "$MCLK"
    for c in "${CARDS[@]}"; do apply "$c" -75 315000000 0 "$MCLK" "$DEFAULT_FAN_TARGET"; done ;;
  stock)
    for c in "${CARDS[@]}"; do apply "$c" reset 300000000 0 "$STOCK_MCLK" "$STOCK_FAN_TARGET"; done ;;
  status)
    for c in "${CARDS[@]}"; do
      P=/sys/bus/pci/devices/$c
      HW=$(ls -d "$P"/hwmon/hwmon* | head -1)
      uv=$(awk '/^OD_VDDGFX_OFFSET:/{getline; print $1; exit}' "$P/pp_od_clk_voltage")
      sclk=$(awk '/^OD_SCLK_OFFSET:/{getline; print $1; exit}' "$P/pp_od_clk_voltage")
      od_mclk=$(awk '/^OD_MCLK:/{f=1;next} f && /^1:/{gsub(/[^0-9]/,"",$2); print $2; exit}' "$P/pp_od_clk_voltage")
      live_mclk=$(( $(cat "$HW/freq2_input") / 1000000 ))
      fan_pwm=$(( $(cat "$HW/pwm1") * 100 / 255 ))
      fan_tgt=$(awk '/^FAN_TARGET_TEMPERATURE:/{getline; gsub(/[^0-9]/,"",$1); print $1; exit}' "$P/gpu_od/fan_ctrl/fan_target_temperature")
      printf "%s  cap=%3dW  uv=%-6s  sclk=%-7s  mclk=%4d/%-4sMHz  fan=%2d%%/%s°C  perf=%-4s  now=%3dW  junc=%2d°C mem=%2d°C\n" "$c" \
        "$(( $(cat "$HW/power1_cap") / 1000000 ))" "$uv" "$sclk" \
        "$live_mclk" "$od_mclk" \
        "$fan_pwm" "$fan_tgt" \
        "$(cat "$P/power_dpm_force_performance_level")" \
        "$(( $(cat "$HW/power1_average") / 1000000 ))" \
        "$(( $(cat "$HW/temp2_input") / 1000 ))" \
        "$(( $(cat "$HW/temp3_input") / 1000 ))"
    done
    exit 0 ;;
  *) echo "usage: gpu-tune {min|min-<MHz>|eco|max|stock|status} [mclk_MHz]" >&2; exit 1 ;;
esac
echo "applied: $1${2:+ (mclk ${2}MHz)}"

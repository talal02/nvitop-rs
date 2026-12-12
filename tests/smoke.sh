#!/usr/bin/env bash
# End-to-end check without a GPU: builds the fake NVML in tests/mock (2 GPUs, the first with 2 MIG instances),
# points nvitop-rs at it and checks the screen, nvisel and the Prometheus exporter.
# usage: tests/smoke.sh [path/to/nvitop-rs]
set -euo pipefail
cd "$(dirname "$0")/.."
BIN=${1:-target/release/nvitop-rs}
BIN=$(realpath "$BIN")
TMP=$(mktemp -d); trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf "$TMP"' EXIT
gcc -shared -fPIC -o "$TMP/libnvidia-ml.so.1" tests/mock/mock_nvml.c -lm
sleep 300 & sleep 300 & sleep 300 &
export MOCK_PIDS=$(jobs -p | tr '\n' ',' | sed 's/,$//') MOCK_STATIC=1 LD_LIBRARY_PATH="$TMP"
fail() { echo "FAIL: $*"; exit 1; }
has() { grep -qF -- "$2" <<<"$1" || fail "missing '$2'"; }

out=$("$BIN" -1 --width 125)
has "$out" "A100-SXM4-40GB"
has "$out" "0:1      2g.10gb @ GI/CI: 5/0"      # MIG instance row
has "$out" "RTX A6000"
has "$out" "MBW:"                                # wide layout: second bar column
[ "$(grep -c "sleep 300" <<<"$out")" = 4 ] || fail "expected 4 process rows"
out=$("$BIN" -1 -p 1 --width 79 || true); has "$out" "No running processes found"

[ "$("$BIN" nvisel)" = "1" ] || fail "nvisel default"
[ "$("$BIN" nvisel -S -C 1)" = "MIG-00000003-aaaa-bbbb-cccc-000000000000" ] || fail "nvisel MIG fallback"
"$BIN" nvisel -c 3 -f 100GiB >/dev/null 2>&1 && fail "nvisel should exit non-zero when too few devices" || [ $? = 4 ]

"$BIN" exporter -H testhost -p 18765 --interval 0.5 >/dev/null 2>&1 &
for _ in $(seq 20); do sleep 0.3; m=$(curl -sf localhost:18765/metrics) && break; done
has "$m" 'nvitop_info{cuda_driver_version="12.4",device_count="2",driver_version="999.99",hostname="testhost"} 1.0'
has "$m" 'gpu_memory_used_MiB{devicename="NVIDIA RTX A6000",hostname="testhost",index="1"'
has "$m" 'index="0:1"'
has "$m" 'process_gpu_memory_MiB'
has "$m" 'gpu_nvlink_tx_throughput_MiBps{devicename="NVIDIA RTX A6000",hostname="testhost",index="1",link="0"'
# 100 + 200 MiB/s over the two links, within timer jitter
total=$(grep '^gpu_nvlink_total_tx_throughput_MiBps{.*index="1"' <<<"$m" | awk '{printf "%.0f", $NF}')
[ "$total" -ge 290 ] && [ "$total" -le 310 ] || fail "NVLink total $total"
# used memory excludes the driver's reserved 256 MiB (nvmlDeviceGetMemoryInfo_v2)
u=$(grep '^gpu_memory_used_MiB{.*index="1"' <<<"$m" | awk '{printf "%.0f", $NF}')
[ "$u" = 24576 ] || fail "used memory $u"
# unified memory: a device without its own memory reports the host's
out=$(MOCK_UNIFIED=1 "$BIN" -1 --width 79)
kb=$(awk '/MemTotal/ {print $2}' /proc/meminfo)
if [ "$kb" -lt $((20 * 1048576)) ]; then want=$(awk -v k="$kb" 'BEGIN {printf "%.0fMiB", k/1024}'); else want=$(awk -v k="$kb" 'BEGIN {printf "%.2fGiB", k/1048576}'); fi
has "$out" "/ $want"
echo "smoke: ok"

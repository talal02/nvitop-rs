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
echo "smoke: ok"

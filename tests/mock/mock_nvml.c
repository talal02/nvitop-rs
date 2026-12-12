// Fake NVML for testing nvitop-rs without matching hardware: 2 GPUs, the first with MIG enabled (2 MIG devices).
// MOCK_PIDS=pid1,pid2,pid3 names real processes to list as GPU processes (so the host side has something to show).
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include <time.h>
#ifdef _WIN32
#include <windows.h>
#define EXPORT __declspec(dllexport)
#else
#define EXPORT __attribute__((visibility("default")))
#endif
typedef void *dev;
enum { OK = 0, NOT_SUPPORTED = 3, INSUFFICIENT = 7 };
// handles: 1 = GPU0 (MIG enabled), 2 = GPU1, 3/4 = MIG devices of GPU0
#define ID(d) ((int)(size_t)(d))
#define IS_MIG(d) (ID(d) >= 3)
static double now(void) { return (double)time(NULL) + (double)(clock() % CLOCKS_PER_SEC) / CLOCKS_PER_SEC; }
static double wave(double period, double phase) { if (getenv("MOCK_STATIC")) return 0.5; return 0.5 + 0.5 * sin(now() / period + phase); }
static unsigned pids[8]; static int npids = -1;
static void load_pids(void) {
  if (npids >= 0) return;
  npids = 0; const char *e = getenv("MOCK_PIDS");
  while (e && *e && npids < 8) { pids[npids++] = (unsigned)strtoul(e, (char **)&e, 10); if (*e == ',') e++; }
}
EXPORT int nvmlInit_v2(void) { load_pids(); return OK; }
EXPORT int nvmlShutdown(void) { return OK; }
EXPORT int nvmlDeviceGetCount_v2(unsigned *n) { *n = 2; return OK; }
EXPORT int nvmlDeviceGetHandleByIndex_v2(unsigned i, dev *d) { if (i > 1) return 2; *d = (dev)(size_t)(i + 1); return OK; }
EXPORT int nvmlSystemGetDriverVersion(char *s, unsigned n) { snprintf(s, n, "999.99"); return OK; }
EXPORT int nvmlSystemGetCudaDriverVersion(int *v) { *v = 12040; return OK; }
EXPORT int nvmlDeviceGetName(dev d, char *s, unsigned n) {
  const char *names[] = {"", "NVIDIA A100-SXM4-40GB", "NVIDIA RTX A6000", "NVIDIA A100-SXM4-40GB MIG 3g.20gb", "NVIDIA A100-SXM4-40GB MIG 2g.10gb"};
  snprintf(s, n, "%s", names[ID(d)]); return OK; }
typedef struct { char legacy[16]; unsigned dom, bus, dev, id, sub; char bus_id[32]; } pci_t;
EXPORT int nvmlDeviceGetPciInfo_v3(dev d, pci_t *p) { memset(p, 0, sizeof *p); snprintf(p->bus_id, 32, "00000000:%02X:00.0", 0x10 * ID(d)); return OK; }
typedef struct { unsigned long long total, free, used; } mem_t;
EXPORT int nvmlDeviceGetMemoryInfo(dev d, mem_t *m) {
  unsigned long long G = 1ULL << 30; unsigned long long tot[] = {0, 40 * G, 48 * G, 20 * G, 10 * G};
  if (getenv("MOCK_UNIFIED") && ID(d) == 2) return NOT_SUPPORTED; // GPU 1 then has no memory of its own
  m->total = tot[ID(d)]; m->used = (unsigned long long)(m->total * (0.2 + 0.6 * wave(5 + ID(d), ID(d)))); m->free = m->total - m->used;
  m->used += 256ULL << 20; return OK; } // like a real v1, "used" includes what the driver reserves
typedef struct { unsigned gpu, memory; } rates_t;
EXPORT int nvmlDeviceGetUtilizationRates(dev d, rates_t *r) { if (IS_MIG(d)) return NOT_SUPPORTED;
  r->gpu = (unsigned)(100 * wave(3, ID(d))); r->memory = (unsigned)(60 * wave(4, ID(d))); return OK; }
EXPORT int nvmlDeviceGetClockInfo(dev d, unsigned t, unsigned *mhz) { if (IS_MIG(d)) return NOT_SUPPORTED; unsigned v[] = {1410, 1410, 1215, 1275}; *mhz = v[t & 3]; return OK; }
EXPORT int nvmlDeviceGetFanSpeed(dev d, unsigned *v) { if (ID(d) == 1 || IS_MIG(d)) return NOT_SUPPORTED; *v = 30 + (unsigned)(40 * wave(9, 0)); return OK; }
EXPORT int nvmlDeviceGetTemperature(dev d, unsigned s, unsigned *v) { if (IS_MIG(d)) return NOT_SUPPORTED; *v = 40 + (unsigned)(30 * wave(7, ID(d))); return OK; }
EXPORT int nvmlDeviceGetPowerUsage(dev d, unsigned *mw) { if (IS_MIG(d)) return NOT_SUPPORTED; *mw = 60000 + (unsigned)(200000 * wave(6, ID(d))); return OK; }
EXPORT int nvmlDeviceGetPowerManagementLimit(dev d, unsigned *mw) { if (IS_MIG(d)) return NOT_SUPPORTED; *mw = ID(d) == 1 ? 400000 : 300000; return OK; }
EXPORT int nvmlDeviceGetDisplayActive(dev d, unsigned *v) { *v = 0; return OK; }
EXPORT int nvmlDeviceGetPersistenceMode(dev d, unsigned *v) { *v = 1; return OK; }
EXPORT int nvmlDeviceGetPerformanceState(dev d, unsigned *v) { if (IS_MIG(d)) return NOT_SUPPORTED; *v = 0; return OK; }
EXPORT int nvmlDeviceGetTotalEccErrors(dev d, unsigned t, unsigned c, unsigned long long *v) { if (IS_MIG(d)) return NOT_SUPPORTED; *v = 0; return OK; }
EXPORT int nvmlDeviceGetComputeMode(dev d, unsigned *v) { *v = 0; return OK; }
typedef struct { unsigned pid; unsigned long long used; unsigned gi, ci; } proc_t;
static int fill(dev d, unsigned *n, proc_t *p, int graphics) {
  int idx[4], k = 0;
  if (graphics) { *n = 0; return OK; }
  if (ID(d) == 3 && npids > 0) idx[k++] = 0;
  if (ID(d) == 4 && npids > 1) idx[k++] = 1;
  if (ID(d) == 2) { if (npids > 0) idx[k++] = 0; if (npids > 2) idx[k++] = 2; }
  if (ID(d) == 1) k = 0;  // MIG-enabled parent lists nothing itself
  if (*n < (unsigned)k) { *n = k; return INSUFFICIENT; }
  for (int i = 0; i < k; i++) { p[i].pid = pids[idx[i]]; p[i].used = (unsigned long long)(300 + 200 * i + 100 * wave(5, i)) << 20; p[i].gi = p[i].ci = 0; }
  *n = k; return OK; }
EXPORT int nvmlDeviceGetComputeRunningProcesses_v3(dev d, unsigned *n, proc_t *p) { return fill(d, n, p, 0); }
EXPORT int nvmlDeviceGetGraphicsRunningProcesses_v3(dev d, unsigned *n, proc_t *p) { return fill(d, n, p, 1); }
typedef struct { unsigned pid; unsigned long long ts; unsigned sm, mem, enc, dec; } sample_t;
EXPORT int nvmlDeviceGetProcessUtilization(dev d, sample_t *s, unsigned *n, unsigned long long since) {
  if (IS_MIG(d)) return NOT_SUPPORTED;
  unsigned cnt = ID(d) == 2 ? (npids > 2 ? 2 : npids > 0 ? 1 : 0) : 0;
  if (!s) { *n = cnt; return INSUFFICIENT; }
  for (unsigned i = 0; i < cnt && i < *n; i++) { s[i].pid = pids[i == 0 ? 0 : 2]; s[i].ts = since + 1 + i; s[i].sm = (unsigned)(90 * wave(3, i)); s[i].mem = (unsigned)(40 * wave(4, i)); s[i].enc = 5; s[i].dec = 7; }
  *n = cnt; return OK; }
EXPORT int nvmlDeviceGetUUID(dev d, char *s, unsigned n) {
  if (IS_MIG(d)) snprintf(s, n, "MIG-0000000%d-aaaa-bbbb-cccc-000000000000", ID(d)); else snprintf(s, n, "GPU-0000000%d-1111-2222-3333-444444444444", ID(d)); return OK; }
EXPORT int nvmlDeviceGetEncoderUtilization(dev d, unsigned *v, unsigned *p) { if (IS_MIG(d)) return NOT_SUPPORTED; *v = 5; *p = 1000; return OK; }
EXPORT int nvmlDeviceGetDecoderUtilization(dev d, unsigned *v, unsigned *p) { if (IS_MIG(d)) return NOT_SUPPORTED; *v = 7; *p = 1000; return OK; }
EXPORT int nvmlDeviceGetPcieThroughput(dev d, unsigned c, unsigned *v) { if (IS_MIG(d)) return NOT_SUPPORTED; *v = c ? 2048 : 1024; return OK; }
EXPORT int nvmlDeviceGetMigMode(dev d, unsigned *cur, unsigned *pend) { if (ID(d) != 1) return NOT_SUPPORTED; *cur = *pend = 1; return OK; }
EXPORT int nvmlDeviceGetMaxMigDeviceCount(dev d, unsigned *n) { *n = ID(d) == 1 ? 7 : 0; return OK; }
EXPORT int nvmlDeviceGetMigDeviceHandleByIndex(dev d, unsigned i, dev *m) { if (ID(d) != 1 || i > 1) return 6; *m = (dev)(size_t)(3 + i); return OK; }
EXPORT int nvmlDeviceGetGpuInstanceId(dev d, unsigned *v) { *v = ID(d) == 3 ? 1 : 5; return OK; }
EXPORT int nvmlDeviceGetComputeInstanceId(dev d, unsigned *v) { *v = 0; return OK; }
typedef struct { unsigned long long total, free, used; } bar_t;
EXPORT int nvmlDeviceGetBAR1MemoryInfo(dev d, bar_t *b) { b->total = 64ULL << 20; b->used = 4ULL << 20; b->free = 60ULL << 20; return OK; }
// extra entry points used by upstream nvitop / nvidia-ml-py
EXPORT int nvmlInitWithFlags(unsigned f) { return nvmlInit_v2(); }
EXPORT int nvmlInit(void) { return nvmlInit_v2(); }
EXPORT int nvmlDeviceGetCount(unsigned *n) { return nvmlDeviceGetCount_v2(n); }
EXPORT int nvmlDeviceGetHandleByIndex(unsigned i, dev *d) { return nvmlDeviceGetHandleByIndex_v2(i, d); }
EXPORT int nvmlDeviceGetPciInfo(dev d, pci_t *p) { return nvmlDeviceGetPciInfo_v3(d, p); }
EXPORT int nvmlDeviceGetPciInfo_v2(dev d, pci_t *p) { return nvmlDeviceGetPciInfo_v3(d, p); }
EXPORT int nvmlDeviceGetComputeRunningProcesses_v2(dev d, unsigned *n, proc_t *p) { return fill(d, n, p, 0); }
EXPORT int nvmlDeviceGetGraphicsRunningProcesses_v2(dev d, unsigned *n, proc_t *p) { return fill(d, n, p, 1); }
typedef struct { unsigned version; unsigned long long total, reserved, free, used; } mem2_t;
EXPORT int nvmlDeviceGetMemoryInfo_v2(dev d, mem2_t *m) { mem_t t; int e = nvmlDeviceGetMemoryInfo(d, &t); if (e) return e;
  m->reserved = 256ULL << 20; m->total = t.total; m->free = t.free; m->used = t.used - m->reserved; return OK; }
// GPU 1 has two NVLinks whose counters grow at 100 MiB/s and 200 MiB/s (receive: twice that)
typedef struct { unsigned field, scope; long long timestamp, latency; unsigned type, ret; unsigned long long value; } fv_t;
EXPORT int nvmlDeviceGetFieldValues(dev d, int n, fv_t *v) {
  for (int i = 0; i < n; i++) {
    v[i].timestamp = (long long)(now() * 1e6); v[i].ret = OK;
    if (ID(d) != 2) v[i].ret = NOT_SUPPORTED;
    else if (v[i].field == 91) { v[i].type = 1; v[i].value = 2; }
    else if (v[i].field == 138 || v[i].field == 139) { v[i].type = 3; v[i].value = (unsigned long long)(v[i].timestamp * 1e-6 * 102400 * (v[i].scope + 1) * (v[i].field - 137)); }
    else v[i].ret = NOT_SUPPORTED;
  }
  return OK; }
typedef struct { unsigned version; unsigned sensor; int temp; } temp_t;
EXPORT int nvmlDeviceGetTemperatureV(dev d, temp_t *t) { if (IS_MIG(d)) return NOT_SUPPORTED; t->temp = 40 + (int)(30 * wave(7, ID(d))); return OK; }

//! Minimal NVML binding, loaded at runtime from the driver (no SDK needed at build or install time).
use std::ffi::{c_char, c_int, c_uint, c_ulonglong, c_void, CStr};

/// Just enough dlopen/dlsym to load the driver library (replaces the `libloading` crate). The library is never unloaded.
mod dl {
    use std::ffi::{c_char, c_void};
    use std::ops::Deref;

    #[cfg(windows)]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryA(name: *const c_char) -> *mut c_void;
        fn GetProcAddress(lib: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    #[cfg(not(windows))]
    #[cfg_attr(target_os = "linux", link(name = "dl"))]
    unsafe extern "C" {
        fn dlopen(name: *const c_char, flags: i32) -> *mut c_void;
        fn dlsym(lib: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    pub struct Library(*mut c_void);
    // A module handle is a plain id; it is only read after creation.
    unsafe impl Send for Library {}
    unsafe impl Sync for Library {}
    /// A looked-up function pointer; derefs to `T` like libloading's `Symbol`.
    pub struct Sym<T>(T);
    impl<T> Deref for Sym<T> {
        type Target = T;
        fn deref(&self) -> &T {
            &self.0
        }
    }

    impl Library {
        pub unsafe fn new(name: &str) -> Result<Self, String> {
            let c = format!("{name}\0");
            #[cfg(windows)]
            let h = unsafe { LoadLibraryA(c.as_ptr().cast()) };
            #[cfg(not(windows))]
            let h = unsafe { dlopen(c.as_ptr().cast(), 2) }; // RTLD_NOW
            if h.is_null() { Err(format!("cannot load {name}")) } else { Ok(Library(h)) }
        }

        /// `name` must be NUL-terminated and `T` a function-pointer type.
        pub unsafe fn get<T: Copy>(&self, name: &[u8]) -> Result<Sym<T>, String> {
            #[cfg(windows)]
            let p = unsafe { GetProcAddress(self.0, name.as_ptr().cast()) };
            #[cfg(not(windows))]
            let p = unsafe { dlsym(self.0, name.as_ptr().cast()) };
            if p.is_null() {
                return Err(format!("missing symbol {}", String::from_utf8_lossy(&name[..name.len() - 1])));
            }
            Ok(Sym(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) }))
        }
    }
}
use dl::Library;

/// Opaque NVML device handle (thread-safe: NVML serialises calls internally).
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Dev(*mut c_void);
unsafe impl Send for Dev {}
unsafe impl Sync for Dev {}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct Mem {
    pub total: u64,
    pub free: u64,
    pub used: u64,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct Rates {
    pub gpu: c_uint,
    pub memory: c_uint,
}
#[repr(C)]
pub struct Pci {
    legacy: [c_char; 16],
    _ids: [c_uint; 5],
    bus_id: [c_char; 32],
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct ProcInfo {
    pub pid: c_uint,
    pub used: c_ulonglong, // u64::MAX == NVML_VALUE_NOT_AVAILABLE (always on WDDM)
    gi: c_uint,
    ci: c_uint,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct Sample {
    pub pid: c_uint,
    pub ts: c_ulonglong,
    pub sm: c_uint,
    pub mem: c_uint,
    pub enc: c_uint,
    pub dec: c_uint,
}

/// `nvmlMemory_v2_t`: unlike v1, `used` does not include the driver's `reserved` part.
#[repr(C)]
pub struct MemV2 {
    version: c_uint,
    total: u64,
    reserved: u64,
    free: u64,
    used: u64,
}

/// `nvmlFieldValue_t`; `value` is a union, read here as its widest (64-bit) member.
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct FieldValue {
    field: c_uint,
    scope: c_uint,
    timestamp: i64,
    latency: i64,
    value_type: c_uint,
    ret: c_uint,
    value: u64,
}
const FI_NVLINK_LINK_COUNT: c_uint = 91;
const FI_NVLINK_DATA_TX: c_uint = 138; // KiB since boot; scope = link
const FI_NVLINK_DATA_RX: c_uint = 139;

type F<A> = unsafe extern "C" fn(Dev, A) -> c_int;
type ProcFn = unsafe extern "C" fn(Dev, *mut c_uint, *mut ProcInfo) -> c_int;

pub struct Nvml {
    _lib: Library,
    shutdown: unsafe extern "C" fn() -> c_int,
    count: unsafe extern "C" fn(*mut c_uint) -> c_int,
    by_index: unsafe extern "C" fn(c_uint, *mut Dev) -> c_int,
    driver_version: unsafe extern "C" fn(*mut c_char, c_uint) -> c_int,
    cuda_version: unsafe extern "C" fn(*mut c_int) -> c_int,
    name: unsafe extern "C" fn(Dev, *mut c_char, c_uint) -> c_int,
    pci: F<*mut Pci>,
    mem: F<*mut Mem>,
    mem_v2: Option<F<*mut MemV2>>,
    rates: F<*mut Rates>,
    clock: unsafe extern "C" fn(Dev, c_uint, *mut c_uint) -> c_int,
    fan: F<*mut c_uint>,
    temp: unsafe extern "C" fn(Dev, c_uint, *mut c_uint) -> c_int,
    power: F<*mut c_uint>,
    power_limit: F<*mut c_uint>,
    display: F<*mut c_uint>,
    persistence: F<*mut c_uint>,
    driver_model: Option<unsafe extern "C" fn(Dev, *mut c_uint, *mut c_uint) -> c_int>,
    pstate: F<*mut c_uint>,
    ecc: unsafe extern "C" fn(Dev, c_uint, c_uint, *mut c_ulonglong) -> c_int,
    compute_mode: F<*mut c_uint>,
    compute_procs: ProcFn,
    graphics_procs: ProcFn,
    proc_util: unsafe extern "C" fn(Dev, *mut Sample, *mut c_uint, c_ulonglong) -> c_int,
    // Optional: absent on old drivers or unsupported hardware, the matching getters then return None.
    uuid: Option<unsafe extern "C" fn(Dev, *mut c_char, c_uint) -> c_int>,
    encoder: Option<unsafe extern "C" fn(Dev, *mut c_uint, *mut c_uint) -> c_int>,
    decoder: Option<unsafe extern "C" fn(Dev, *mut c_uint, *mut c_uint) -> c_int>,
    pcie: Option<unsafe extern "C" fn(Dev, c_uint, *mut c_uint) -> c_int>,
    mig_mode: Option<unsafe extern "C" fn(Dev, *mut c_uint, *mut c_uint) -> c_int>,
    mig_max: Option<F<*mut c_uint>>,
    mig_by_index: Option<unsafe extern "C" fn(Dev, c_uint, *mut Dev) -> c_int>,
    gi_id: Option<F<*mut c_uint>>,
    ci_id: Option<F<*mut c_uint>>,
    bar1: Option<F<*mut Bar1>>,
    field_values: Option<unsafe extern "C" fn(Dev, c_int, *mut FieldValue) -> c_int>,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct Bar1 {
    pub total: u64,
    pub free: u64,
    pub used: u64,
}

fn cstr(b: &[c_char]) -> String {
    unsafe { CStr::from_ptr(b.as_ptr()) }.to_string_lossy().into_owned()
}

fn get<T: Default>(f: impl FnOnce(*mut T) -> c_int) -> Option<T> {
    let mut v = T::default();
    (f(&mut v) == 0).then_some(v)
}

impl Nvml {
    pub fn init() -> Result<Self, String> {
        let names: &[&str] = if cfg!(windows) {
            &["nvml.dll", "C:\\Program Files\\NVIDIA Corporation\\NVSMI\\nvml.dll"]
        } else {
            &["libnvidia-ml.so.1"]
        };
        let lib = names
            .iter()
            .find_map(|n| unsafe { Library::new(*n) }.ok())
            .ok_or("NVML shared library not found (is the NVIDIA driver installed?)")?;
        unsafe {
            macro_rules! s { ($n:literal) => { *lib.get($n).map_err(|e| e.to_string())? }; }
            macro_rules! o { ($n:literal) => { lib.get($n).ok().map(|f| *f) }; }
            let init: unsafe extern "C" fn() -> c_int = s!(b"nvmlInit_v2\0");
            let me = Nvml {
                shutdown: s!(b"nvmlShutdown\0"),
                count: s!(b"nvmlDeviceGetCount_v2\0"),
                by_index: s!(b"nvmlDeviceGetHandleByIndex_v2\0"),
                driver_version: s!(b"nvmlSystemGetDriverVersion\0"),
                cuda_version: s!(b"nvmlSystemGetCudaDriverVersion\0"),
                name: s!(b"nvmlDeviceGetName\0"),
                pci: s!(b"nvmlDeviceGetPciInfo_v3\0"),
                mem: s!(b"nvmlDeviceGetMemoryInfo\0"),
                mem_v2: o!(b"nvmlDeviceGetMemoryInfo_v2\0"),
                rates: s!(b"nvmlDeviceGetUtilizationRates\0"),
                clock: s!(b"nvmlDeviceGetClockInfo\0"),
                fan: s!(b"nvmlDeviceGetFanSpeed\0"),
                temp: s!(b"nvmlDeviceGetTemperature\0"),
                power: s!(b"nvmlDeviceGetPowerUsage\0"),
                power_limit: s!(b"nvmlDeviceGetPowerManagementLimit\0"),
                display: s!(b"nvmlDeviceGetDisplayActive\0"),
                persistence: s!(b"nvmlDeviceGetPersistenceMode\0"),
                driver_model: lib
                    .get(b"nvmlDeviceGetDriverModel_v2\0")
                    .or_else(|_| lib.get(b"nvmlDeviceGetDriverModel\0"))
                    .ok()
                    .map(|f| *f),
                pstate: s!(b"nvmlDeviceGetPerformanceState\0"),
                ecc: s!(b"nvmlDeviceGetTotalEccErrors\0"),
                compute_mode: s!(b"nvmlDeviceGetComputeMode\0"),
                compute_procs: *lib
                    .get(b"nvmlDeviceGetComputeRunningProcesses_v3\0")
                    .or_else(|_| lib.get(b"nvmlDeviceGetComputeRunningProcesses_v2\0"))
                    .map_err(|e| e.to_string())?,
                graphics_procs: *lib
                    .get(b"nvmlDeviceGetGraphicsRunningProcesses_v3\0")
                    .or_else(|_| lib.get(b"nvmlDeviceGetGraphicsRunningProcesses_v2\0"))
                    .map_err(|e| e.to_string())?,
                proc_util: s!(b"nvmlDeviceGetProcessUtilization\0"),
                uuid: o!(b"nvmlDeviceGetUUID\0"),
                encoder: o!(b"nvmlDeviceGetEncoderUtilization\0"),
                decoder: o!(b"nvmlDeviceGetDecoderUtilization\0"),
                pcie: o!(b"nvmlDeviceGetPcieThroughput\0"),
                mig_mode: o!(b"nvmlDeviceGetMigMode\0"),
                mig_max: o!(b"nvmlDeviceGetMaxMigDeviceCount\0"),
                mig_by_index: o!(b"nvmlDeviceGetMigDeviceHandleByIndex\0"),
                gi_id: o!(b"nvmlDeviceGetGpuInstanceId\0"),
                ci_id: o!(b"nvmlDeviceGetComputeInstanceId\0"),
                bar1: o!(b"nvmlDeviceGetBAR1MemoryInfo\0"),
                field_values: o!(b"nvmlDeviceGetFieldValues\0"),
                _lib: lib,
            };
            match init() {
                0 => Ok(me),
                e => Err(format!("nvmlInit failed (error {e})")),
            }
        }
    }

    pub fn device_count(&self) -> u32 {
        get(|p| unsafe { (self.count)(p) }).unwrap_or(0)
    }
    pub fn device(&self, i: u32) -> Option<Dev> {
        let mut d = Dev(std::ptr::null_mut());
        (unsafe { (self.by_index)(i, &mut d) } == 0).then_some(d)
    }
    pub fn driver_version(&self) -> Option<String> {
        let mut b = [0 as c_char; 96];
        (unsafe { (self.driver_version)(b.as_mut_ptr(), 96) } == 0).then(|| cstr(&b))
    }
    pub fn cuda_version(&self) -> Option<String> {
        get::<c_int>(|p| unsafe { (self.cuda_version)(p) }).map(|v| format!("{}.{}", v / 1000, (v % 1000) / 10))
    }
    pub fn name(&self, d: Dev) -> Option<String> {
        let mut b = [0 as c_char; 96];
        (unsafe { (self.name)(d, b.as_mut_ptr(), 96) } == 0).then(|| cstr(&b))
    }
    pub fn bus_id(&self, d: Dev) -> Option<String> {
        let mut p = Pci { legacy: [0; 16], _ids: [0; 5], bus_id: [0; 32] };
        let _ = &p.legacy;
        (unsafe { (self.pci)(d, &mut p) } == 0).then(|| cstr(&p.bus_id))
    }
    /// `total == 0` means NVML has no GPU memory to report (unified-memory devices such as DGX Spark).
    pub fn memory(&self, d: Dev) -> Option<Mem> {
        if let Some(f) = self.mem_v2 {
            let version = std::mem::size_of::<MemV2>() as c_uint | (2 << 24);
            let mut m = MemV2 { version, total: 0, reserved: 0, free: 0, used: 0 };
            if unsafe { f(d, &mut m) } == 0 {
                return Some(Mem { total: m.total, free: m.free, used: m.used });
            }
        }
        let mut m = Mem::default();
        match unsafe { (self.mem)(d, &mut m) } {
            0 => Some(m),
            3 => Some(Mem::default()), // NVML_ERROR_NOT_SUPPORTED
            _ => None,
        }
    }
    pub fn rates(&self, d: Dev) -> Option<Rates> {
        get(|p| unsafe { (self.rates)(d, p) })
    }
    /// kind: 1 = SM, 2 = memory
    pub fn clock(&self, d: Dev, kind: u32) -> Option<u32> {
        get(|p| unsafe { (self.clock)(d, kind, p) })
    }
    pub fn fan(&self, d: Dev) -> Option<u32> {
        get(|p| unsafe { (self.fan)(d, p) })
    }
    pub fn temp(&self, d: Dev) -> Option<u32> {
        get(|p| unsafe { (self.temp)(d, 0, p) })
    }
    pub fn power(&self, d: Dev) -> Option<u32> {
        get(|p| unsafe { (self.power)(d, p) })
    }
    pub fn power_limit(&self, d: Dev) -> Option<u32> {
        get(|p| unsafe { (self.power_limit)(d, p) })
    }
    pub fn display_active(&self, d: Dev) -> Option<u32> {
        get(|p| unsafe { (self.display)(d, p) })
    }
    pub fn persistence(&self, d: Dev) -> Option<u32> {
        get(|p| unsafe { (self.persistence)(d, p) })
    }
    pub fn driver_model(&self, d: Dev) -> Option<u32> {
        let f = self.driver_model?;
        let (mut cur, mut pend) = (0, 0);
        (unsafe { f(d, &mut cur, &mut pend) } == 0).then_some(cur)
    }
    pub fn pstate(&self, d: Dev) -> Option<u32> {
        get(|p| unsafe { (self.pstate)(d, p) })
    }
    pub fn ecc_uncorrected_volatile(&self, d: Dev) -> Option<u64> {
        get(|p| unsafe { (self.ecc)(d, 1, 0, p) })
    }
    pub fn compute_mode(&self, d: Dev) -> Option<u32> {
        get(|p| unsafe { (self.compute_mode)(d, p) })
    }

    pub fn uuid(&self, d: Dev) -> Option<String> {
        let mut b = [0 as c_char; 96];
        (unsafe { self.uuid?(d, b.as_mut_ptr(), 96) } == 0).then(|| cstr(&b))
    }
    /// Encoder / decoder utilisation in percent.
    pub fn encoder_util(&self, d: Dev) -> Option<u32> {
        let (mut v, mut period) = (0, 0);
        (unsafe { self.encoder?(d, &mut v, &mut period) } == 0).then_some(v)
    }
    pub fn decoder_util(&self, d: Dev) -> Option<u32> {
        let (mut v, mut period) = (0, 0);
        (unsafe { self.decoder?(d, &mut v, &mut period) } == 0).then_some(v)
    }
    /// PCIe throughput in KB/s over a 20 ms window; `rx` picks the direction.
    pub fn pcie_throughput(&self, d: Dev, rx: bool) -> Option<u32> {
        let mut v = 0;
        (unsafe { self.pcie?(d, rx as c_uint, &mut v) } == 0).then_some(v)
    }
    /// `(value, timestamp in us)` per `(field, scope)`, `None` where the driver reports an error.
    fn field_values(&self, d: Dev, fields: &[(c_uint, c_uint)]) -> Vec<Option<(u64, i64)>> {
        let Some(f) = self.field_values else { return Vec::new() };
        // one spare entry: some drivers write past the count on NVLink queries (nvitop 1.7.2 guards the same way)
        let mut buf = vec![FieldValue { ret: 2, ..Default::default() }; fields.len() + 1];
        for (v, &(field, scope)) in buf.iter_mut().zip(fields) {
            (v.field, v.scope) = (field, scope);
        }
        if unsafe { f(d, fields.len() as c_int, buf.as_mut_ptr()) } != 0 {
            return Vec::new();
        }
        buf[..fields.len()]
            .iter()
            .map(|v| (v.ret == 0).then(|| (if v.value_type == 1 { v.value & 0xffff_ffff } else { v.value }, v.timestamp)))
            .collect()
    }
    pub fn nvlink_count(&self, d: Dev) -> u32 {
        self.field_values(d, &[(FI_NVLINK_LINK_COUNT, 0)]).first().copied().flatten().map_or(0, |v| (v.0 as u32).min(64))
    }
    /// Data counters: all links' TX, then all links' RX.
    pub fn nvlink_counters(&self, d: Dev, links: u32) -> Vec<Option<(u64, i64)>> {
        let fields: Vec<_> = (0..links).map(|i| (FI_NVLINK_DATA_TX, i)).chain((0..links).map(|i| (FI_NVLINK_DATA_RX, i))).collect();
        if fields.is_empty() { Vec::new() } else { self.field_values(d, &fields) }
    }
    pub fn bar1(&self, d: Dev) -> Option<Bar1> {
        let mut b = Bar1::default();
        (unsafe { self.bar1?(d, &mut b) } == 0).then_some(b)
    }
    /// `Some(true)` when MIG mode is currently enabled, `None` when the device has no MIG support.
    pub fn mig_enabled(&self, d: Dev) -> Option<bool> {
        let (mut cur, mut pend) = (0, 0);
        (unsafe { self.mig_mode?(d, &mut cur, &mut pend) } == 0).then_some(cur == 1)
    }
    /// MIG child devices of a MIG-enabled physical device.
    pub fn mig_devices(&self, d: Dev) -> Vec<Dev> {
        let (Some(max), Some(by_index)) = (self.mig_max, self.mig_by_index) else { return Vec::new() };
        let mut n = 0;
        if unsafe { max(d, &mut n) } != 0 {
            return Vec::new();
        }
        (0..n)
            .filter_map(|i| {
                let mut m = Dev(std::ptr::null_mut());
                (unsafe { by_index(d, i, &mut m) } == 0).then_some(m)
            })
            .collect()
    }
    /// (GPU instance id, compute instance id) of a MIG device handle.
    pub fn mig_ids(&self, d: Dev) -> Option<(u32, u32)> {
        let (mut gi, mut ci) = (0, 0);
        let ok = unsafe { self.gi_id?(d, &mut gi) == 0 && self.ci_id?(d, &mut ci) == 0 };
        ok.then_some((gi, ci))
    }

    fn procs(&self, f: ProcFn, d: Dev) -> Vec<ProcInfo> {
        let mut n = 32usize;
        loop {
            let mut buf = vec![ProcInfo::default(); n];
            let mut cnt = n as c_uint;
            match unsafe { f(d, &mut cnt, buf.as_mut_ptr()) } {
                0 => {
                    buf.truncate(cnt as usize);
                    return buf;
                }
                7 if cnt as usize > n => n = cnt as usize + 8, // INSUFFICIENT_SIZE: cnt holds the needed size
                _ => return Vec::new(),
            }
        }
    }
    pub fn compute_procs(&self, d: Dev) -> Vec<ProcInfo> {
        self.procs(self.compute_procs, d)
    }
    pub fn graphics_procs(&self, d: Dev) -> Vec<ProcInfo> {
        self.procs(self.graphics_procs, d)
    }
    pub fn proc_util(&self, d: Dev, since_us: u64) -> Vec<Sample> {
        let mut cnt: c_uint = 0;
        unsafe { (self.proc_util)(d, std::ptr::null_mut(), &mut cnt, since_us) };
        if cnt == 0 {
            return Vec::new();
        }
        let mut buf = vec![Sample::default(); cnt as usize + 8];
        cnt = buf.len() as c_uint;
        if unsafe { (self.proc_util)(d, buf.as_mut_ptr(), &mut cnt, since_us) } != 0 {
            return Vec::new();
        }
        buf.truncate(cnt as usize);
        buf
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe { (self.shutdown)() };
    }
}

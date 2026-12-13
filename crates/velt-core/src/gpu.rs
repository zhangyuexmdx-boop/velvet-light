//! GPU and NPU adapter, engine, memory, and vendor sensor telemetry.

use std::collections::HashMap;
use std::ffi::c_void;

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory1,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW, LoadLibraryW,
};
use windows::core::{GUID, HRESULT, PCWSTR, s, w};

use crate::{GpuAdapterSample, GpuProcessEngine, NpuAdapterSample, decode_utf16_nul};

const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const PDH_MORE_DATA: u32 = 0x8000_07D2;
const PDH_CSTATUS_VALID_DATA: u32 = 0x0000_0000;
const PDH_CSTATUS_NEW_DATA: u32 = 0x0000_0001;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PciAddress {
    pub bus: u32,
    pub device: u32,
    pub function: u32,
}

impl PciAddress {
    fn is_trusted(self) -> bool {
        self.bus != 0 || self.device != 0 || self.function != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GpuAdapterInfo {
    pub name: String,
    pub vendor_id: u32,
    pub dedicated_vram_bytes: u64,
    pub luid_high: u32,
    pub luid_low: u32,
    pub pci_addr: Option<PciAddress>,
    pub alias_luids: Vec<(u32, u32)>,
}

impl GpuAdapterInfo {
    pub fn luid_u64(&self) -> u64 {
        ((self.luid_high as u64) << 32) | (self.luid_low as u64)
    }

    pub fn matches_luid(&self, high: u32, low: u32) -> bool {
        (self.luid_high == high && self.luid_low == low) || self.alias_luids.contains(&(high, low))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GpuEngineInstance<'a> {
    pub pid: u32,
    pub luid_high: u32,
    pub luid_low: u32,
    pub phys: u32,
    pub eng: u32,
    pub engtype: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GpuMemoryInstance {
    pub luid_high: u32,
    pub luid_low: u32,
    pub phys: u32,
}

#[derive(Debug, Default)]
pub(crate) struct GpuSample {
    pub utilization_percent: f32,
    pub dedicated_vram_used_bytes: u64,
    pub shared_vram_used_bytes: u64,
    pub adapters: Vec<GpuAdapterSample>,
    pub npus: Vec<NpuAdapterSample>,
    pub per_pid: HashMap<u32, f32>,
    pub process_engines: Vec<GpuProcessEngine>,
    pub per_pid_dedicated: HashMap<u32, u64>,
    pub per_pid_shared: HashMap<u32, u64>,
}

type ProcessEngineTotals = HashMap<(u32, u64, u32, u32), f64>;

fn accumulate_process_engine(
    totals: &mut ProcessEngineTotals,
    gpus: &[GpuAdapterInfo],
    instance: &GpuEngineInstance<'_>,
    value: f64,
) {
    if !value.is_finite() || value <= 0.0 {
        return;
    }
    if let Some(canonical) = gpus
        .iter()
        .find(|g| g.matches_luid(instance.luid_high, instance.luid_low))
    {
        *totals
            .entry((
                instance.pid,
                canonical.luid_u64(),
                instance.phys,
                instance.eng,
            ))
            .or_default() += value;
    }
}

fn finish_process_engines(
    totals: ProcessEngineTotals,
) -> (HashMap<u32, f32>, Vec<GpuProcessEngine>) {
    let mut per_pid = HashMap::<u32, f32>::new();
    let mut engines = Vec::with_capacity(totals.len());
    for ((pid, luid, physical, engine), value) in totals {
        let utilization_percent = value.clamp(0.0, 100.0) as f32;
        let pct = per_pid.entry(pid).or_default();
        *pct = pct.max(utilization_percent);
        engines.push(GpuProcessEngine {
            pid,
            luid,
            physical,
            engine,
            utilization_percent,
        });
    }
    (per_pid, engines)
}

/// Returns `true` if the adapter description identifies a Neural Processing Unit (NPU).
pub(crate) fn is_npu_adapter_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("npu")
        || lower.contains("ai boost")
        || lower.contains("xdna")
        || lower.contains("hexagon")
        || lower.contains("ipu")
        || lower.contains("neural")
        || lower.contains("movidius")
}

/// Separates NPU devices out of the DXGI GPU list so NPUs are never duplicated on the GPU page.
pub(crate) fn split_gpu_and_npu_adapters(
    dxgi_adapters: Vec<GpuAdapterInfo>,
    dxcore_npus: Vec<GpuAdapterInfo>,
) -> (Vec<GpuAdapterInfo>, Vec<GpuAdapterInfo>) {
    let mut npus: Vec<GpuAdapterInfo> = Vec::new();
    let mut gpus: Vec<GpuAdapterInfo> = Vec::with_capacity(dxgi_adapters.len());

    for npu in dxcore_npus {
        if !npus
            .iter()
            .any(|existing| existing.luid_u64() == npu.luid_u64())
        {
            npus.push(npu);
        }
    }

    for adapter in dxgi_adapters {
        let is_dxcore_npu = npus.iter().any(|n| n.luid_u64() == adapter.luid_u64());
        if is_dxcore_npu || is_npu_adapter_name(&adapter.name) {
            if !is_dxcore_npu {
                npus.push(adapter);
            }
        } else {
            gpus.push(adapter);
        }
    }

    (gpus, npus)
}

#[repr(C)]
struct ComObject {
    vtable: *const *const c_void,
}

unsafe fn com_release(obj: *mut ComObject) {
    if !obj.is_null() {
        // SAFETY: obj is a valid COM interface pointer whose vtable slot 2 is IUnknown::Release.
        unsafe {
            let vtbl = (*obj).vtable;
            let release: unsafe extern "system" fn(*mut ComObject) -> u32 =
                std::mem::transmute(*vtbl.add(2));
            let _ = release(obj);
        }
    }
}

/// Queries hardware NPU adapters via `dxcore.dll` (`DXCORE_ADAPTER_ATTRIBUTE_D3D12_GENERIC_ML`).
pub(crate) fn query_dxcore_npus() -> Vec<GpuAdapterInfo> {
    const IID_DXCORE_ADAPTER_FACTORY: GUID =
        GUID::from_u128(0x78ee5945_c36e_4b13_a669_005dd11c0f06);
    const IID_DXCORE_ADAPTER_LIST: GUID = GUID::from_u128(0x526c7776_40e9_459b_b711_f32ad76dfc28);
    const IID_DXCORE_ADAPTER: GUID = GUID::from_u128(0xf0db4c7f_fe5a_42a2_bd62_f2a6cf6fc83e);
    const ATTR_D3D12_GENERIC_ML: GUID = GUID::from_u128(0xb71b0d41_1088_422f_a27c_0250b7d3a988);
    const ATTR_D3D12_GRAPHICS: GUID = GUID::from_u128(0x0c9ece4d_2f6e_4f01_8c96_e89e331b47b1);
    const PROP_INSTANCE_LUID: u32 = 0;
    const PROP_DRIVER_DESC: u32 = 2;
    const PROP_HARDWARE_ID: u32 = 3;
    const PROP_IS_HARDWARE: u32 = 11;

    #[repr(C)]
    #[derive(Default)]
    struct DxCoreHardwareId {
        vendor_id: u32,
        device_id: u32,
        sub_sys_id: u32,
        revision: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Luid {
        low_part: u32,
        high_part: i32,
    }

    type DxCoreCreateAdapterFactoryFn =
        unsafe extern "system" fn(riid: *const GUID, ppv_factory: *mut *mut c_void) -> HRESULT;

    // SAFETY: LoadLibraryW probes optional dxcore.dll; returns Err on older Windows builds.
    let Ok(lib) = (unsafe { LoadLibraryW(w!("dxcore.dll")) }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    // SAFETY: resolving DXCoreCreateAdapterFactory and calling documented DXCore COM vtable slots.
    unsafe {
        let Some(create_sym) = GetProcAddress(lib, s!("DXCoreCreateAdapterFactory")) else {
            let _ = FreeLibrary(lib);
            return out;
        };
        let create_fn: DxCoreCreateAdapterFactoryFn = std::mem::transmute(create_sym);
        let mut factory_raw: *mut c_void = std::ptr::null_mut();
        if create_fn(&IID_DXCORE_ADAPTER_FACTORY, &mut factory_raw).is_err()
            || factory_raw.is_null()
        {
            let _ = FreeLibrary(lib);
            return out;
        }
        let factory = factory_raw.cast::<ComObject>();
        let create_list: unsafe extern "system" fn(
            *mut ComObject,
            u32,
            *const GUID,
            *const GUID,
            *mut *mut c_void,
        ) -> HRESULT = std::mem::transmute(*(*factory).vtable.add(3));
        let mut list_raw: *mut c_void = std::ptr::null_mut();
        let hr = create_list(
            factory,
            1,
            &ATTR_D3D12_GENERIC_ML,
            &IID_DXCORE_ADAPTER_LIST,
            &mut list_raw,
        );
        if hr.is_ok() && !list_raw.is_null() {
            let list = list_raw.cast::<ComObject>();
            let get_adapter: unsafe extern "system" fn(
                *mut ComObject,
                u32,
                *const GUID,
                *mut *mut c_void,
            ) -> HRESULT = std::mem::transmute(*(*list).vtable.add(3));
            let get_count: unsafe extern "system" fn(*mut ComObject) -> u32 =
                std::mem::transmute(*(*list).vtable.add(4));
            let count = get_count(list);
            for i in 0..count {
                let mut adapter_raw: *mut c_void = std::ptr::null_mut();
                if get_adapter(list, i, &IID_DXCORE_ADAPTER, &mut adapter_raw).is_err()
                    || adapter_raw.is_null()
                {
                    continue;
                }
                let adapter = adapter_raw.cast::<ComObject>();
                let is_attr: unsafe extern "system" fn(*mut ComObject, *const GUID) -> bool =
                    std::mem::transmute(*(*adapter).vtable.add(4));
                let get_prop: unsafe extern "system" fn(
                    *mut ComObject,
                    u32,
                    usize,
                    *mut c_void,
                ) -> HRESULT = std::mem::transmute(*(*adapter).vtable.add(6));
                let get_prop_size: unsafe extern "system" fn(
                    *mut ComObject,
                    u32,
                    *mut usize,
                ) -> HRESULT = std::mem::transmute(*(*adapter).vtable.add(7));

                let mut is_hw = 0u8;
                let hw_ok = get_prop(
                    adapter,
                    PROP_IS_HARDWARE,
                    size_of::<u8>(),
                    (&raw mut is_hw).cast(),
                )
                .is_ok();
                if hw_ok && is_hw == 0 {
                    com_release(adapter);
                    continue;
                }

                let mut desc_len = 0usize;
                let name = if get_prop_size(adapter, PROP_DRIVER_DESC, &mut desc_len).is_ok()
                    && desc_len > 0
                    && desc_len <= 512
                {
                    let mut buf = vec![0u8; desc_len];
                    if get_prop(adapter, PROP_DRIVER_DESC, desc_len, buf.as_mut_ptr().cast())
                        .is_ok()
                    {
                        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                        String::from_utf8_lossy(&buf[..end]).trim().to_owned()
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };

                // Skip regular D3D12 graphics GPUs unless their driver description explicitly names an NPU.
                let is_graphics = is_attr(adapter, &ATTR_D3D12_GRAPHICS);
                if is_graphics && !is_npu_adapter_name(&name) {
                    com_release(adapter);
                    continue;
                }

                let mut luid = Luid::default();
                if get_prop(
                    adapter,
                    PROP_INSTANCE_LUID,
                    size_of::<Luid>(),
                    (&raw mut luid).cast(),
                )
                .is_err()
                {
                    com_release(adapter);
                    continue;
                }

                let mut hw_id = DxCoreHardwareId::default();
                let _ = get_prop(
                    adapter,
                    PROP_HARDWARE_ID,
                    size_of::<DxCoreHardwareId>(),
                    (&raw mut hw_id).cast(),
                );

                out.push(GpuAdapterInfo {
                    name: if name.is_empty() {
                        "NPU".to_owned()
                    } else {
                        name
                    },
                    vendor_id: hw_id.vendor_id,
                    dedicated_vram_bytes: 0,
                    luid_high: luid.high_part as u32,
                    luid_low: luid.low_part,
                    pci_addr: None,
                    alias_luids: Vec::new(),
                });
                com_release(adapter);
            }
            com_release(list);
        }
        com_release(factory);
        let _ = FreeLibrary(lib);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum EngineBucket {
    ThreeD,
    Copy,
    VideoEncode,
    VideoDecode,
    Other,
}

fn classify_engine_bucket(engtype: &str) -> EngineBucket {
    let lower = engtype.to_ascii_lowercase();
    if lower == "3d" {
        EngineBucket::ThreeD
    } else if lower == "copy" {
        EngineBucket::Copy
    } else if lower.contains("encode") {
        EngineBucket::VideoEncode
    } else if lower.contains("decode") {
        EngineBucket::VideoDecode
    } else {
        EngineBucket::Other
    }
}

pub(crate) fn is_software_adapter(flags: u32, vendor_id: u32, device_id: u32, name: &str) -> bool {
    (flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0
        || (vendor_id == 0x1414 && device_id == 0x008c)
        || name.eq_ignore_ascii_case("Microsoft Basic Render Driver")
}

#[cfg(test)]
pub(crate) fn select_primary_gpu(adapters: &[GpuAdapterInfo]) -> Option<GpuAdapterInfo> {
    adapters
        .iter()
        .max_by_key(|a| a.dedicated_vram_bytes)
        .cloned()
}

#[repr(C)]
struct D3dkmtLuid {
    low_part: u32,
    high_part: i32,
}

#[repr(C)]
struct D3dkmtOpenAdapterFromLuid {
    adapter_luid: D3dkmtLuid,
    h_adapter: u32,
}

#[repr(C)]
struct D3dkmtQueryAdapterInfo {
    h_adapter: u32,
    query_type: u32,
    private_driver_data: *mut c_void,
    private_driver_data_size: u32,
}

#[repr(C)]
#[derive(Default)]
struct D3dkmtAdapterAddress {
    bus_number: u32,
    device_number: u32,
    function_number: u32,
}

#[repr(C)]
struct D3dkmtCloseAdapter {
    h_adapter: u32,
}

type D3dkmtOpenAdapterFromLuidFn = unsafe extern "system" fn(*mut D3dkmtOpenAdapterFromLuid) -> i32;
type D3dkmtQueryAdapterInfoFn = unsafe extern "system" fn(*const D3dkmtQueryAdapterInfo) -> i32;
type D3dkmtCloseAdapterFn = unsafe extern "system" fn(*const D3dkmtCloseAdapter) -> i32;

struct D3dkmtAddressProber {
    lib: HMODULE,
    open_fn: D3dkmtOpenAdapterFromLuidFn,
    query_fn: D3dkmtQueryAdapterInfoFn,
    close_fn: D3dkmtCloseAdapterFn,
}

impl Drop for D3dkmtAddressProber {
    fn drop(&mut self) {
        if !self.lib.is_invalid() {
            // SAFETY: self.lib was loaded by LoadLibraryExW in try_load.
            unsafe {
                let _ = FreeLibrary(self.lib);
            }
        }
    }
}

impl D3dkmtAddressProber {
    fn try_load() -> Option<Self> {
        // SAFETY: Loads standard System32 gdi32.dll for optional D3DKMT PCI address queries.
        let lib =
            unsafe { LoadLibraryExW(w!("gdi32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok()?;
        // SAFETY: Resolving standard Windows D3DKMT entry points from gdi32.dll.
        unsafe {
            let (Some(open), Some(query), Some(close)) = (
                GetProcAddress(lib, s!("D3DKMTOpenAdapterFromLuid")),
                GetProcAddress(lib, s!("D3DKMTQueryAdapterInfo")),
                GetProcAddress(lib, s!("D3DKMTCloseAdapter")),
            ) else {
                let _ = FreeLibrary(lib);
                return None;
            };
            Some(Self {
                lib,
                open_fn: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    D3dkmtOpenAdapterFromLuidFn,
                >(open),
                query_fn: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    D3dkmtQueryAdapterInfoFn,
                >(query),
                close_fn: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    D3dkmtCloseAdapterFn,
                >(close),
            })
        }
    }

    fn query_pci(&self, luid_high: u32, luid_low: u32) -> Option<PciAddress> {
        const KMTQAITYPE_ADAPTERADDRESS: u32 = 23;
        let mut open = D3dkmtOpenAdapterFromLuid {
            adapter_luid: D3dkmtLuid {
                low_part: luid_low,
                high_part: luid_high as i32,
            },
            h_adapter: 0,
        };
        // SAFETY: open points to a valid D3dkmtOpenAdapterFromLuid struct.
        if unsafe { (self.open_fn)(&mut open) } != 0 || open.h_adapter == 0 {
            return None;
        }
        let mut addr = D3dkmtAdapterAddress::default();
        let query = D3dkmtQueryAdapterInfo {
            h_adapter: open.h_adapter,
            query_type: KMTQAITYPE_ADAPTERADDRESS,
            private_driver_data: (&raw mut addr).cast(),
            private_driver_data_size: size_of::<D3dkmtAdapterAddress>() as u32,
        };
        // SAFETY: query points to a valid D3dkmtQueryAdapterInfo with matching D3dkmtAdapterAddress buffer.
        let status = unsafe { (self.query_fn)(&query) };
        let close = D3dkmtCloseAdapter {
            h_adapter: open.h_adapter,
        };
        // SAFETY: open.h_adapter was opened by D3DKMTOpenAdapterFromLuid above.
        unsafe {
            let _ = (self.close_fn)(&close);
        }
        if status != 0 {
            return None;
        }
        let pci = PciAddress {
            bus: addr.bus_number,
            device: addr.device_number,
            function: addr.function_number,
        };
        pci.is_trusted().then_some(pci)
    }
}

pub(crate) fn deduplicate_gpu_adapters(adapters: Vec<GpuAdapterInfo>) -> Vec<GpuAdapterInfo> {
    let mut merged: Vec<GpuAdapterInfo> = Vec::with_capacity(adapters.len());
    for candidate in adapters {
        let cand_luid = (candidate.luid_high, candidate.luid_low);
        let existing_idx = merged.iter().position(|existing| {
            if existing.matches_luid(cand_luid.0, cand_luid.1) {
                return true;
            }
            if existing.vendor_id == candidate.vendor_id
                && let (Some(a), Some(b)) = (existing.pci_addr, candidate.pci_addr)
                && a.is_trusted()
                && a == b
            {
                return true;
            }
            false
        });
        if let Some(idx) = existing_idx {
            let dst = &mut merged[idx];
            if !dst.matches_luid(cand_luid.0, cand_luid.1) {
                dst.alias_luids.push(cand_luid);
            }
            for alias in candidate.alias_luids {
                if !dst.matches_luid(alias.0, alias.1) {
                    dst.alias_luids.push(alias);
                }
            }
            if candidate.dedicated_vram_bytes > dst.dedicated_vram_bytes {
                dst.dedicated_vram_bytes = candidate.dedicated_vram_bytes;
            }
            if dst.pci_addr.is_none() {
                dst.pci_addr = candidate.pci_addr;
            }
        } else {
            merged.push(candidate);
        }
    }
    merged.sort_unstable_by(|a, b| {
        b.dedicated_vram_bytes
            .cmp(&a.dedicated_vram_bytes)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.luid_u64().cmp(&b.luid_u64()))
    });
    merged
}

pub(crate) fn query_all_hardware_gpus() -> Vec<GpuAdapterInfo> {
    // SAFETY: CreateDXGIFactory1 initializes a standard DXGI 1.1 factory.
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return Vec::new();
    };
    let d3dkmt = D3dkmtAddressProber::try_load();
    let mut candidates = Vec::new();
    let mut index = 0u32;
    loop {
        // SAFETY: EnumAdapters1 enumerates adapters up to DXGI_ERROR_NOT_FOUND.
        let Ok(adapter): Result<IDXGIAdapter1, _> = (unsafe { factory.EnumAdapters1(index) })
        else {
            break;
        };
        index += 1;
        // SAFETY: GetDesc1 fills DXGI_ADAPTER_DESC1 for the live adapter.
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        let name = decode_utf16_nul(&desc.Description);
        if is_software_adapter(desc.Flags, desc.VendorId, desc.DeviceId, &name) {
            continue;
        }
        let luid_high = desc.AdapterLuid.HighPart as u32;
        let luid_low = desc.AdapterLuid.LowPart;
        let pci_addr = d3dkmt
            .as_ref()
            .and_then(|prober| prober.query_pci(luid_high, luid_low));
        candidates.push(GpuAdapterInfo {
            name,
            vendor_id: desc.VendorId,
            dedicated_vram_bytes: desc.DedicatedVideoMemory as u64,
            luid_high,
            luid_low,
            pci_addr,
            alias_luids: Vec::new(),
        });
    }
    deduplicate_gpu_adapters(candidates)
}

#[repr(C)]
#[derive(Default)]
struct PdhFmtCounterValue {
    status: u32,
    double_value: f64,
}

#[repr(C)]
#[derive(Default)]
struct PdhFmtCounterValueItemW {
    name: *const u16,
    fmt_value: PdhFmtCounterValue,
}

type PdhOpenQueryWFn = unsafe extern "system" fn(
    data_source: PCWSTR,
    user_data: usize,
    query: *mut *mut c_void,
) -> u32;
type PdhAddEnglishCounterWFn = unsafe extern "system" fn(
    query: *mut c_void,
    full_counter_path: PCWSTR,
    user_data: usize,
    counter: *mut *mut c_void,
) -> u32;
type PdhCollectQueryDataFn = unsafe extern "system" fn(query: *mut c_void) -> u32;
type PdhGetFormattedCounterArrayWFn = unsafe extern "system" fn(
    counter: *mut c_void,
    format: u32,
    buffer_size: *mut u32,
    item_count: *mut u32,
    item_buffer: *mut PdhFmtCounterValueItemW,
) -> u32;
type PdhCloseQueryFn = unsafe extern "system" fn(query: *mut c_void) -> u32;
type PdhRemoveCounterFn = unsafe extern "system" fn(counter: *mut c_void) -> u32;

type NvmlInitV2Fn = unsafe extern "C" fn() -> u32;
type NvmlShutdownFn = unsafe extern "C" fn() -> u32;
type NvmlDeviceGetCountV2Fn = unsafe extern "C" fn(count: *mut u32) -> u32;
type NvmlDeviceGetHandleByIndexV2Fn =
    unsafe extern "C" fn(index: u32, device: *mut *mut c_void) -> u32;
type NvmlDeviceGetNameFn =
    unsafe extern "C" fn(device: *mut c_void, name: *mut u8, length: u32) -> u32;
type NvmlDeviceGetTemperatureFn =
    unsafe extern "C" fn(device: *mut c_void, sensor_type: u32, temp: *mut u32) -> u32;
type NvmlDeviceGetPowerUsageFn =
    unsafe extern "C" fn(device: *mut c_void, power_mw: *mut u32) -> u32;

#[repr(C)]
struct NvmlPciInfo {
    bus_id_legacy: [u8; 16],
    domain: u32,
    bus: u32,
    device: u32,
    pci_device_id: u32,
    pci_sub_system_id: u32,
    bus_id: [u8; 32],
}

type NvmlDeviceGetPciInfoV3Fn =
    unsafe extern "C" fn(device: *mut c_void, pci: *mut NvmlPciInfo) -> u32;

struct NvmlDevice {
    handle: *mut c_void,
    name: String,
    pci_bus_device: Option<(u32, u32)>,
}

struct NvmlReader {
    lib: HMODULE,
    shutdown: NvmlShutdownFn,
    get_temp: NvmlDeviceGetTemperatureFn,
    get_power: Option<NvmlDeviceGetPowerUsageFn>,
    devices: Vec<NvmlDevice>,
}

impl Drop for NvmlReader {
    fn drop(&mut self) {
        // SAFETY: nvmlInit_v2 succeeded during construction, so nvmlShutdown pairs with it once.
        unsafe {
            let _ = (self.shutdown)();
        }
        if !self.lib.is_invalid() {
            // SAFETY: self.lib was loaded by LoadLibraryW.
            unsafe {
                let _ = FreeLibrary(self.lib);
            }
        }
    }
}

impl NvmlReader {
    fn try_load() -> Option<Self> {
        // SAFETY: Only the trusted System32 directory is searched for the optional NVIDIA library.
        let lib =
            unsafe { LoadLibraryExW(w!("nvml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok()?;
        // SAFETY: resolving standard NVML C symbols from nvml.dll.
        let loaded = unsafe {
            let (
                Some(init),
                Some(shutdown),
                Some(get_count),
                Some(get_handle),
                Some(get_name),
                Some(get_temp),
            ) = (
                GetProcAddress(lib, s!("nvmlInit_v2")),
                GetProcAddress(lib, s!("nvmlShutdown")),
                GetProcAddress(lib, s!("nvmlDeviceGetCount_v2")),
                GetProcAddress(lib, s!("nvmlDeviceGetHandleByIndex_v2")),
                GetProcAddress(lib, s!("nvmlDeviceGetName")),
                GetProcAddress(lib, s!("nvmlDeviceGetTemperature")),
            )
            else {
                let _ = FreeLibrary(lib);
                return None;
            };
            let init_fn: NvmlInitV2Fn = std::mem::transmute(init);
            let shutdown_fn: NvmlShutdownFn = std::mem::transmute(shutdown);
            let get_count_fn: NvmlDeviceGetCountV2Fn = std::mem::transmute(get_count);
            let get_handle_fn: NvmlDeviceGetHandleByIndexV2Fn = std::mem::transmute(get_handle);
            let get_name_fn: NvmlDeviceGetNameFn = std::mem::transmute(get_name);
            let get_temp_fn: NvmlDeviceGetTemperatureFn = std::mem::transmute(get_temp);
            let get_power_fn: Option<NvmlDeviceGetPowerUsageFn> =
                GetProcAddress(lib, s!("nvmlDeviceGetPowerUsage")).map(|f| std::mem::transmute(f));
            let get_pci_fn: Option<NvmlDeviceGetPciInfoV3Fn> =
                GetProcAddress(lib, s!("nvmlDeviceGetPciInfo_v3")).map(|f| std::mem::transmute(f));

            if init_fn() != 0 {
                let _ = FreeLibrary(lib);
                return None;
            }
            let mut count = 0u32;
            if get_count_fn(&mut count) != 0 || count == 0 {
                let _ = shutdown_fn();
                let _ = FreeLibrary(lib);
                return None;
            }
            let mut devices = Vec::with_capacity(count as usize);
            for i in 0..count {
                let mut handle: *mut c_void = std::ptr::null_mut();
                if get_handle_fn(i, &mut handle) != 0 || handle.is_null() {
                    continue;
                }
                let mut name_buf = [0u8; 96];
                let name = if get_name_fn(handle, name_buf.as_mut_ptr(), name_buf.len() as u32) == 0
                {
                    let end = name_buf
                        .iter()
                        .position(|&b| b == 0)
                        .unwrap_or(name_buf.len());
                    String::from_utf8_lossy(&name_buf[..end]).into_owned()
                } else {
                    String::new()
                };
                let pci_bus_device = get_pci_fn.and_then(|get_pci| {
                    let mut pci = NvmlPciInfo {
                        bus_id_legacy: [0; 16],
                        domain: 0,
                        bus: 0,
                        device: 0,
                        pci_device_id: 0,
                        pci_sub_system_id: 0,
                        bus_id: [0; 32],
                    };
                    (get_pci(handle, &mut pci) == 0 && (pci.bus != 0 || pci.device != 0))
                        .then_some((pci.bus, pci.device))
                });
                devices.push(NvmlDevice {
                    handle,
                    name,
                    pci_bus_device,
                });
            }
            if devices.is_empty() {
                let _ = shutdown_fn();
                let _ = FreeLibrary(lib);
                return None;
            }
            Self {
                lib,
                shutdown: shutdown_fn,
                get_temp: get_temp_fn,
                get_power: get_power_fn,
                devices,
            }
        };
        Some(loaded)
    }

    fn query_device(&self, device_index: usize) -> (Option<u32>, Option<f32>) {
        let Some(dev) = self.devices.get(device_index) else {
            return (None, None);
        };
        const NVML_TEMPERATURE_GPU: u32 = 0;
        let mut temp = 0u32;
        // SAFETY: dev.handle is a valid NVML device handle returned by nvmlDeviceGetHandleByIndex_v2.
        let temp_celsius =
            (unsafe { (self.get_temp)(dev.handle, NVML_TEMPERATURE_GPU, &mut temp) } == 0)
                .then_some(temp);
        let power_watts = self.get_power.and_then(|get_power| {
            let mut mw = 0u32;
            // SAFETY: dev.handle is a valid NVML device handle.
            (unsafe { get_power(dev.handle, &mut mw) } == 0).then(|| mw as f32 / 1000.0)
        });
        (temp_celsius, power_watts)
    }
}

fn normalize_gpu_name(s: &str) -> String {
    s.trim()
        .to_ascii_lowercase()
        .replace("nvidia ", "")
        .replace("geforce ", "")
}

/// Assigns at most one NVML device index to each NVIDIA adapter:
/// 1. Exact PCI (bus, device) match (strict 1-to-1).
/// 2. Exact normalized name match only when both sides are uniquely named (strict 1-to-1).
/// 3. Single remaining NVIDIA adapter + single remaining NVML device fallback.
fn assign_nvml_devices(adapters: &[GpuAdapterInfo], devices: &[NvmlDevice]) -> Vec<Option<usize>> {
    let mut assigned = vec![None; adapters.len()];
    let mut used = vec![false; devices.len()];

    // Pass 1: trusted PCI (bus, device) match.
    for (ai, adapter) in adapters.iter().enumerate() {
        if adapter.vendor_id != 0x10DE {
            continue;
        }
        let Some(pci) = adapter.pci_addr else {
            continue;
        };
        if let Some((di, _)) = devices
            .iter()
            .enumerate()
            .find(|&(di, d)| !used[di] && d.pci_bus_device == Some((pci.bus, pci.device)))
        {
            assigned[ai] = Some(di);
            used[di] = true;
        }
    }

    // Pass 2: strict 1-to-1 normalized exact name match (no fuzzy substrings, no duplicate-name cross-binding).
    let norm_adapters: Vec<String> = adapters
        .iter()
        .map(|a| normalize_gpu_name(&a.name))
        .collect();
    let norm_devices: Vec<String> = devices
        .iter()
        .map(|d| normalize_gpu_name(&d.name))
        .collect();

    for ai in 0..adapters.len() {
        if adapters[ai].vendor_id != 0x10DE || assigned[ai].is_some() {
            continue;
        }
        let target = &norm_adapters[ai];
        if target.is_empty() {
            continue;
        }
        let matching_adapters = (0..adapters.len())
            .filter(|&i| {
                adapters[i].vendor_id == 0x10DE
                    && assigned[i].is_none()
                    && norm_adapters[i] == *target
            })
            .count();
        if matching_adapters != 1 {
            continue;
        }
        let mut matching_devices =
            (0..devices.len()).filter(|&di| !used[di] && norm_devices[di] == *target);
        if let (Some(di), None) = (matching_devices.next(), matching_devices.next()) {
            assigned[ai] = Some(di);
            used[di] = true;
        }
    }

    // Pass 3: single unbound NVIDIA adapter + single unbound NVML device.
    let unbound_adapters: Vec<usize> = (0..adapters.len())
        .filter(|&i| adapters[i].vendor_id == 0x10DE && assigned[i].is_none())
        .collect();
    let unbound_devices: Vec<usize> = (0..devices.len()).filter(|&di| !used[di]).collect();
    if unbound_adapters.len() == 1 && unbound_devices.len() == 1 {
        assigned[unbound_adapters[0]] = Some(unbound_devices[0]);
    }

    assigned
}

fn register_engine_counters(
    has_npu: bool,
    mut add: impl FnMut(PCWSTR) -> *mut c_void,
) -> (*mut c_void, *mut c_void) {
    let gpu = add(w!("\\GPU Engine(*)\\Utilization Percentage"));
    let npu = if has_npu {
        add(w!("\\NPU Engine(*)\\Utilization Percentage"))
    } else {
        std::ptr::null_mut()
    };
    (gpu, npu)
}

pub(crate) struct GpuCollector {
    pub name: String,
    pub dedicated_vram_bytes: u64,
    adapters: Vec<GpuAdapterInfo>,
    npu_adapters: Vec<GpuAdapterInfo>,
    nvml: Option<NvmlReader>,
    nvml_indices: Vec<Option<usize>>,
    pdh_lib: HMODULE,
    query: *mut c_void,
    engine_counter: *mut c_void,
    npu_engine_counter: *mut c_void,
    dedicated_mem_counter: *mut c_void,
    shared_mem_counter: *mut c_void,
    proc_dedicated_mem_counter: *mut c_void,
    proc_shared_mem_counter: *mut c_void,
    proc_vram_mask: u8,
    remove_counter_fn: Option<PdhRemoveCounterFn>,
    add_counter_fn: Option<PdhAddEnglishCounterWFn>,
    collect_fn: Option<PdhCollectQueryDataFn>,
    get_arr_fn: Option<PdhGetFormattedCounterArrayWFn>,
    close_fn: Option<PdhCloseQueryFn>,
    array_buf: Vec<u8>,
    name_buf: String,
    primed: bool,
}

// SAFETY: PDH query handles are only accessed by the single SystemCollector owner thread.
unsafe impl Send for GpuCollector {}

impl Drop for GpuCollector {
    fn drop(&mut self) {
        if !self.query.is_null()
            && let Some(close) = self.close_fn
        {
            // SAFETY: self.query was opened by PdhOpenQueryW.
            unsafe {
                let _ = close(self.query);
            }
        }
        if !self.pdh_lib.is_invalid() {
            // SAFETY: self.pdh_lib was loaded by LoadLibraryW.
            unsafe {
                let _ = FreeLibrary(self.pdh_lib);
            }
        }
    }
}

impl GpuCollector {
    pub fn new() -> Self {
        let dxgi = query_all_hardware_gpus();
        let dxcore_npus = query_dxcore_npus();
        let (adapters, npu_adapters) = split_gpu_and_npu_adapters(dxgi, dxcore_npus);
        Self::from_adapters(adapters, npu_adapters)
    }

    fn from_adapters(adapters: Vec<GpuAdapterInfo>, npu_adapters: Vec<GpuAdapterInfo>) -> Self {
        let adapters = deduplicate_gpu_adapters(adapters);
        let (name, dedicated_vram_bytes) = match adapters.first() {
            Some(info) => (info.name.clone(), info.dedicated_vram_bytes),
            None => (String::new(), 0),
        };
        let nvml = if adapters.iter().any(|a| a.vendor_id == 0x10DE) {
            NvmlReader::try_load()
        } else {
            None
        };
        let nvml_indices = nvml.as_ref().map_or_else(
            || vec![None; adapters.len()],
            |n| assign_nvml_devices(&adapters, &n.devices),
        );
        let mut collector = Self {
            name,
            dedicated_vram_bytes,
            adapters,
            npu_adapters,
            nvml,
            nvml_indices,
            pdh_lib: HMODULE::default(),
            query: std::ptr::null_mut(),
            engine_counter: std::ptr::null_mut(),
            npu_engine_counter: std::ptr::null_mut(),
            dedicated_mem_counter: std::ptr::null_mut(),
            shared_mem_counter: std::ptr::null_mut(),
            proc_dedicated_mem_counter: std::ptr::null_mut(),
            proc_shared_mem_counter: std::ptr::null_mut(),
            proc_vram_mask: 0,
            remove_counter_fn: None,
            add_counter_fn: None,
            collect_fn: None,
            get_arr_fn: None,
            close_fn: None,
            array_buf: Vec::new(),
            name_buf: String::with_capacity(128),
            primed: false,
        };
        collector.init_pdh();
        collector
    }

    fn init_pdh(&mut self) {
        if self.adapters.is_empty() && self.npu_adapters.is_empty() {
            return;
        }
        // SAFETY: dynamically loading pdh.dll for optional GPU utilization and VRAM telemetry.
        let Ok(lib) = (unsafe { LoadLibraryW(w!("pdh.dll")) }) else {
            return;
        };
        self.pdh_lib = lib;
        // SAFETY: resolving standard PDH functions from pdh.dll.
        unsafe {
            let (Some(open), Some(add), Some(collect), Some(get_arr), Some(close), Some(remove)) = (
                GetProcAddress(lib, s!("PdhOpenQueryW")),
                GetProcAddress(lib, s!("PdhAddEnglishCounterW")),
                GetProcAddress(lib, s!("PdhCollectQueryData")),
                GetProcAddress(lib, s!("PdhGetFormattedCounterArrayW")),
                GetProcAddress(lib, s!("PdhCloseQuery")),
                GetProcAddress(lib, s!("PdhRemoveCounter")),
            ) else {
                return;
            };
            let open_fn: PdhOpenQueryWFn = std::mem::transmute(open);
            let add_fn: PdhAddEnglishCounterWFn = std::mem::transmute(add);
            let collect_fn: PdhCollectQueryDataFn = std::mem::transmute(collect);
            let get_arr_fn: PdhGetFormattedCounterArrayWFn = std::mem::transmute(get_arr);
            let close_fn: PdhCloseQueryFn = std::mem::transmute(close);
            let remove_fn: PdhRemoveCounterFn = std::mem::transmute(remove);

            let mut query: *mut c_void = std::ptr::null_mut();
            if open_fn(PCWSTR::null(), 0, &mut query) != 0 || query.is_null() {
                return;
            }
            let (engine_counter, npu_engine_counter) =
                register_engine_counters(!self.npu_adapters.is_empty(), |path| {
                    let mut counter = std::ptr::null_mut();
                    if add_fn(query, path, 0, &mut counter) == 0 {
                        counter
                    } else {
                        std::ptr::null_mut()
                    }
                });
            let mut dedicated_mem_counter: *mut c_void = std::ptr::null_mut();
            if add_fn(
                query,
                w!("\\GPU Adapter Memory(*)\\Dedicated Usage"),
                0,
                &mut dedicated_mem_counter,
            ) != 0
            {
                dedicated_mem_counter = std::ptr::null_mut();
            }
            let mut shared_mem_counter: *mut c_void = std::ptr::null_mut();
            if add_fn(
                query,
                w!("\\GPU Adapter Memory(*)\\Shared Usage"),
                0,
                &mut shared_mem_counter,
            ) != 0
            {
                shared_mem_counter = std::ptr::null_mut();
            }
            self.query = query;
            self.engine_counter = engine_counter;
            self.npu_engine_counter = npu_engine_counter;
            self.dedicated_mem_counter = dedicated_mem_counter;
            self.shared_mem_counter = shared_mem_counter;
            self.add_counter_fn = Some(add_fn);
            self.remove_counter_fn = Some(remove_fn);
            self.collect_fn = Some(collect_fn);
            self.get_arr_fn = Some(get_arr_fn);
            self.close_fn = Some(close_fn);
        }
    }

    fn set_pid_vram_columns(&mut self, dedicated: bool, shared: bool) {
        let (Some(add), Some(remove)) = (self.add_counter_fn, self.remove_counter_fn) else {
            return;
        };
        let mask = u8::from(dedicated) | (u8::from(shared) << 1);
        for (bit, counter, path) in [
            (
                1,
                &mut self.proc_dedicated_mem_counter,
                w!("\\GPU Process Memory(*)\\Dedicated Usage"),
            ),
            (
                2,
                &mut self.proc_shared_mem_counter,
                w!("\\GPU Process Memory(*)\\Shared Usage"),
            ),
        ] {
            if (mask ^ self.proc_vram_mask) & bit == 0 {
                continue;
            }
            if mask & bit != 0 {
                let mut added = std::ptr::null_mut();
                // SAFETY: query is live and path is a static UTF-16 counter name; added is writable.
                if unsafe { add(self.query, path, 0, &mut added) } == 0 {
                    *counter = added;
                    self.proc_vram_mask |= bit;
                }
            } else if !counter.is_null() {
                // SAFETY: counter belongs to this query and is removed only once.
                let _ = unsafe { remove(*counter) };
                *counter = std::ptr::null_mut();
                self.proc_vram_mask &= !bit;
            }
        }
    }

    fn read_counter_array(&mut self, counter: *mut c_void) -> usize {
        let Some(get_arr) = self.get_arr_fn else {
            return 0;
        };
        if counter.is_null() {
            return 0;
        }
        let mut buf_size = self.array_buf.len() as u32;
        let mut item_count = 0u32;
        // SAFETY: counter is a live PDH counter handle; buf_size matches array_buf capacity.
        let mut status = unsafe {
            get_arr(
                counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                if self.array_buf.is_empty() {
                    std::ptr::null_mut()
                } else {
                    self.array_buf.as_mut_ptr().cast()
                },
            )
        };
        if status == PDH_MORE_DATA && buf_size as usize > self.array_buf.len() {
            self.array_buf.resize(buf_size as usize, 0);
            // SAFETY: array_buf was resized to buf_size bytes as requested by PDH_MORE_DATA.
            status = unsafe {
                get_arr(
                    counter,
                    PDH_FMT_DOUBLE,
                    &mut buf_size,
                    &mut item_count,
                    self.array_buf.as_mut_ptr().cast(),
                )
            };
        }
        if status != 0 || item_count == 0 {
            return 0;
        }
        let items_len = item_count as usize;
        let needed = items_len.saturating_mul(size_of::<PdhFmtCounterValueItemW>());
        if needed > self.array_buf.len() {
            return 0;
        }
        items_len
    }

    #[cfg(test)]
    pub fn sample(&mut self) -> GpuSample {
        self.sample_with_pid_vram(false, false)
    }

    pub fn sample_with_pid_vram(&mut self, need_dedicated: bool, need_shared: bool) -> GpuSample {
        if self.adapters.is_empty() && self.npu_adapters.is_empty() {
            return GpuSample::default();
        }
        let Some(collect) = self.collect_fn else {
            return GpuSample::default();
        };
        if self.query.is_null() {
            return GpuSample::default();
        }
        self.set_pid_vram_columns(need_dedicated, need_shared);
        // SAFETY: query is an open PDH handle.
        if unsafe { collect(self.query) } != 0 {
            return GpuSample::default();
        }
        if !self.primed {
            self.primed = true;
            return GpuSample::default();
        }

        let mut engine_totals: HashMap<((u32, u32), u32, u32, EngineBucket), f64> = HashMap::new();
        let mut process_totals = HashMap::new();

        let engine_len = self.read_counter_array(self.engine_counter);
        if engine_len > 0 {
            // SAFETY: read_counter_array verified engine_len * size_of::<PdhFmtCounterValueItemW>() <= array_buf.len().
            let items = unsafe {
                std::slice::from_raw_parts(
                    self.array_buf.as_ptr().cast::<PdhFmtCounterValueItemW>(),
                    engine_len,
                )
            };
            for item in items {
                if !is_valid_pdh_status(item.fmt_value.status) {
                    continue;
                }
                let val = item.fmt_value.double_value;
                if !val.is_finite() || val < 0.0 {
                    continue;
                }
                if !decode_utf16_ptr_into(item.name, &mut self.name_buf) {
                    continue;
                }
                if let Some(inst) = parse_gpu_engine_instance(&self.name_buf) {
                    accumulate_process_engine(&mut process_totals, &self.adapters, &inst, val);
                    if val > 0.0 {
                        let bucket = classify_engine_bucket(inst.engtype);
                        let key = ((inst.luid_high, inst.luid_low), inst.phys, inst.eng, bucket);
                        *engine_totals.entry(key).or_insert(0.0) += val;
                    }
                }
            }
        }

        let (per_pid, process_engines) = finish_process_engines(process_totals);
        let mut npu_engine_totals: HashMap<((u32, u32), u32, u32), f64> = HashMap::new();
        let npu_len = self.read_counter_array(self.npu_engine_counter);
        if npu_len > 0 {
            // SAFETY: read_counter_array verified npu_len * size_of::<PdhFmtCounterValueItemW>() <= array_buf.len().
            let items = unsafe {
                std::slice::from_raw_parts(
                    self.array_buf.as_ptr().cast::<PdhFmtCounterValueItemW>(),
                    npu_len,
                )
            };
            for item in items {
                if !is_valid_pdh_status(item.fmt_value.status) {
                    continue;
                }
                let val = item.fmt_value.double_value;
                if !val.is_finite() || val <= 0.0 {
                    continue;
                }
                if !decode_utf16_ptr_into(item.name, &mut self.name_buf) {
                    continue;
                }
                if let Some(inst) = parse_gpu_engine_instance(&self.name_buf) {
                    let key = ((inst.luid_high, inst.luid_low), inst.phys, inst.eng);
                    *npu_engine_totals.entry(key).or_insert(0.0) += val;
                }
            }
        }

        let dedicated_by_luid = self.sample_memory_counter_map(self.dedicated_mem_counter);
        let shared_by_luid = self.sample_memory_counter_map(self.shared_mem_counter);
        let per_pid_dedicated = if need_dedicated && !self.proc_dedicated_mem_counter.is_null() {
            self.sample_proc_memory_map(self.proc_dedicated_mem_counter)
        } else {
            HashMap::new()
        };
        let per_pid_shared = if need_shared && !self.proc_shared_mem_counter.is_null() {
            self.sample_proc_memory_map(self.proc_shared_mem_counter)
        } else {
            HashMap::new()
        };
        let mut adapters = Vec::with_capacity(self.adapters.len());
        for (adapter_idx, info) in self.adapters.iter().enumerate() {
            let mut util = 0.0_f64;
            let mut e_3d = 0.0_f64;
            let mut e_copy = 0.0_f64;
            let mut e_enc = 0.0_f64;
            let mut e_dec = 0.0_f64;

            for (&(luid, _phys, _eng, bucket), &sum) in &engine_totals {
                if !info.matches_luid(luid.0, luid.1) {
                    continue;
                }
                util = util.max(sum);
                match bucket {
                    EngineBucket::ThreeD => e_3d = e_3d.max(sum),
                    EngineBucket::Copy => e_copy = e_copy.max(sum),
                    EngineBucket::VideoEncode => e_enc = e_enc.max(sum),
                    EngineBucket::VideoDecode => e_dec = e_dec.max(sum),
                    EngineBucket::Other => {}
                }
            }

            let mut vram_used_bytes = dedicated_by_luid
                .get(&(info.luid_high, info.luid_low))
                .copied()
                .unwrap_or(0);
            let mut shared_vram_used_bytes = shared_by_luid
                .get(&(info.luid_high, info.luid_low))
                .copied()
                .unwrap_or(0);
            for &alias in &info.alias_luids {
                if let Some(&v) = dedicated_by_luid.get(&alias) {
                    vram_used_bytes = vram_used_bytes.max(v);
                }
                if let Some(&s) = shared_by_luid.get(&alias) {
                    shared_vram_used_bytes = shared_vram_used_bytes.max(s);
                }
            }

            let (temp_celsius, power_watts) = if let (Some(nvml), Some(dev_idx)) = (
                &self.nvml,
                self.nvml_indices.get(adapter_idx).copied().flatten(),
            ) {
                nvml.query_device(dev_idx)
            } else {
                (None, None)
            };

            adapters.push(GpuAdapterSample {
                luid: info.luid_u64(),
                name: info.name.clone(),
                vendor_id: info.vendor_id,
                utilization_percent: util.clamp(0.0, 100.0) as f32,
                vram_used_bytes,
                vram_total_bytes: info.dedicated_vram_bytes,
                shared_vram_used_bytes,
                engine_3d: e_3d.clamp(0.0, 100.0) as f32,
                engine_copy: e_copy.clamp(0.0, 100.0) as f32,
                engine_video_encode: e_enc.clamp(0.0, 100.0) as f32,
                engine_video_decode: e_dec.clamp(0.0, 100.0) as f32,
                temp_celsius,
                power_watts,
            });
        }

        let mut npus = Vec::with_capacity(self.npu_adapters.len());
        for info in &self.npu_adapters {
            let luid_pair = (info.luid_high, info.luid_low);
            let mut util = 0.0_f64;
            for (&(luid, _phys, _eng, _bucket), &sum) in &engine_totals {
                if luid == luid_pair {
                    util = util.max(sum);
                }
            }
            for (&(luid, _phys, _eng), &sum) in &npu_engine_totals {
                if luid == luid_pair {
                    util = util.max(sum);
                }
            }
            npus.push(NpuAdapterSample {
                luid: info.luid_u64(),
                name: info.name.clone(),
                vendor_id: info.vendor_id,
                utilization_percent: util.clamp(0.0, 100.0) as f32,
            });
        }

        let (utilization_percent, dedicated_vram_used_bytes, shared_vram_used_bytes) =
            adapters.first().map_or((0.0, 0, 0), |primary| {
                (
                    primary.utilization_percent,
                    primary.vram_used_bytes,
                    primary.shared_vram_used_bytes,
                )
            });

        GpuSample {
            utilization_percent,
            dedicated_vram_used_bytes,
            shared_vram_used_bytes,
            adapters,
            npus,
            per_pid,
            process_engines,
            per_pid_dedicated,
            per_pid_shared,
        }
    }

    fn sample_proc_memory_map(&mut self, counter: *mut c_void) -> HashMap<u32, u64> {
        let mut totals = HashMap::new();
        let len = self.read_counter_array(counter);
        if len == 0 {
            return totals;
        }
        // SAFETY: read_counter_array verified len * size_of::<PdhFmtCounterValueItemW>() <= array_buf.len().
        let items = unsafe {
            std::slice::from_raw_parts(
                self.array_buf.as_ptr().cast::<PdhFmtCounterValueItemW>(),
                len,
            )
        };
        for item in items {
            if !is_valid_pdh_status(item.fmt_value.status) {
                continue;
            }
            let val = item.fmt_value.double_value;
            if !val.is_finite() || val < 0.0 {
                continue;
            }
            if !decode_utf16_ptr_into(item.name, &mut self.name_buf) {
                continue;
            }
            if let Some(pid) = self
                .name_buf
                .strip_prefix("pid_")
                .and_then(|r| r.split('_').next())
                .and_then(|p| p.parse::<u32>().ok())
            {
                let entry = totals.entry(pid).or_insert(0u64);
                *entry = entry.saturating_add(val as u64);
            }
        }
        totals
    }

    fn sample_memory_counter_map(&mut self, counter: *mut c_void) -> HashMap<(u32, u32), u64> {
        let mut totals = HashMap::new();
        let len = self.read_counter_array(counter);
        if len == 0 {
            return totals;
        }
        // SAFETY: read_counter_array verified len * size_of::<PdhFmtCounterValueItemW>() <= array_buf.len().
        let items = unsafe {
            std::slice::from_raw_parts(
                self.array_buf.as_ptr().cast::<PdhFmtCounterValueItemW>(),
                len,
            )
        };
        for item in items {
            if !is_valid_pdh_status(item.fmt_value.status) {
                continue;
            }
            let val = item.fmt_value.double_value;
            if !val.is_finite() || val < 0.0 {
                continue;
            }
            if !decode_utf16_ptr_into(item.name, &mut self.name_buf) {
                continue;
            }
            if let Some(inst) = parse_gpu_memory_instance(&self.name_buf) {
                let entry = totals
                    .entry((inst.luid_high, inst.luid_low))
                    .or_insert(0u64);
                *entry = entry.saturating_add(val as u64);
            }
        }
        totals
    }
}

fn is_valid_pdh_status(status: u32) -> bool {
    status == PDH_CSTATUS_VALID_DATA || status == PDH_CSTATUS_NEW_DATA
}

fn decode_utf16_ptr_into(ptr: *const u16, out: &mut String) -> bool {
    out.clear();
    if ptr.is_null() {
        return false;
    }
    let mut len = 0usize;
    while len < 512 {
        // SAFETY: ptr is a non-null NUL-terminated UTF-16 string owned by array_buf; bounded at 512 code units.
        if unsafe { *ptr.add(len) } == 0 {
            break;
        }
        len += 1;
    }
    // SAFETY: ptr[..len] was verified non-null and within the NUL-terminated PDH instance string.
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    for ch in std::char::decode_utf16(slice.iter().copied()) {
        out.push(ch.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
    true
}

fn parse_hex_u32(s: &str) -> Option<u32> {
    let hex = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    u32::from_str_radix(hex, 16).ok()
}

pub(crate) fn parse_gpu_engine_instance(s: &str) -> Option<GpuEngineInstance<'_>> {
    let rest = s.strip_prefix("pid_")?;
    let (pid_str, rest) = rest.split_once("_luid_")?;
    let pid = pid_str.parse::<u32>().ok()?;
    let (high_str, rest) = rest.split_once('_')?;
    let (low_str, rest) = rest.split_once("_phys_")?;
    let luid_high = parse_hex_u32(high_str)?;
    let luid_low = parse_hex_u32(low_str)?;
    let (phys_str, rest) = rest.split_once("_eng_")?;
    let phys = phys_str.parse::<u32>().ok()?;
    let (eng_str, engtype) = rest.split_once("_engtype_")?;
    let eng = eng_str.parse::<u32>().ok()?;
    if engtype.is_empty() {
        return None;
    }
    Some(GpuEngineInstance {
        pid,
        luid_high,
        luid_low,
        phys,
        eng,
        engtype,
    })
}

pub(crate) fn parse_gpu_memory_instance(s: &str) -> Option<GpuMemoryInstance> {
    let rest = s.strip_prefix("luid_")?;
    let (high_str, rest) = rest.split_once('_')?;
    let (low_str, phys_str) = rest.split_once("_phys_")?;
    let luid_high = parse_hex_u32(high_str)?;
    let luid_low = parse_hex_u32(low_str)?;
    let phys = phys_str.parse::<u32>().ok()?;
    Some(GpuMemoryInstance {
        luid_high,
        luid_low,
        phys,
    })
}

#[cfg(test)]
pub(crate) fn aggregate_gpu_samples(
    samples: &[(&str, u32, f64)],
    target_luid: (u32, u32),
) -> (f32, HashMap<u32, f32>) {
    let mut engine_totals: HashMap<(u32, u32, &str), f64> = HashMap::new();
    let mut per_pid: HashMap<u32, f32> = HashMap::new();
    for &(name, status, val) in samples {
        if !is_valid_pdh_status(status) || !val.is_finite() || val < 0.0 {
            continue;
        }
        let Some(inst) = parse_gpu_engine_instance(name) else {
            continue;
        };
        let pct = (val as f32).clamp(0.0, 100.0);
        if pct > 0.05 {
            let entry = per_pid.entry(inst.pid).or_insert(0.0);
            *entry = (*entry).max(pct);
        }
        if (inst.luid_high, inst.luid_low) == target_luid && val > 0.0 {
            *engine_totals
                .entry((inst.phys, inst.eng, inst.engtype))
                .or_insert(0.0) += val;
        }
    }
    let utilization = engine_totals
        .values()
        .copied()
        .fold(0.0_f64, f64::max)
        .clamp(0.0, 100.0) as f32;
    (utilization, per_pid)
}

#[cfg(test)]
pub(crate) fn aggregate_vram_samples(samples: &[(&str, u32, f64)], target_luid: (u32, u32)) -> u64 {
    let mut total = 0u64;
    for &(name, status, val) in samples {
        if !is_valid_pdh_status(status) || !val.is_finite() || val < 0.0 {
            continue;
        }
        if let Some(inst) = parse_gpu_memory_instance(name)
            && (inst.luid_high, inst.luid_low) == target_luid
        {
            total = total.saturating_add(val as u64);
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_gpu_sums_contexts_per_engine_and_rejects_npu_luids() {
        let gpu = GpuAdapterInfo {
            name: "GPU".into(),
            vendor_id: 0,
            dedicated_vram_bytes: 0,
            luid_high: 1,
            luid_low: 2,
            pci_addr: None,
            alias_luids: Vec::new(),
        };
        let mut totals = ProcessEngineTotals::new();
        let mut inst = GpuEngineInstance {
            pid: 42,
            luid_high: 1,
            luid_low: 2,
            phys: 0,
            eng: 0,
            engtype: "3D",
        };
        let gpus = [gpu];
        accumulate_process_engine(&mut totals, &gpus, &inst, 20.0);
        accumulate_process_engine(&mut totals, &gpus, &inst, 30.0);
        inst.eng = 1;
        accumulate_process_engine(&mut totals, &gpus, &inst, 40.0);
        inst.luid_low = 3;
        accumulate_process_engine(&mut totals, &gpus, &inst, 99.0);
        inst.pid = 43;
        accumulate_process_engine(&mut totals, &gpus, &inst, 100.0);
        let (per_pid, engines) = finish_process_engines(totals);
        assert_eq!(per_pid.get(&42), Some(&50.0));
        assert!(!per_pid.contains_key(&43));
        assert_eq!(engines.len(), 2);
        assert!(engines.iter().all(|e| e.luid == (1_u64 << 32) | 2));
    }

    #[test]
    fn npu_registration_and_sampling_survive_missing_gpu_counter() {
        let mut calls = 0;
        let handle = std::ptr::dangling_mut::<c_void>();
        let (gpu, npu) = register_engine_counters(true, |_| {
            calls += 1;
            if calls == 1 {
                std::ptr::null_mut()
            } else {
                handle
            }
        });
        assert!(gpu.is_null());
        assert_eq!(npu, handle);
        assert_eq!(calls, 2);

        unsafe extern "system" fn collect(_: *mut c_void) -> u32 {
            0
        }
        let mut collector = GpuCollector::from_adapters(Vec::new(), Vec::new());
        collector.npu_adapters.push(GpuAdapterInfo {
            name: "NPU".into(),
            vendor_id: 0,
            dedicated_vram_bytes: 0,
            luid_high: 0,
            luid_low: 1,
            pci_addr: None,
            alias_luids: Vec::new(),
        });
        collector.query = handle;
        collector.npu_engine_counter = npu;
        collector.collect_fn = Some(collect);
        collector.sample();
        assert_eq!(collector.sample().npus.len(), 1);
    }

    #[test]
    fn process_memory_registration_failures_retry_without_readding_successes() {
        thread_local! {
            static ATTEMPTS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        }
        unsafe extern "system" fn add(
            _: *mut c_void,
            path: PCWSTR,
            _: usize,
            counter: *mut *mut c_void,
        ) -> u32 {
            // SAFETY: The caller supplies a static terminated path and writable counter slot.
            let dedicated = unsafe { path.to_string() }.unwrap().contains("Dedicated");
            if dedicated {
                let attempt = ATTEMPTS.with(|a| {
                    a.set(a.get() + 1);
                    a.get()
                });
                if attempt == 1 {
                    return 1;
                }
            }
            // SAFETY: The output is writable; these mock handles are never dereferenced.
            unsafe {
                *counter = if dedicated { 1usize } else { 2usize } as *mut c_void;
            }
            0
        }
        unsafe extern "system" fn remove(_: *mut c_void) -> u32 {
            0
        }
        let mut collector = GpuCollector::from_adapters(Vec::new(), Vec::new());
        collector.query = std::ptr::dangling_mut::<c_void>();
        collector.add_counter_fn = Some(add);
        collector.remove_counter_fn = Some(remove);
        collector.set_pid_vram_columns(true, true);
        assert_eq!(collector.proc_vram_mask, 2);
        collector.set_pid_vram_columns(true, true);
        assert_eq!(collector.proc_vram_mask, 3);
        collector.set_pid_vram_columns(true, true);
        ATTEMPTS.with(|a| assert_eq!(a.get(), 2));
        collector.set_pid_vram_columns(false, false);
        assert_eq!(collector.proc_vram_mask, 0);
    }

    #[test]
    fn process_memory_counters_are_independent_and_removed_when_hidden() {
        thread_local! {
            static EVENTS: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        unsafe extern "system" fn add(
            _: *mut c_void,
            path: PCWSTR,
            _: usize,
            counter: *mut *mut c_void,
        ) -> u32 {
            // SAFETY: The tested caller passes a static NUL-terminated path and writable counter slot.
            let dedicated = unsafe { path.to_string() }.unwrap().contains("Dedicated");
            EVENTS.with_borrow_mut(|events| {
                events.push(if dedicated {
                    "add-dedicated"
                } else {
                    "add-shared"
                })
            });
            // SAFETY: counter is the caller's writable output; test handles are never dereferenced.
            unsafe {
                *counter = if dedicated { 1usize } else { 2usize } as *mut c_void;
            }
            0
        }
        unsafe extern "system" fn remove(counter: *mut c_void) -> u32 {
            EVENTS.with_borrow_mut(|events| {
                events.push(if counter as usize == 1 {
                    "remove-dedicated"
                } else {
                    "remove-shared"
                })
            });
            0
        }
        let mut collector = GpuCollector::from_adapters(Vec::new(), Vec::new());
        collector.query = std::ptr::dangling_mut::<c_void>();
        collector.add_counter_fn = Some(add);
        collector.remove_counter_fn = Some(remove);
        collector.set_pid_vram_columns(true, false);
        assert!(!collector.proc_dedicated_mem_counter.is_null());
        assert!(collector.proc_shared_mem_counter.is_null());
        collector.set_pid_vram_columns(true, false);
        collector.set_pid_vram_columns(false, true);
        assert!(collector.proc_dedicated_mem_counter.is_null());
        assert!(!collector.proc_shared_mem_counter.is_null());
        collector.set_pid_vram_columns(false, false);
        collector.set_pid_vram_columns(true, false);
        collector.set_pid_vram_columns(false, false);
        EVENTS.with_borrow(|events| {
            assert_eq!(
                *events,
                [
                    "add-dedicated",
                    "remove-dedicated",
                    "add-shared",
                    "remove-shared",
                    "add-dedicated",
                    "remove-dedicated",
                ]
            )
        });
    }

    #[test]
    fn gpu_collector_initializes_and_samples_without_panic() {
        let mut gpu = GpuCollector::new();
        let s1 = gpu.sample();
        let s2 = gpu.sample();
        assert!((0.0..=100.0).contains(&s1.utilization_percent));
        assert!((0.0..=100.0).contains(&s2.utilization_percent));
    }

    #[test]
    fn parses_pdh_engine_instance_case_and_leading_zeros() {
        let a = parse_gpu_engine_instance(
            "pid_1036_luid_0x00000000_0x00006C88_phys_0_eng_10_engtype_3D",
        )
        .unwrap();
        assert_eq!(a.pid, 1036);
        assert_eq!(a.luid_high, 0);
        assert_eq!(a.luid_low, 0x6C88);
        assert_eq!(a.phys, 0);
        assert_eq!(a.eng, 10);
        assert_eq!(a.engtype, "3D");

        let b = parse_gpu_engine_instance(
            "pid_42_luid_0X1_0x6f4bac8f_phys_1_eng_3_engtype_Video_Decode",
        )
        .unwrap();
        assert_eq!(b.pid, 42);
        assert_eq!(b.luid_high, 1);
        assert_eq!(b.luid_low, 0x6f4b_ac8f);
        assert_eq!(b.phys, 1);
        assert_eq!(b.eng, 3);
        assert_eq!(b.engtype, "Video_Decode");

        assert!(parse_gpu_engine_instance("invalid_instance").is_none());
        assert!(parse_gpu_engine_instance("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_").is_none());
    }

    #[test]
    fn parses_pdh_memory_instance() {
        let m = parse_gpu_memory_instance("luid_0x00000000_0x00006C88_phys_0").unwrap();
        assert_eq!(m.luid_high, 0);
        assert_eq!(m.luid_low, 0x6C88);
        assert_eq!(m.phys, 0);
    }

    #[test]
    fn aggregates_dual_gpu_and_multi_engine_like_taskmgr() {
        let target_luid = (0x0, 0x1_A2B3);
        let igpu_luid = "0x00000000_0x00009999";
        let dgpu_luid = "0x00000000_0x0001a2b3";

        let samples = [
            // dGPU: two processes share 3D eng_0 (4.0 + 3.0 = 7.0%)
            (
                &*format!("pid_100_luid_{dgpu_luid}_phys_0_eng_0_engtype_3D"),
                PDH_CSTATUS_VALID_DATA,
                4.0,
            ),
            (
                &*format!("pid_200_luid_{dgpu_luid}_phys_0_eng_0_engtype_3D"),
                PDH_CSTATUS_NEW_DATA,
                3.0,
            ),
            // dGPU: pid 100 also uses Copy eng_1 (2.5%) — should NOT add to 3D's 7.0%
            (
                &*format!("pid_100_luid_{dgpu_luid}_phys_0_eng_1_engtype_Copy"),
                PDH_CSTATUS_VALID_DATA,
                2.5,
            ),
            // iGPU: heavy 85% load on another LUID — must be excluded from dGPU total
            (
                &*format!("pid_300_luid_{igpu_luid}_phys_0_eng_0_engtype_3D"),
                PDH_CSTATUS_VALID_DATA,
                85.0,
            ),
            // Invalid PDH status & negative value — must be ignored
            (
                &*format!("pid_400_luid_{dgpu_luid}_phys_0_eng_0_engtype_3D"),
                0xC000_0BC6,
                99.0,
            ),
            (
                &*format!("pid_401_luid_{dgpu_luid}_phys_0_eng_0_engtype_3D"),
                PDH_CSTATUS_VALID_DATA,
                -5.0,
            ),
        ];

        let refs: Vec<(&str, u32, f64)> = samples.iter().map(|(s, st, v)| (*s, *st, *v)).collect();
        let (total, per_pid) = aggregate_gpu_samples(&refs, target_luid);
        assert!((total - 7.0).abs() < 1e-4, "expected 7.0, got {total}");
        assert!((per_pid[&100] - 4.0).abs() < 1e-4);
        assert!((per_pid[&200] - 3.0).abs() < 1e-4);
        assert!((per_pid[&300] - 85.0).abs() < 1e-4);
        assert!(!per_pid.contains_key(&400));
        assert!(!per_pid.contains_key(&401));
    }

    #[test]
    fn aggregates_vram_by_luid_across_processes() {
        let samples = [
            (
                "luid_0x00000000_0x0001A2B3_phys_0",
                PDH_CSTATUS_VALID_DATA,
                1_500_000_000.0,
            ),
            (
                "luid_0x00000000_0x0001a2b3_phys_1",
                PDH_CSTATUS_NEW_DATA,
                500_000_000.0,
            ),
            (
                "luid_0x00000000_0x00009999_phys_0",
                PDH_CSTATUS_VALID_DATA,
                9_000_000_000.0,
            ),
            ("luid_0x00000000_0x0001a2b3_phys_2", 0xC000_0BC6, 123_456.0),
        ];
        assert_eq!(
            aggregate_vram_samples(&samples, (0, 0x1_A2B3)),
            2_000_000_000
        );
    }

    #[test]
    fn skips_software_and_basic_render_adapters() {
        assert!(is_software_adapter(
            DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32,
            0x10DE,
            0x2800,
            "WARP",
        ));
        assert!(is_software_adapter(0, 0x1414, 0x008c, "Remote Display"));
        assert!(is_software_adapter(
            0,
            0,
            0,
            "Microsoft Basic Render Driver"
        ));
        assert!(!is_software_adapter(
            0,
            0x10DE,
            0x2D18,
            "NVIDIA GeForce RTX 5070 Laptop GPU",
        ));

        let adapters = [
            GpuAdapterInfo {
                name: "AMD Radeon(TM) Graphics".to_owned(),
                vendor_id: 0x1002,
                dedicated_vram_bytes: 512 * 1024 * 1024,
                luid_high: 0,
                luid_low: 0x9999,
                pci_addr: None,
                alias_luids: Vec::new(),
            },
            GpuAdapterInfo {
                name: "NVIDIA GeForce RTX 5070 Laptop GPU".to_owned(),
                vendor_id: 0x10DE,
                dedicated_vram_bytes: 8 * 1024 * 1024 * 1024,
                luid_high: 0,
                luid_low: 0x1_A2B3,
                pci_addr: None,
                alias_luids: Vec::new(),
            },
        ];
        let picked = select_primary_gpu(&adapters).unwrap();
        assert_eq!(picked.name, "NVIDIA GeForce RTX 5070 Laptop GPU");
        assert_eq!((picked.luid_high, picked.luid_low), (0, 0x1_A2B3));
    }

    #[test]
    fn classifies_four_gpu_engines_and_assigns_nvml_one_to_one() {
        assert_eq!(classify_engine_bucket("3D"), EngineBucket::ThreeD);
        assert_eq!(classify_engine_bucket("Copy"), EngineBucket::Copy);
        assert_eq!(
            classify_engine_bucket("VideoEncode"),
            EngineBucket::VideoEncode
        );
        assert_eq!(
            classify_engine_bucket("Video_Decode"),
            EngineBucket::VideoDecode
        );

        let devices = [NvmlDevice {
            handle: std::ptr::null_mut(),
            name: "NVIDIA GeForce RTX 4090".to_owned(),
            pci_bus_device: Some((1, 0)),
        }];
        let single_adapter = [GpuAdapterInfo {
            name: "NVIDIA GeForce RTX 4090".to_owned(),
            vendor_id: 0x10DE,
            dedicated_vram_bytes: 24 * 1024 * 1024 * 1024,
            luid_high: 0,
            luid_low: 0x1001,
            pci_addr: Some(PciAddress {
                bus: 1,
                device: 0,
                function: 0,
            }),
            alias_luids: Vec::new(),
        }];
        assert_eq!(
            assign_nvml_devices(&single_adapter, &devices),
            vec![Some(0)]
        );

        // Two same-named NVIDIA adapters with different PCI addresses and only one NVML device
        // must never bind the same NVML device twice or guess when PCI is absent.
        let dual_same_name_no_pci = [
            GpuAdapterInfo {
                name: "NVIDIA GeForce RTX 4090".to_owned(),
                vendor_id: 0x10DE,
                dedicated_vram_bytes: 24 * 1024 * 1024 * 1024,
                luid_high: 0,
                luid_low: 0x1001,
                pci_addr: None,
                alias_luids: Vec::new(),
            },
            GpuAdapterInfo {
                name: "NVIDIA GeForce RTX 4090".to_owned(),
                vendor_id: 0x10DE,
                dedicated_vram_bytes: 24 * 1024 * 1024 * 1024,
                luid_high: 0,
                luid_low: 0x1002,
                pci_addr: None,
                alias_luids: Vec::new(),
            },
        ];
        assert_eq!(
            assign_nvml_devices(&dual_same_name_no_pci, &devices),
            vec![None, None]
        );
    }

    #[test]
    fn deduplicates_gpus_by_luid_and_trusted_pci_without_merging_distinct_cards() {
        let laptop_dgpu_pci = Some(PciAddress {
            bus: 1,
            device: 0,
            function: 0,
        });
        let second_slot_pci = Some(PciAddress {
            bus: 2,
            device: 0,
            function: 0,
        });
        let raw = vec![
            // Real dGPU
            GpuAdapterInfo {
                name: "NVIDIA GeForce RTX 4070 Laptop GPU".to_owned(),
                vendor_id: 0x10DE,
                dedicated_vram_bytes: 8 * 1024 * 1024 * 1024,
                luid_high: 0,
                luid_low: 0x1001,
                pci_addr: laptop_dgpu_pci,
                alias_luids: Vec::new(),
            },
            // Duplicate dGPU with different LUID but identical trusted PCI address
            GpuAdapterInfo {
                name: "NVIDIA GeForce RTX 4070 Laptop GPU".to_owned(),
                vendor_id: 0x10DE,
                dedicated_vram_bytes: 8 * 1024 * 1024 * 1024,
                luid_high: 0,
                luid_low: 0x1002,
                pci_addr: laptop_dgpu_pci,
                alias_luids: Vec::new(),
            },
            // Duplicate exact LUID
            GpuAdapterInfo {
                name: "NVIDIA GeForce RTX 4070 Laptop GPU".to_owned(),
                vendor_id: 0x10DE,
                dedicated_vram_bytes: 8 * 1024 * 1024 * 1024,
                luid_high: 0,
                luid_low: 0x1001,
                pci_addr: None,
                alias_luids: Vec::new(),
            },
            // Genuine second identical GPU in another PCI slot (must NOT merge)
            GpuAdapterInfo {
                name: "NVIDIA GeForce RTX 4070 Laptop GPU".to_owned(),
                vendor_id: 0x10DE,
                dedicated_vram_bytes: 8 * 1024 * 1024 * 1024,
                luid_high: 0,
                luid_low: 0x1003,
                pci_addr: second_slot_pci,
                alias_luids: Vec::new(),
            },
            // Integrated GPU with no PCI info (must remain preserved)
            GpuAdapterInfo {
                name: "AMD Radeon(TM) Graphics".to_owned(),
                vendor_id: 0x1002,
                dedicated_vram_bytes: 512 * 1024 * 1024,
                luid_high: 0,
                luid_low: 0x2001,
                pci_addr: None,
                alias_luids: Vec::new(),
            },
        ];

        let deduped = deduplicate_gpu_adapters(raw);
        assert_eq!(deduped.len(), 3);
        let first = deduped.iter().find(|g| g.luid_low == 0x1001).unwrap();
        assert_eq!(first.dedicated_vram_bytes, 8 * 1024 * 1024 * 1024);
        assert!(first.matches_luid(0, 0x1001));
        assert!(first.matches_luid(0, 0x1002));
        assert!(!first.matches_luid(0, 0x1003));

        // Alias LUID process engine samples map onto the canonical LUID.
        let mut totals = ProcessEngineTotals::new();
        let alias_inst = GpuEngineInstance {
            pid: 77,
            luid_high: 0,
            luid_low: 0x1002,
            phys: 0,
            eng: 0,
            engtype: "3D",
        };
        accumulate_process_engine(&mut totals, &deduped, &alias_inst, 35.0);
        let (per_pid, engines) = finish_process_engines(totals);
        assert_eq!(per_pid.get(&77), Some(&35.0));
        assert_eq!(engines.len(), 1);
        assert_eq!(engines[0].luid, 0x1001);
    }

    #[test]
    fn identifies_and_separates_npu_from_gpu_list() {
        assert!(is_npu_adapter_name("Intel(R) AI Boost"));
        assert!(is_npu_adapter_name("AMD XDNA NPU"));
        assert!(is_npu_adapter_name("Qualcomm(R) Hexagon(TM) NPU"));
        assert!(!is_npu_adapter_name("NVIDIA GeForce RTX 4090"));
        assert!(!is_npu_adapter_name("AMD Radeon(TM) Graphics"));

        let dxgi = vec![
            GpuAdapterInfo {
                name: "NVIDIA GeForce RTX 4090".to_owned(),
                vendor_id: 0x10DE,
                dedicated_vram_bytes: 24 * 1024 * 1024 * 1024,
                luid_high: 0,
                luid_low: 0x1001,
                pci_addr: None,
                alias_luids: Vec::new(),
            },
            GpuAdapterInfo {
                name: "Intel(R) AI Boost".to_owned(),
                vendor_id: 0x8086,
                dedicated_vram_bytes: 0,
                luid_high: 0,
                luid_low: 0x2002,
                pci_addr: None,
                alias_luids: Vec::new(),
            },
        ];
        let dxcore_npus = vec![GpuAdapterInfo {
            name: "Intel(R) AI Boost".to_owned(),
            vendor_id: 0x8086,
            dedicated_vram_bytes: 0,
            luid_high: 0,
            luid_low: 0x2002,
            pci_addr: None,
            alias_luids: Vec::new(),
        }];
        let (gpus, npus) = split_gpu_and_npu_adapters(dxgi, dxcore_npus);
        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].name, "NVIDIA GeForce RTX 4090");
        assert_eq!(npus.len(), 1);
        assert_eq!(npus[0].name, "Intel(R) AI Boost");
        assert_eq!(npus[0].luid_u64(), 0x2002);
    }
}

//! Андервольт и частоты видеокарты NVIDIA через NVML (`libnvidia-ml.so.1`).
//!
//! Чтение текущих смещений и пределов работает от обычного пользователя.
//! Запись (`nvmlDeviceSetGpcClkVfOffset`, `nvmlDeviceSetMemClkVfOffset`,
//! `nvmlDeviceSetGpuLockedClocks`) требует прав root: если процесс запущен не
//! от root, вызывается `sudo -n /usr/bin/linux-legion --gpu-uv …` (правило
//! `/etc/sudoers.d/linux-legion` разрешает только эту команду для группы wheel).
//! Спящую дискретную карту (D3cold) не трогает и не будит.

use super::sensors;
use std::ffi::{c_char, c_int, c_uint, c_void};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::OnceLock;

const SUDOERS_PATH: &str = "/etc/sudoers.d/linux-legion";
const INSTALLED_BIN: &str = "/usr/bin/linux-legion";

const NVML_SUCCESS: c_int = 0;
const NVML_CLOCK_GRAPHICS: c_uint = 0;

/// Безопасные пределы для пользовательских настроек (МГц).
pub const SAFE_CORE_MIN: i32 = -300;
pub const SAFE_CORE_MAX: i32 = 400;
pub const SAFE_MEM_MIN: i32 = -500;
pub const SAFE_MEM_MAX: i32 = 2500;
pub const SAFE_CLOCK_MIN: u32 = 1200;

/// Настройки андервольта NVIDIA (кривая V/F + потолок частоты + память).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuUvConfig {
    /// Положительный сдвиг кривой V/F ядра (МГц): выше частота при том же напряжении.
    pub core_offset: i32,
    /// Сдвиг частоты видеопамяти (МГц, NVML: +1000 МГц = +2000 MT/s для GDDR7).
    pub mem_offset: i32,
    /// Потолок частоты ядра (МГц); `0` — без ограничения.
    pub max_clock: u32,
}

impl Default for GpuUvConfig {
    fn default() -> Self {
        Self {
            core_offset: 200,
            mem_offset: 1000,
            max_clock: 2400,
        }
    }
}

/// Текущее состояние NVML и пределы карты.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct GpuUvState {
    pub available: bool,
    pub sleeping: bool,
    pub can_apply: bool,
    pub core_offset: i32,
    pub core_min: i32,
    pub core_max: i32,
    pub mem_offset: i32,
    pub mem_min: i32,
    pub mem_max: i32,
    pub max_gr_clock: u32,
    /// Последний потолок частоты, применённый этим процессом (`0` — нет).
    pub applied_max_clock: u32,
}

impl GpuUvState {
    pub fn core_range(&self) -> (i32, i32) {
        let lo = self.core_min.max(SAFE_CORE_MIN);
        let hi = self.core_max.min(SAFE_CORE_MAX);
        if lo < hi { (lo, hi) } else { (SAFE_CORE_MIN, SAFE_CORE_MAX) }
    }

    pub fn mem_range(&self) -> (i32, i32) {
        let lo = self.mem_min.max(SAFE_MEM_MIN);
        let hi = self.mem_max.min(SAFE_MEM_MAX);
        if lo < hi { (lo, hi) } else { (SAFE_MEM_MIN, SAFE_MEM_MAX) }
    }

    pub fn clock_range(&self) -> (u32, u32) {
        let hi = self.max_gr_clock.max(2400);
        (SAFE_CLOCK_MIN.min(hi), hi)
    }
}

static SIMULATED: AtomicBool = AtomicBool::new(false);
static SIM_CORE: AtomicI32 = AtomicI32::new(0);
static SIM_MEM: AtomicI32 = AtomicI32::new(0);
static SIM_MAX_CLK: AtomicU32 = AtomicU32::new(0);
/// Последний потолок частоты, выставленный этим процессом (NVML не умеет его читать обратно).
static LAST_MAX_CLK: AtomicU32 = AtomicU32::new(0);
static LAST_LOCKED: AtomicBool = AtomicBool::new(false);

pub fn set_simulated(on: bool) {
    SIMULATED.store(on, Ordering::Relaxed);
}

fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

fn can_apply_now() -> bool {
    if SIMULATED.load(Ordering::Relaxed) || is_root() {
        return true;
    }
    if !Path::new(INSTALLED_BIN).exists() {
        return false;
    }
    // `/etc/sudoers.d/` обычно закрыт правами 0750 root:root, поэтому
    // проверяем разрешение через `sudo -n -l` (кэшируем результат).
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| {
        Command::new("sudo")
            .args(["-n", "-l", INSTALLED_BIN, "--gpu-uv", "off"])
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

type NvmlDevice = *mut c_void;

struct NvmlLib {
    _handle: *mut c_void,
    init: unsafe extern "C" fn() -> c_int,
    get_handle: unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> c_int,
    get_gpc_minmax: unsafe extern "C" fn(NvmlDevice, *mut c_int, *mut c_int) -> c_int,
    get_gpc_offset: unsafe extern "C" fn(NvmlDevice, *mut c_int) -> c_int,
    set_gpc_offset: unsafe extern "C" fn(NvmlDevice, c_int) -> c_int,
    get_mem_minmax: unsafe extern "C" fn(NvmlDevice, *mut c_int, *mut c_int) -> c_int,
    get_mem_offset: unsafe extern "C" fn(NvmlDevice, *mut c_int) -> c_int,
    set_mem_offset: unsafe extern "C" fn(NvmlDevice, c_int) -> c_int,
    get_max_clock: unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> c_int,
    set_locked_clocks: unsafe extern "C" fn(NvmlDevice, c_uint, c_uint) -> c_int,
    reset_locked_clocks: unsafe extern "C" fn(NvmlDevice) -> c_int,
}

unsafe impl Send for NvmlLib {}
unsafe impl Sync for NvmlLib {}

static NVML: OnceLock<Option<NvmlLib>> = OnceLock::new();

unsafe fn sym<T>(handle: *mut c_void, name: &[u8]) -> Option<T> {
    let p = libc::dlsym(handle, name.as_ptr() as *const c_char);
    if p.is_null() { None } else { Some(std::mem::transmute_copy(&p)) }
}

fn nvml() -> Option<&'static NvmlLib> {
    NVML.get_or_init(|| unsafe {
        let h = libc::dlopen(b"libnvidia-ml.so.1\0".as_ptr() as *const c_char, libc::RTLD_LAZY);
        if h.is_null() {
            return None;
        }
        let lib = NvmlLib {
            _handle: h,
            init: sym(h, b"nvmlInit_v2\0")?,
            get_handle: sym(h, b"nvmlDeviceGetHandleByIndex_v2\0")?,
            get_gpc_minmax: sym(h, b"nvmlDeviceGetGpcClkMinMaxVfOffset\0")?,
            get_gpc_offset: sym(h, b"nvmlDeviceGetGpcClkVfOffset\0")?,
            set_gpc_offset: sym(h, b"nvmlDeviceSetGpcClkVfOffset\0")?,
            get_mem_minmax: sym(h, b"nvmlDeviceGetMemClkMinMaxVfOffset\0")?,
            get_mem_offset: sym(h, b"nvmlDeviceGetMemClkVfOffset\0")?,
            set_mem_offset: sym(h, b"nvmlDeviceSetMemClkVfOffset\0")?,
            get_max_clock: sym(h, b"nvmlDeviceGetMaxClockInfo\0")?,
            set_locked_clocks: sym(h, b"nvmlDeviceSetGpuLockedClocks\0")?,
            reset_locked_clocks: sym(h, b"nvmlDeviceResetGpuLockedClocks\0")?,
        };
        if (lib.init)() != NVML_SUCCESS {
            return None;
        }
        Some(lib)
    })
    .as_ref()
}

fn device_handle(lib: &NvmlLib) -> Option<NvmlDevice> {
    let mut dev: NvmlDevice = std::ptr::null_mut();
    let rc = unsafe { (lib.get_handle)(0, &mut dev) };
    (rc == NVML_SUCCESS && !dev.is_null()).then_some(dev)
}

/// Прочитать состояние NVML. Спящую карту (D3cold) не будит.
pub fn read() -> GpuUvState {
    if SIMULATED.load(Ordering::Relaxed) {
        return GpuUvState {
            available: true,
            sleeping: false,
            can_apply: true,
            core_offset: SIM_CORE.load(Ordering::Relaxed),
            core_min: -1000,
            core_max: 1000,
            mem_offset: SIM_MEM.load(Ordering::Relaxed),
            mem_min: -2000,
            mem_max: 6000,
            max_gr_clock: 3090,
            applied_max_clock: SIM_MAX_CLK.load(Ordering::Relaxed),
        };
    }
    let (present, sleeping) = sensors::nvidia_status();
    if !present {
        return GpuUvState::default();
    }
    if sleeping {
        return GpuUvState {
            available: true,
            sleeping: true,
            can_apply: can_apply_now(),
            core_min: SAFE_CORE_MIN,
            core_max: SAFE_CORE_MAX,
            mem_min: SAFE_MEM_MIN,
            mem_max: SAFE_MEM_MAX,
            max_gr_clock: 3090,
            applied_max_clock: LAST_MAX_CLK.load(Ordering::Relaxed),
            ..Default::default()
        };
    }
    let Some(lib) = nvml() else { return GpuUvState::default() };
    let Some(dev) = device_handle(lib) else { return GpuUvState::default() };

    let mut gpc_min = SAFE_CORE_MIN;
    let mut gpc_max = SAFE_CORE_MAX;
    let mut gpc_cur = 0;
    let mut mem_min = SAFE_MEM_MIN;
    let mut mem_max = SAFE_MEM_MAX;
    let mut mem_cur = 0;
    let mut max_gr: c_uint = 3090;

    unsafe {
        let rc_gpc = (lib.get_gpc_minmax)(dev, &mut gpc_min, &mut gpc_max);
        if rc_gpc != NVML_SUCCESS {
            return GpuUvState::default();
        }
        let _ = (lib.get_gpc_offset)(dev, &mut gpc_cur);
        let _ = (lib.get_mem_minmax)(dev, &mut mem_min, &mut mem_max);
        let _ = (lib.get_mem_offset)(dev, &mut mem_cur);
        let _ = (lib.get_max_clock)(dev, NVML_CLOCK_GRAPHICS, &mut max_gr);
    }

    GpuUvState {
        available: true,
        sleeping: false,
        can_apply: can_apply_now(),
        core_offset: gpc_cur,
        core_min: gpc_min,
        core_max: gpc_max,
        mem_offset: mem_cur,
        mem_min,
        mem_max,
        max_gr_clock: max_gr,
        applied_max_clock: LAST_MAX_CLK.load(Ordering::Relaxed),
    }
}

fn clamp_cfg(cfg: GpuUvConfig, st: &GpuUvState) -> GpuUvConfig {
    let (cmin, cmax) = st.core_range();
    let (mmin, mmax) = st.mem_range();
    let (kmin, kmax) = st.clock_range();
    GpuUvConfig {
        core_offset: cfg.core_offset.clamp(cmin, cmax),
        mem_offset: cfg.mem_offset.clamp(mmin, mmax),
        max_clock: if cfg.max_clock == 0 { 0 } else { cfg.max_clock.clamp(kmin, kmax) },
    }
}

fn apply_direct(cfg: Option<GpuUvConfig>) -> Result<Vec<String>, String> {
    let st = read();
    if !st.available {
        return Err("видеокарта NVIDIA или libnvidia-ml не найдены".into());
    }
    if st.sleeping {
        return Ok(Vec::new());
    }
    let lib = nvml().ok_or_else(|| "не удалось загрузить libnvidia-ml.so.1".to_string())?;
    let dev = device_handle(lib).ok_or_else(|| "не удалось открыть устройство NVIDIA #0".to_string())?;

    let mut done = Vec::new();
    match cfg {
        None => {
            let rc_r = unsafe { (lib.reset_locked_clocks)(dev) };
            if rc_r != NVML_SUCCESS {
                return Err(format!("NVML reset_locked_clocks: код {rc_r}"));
            }
            let rc_g = unsafe { (lib.set_gpc_offset)(dev, 0) };
            if rc_g != NVML_SUCCESS {
                return Err(format!("NVML set_gpc_offset(0): код {rc_g}"));
            }
            let rc_m = unsafe { (lib.set_mem_offset)(dev, 0) };
            if rc_m != NVML_SUCCESS {
                return Err(format!("NVML set_mem_offset(0): код {rc_m}"));
            }
            LAST_MAX_CLK.store(0, Ordering::Relaxed);
            LAST_LOCKED.store(false, Ordering::Relaxed);
            done.push("gpu_uv=выкл".into());
        }
        Some(raw) => {
            let c = clamp_cfg(raw, &st);
            let rc_g = unsafe { (lib.set_gpc_offset)(dev, c.core_offset) };
            if rc_g != NVML_SUCCESS {
                return Err(format!("NVML set_gpc_offset({}): код {rc_g}", c.core_offset));
            }
            let rc_m = unsafe { (lib.set_mem_offset)(dev, c.mem_offset) };
            if rc_m != NVML_SUCCESS {
                return Err(format!("NVML set_mem_offset({}): код {rc_m}", c.mem_offset));
            }
            if c.max_clock > 0 {
                let rc_l = unsafe { (lib.set_locked_clocks)(dev, 0, c.max_clock) };
                if rc_l != NVML_SUCCESS {
                    return Err(format!("NVML set_locked_clocks(0, {}): код {rc_l}", c.max_clock));
                }
                LAST_MAX_CLK.store(c.max_clock, Ordering::Relaxed);
                LAST_LOCKED.store(true, Ordering::Relaxed);
            } else {
                let rc_r = unsafe { (lib.reset_locked_clocks)(dev) };
                if rc_r != NVML_SUCCESS {
                    return Err(format!("NVML reset_locked_clocks: код {rc_r}"));
                }
                LAST_MAX_CLK.store(0, Ordering::Relaxed);
                LAST_LOCKED.store(false, Ordering::Relaxed);
            }
            done.push(format_summary(c));
        }
    }
    Ok(done)
}

fn format_summary(c: GpuUvConfig) -> String {
    let mut parts = vec![format!("ядро {:+} МГц", c.core_offset)];
    if c.mem_offset != 0 {
        parts.push(format!("память {:+} МГц", c.mem_offset));
    }
    if c.max_clock > 0 {
        parts.push(format!("≤ {} МГц", c.max_clock));
    }
    format!("gpu_uv ({})", parts.join(", "))
}

/// Применить андервольт (`Some(cfg)`) или сбросить (`None`).
/// Идемпотентно: если текущие значения уже совпадают, `sudo` не вызывается.
pub fn apply(cfg: Option<GpuUvConfig>, force: bool) -> Result<Vec<String>, String> {
    if SIMULATED.load(Ordering::Relaxed) {
        return match cfg {
            None => {
                let changed = force
                    || SIM_CORE.load(Ordering::Relaxed) != 0
                    || SIM_MEM.load(Ordering::Relaxed) != 0
                    || SIM_MAX_CLK.load(Ordering::Relaxed) != 0;
                SIM_CORE.store(0, Ordering::Relaxed);
                SIM_MEM.store(0, Ordering::Relaxed);
                SIM_MAX_CLK.store(0, Ordering::Relaxed);
                Ok(if changed { vec!["gpu_uv=выкл".into()] } else { Vec::new() })
            }
            Some(c) => {
                let c = clamp_cfg(c, &read());
                let changed = force
                    || SIM_CORE.load(Ordering::Relaxed) != c.core_offset
                    || SIM_MEM.load(Ordering::Relaxed) != c.mem_offset
                    || SIM_MAX_CLK.load(Ordering::Relaxed) != c.max_clock;
                SIM_CORE.store(c.core_offset, Ordering::Relaxed);
                SIM_MEM.store(c.mem_offset, Ordering::Relaxed);
                SIM_MAX_CLK.store(c.max_clock, Ordering::Relaxed);
                Ok(if changed { vec![format_summary(c)] } else { Vec::new() })
            }
        };
    }

    let st = read();
    if !st.available || st.sleeping {
        return Ok(Vec::new());
    }

    // Идемпотентность: без нужды не дергаем sudo.
    if !force {
        match cfg {
            None => {
                if st.core_offset == 0 && st.mem_offset == 0 && !LAST_LOCKED.load(Ordering::Relaxed) {
                    return Ok(Vec::new());
                }
            }
            Some(raw) => {
                let c = clamp_cfg(raw, &st);
                let clk_match = if c.max_clock > 0 {
                    LAST_LOCKED.load(Ordering::Relaxed) && LAST_MAX_CLK.load(Ordering::Relaxed) == c.max_clock
                } else {
                    !LAST_LOCKED.load(Ordering::Relaxed)
                };
                if st.core_offset == c.core_offset && st.mem_offset == c.mem_offset && clk_match {
                    return Ok(Vec::new());
                }
            }
        }
    }

    if is_root() {
        return apply_direct(cfg);
    }

    let mut cmd = Command::new("sudo");
    cmd.arg("-n").arg(INSTALLED_BIN).arg("--gpu-uv");
    match cfg {
        None => {
            cmd.arg("off");
        }
        Some(raw) => {
            let c = clamp_cfg(raw, &st);
            cmd.arg("set")
                .arg(c.core_offset.to_string())
                .arg(c.mem_offset.to_string())
                .arg(c.max_clock.to_string());
        }
    }
    let out = cmd.output().map_err(|e| format!("sudo: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if stderr.contains("password") || stderr.contains("пароль") || stderr.contains("not allowed") {
            return Err(format!("нет прав sudo для NVIDIA — установите {SUDOERS_PATH} (переустановите пакет)"));
        }
        return Err(if stderr.is_empty() { "не удалось применить андервольт NVIDIA".into() } else { stderr });
    }

    match cfg {
        None => {
            LAST_MAX_CLK.store(0, Ordering::Relaxed);
            LAST_LOCKED.store(false, Ordering::Relaxed);
            Ok(vec!["gpu_uv=выкл".into()])
        }
        Some(raw) => {
            let c = clamp_cfg(raw, &st);
            LAST_MAX_CLK.store(c.max_clock, Ordering::Relaxed);
            LAST_LOCKED.store(c.max_clock > 0, Ordering::Relaxed);
            Ok(vec![format_summary(c)])
        }
    }
}

/// Разбор и выполнение `--gpu-uv <off | set <core> <mem> <max_clock>>` (вызывается через `sudo -n`).
pub fn run_cli(args: &[String]) -> Result<Vec<String>, String> {
    match args {
        [cmd] if cmd == "off" => apply_direct(None),
        [cmd, core, mem, max_clk] if cmd == "set" => {
            let core_offset = core.parse::<i32>().map_err(|_| format!("некорректный core_offset: {core}"))?;
            let mem_offset = mem.parse::<i32>().map_err(|_| format!("некорректный mem_offset: {mem}"))?;
            let max_clock = max_clk.parse::<u32>().map_err(|_| format!("некорректный max_clock: {max_clk}"))?;
            apply_direct(Some(GpuUvConfig { core_offset, mem_offset, max_clock }))
        }
        _ => Err("использование: linux-legion --gpu-uv <off | set CORE_MHZ MEM_MHZ MAX_CLK_MHZ>".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_roundtrip_and_clamp() {
        set_simulated(true);
        let st = read();
        assert!(st.available && st.can_apply);
        let done = apply(Some(GpuUvConfig { core_offset: 999, mem_offset: 9999, max_clock: 2400 }), true).unwrap();
        assert!(!done.is_empty());
        let st2 = read();
        assert_eq!(st2.core_offset, SAFE_CORE_MAX);
        assert_eq!(st2.mem_offset, SAFE_MEM_MAX);
        assert_eq!(st2.applied_max_clock, 2400);
        // Идемпотентный повтор без изменений
        assert!(apply(Some(GpuUvConfig { core_offset: SAFE_CORE_MAX, mem_offset: SAFE_MEM_MAX, max_clock: 2400 }), false).unwrap().is_empty());
        // Сброс
        let off = apply(None, true).unwrap();
        assert_eq!(off, vec!["gpu_uv=выкл"]);
        let st3 = read();
        assert_eq!(st3.core_offset, 0);
        assert_eq!(st3.mem_offset, 0);
        assert_eq!(st3.applied_max_clock, 0);
    }
}

/// Перезапуск `nvidia-powerd` после выхода из сна: служба теряет управление мощностью ноутбучной карты,
/// и та застревает в P4 (память на нижней ступени, ~100 Вт под нагрузкой) до перезагрузки; перезапуск
/// сразу возвращает P0. Ничего не делает, если служба не запущена (нет Dynamic Boost). Не от root —
/// через `sudo -n /usr/bin/linux-legion --gpu-powerd restart` (правило в `/etc/sudoers.d/linux-legion`).
pub fn restart_powerd() -> Result<Vec<String>, String> {
    if SIMULATED.load(Ordering::Relaxed) {
        return Ok(Vec::new());
    }
    let active = Command::new("systemctl")
        .args(["is-active", "--quiet", "nvidia-powerd.service"])
        .status()
        .is_ok_and(|s| s.success());
    if !active {
        return Ok(Vec::new());
    }
    let out = if is_root() {
        Command::new("systemctl").args(["restart", "nvidia-powerd.service"]).output()
    } else {
        Command::new("sudo").args(["-n", INSTALLED_BIN, "--gpu-powerd", "restart"]).output()
    }
    .map_err(|e| format!("nvidia-powerd: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if stderr.contains("password") || stderr.contains("пароль") || stderr.contains("not allowed") {
            return Err(format!("нет прав sudo для nvidia-powerd — установите {SUDOERS_PATH} (переустановите пакет)"));
        }
        return Err(if stderr.is_empty() { "не удалось перезапустить nvidia-powerd".into() } else { stderr });
    }
    Ok(vec!["nvidia-powerd перезапущен".into()])
}

/// `--gpu-powerd restart` (вызывается через `sudo -n`).
pub fn run_powerd_cli(args: &[String]) -> Result<Vec<String>, String> {
    match args {
        [cmd] if cmd == "restart" && is_root() => restart_powerd(),
        [cmd] if cmd == "restart" => Err("нужны права root".into()),
        _ => Err("использование: linux-legion --gpu-powerd restart".into()),
    }
}

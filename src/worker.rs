//! Фоновый поток: опрашивает датчики и sysfs, общается с контроллером
//! подсветки и выполняет команды UI. Результаты уходят в сигналы
//! (`set()` потокобезопасен); читать сигналы отсюда нельзя.

use crate::autoapply::{self, Flag, Profile, Saved, ServiceState};
use crate::hw::battery::{self, Battery, ChargeType};
use crate::hw::cpufreq::{self, Epp};
use crate::hw::device::{self, SystemInfo, Toggle, Toggles};
use crate::hw::fans::{self, Fan};
use crate::hw::nvidia::{self, GpuUvConfig, GpuUvState};
use crate::hw::power::{self, PowerMode, PowerState, Tunable};
use crate::hw::rapl::{self, Rapl};
use crate::hw::sensors::{Gpu, Sampler, Sensors};
use crate::hw::sysfs;
use crate::hw::tcc::{self, Tcc};
use crate::spectrum::device::{Error as KbError, KeyMatrix, Keyboard};
use crate::spectrum::protocol::{Effect, Rgb};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use syngui::prelude::*;

/// Разделы, от которых зависит частота опроса.
pub mod page {
    pub const HOME: u8 = 0;
    pub const POWER: u8 = 1;
    pub const LIGHTING: u8 = 2;
}

const SYSFS_POLL: Duration = Duration::from_millis(1000);
/// Видеокарту опрашиваем реже, на батарее — ещё реже.
const GPU_POLL_AC: Duration = Duration::from_secs(2);
const GPU_POLL_BATTERY: Duration = Duration::from_secs(10);
const RGB_FRAME: Duration = Duration::from_millis(100);
const RGB_STATUS: Duration = Duration::from_millis(1500);
const RGB_RETRY: Duration = Duration::from_secs(3);

pub enum Job {
    SetPowerMode(PowerMode),
    SetTunable(String, i64),
    SetFanTarget(u8, u32),
    SetChargeType(ChargeType),
    SetToggle(Toggle, bool),
    RgbProfile(u8),
    RgbBrightness(u8),
    RgbLogo(bool),
    /// Перечитать слои профиля в `rgb_effects`.
    RgbLoad(u8),
    RgbWrite(u8, Vec<Effect>),
    RgbReset(u8),
    /// Включить/выключить службу автоприменения.
    SetAutoApply(bool),
    /// Переключатель службы (кривая вентиляторов, RAPL, EPP).
    SetFlag(Flag, bool),
    /// Включить свой профиль (его режим и всё поверх).
    ActivateProfile(u32),
    /// Сохранить свой профиль (новый или изменённый).
    SaveProfile(Profile),
    DeleteProfile(u32),
    /// Копия встроенного режима или своего профиля — новый профиль, сразу активный.
    CloneProfile(CloneFrom),
    /// Сохранить параметры андервольта NVIDIA (и применить, если переключатель включён).
    SetGpuUv(GpuUvConfig),
}

/// Откуда клонировать профиль.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloneFrom {
    Mode(PowerMode),
    Profile(u32),
}

/// Лимиты CPU (RAPL) и EPP — то, чем управляет служба по режиму.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CpuState {
    pub rapl: Rapl,
    pub epp: Epp,
    /// Предел температуры CPU (TCC offset).
    pub tcc: Option<Tcc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum RgbLink {
    #[default]
    Searching,
    NotFound,
    NoAccess(String),
    Error(String),
    Ready,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RgbState {
    pub link: RgbLink,
    pub name: String,
    pub profile: u8,
    pub brightness: u8,
    pub logo: bool,
    pub matrix: KeyMatrix,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Success,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub kind: NoticeKind,
    pub text: String,
    /// Растёт с каждым уведомлением — одинаковый текст всё равно покажется.
    pub seq: u64,
}

/// Сигналы, в которые пишет поток.
#[derive(Clone, Copy)]
pub struct Sink {
    pub sensors: RwSignal<Sensors>,
    pub power: RwSignal<PowerState>,
    pub tunables: RwSignal<Vec<Tunable>>,
    pub fans: RwSignal<Vec<Fan>>,
    pub battery: RwSignal<Option<Battery>>,
    pub toggles: RwSignal<Toggles>,
    pub info: RwSignal<SystemInfo>,
    pub rgb: RwSignal<RgbState>,
    pub rgb_frame: RwSignal<Vec<(u16, Rgb)>>,
    /// Слои профиля, как они записаны в контроллере: (профиль, слои).
    pub rgb_effects: RwSignal<Option<(u8, Vec<Effect>)>>,
    pub busy: RwSignal<bool>,
    pub notice: RwSignal<Option<Notice>>,
    /// Служба автоприменения и сохранённые значения режима «Свой».
    pub autoapply: RwSignal<(ServiceState, Saved)>,
    pub cpu: RwSignal<CpuState>,
    pub gpu_uv: RwSignal<GpuUvState>,
}

pub fn spawn(sink: Sink, simulate: bool, page: Arc<AtomicU8>, rx: Receiver<Job>) {
    std::thread::Builder::new()
        .name("legion-worker".into())
        .spawn(move || {
            let mut w = Worker {
                sink,
                simulate,
                page,
                sampler: Sampler::default(),
                kb: None,
                matrix: KeyMatrix::default(),
                last_gpu: Gpu::Absent,
                seq: 0,
                last_rgb_try: None,
            };
            w.run(rx)
        })
        .expect("не удалось запустить фоновый поток");
}

struct Worker {
    sink: Sink,
    simulate: bool,
    page: Arc<AtomicU8>,
    sampler: Sampler,
    kb: Option<Keyboard>,
    /// Матрица зон не меняется, пока контроллер подключён.
    matrix: KeyMatrix,
    last_gpu: Gpu,
    seq: u64,
    last_rgb_try: Option<Instant>,
}

impl Worker {
    fn run(&mut self, rx: Receiver<Job>) {
        self.sink.info.set(device::read_info());
        self.refresh_sysfs();
        self.refresh_autoapply();
        let mut next_sysfs = Instant::now();
        let mut next_gpu = Instant::now();
        let mut next_status = Instant::now();
        let mut next_frame = Instant::now();
        loop {
            let now = Instant::now();
            let page = self.page.load(Ordering::Relaxed);

            if now >= next_sysfs {
                let gpu = (page == page::HOME || page == page::POWER) && now >= next_gpu;
                let on_ac = battery::read_battery().is_none_or(|b| b.ac_online);
                if gpu {
                    next_gpu = now + if on_ac { GPU_POLL_AC } else { GPU_POLL_BATTERY };
                }
                let mut s = self.sampler.read(gpu);
                if gpu {
                    self.sink.gpu_uv.set(nvidia::read());
                } else {
                    // Сохраняем прошлое состояние видеокарты до следующего опроса.
                    s.gpu = self.last_gpu.clone();
                }
                self.last_gpu = s.gpu.clone();
                self.sink.sensors.set(s);
                self.refresh_sysfs();
                next_sysfs = now + SYSFS_POLL;
            }

            if self.kb.is_none() && self.last_rgb_try.is_none_or(|t| t.elapsed() >= RGB_RETRY) {
                self.connect_rgb();
            }
            if self.kb.is_some() && now >= next_status {
                self.rgb_status();
                next_status = now + RGB_STATUS;
            }
            if self.kb.is_some() && page == page::LIGHTING && now >= next_frame {
                self.rgb_frame();
                next_frame = now + RGB_FRAME;
            }

            let wait = if page == page::LIGHTING && self.kb.is_some() { RGB_FRAME } else { Duration::from_millis(250) };
            match rx.recv_timeout(wait) {
                Ok(job) => self.handle(job),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    fn notify(&mut self, kind: NoticeKind, text: impl Into<String>) {
        self.seq += 1;
        self.sink.notice.set(Some(Notice { kind, text: text.into(), seq: self.seq }));
    }

    fn refresh_sysfs(&mut self) {
        self.sink.power.set(power::read_state());
        self.sink.tunables.set(power::read_tunables());
        self.sink.fans.set(fans::read_fans());
        self.sink.cpu.set(CpuState { rapl: rapl::read(), epp: cpufreq::read(), tcc: tcc::read() });
        self.sink.battery.set(battery::read_battery());
        self.sink.toggles.set(device::read_toggles());
    }

    fn refresh_autoapply(&mut self) {
        let service = if self.simulate { ServiceState::default() } else { autoapply::service_state() };
        self.sink.autoapply.set((service, autoapply::load()));
    }

    fn sysfs_result(&mut self, r: sysfs::Result<()>, ok: String) {
        match r {
            Ok(()) => self.notify(NoticeKind::Success, ok),
            Err(sysfs::Error::Rejected(..)) if power::read_state().mode != Some(PowerMode::Custom) => {
                self.notify(NoticeKind::Error, t!("Драйвер принимает это значение только в режиме «Свой»"))
            }
            Err(e) => self.notify(NoticeKind::Error, e.to_string()),
        }
        self.refresh_sysfs();
    }

    fn handle(&mut self, job: Job) {
        match job {
            Job::SetPowerMode(m) => {
                // Встроенный режим снимает свой профиль.
                let _ = autoapply::set_active(None);
                let r = self.switch_mode(m);
                self.refresh_autoapply();
                self.sysfs_result(r, t!("Режим питания: {label}", label = m.label()));
            }
            Job::ActivateProfile(id) => {
                let saved = autoapply::load();
                let Some(p) = saved.profile(id).cloned() else { return };
                let _ = autoapply::set_active(Some(id));
                let r = self.switch_mode(p.base);
                self.refresh_autoapply();
                self.sysfs_result(r, t!("Профиль: {name}", name = p.name));
            }
            Job::SaveProfile(p) => {
                let (id, name, base) = (p.id, p.name.clone(), p.base);
                match autoapply::save_profile(p) {
                    Ok(()) => {
                        // Действующий профиль — применить сразу (режим мог смениться).
                        if autoapply::load().active == Some(id) {
                            let r = self.switch_mode(base);
                            self.sysfs_result(r, t!("Профиль «{name}» сохранён", name = name));
                        } else {
                            self.notify(NoticeKind::Success, t!("Профиль «{name}» сохранён", name = name));
                        }
                    }
                    Err(e) => self.notify(NoticeKind::Error, e.to_string()),
                }
                self.refresh_autoapply();
            }
            Job::DeleteProfile(id) => {
                let saved = autoapply::load();
                let name = saved.profile(id).map(|p| p.name.clone()).unwrap_or_default();
                let was_active = saved.active == Some(id);
                match autoapply::delete_profile(id) {
                    Ok(()) => {
                        if was_active {
                            // Вернуть встроенные значения режима.
                            if let Some(m) = power::read_state().mode {
                                let _ = self.switch_mode(m);
                            }
                        }
                        self.notify(NoticeKind::Success, t!("Профиль «{name}» удалён", name = name));
                    }
                    Err(e) => self.notify(NoticeKind::Error, e.to_string()),
                }
                self.refresh_autoapply();
                self.refresh_sysfs();
            }
            Job::CloneProfile(from) => {
                let p = self.clone_profile(from);
                let (id, name) = (p.id, p.name.clone());
                match autoapply::save_profile(p).and_then(|_| autoapply::set_active(Some(id))) {
                    Ok(()) => {
                        if let Some(m) = power::read_state().mode {
                            let _ = self.switch_mode(m);
                        }
                        self.notify(NoticeKind::Success, t!("Создан профиль «{name}»", name = name));
                    }
                    Err(e) => self.notify(NoticeKind::Error, e.to_string()),
                }
                self.refresh_autoapply();
                self.refresh_sysfs();
            }
            Job::SetTunable(name, v) => {
                let label = self.label_of(&name);
                let r = power::set_tunable(&name, v);
                if r.is_ok() {
                    autoapply::remember_tunable(&name, v);
                    self.refresh_autoapply();
                }
                self.sysfs_result(r, format!("{label}: {v}"));
            }
            Job::SetFanTarget(i, rpm) => {
                let r = fans::set_target(i, rpm);
                if r.is_ok() {
                    autoapply::remember_fan(i, rpm);
                    self.refresh_autoapply();
                }
                let text = if rpm == 0 { t!("авто").to_string() } else { t!("{rpm} об/мин", rpm = rpm) };
                self.sysfs_result(r, t!("Вентилятор {i}: {text}", i = i, text = text));
            }
            Job::SetChargeType(t) => {
                let r = battery::set_charge_type(t);
                self.sysfs_result(r, t!("Режим зарядки: {label}", label = t.label()));
            }
            Job::SetToggle(t, on) => {
                let r = device::set_toggle(t, on);
                let state = if on { t!("включено") } else { t!("выключено") };
                self.sysfs_result(r, format!("{}: {state}", t.label()));
            }
            Job::RgbProfile(n) => self.rgb_cmd(|kb| kb.set_profile(n), t!("Профиль подсветки {n}", n = n), Some(n)),
            Job::RgbBrightness(v) => self.rgb_cmd(|kb| kb.set_brightness(v), String::new(), None),
            Job::RgbLogo(on) => self.rgb_cmd(
                |kb| kb.set_logo(on),
                if on { t!("Логотип включён") } else { t!("Логотип выключен") },
                None,
            ),
            Job::RgbLoad(n) => self.load_effects(n),
            Job::RgbWrite(n, effects) => {
                self.sink.busy.set(true);
                self.rgb_cmd(|kb| kb.set_effects(n, &effects), t!("Эффекты записаны в профиль {n}", n = n), Some(n));
                self.sink.busy.set(false);
            }
            Job::SetAutoApply(on) => {
                match autoapply::set_service(on) {
                    Ok(()) if on => self.notify(NoticeKind::Success, t!("Автоприменение включено")),
                    Ok(()) => self.notify(NoticeKind::Success, t!("Автоприменение выключено")),
                    Err(e) => self.notify(NoticeKind::Error, t!("Служба автоприменения: {e}", e = e)),
                }
                self.refresh_autoapply();
            }
            Job::RgbReset(n) => {
                self.rgb_cmd(|kb| kb.reset_profile(n), t!("Профиль {n} сброшен к заводскому", n = n), Some(n))
            }
            Job::SetFlag(flag, on) => {
                autoapply::remember_flag(flag, on);
                let state = if on { t!("включено") } else { t!("выключено") };
                let what = match flag {
                    Flag::FanCurve => t!("Программное авто вентиляторов"),
                    Flag::Rapl => t!("Лимиты CPU по режиму"),
                    Flag::Epp => t!("EPP по режиму"),
                    Flag::GpuUv => t!("Андервольт NVIDIA"),
                };
                let mut r = Ok(());
                if flag == Flag::GpuUv {
                    r = autoapply::apply_gpu_uv(true).map(|_| ());
                    self.sink.gpu_uv.set(nvidia::read());
                } else if let Some(m) = power::read_state().mode {
                    if matches!(flag, Flag::Rapl | Flag::Epp) {
                        r = autoapply::apply_cpu(m).map(|_| ());
                    }
                }
                // Выключили программное авто — вернуть вентиляторы EC.
                if flag == Flag::FanCurve && !on && power::read_state().mode != Some(PowerMode::Custom) {
                    autoapply::release_fans();
                }
                match r {
                    Ok(()) => self.notify(NoticeKind::Success, format!("{what}: {state}")),
                    Err(e) => self.notify(NoticeKind::Error, format!("{what}: {e}")),
                }
                self.refresh_autoapply();
                self.refresh_sysfs();
            }
            Job::SetGpuUv(cfg) => {
                autoapply::remember_gpu_uv(cfg);
                let enabled = autoapply::load().gpu_uv_on;
                let r = if enabled { autoapply::apply_gpu_uv(true).map(|_| ()) } else { Ok(()) };
                self.sink.gpu_uv.set(nvidia::read());
                self.refresh_autoapply();
                match r {
                    Ok(()) if enabled => self.notify(NoticeKind::Success, t!("Андервольт NVIDIA применён")),
                    Ok(()) => self.notify(NoticeKind::Success, t!("Настройки андервольта сохранены")),
                    Err(e) => self.notify(NoticeKind::Error, t!("Андервольт NVIDIA: {e}", e = e)),
                }
            }
        }
    }

    /// Включить режим и применить то, что в нём действует (профиль или
    /// встроенное) — на случай, если служба не запущена.
    fn switch_mode(&mut self, m: PowerMode) -> sysfs::Result<()> {
        let was = power::read_state().mode;
        let r = if was == Some(m) { Ok(()) } else { power::set_mode(m) };
        if r.is_ok() {
            // EC Legion помнит ручные обороты и вне «Свой» — вернуть
            // авто, если вентиляторы не ведёт служба.
            if was == Some(PowerMode::Custom) && m != PowerMode::Custom && !autoapply::load().fan_curve {
                autoapply::release_fans();
            }
            if m == PowerMode::Custom {
                if was != Some(m) {
                    std::thread::sleep(Duration::from_millis(300));
                }
                let _ = autoapply::apply_custom();
            }
            let _ = autoapply::apply_cpu(m);
        }
        r
    }

    /// Новый профиль — копия режима (его заводские PL1/PL2, а для «Свой» —
    /// сохранённые лимиты и обороты) или своего профиля.
    fn clone_profile(&self, from: CloneFrom) -> Profile {
        let saved = autoapply::load();
        let id = saved.next_id();
        match from {
            CloneFrom::Profile(src) if saved.profile(src).is_some() => {
                let mut p = saved.profile(src).cloned().unwrap();
                p.id = id;
                p.name = t!("{name} — копия", name = p.name);
                p
            }
            CloneFrom::Profile(_) => Profile::new(id, t!("Новый профиль"), PowerMode::Custom),
            CloneFrom::Mode(m) => {
                let mut p = Profile::new(id, t!("{name} — копия", name = m.label()), m);
                // Заводские PL1/PL2 наследуются; свои rapl.<режим> из конфига — копируются.
                p.rapl = saved.rapl_modes.get(m.key()).copied();
                if m == PowerMode::Custom {
                    // Текущие значения прошивки поверх сохранённых.
                    let eff = saved.effective(PowerMode::Custom);
                    p.tunables = power::read_tunables()
                        .into_iter()
                        .filter(|t| t.adjustable())
                        .map(|t| (t.name.clone(), eff.tunables.get(&t.name).copied().unwrap_or(t.value)))
                        .collect();
                    p.fans = eff.fans;
                }
                p
            }
        }
    }

    fn label_of(&self, name: &str) -> String {
        power::read_tunables().into_iter().find(|t| t.name == name).map(|t| t!(&t.label)).unwrap_or_else(|| name.into())
    }

    // --- подсветка ---------------------------------------------------------

    fn connect_rgb(&mut self) {
        self.last_rgb_try = Some(Instant::now());
        let res = Keyboard::open(self.simulate).and_then(|mut kb| {
            let m = kb.key_matrix()?;
            Ok((kb, m))
        });
        match res {
            Ok((kb, matrix)) => {
                let name = kb.name();
                self.kb = Some(kb);
                self.matrix = matrix.clone();
                self.sink.rgb.set(RgbState { link: RgbLink::Ready, name, matrix, ..Default::default() });
                self.rgb_status();
            }
            Err(e) => self.rgb_fail(e),
        }
    }

    fn rgb_fail(&mut self, e: KbError) {
        self.kb = None;
        let link = match e {
            KbError::NotFound => RgbLink::NotFound,
            KbError::Permission(p) => RgbLink::NoAccess(p),
            e => RgbLink::Error(e.to_string()),
        };
        self.sink.rgb.set(RgbState { link, ..Default::default() });
    }

    /// Профиль, яркость и логотип могут поменяться с клавиатуры (Fn+Пробел).
    fn rgb_status(&mut self) {
        let Some(kb) = self.kb.as_mut() else { return };
        let res = (|| Ok::<_, KbError>((kb.profile()?, kb.brightness()?, kb.logo()?)))();
        match res {
            Ok((profile, brightness, logo)) => {
                let name = kb.name();
                let matrix = self.matrix.clone();
                let st = RgbState { link: RgbLink::Ready, name, profile, brightness, logo, matrix };
                self.sink.rgb.set(st);
            }
            Err(e) => self.rgb_fail(e),
        }
    }

    fn rgb_frame(&mut self) {
        let Some(kb) = self.kb.as_mut() else { return };
        match kb.state() {
            Ok(Some(frame)) => self.sink.rgb_frame.set(frame),
            Ok(None) => {}
            Err(e) => self.rgb_fail(e),
        }
    }

    fn load_effects(&mut self, n: u8) {
        let Some(kb) = self.kb.as_mut() else { return };
        match kb.effects(n) {
            Ok(e) => self.sink.rgb_effects.set_always(Some((n, e))),
            Err(e) => {
                self.notify(NoticeKind::Error, t!("Не удалось прочитать профиль {n}: {e}", n = n, e = e));
            }
        }
    }

    fn rgb_cmd(&mut self, f: impl FnOnce(&mut Keyboard) -> crate::spectrum::device::Result<()>, ok: String, reload: Option<u8>) {
        let Some(kb) = self.kb.as_mut() else {
            return self.notify(NoticeKind::Error, t!("Контроллер подсветки не подключён"));
        };
        match f(kb) {
            Ok(()) => {
                if !ok.is_empty() {
                    self.notify(NoticeKind::Success, ok);
                }
                std::thread::sleep(Duration::from_millis(60));
                self.rgb_status();
                if let Some(n) = reload {
                    self.load_effects(n);
                }
            }
            Err(e) => {
                self.notify(NoticeKind::Error, t!("Подсветка: {e}", e = e));
                if matches!(e, KbError::NotFound | KbError::Io(_)) {
                    self.rgb_fail(e);
                }
            }
        }
    }
}


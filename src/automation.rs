//! Read-only context detection and deterministic policy for automatic profiles.
//! Applying/restoring a Windows plan remains the UI/Plan owner's responsibility.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerSource {
    Ac,
    Battery,
    Unknown,
}

#[derive(Clone, Debug)]
pub struct Context {
    pub source: PowerSource,
    pub battery_percent: Option<u8>,
    pub charging: Option<bool>,
    /// Local time, 0..1439.
    pub minute_of_day: u16,
    /// Basename only, never command line or window contents.
    pub foreground_exe: Option<String>,
}

#[cfg(windows)]
impl Context {
    pub fn read() -> Self {
        use std::{mem::zeroed, ptr::null_mut};
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::{
                Power::GetSystemPowerStatus,
                SystemInformation::GetLocalTime,
                Threading::{
                    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
                },
            },
            UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
        };
        unsafe {
            let mut s = zeroed();
            let mut source = PowerSource::Unknown;
            let mut battery_percent = None;
            let mut charging = None;
            if GetSystemPowerStatus(&mut s) != 0 {
                source = match s.ACLineStatus {
                    0 => PowerSource::Battery,
                    1 => PowerSource::Ac,
                    _ => PowerSource::Unknown,
                };
                if s.BatteryFlag != 255 && s.BatteryFlag & 128 == 0 {
                    if s.BatteryLifePercent <= 100 {
                        battery_percent = Some(s.BatteryLifePercent);
                    }
                    charging = Some(s.BatteryFlag & 8 != 0);
                }
            }
            let mut local = zeroed();
            GetLocalTime(&mut local);
            let minute_of_day = local.wHour * 60 + local.wMinute;
            let mut foreground_exe = None;
            let hwnd = GetForegroundWindow();
            if !hwnd.is_null() {
                let mut pid = 0;
                if GetWindowThreadProcessId(hwnd, &mut pid) != 0 && pid != 0 {
                    let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                    if process != null_mut() {
                        let mut buf = vec![0u16; 32768];
                        let mut len = buf.len() as u32;
                        if QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len) != 0
                            && len > 0
                            && len as usize <= buf.len()
                        {
                            let path = String::from_utf16_lossy(&buf[..len as usize]);
                            foreground_exe = path
                                .rsplit(['\\', '/'])
                                .next()
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned);
                        }
                        CloseHandle(process);
                    }
                }
            }
            Self {
                source,
                battery_percent,
                charging,
                minute_of_day,
                foreground_exe,
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct AppRule {
    pub exe: String,
    pub mode: usize,
}

#[derive(Clone, Debug)]
pub struct AutoConfig {
    /// Ordered, first matching executable wins. Case insensitive exact basename.
    pub app_rules: Vec<AppRule>,
    /// Optional battery override; takes precedence over application/time rules.
    pub battery_mode: Option<usize>,
    /// (inclusive start minute, exclusive end minute, mode). Equal start/end disables.
    pub night: Option<(u16, u16, usize)>,
    pub default_mode: usize,
}

impl Default for AutoConfig {
    fn default() -> Self {
        Self {
            app_rules: vec![],
            battery_mode: Some(0),
            night: Some((23 * 60, 7 * 60, 0)),
            default_mode: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileReason {
    Battery,
    Application,
    Night,
    Default,
}
impl ProfileReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::Battery => "От батареи",
            Self::Application => "Правило приложения",
            Self::Night => "Ночной режим",
            Self::Default => "Профиль по умолчанию",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileChoice {
    pub mode: usize,
    pub reason: ProfileReason,
}

fn choose(context: &Context, config: &AutoConfig) -> Option<ProfileChoice> {
    if context.source == PowerSource::Unknown {
        return None;
    }
    if context.source == PowerSource::Battery {
        if let Some(mode) = config.battery_mode.filter(|&mode| mode < 3) {
            return Some(ProfileChoice {
                mode,
                reason: ProfileReason::Battery,
            });
        }
    }
    if let Some(exe) = context.foreground_exe.as_deref() {
        if let Some(rule) = config.app_rules.iter().find(|r| {
            r.mode < 3 && !r.exe.trim().is_empty() && r.exe.trim().eq_ignore_ascii_case(exe)
        }) {
            return Some(ProfileChoice {
                mode: rule.mode,
                reason: ProfileReason::Application,
            });
        }
    }
    if let Some((start, end, mode)) = config.night {
        let t = context.minute_of_day;
        let active = start < 1440
            && end < 1440
            && t < 1440
            && start != end
            && if start < end {
                t >= start && t < end
            } else {
                t >= start || t < end
            };
        if active && mode < 3 {
            return Some(ProfileChoice {
                mode,
                reason: ProfileReason::Night,
            });
        }
    }
    Some(ProfileChoice {
        mode: if config.default_mode < 3 {
            config.default_mode
        } else {
            1
        },
        reason: ProfileReason::Default,
    })
}

fn elapsed(now: Instant, since: Instant) -> Duration {
    now.checked_duration_since(since).unwrap_or_default()
}

#[derive(Default)]
pub struct AutoProfiles {
    stable: Option<ProfileChoice>,
    pending: Option<(ProfileChoice, Instant)>,
    last: Option<Instant>,
}
impl AutoProfiles {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Returns the currently stable choice. Compare the mode with the last actually
    /// applied mode to avoid unnecessary Windows writes. None means no stable choice.
    pub fn update(
        &mut self,
        now: Instant,
        context: &Context,
        config: &AutoConfig,
    ) -> Option<ProfileChoice> {
        if self
            .last
            .is_some_and(|last| now < last || elapsed(now, last) > Duration::from_secs(60))
        {
            self.reset();
        }
        self.last = Some(now);
        let Some(next) = choose(context, config) else {
            self.stable = None;
            self.pending = None;
            return None;
        };
        if self.stable == Some(next) {
            self.pending = None;
            return self.stable;
        }
        // Battery transitions should be prompt. Leaving an app rule is slower so
        // Alt-Tab or modal dialogs don't reset a running game's power profile.
        let delay = if next.reason == ProfileReason::Battery
            || self
                .stable
                .is_some_and(|s| s.reason == ProfileReason::Battery)
        {
            2
        } else if self
            .stable
            .is_some_and(|s| s.reason == ProfileReason::Application)
        {
            15
        } else {
            3
        };
        if let Some((candidate, since)) = self.pending {
            if candidate == next {
                if elapsed(now, since) >= Duration::from_secs(delay) {
                    self.stable = Some(next);
                    self.pending = None;
                }
                return self.stable;
            }
        }
        self.pending = Some((next, now));
        self.stable
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardState {
    Unknown,
    Monitoring,
    Discharging,
    Recovering,
}
impl GuardState {
    pub fn is_discharging(self) -> bool {
        matches!(self, Self::Discharging | Self::Recovering)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Нет данных о зарядке от сети",
            Self::Monitoring => "Наблюдаем заряд от сети",
            Self::Discharging => "Заряд снижается при подключённом питании",
            Self::Recovering => "Проверяем восстановление заряда",
        }
    }
}

/// Trend over battery percentage, not an electrical-power measurement. A decrease
/// on AC can also be deliberate battery management or gauge recalibration.
pub struct PowerGuard {
    state: GuardState,
    samples: VecDeque<(Instant, u8)>,
    last: Option<Instant>,
    last_sample: Option<Instant>,
    lowest: Option<u8>,
    stable_since: Option<Instant>,
    pending_discharge: Option<Instant>,
    charge_recovery_since: Option<Instant>,
}
impl Default for PowerGuard {
    fn default() -> Self {
        Self {
            state: GuardState::Unknown,
            samples: VecDeque::new(),
            last: None,
            last_sample: None,
            lowest: None,
            stable_since: None,
            pending_discharge: None,
            charge_recovery_since: None,
        }
    }
}
impl PowerGuard {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Call at least once per minute; no valid battery/AC or a long gap resets
    /// the observation. No actions, notifications or plan changes occur here.
    pub fn update(&mut self, now: Instant, context: &Context) -> GuardState {
        let Some(pct) = context.battery_percent.filter(|&p| p <= 100) else {
            self.reset();
            return self.state;
        };
        if context.source != PowerSource::Ac {
            self.reset();
            return self.state;
        }
        if self
            .last
            .is_some_and(|last| now < last || elapsed(now, last) > Duration::from_secs(90))
        {
            self.reset();
        }
        self.last = Some(now);
        if self.state == GuardState::Unknown {
            self.state = GuardState::Monitoring;
        }
        // Decimate; a 10-minute history is bounded even when UI ticks rapidly.
        if self
            .last_sample
            .is_some_and(|last| elapsed(now, last) < Duration::from_secs(15))
        {
            return self.state;
        }
        self.last_sample = Some(now);
        self.samples.push_back((now, pct));
        while self
            .samples
            .front()
            .is_some_and(|&(t, _)| elapsed(now, t) > Duration::from_secs(600))
        {
            self.samples.pop_front();
        }
        if self.state.is_discharging() {
            let floor = self.lowest.unwrap_or(pct);
            if pct < floor {
                self.lowest = Some(pct);
                self.stable_since = Some(now);
                self.state = GuardState::Discharging;
                self.charge_recovery_since = None;
            } else {
                let since = *self.stable_since.get_or_insert(now);
                // Require sustained positive recovery, or five minutes without a
                // new low. Brief pauses don't repeatedly toggle the power plan.
                let recovered_charging = if pct > floor && context.charging == Some(true) {
                    let charge_since = *self.charge_recovery_since.get_or_insert(now);
                    elapsed(now, charge_since) >= Duration::from_secs(120)
                } else {
                    self.charge_recovery_since = None;
                    false
                };
                if recovered_charging || elapsed(now, since) >= Duration::from_secs(300) {
                    self.samples.clear();
                    self.samples.push_back((now, pct));
                    self.lowest = None;
                    self.stable_since = None;
                    self.charge_recovery_since = None;
                    self.state = GuardState::Monitoring;
                } else if elapsed(now, since) >= Duration::from_secs(30) {
                    self.state = GuardState::Recovering;
                }
            }
        } else if self.samples.iter().any(|&(t, old)| {
            elapsed(now, t) >= Duration::from_secs(300) && old >= pct.saturating_add(2)
        }) {
            // Reject a single spurious low percentage sample. A sustained low
            // must still satisfy the trend rule at least 30 seconds later.
            let since = *self.pending_discharge.get_or_insert(now);
            if elapsed(now, since) >= Duration::from_secs(30) {
                self.lowest = Some(pct);
                self.stable_since = Some(now);
                self.pending_discharge = None;
                self.state = GuardState::Discharging;
            }
        } else {
            self.pending_discharge = None;
        }
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(source: PowerSource, pct: Option<u8>, minute: u16, exe: Option<&str>) -> Context {
        Context {
            source,
            battery_percent: pct,
            charging: Some(false),
            minute_of_day: minute,
            foreground_exe: exe.map(str::to_owned),
        }
    }
    #[test]
    fn profile_schedule_and_priority() {
        let mut cfg = AutoConfig::default();
        cfg.app_rules.push(AppRule {
            exe: "game.exe".into(),
            mode: 2,
        });
        let c = |source, minute, exe| context(source, Some(50), minute, exe);
        assert_eq!(
            choose(&c(PowerSource::Ac, 23 * 60, None), &cfg)
                .unwrap()
                .reason,
            ProfileReason::Night
        );
        assert_eq!(
            choose(&c(PowerSource::Ac, 6 * 60 + 59, None), &cfg)
                .unwrap()
                .mode,
            0
        );
        assert_eq!(
            choose(&c(PowerSource::Ac, 7 * 60, None), &cfg)
                .unwrap()
                .mode,
            1
        );
        assert_eq!(
            choose(&c(PowerSource::Ac, 0, Some("GAME.EXE")), &cfg)
                .unwrap()
                .mode,
            2
        );
        assert_eq!(
            choose(&c(PowerSource::Battery, 0, Some("game.exe")), &cfg)
                .unwrap()
                .mode,
            0
        );
        assert_eq!(choose(&c(PowerSource::Unknown, 0, None), &cfg), None);
        cfg.app_rules.insert(
            0,
            AppRule {
                exe: "game.exe".into(),
                mode: 0,
            },
        );
        assert_eq!(
            choose(&c(PowerSource::Ac, 720, Some("game.exe")), &cfg)
                .unwrap()
                .mode,
            0
        );
        cfg.night = Some((0, 0, 0));
        assert_eq!(choose(&c(PowerSource::Ac, 0, None), &cfg).unwrap().mode, 1);
    }
    #[test]
    fn debounce_and_resume() {
        let t = Instant::now();
        let mut cfg = AutoConfig::default();
        cfg.app_rules.push(AppRule {
            exe: "game.exe".into(),
            mode: 2,
        });
        let plain = context(PowerSource::Ac, Some(50), 720, None);
        let game = context(PowerSource::Ac, Some(50), 720, Some("game.exe"));
        let battery = context(PowerSource::Battery, Some(50), 720, Some("game.exe"));
        let mut auto = AutoProfiles::default();
        let mut tick = |s, c| auto.update(t + Duration::from_secs(s), c, &cfg);
        assert_eq!(tick(0, &plain), None);
        assert_eq!(tick(3, &plain).unwrap().mode, 1);
        assert_eq!(tick(4, &game).unwrap().mode, 1);
        assert_eq!(tick(5, &plain).unwrap().mode, 1);
        assert_eq!(tick(8, &game).unwrap().mode, 1);
        assert_eq!(tick(11, &game).unwrap().mode, 2);
        assert_eq!(tick(12, &plain).unwrap().mode, 2);
        assert_eq!(tick(26, &plain).unwrap().mode, 2);
        assert_eq!(tick(27, &plain).unwrap().mode, 1);
        assert_eq!(tick(28, &battery).unwrap().mode, 1);
        assert_eq!(tick(30, &battery).unwrap().mode, 0);
        assert_eq!(tick(200, &plain), None);
        assert_eq!(tick(203, &plain).unwrap().mode, 1);
    }
    #[test]
    fn detects_sustained_discharge_recovers_without_realert() {
        let t = Instant::now();
        let mut guard = PowerGuard::default();
        for s in (0..=630).step_by(30) {
            let pct = if s < 150 {
                60
            } else if s < 300 {
                59
            } else {
                58
            };
            let state = guard.update(
                t + Duration::from_secs(s),
                &context(PowerSource::Ac, Some(pct), 720, None),
            );
            if s < 330 {
                assert_eq!(state, GuardState::Monitoring);
            } else if s < 630 {
                assert!(state.is_discharging());
            } else {
                assert_eq!(state, GuardState::Monitoring);
            }
        }
        assert_eq!(
            guard.update(
                t + Duration::from_secs(660),
                &context(PowerSource::Ac, Some(58), 720, None)
            ),
            GuardState::Monitoring
        );
    }
    #[test]
    fn ignores_single_low_sample() {
        let t = Instant::now();
        let mut guard = PowerGuard::default();
        for s in (0..=480).step_by(30) {
            let pct = if s == 330 { 57 } else { 60 };
            assert_eq!(
                guard.update(
                    t + Duration::from_secs(s),
                    &context(PowerSource::Ac, Some(pct), 720, None)
                ),
                GuardState::Monitoring
            );
        }
    }
    #[test]
    fn no_false_alert_for_stable_charge_unplug_or_gap() {
        let t = Instant::now();
        let mut guard = PowerGuard::default();
        for s in (0..=360).step_by(30) {
            assert_eq!(
                guard.update(
                    t + Duration::from_secs(s),
                    &context(PowerSource::Ac, Some(80), 720, None)
                ),
                GuardState::Monitoring
            );
        }
        assert_eq!(
            guard.update(
                t + Duration::from_secs(390),
                &context(PowerSource::Battery, Some(77), 720, None)
            ),
            GuardState::Unknown
        );
        assert_eq!(
            guard.update(
                t + Duration::from_secs(420),
                &context(PowerSource::Ac, Some(77), 720, None)
            ),
            GuardState::Monitoring
        );
        assert_eq!(
            guard.update(
                t + Duration::from_secs(900),
                &context(PowerSource::Ac, Some(70), 720, None)
            ),
            GuardState::Monitoring
        );
        assert_eq!(
            guard.update(
                t + Duration::from_secs(930),
                &context(PowerSource::Ac, None, 720, None)
            ),
            GuardState::Unknown
        );
    }
}

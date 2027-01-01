use super::sensor;
use std::{
    io::{Read, Write},
    process::{Child, Command, Stdio},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};
use windows::Win32::System::Com::*;
use windows_sys::Win32::{
    Foundation::{CloseHandle, GetLastError, SetLastError, ERROR_ALREADY_EXISTS, HANDLE},
    System::Threading::{CreateMutexW, ReleaseMutex},
};

const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(5);
const READ_BUDGET: Duration = Duration::from_secs(3);
const SESSION_LIMIT: Duration = Duration::from_secs(1800);
const SPIN_UP: Duration = Duration::from_secs(4);
const RPM_DEVIATION_LIMIT: Duration = Duration::from_secs(10);

// Machine-wide among this version's guards and recovery calls. This does not
// arbitrate Huawei's own utilities or any older/unrelated fan controller.
struct Ownership(HANDLE);
impl Ownership {
    fn acquire() -> Option<Self> {
        unsafe {
            SetLastError(0);
            let handle = CreateMutexW(
                std::ptr::null(),
                1,
                super::wide("Global\\QuietFan.MCLF.Guard").as_ptr(),
            );
            let existed = GetLastError() == ERROR_ALREADY_EXISTS;
            if handle.is_null() {
                None
            } else if existed {
                CloseHandle(handle);
                None
            } else {
                Some(Self(handle))
            }
        }
    }
}
impl Drop for Ownership {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

fn native_return() -> bool {
    // Finite retry count. A synchronous OEM WMI request itself may still hang.
    for _ in 0..3 {
        if sensor::set(0) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Explicit recovery only after the guard has exited. A successful return is
/// acknowledgement of the OEM Auto command, not independent mode readback.
/// The caller must have initialized COM on its current thread.
pub fn auto() -> bool {
    let Some(_ownership) = Ownership::acquire() else {
        return false;
    };
    native_return()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitOutcome {
    NativeAck,
    NoManualWrite,
    RestoreFailed,
    OwnershipUnavailable,
    Unknown,
    ProbeOk,
}

pub fn exit_outcome(code: Option<i32>) -> ExitOutcome {
    match code {
        Some(0 | 2..=8) => ExitOutcome::NativeAck,
        Some(20 | 22..=28 | 10 | 11) => ExitOutcome::NoManualWrite,
        Some(9) => ExitOutcome::RestoreFailed,
        Some(12) => ExitOutcome::OwnershipUnavailable,
        Some(42) => ExitOutcome::ProbeOk,
        _ => ExitOutcome::Unknown,
    }
}

pub fn stop_reason(code: Option<i32>) -> &'static str {
    match code {
        Some(0 | 20) => "запрошен возврат",
        Some(2 | 22) => "нет связи с окном",
        Some(3 | 23) => "недопустимые обороты",
        Some(4 | 24) => "прошло 30 минут",
        Some(5 | 25) => "датчик недоступен или данные устарели",
        Some(6 | 26) => "температурная защита",
        Some(7 | 27) => "отклонение оборотов",
        Some(8 | 28) => "контроллер не подтвердил команду",
        Some(9) => "контроллер не подтвердил возврат",
        Some(10) => "неподдерживаемая модель или BIOS",
        Some(11) => "ошибка COM",
        Some(12) => "контроллер уже занят или недоступен",
        _ => "защита или отказ контроллера",
    }
}

fn valid_target(target: u16) -> bool {
    (2800..=4200).contains(&target) && target % 100 == 0
}

#[derive(Clone, Copy, Debug)]
enum Signal {
    Waiting,
    Heartbeat(u16, Instant),
    Stop,
    Eof,
}

fn latest_target(signal: Signal, started: Instant, now: Instant) -> Result<Option<u16>, i32> {
    match signal {
        Signal::Stop => Err(0),
        Signal::Eof => Err(2),
        Signal::Waiting if now.saturating_duration_since(started) < HEARTBEAT_TIMEOUT => Ok(None),
        Signal::Waiting => Err(2),
        Signal::Heartbeat(_, sent) if now.saturating_duration_since(sent) >= HEARTBEAT_TIMEOUT => {
            Err(2)
        }
        Signal::Heartbeat(target, _) if !valid_target(target) => Err(3),
        Signal::Heartbeat(_, _) if now.saturating_duration_since(started) >= SESSION_LIMIT => {
            Err(4)
        }
        Signal::Heartbeat(target, _) => Ok(Some(target)),
    }
}

fn valid_sample(rpm: i32, temp: i32, target: u16, elapsed: Duration) -> Result<(), i32> {
    if elapsed > READ_BUDGET || !(15..=115).contains(&temp) || !(0..=12000).contains(&rpm) {
        return Err(5);
    }
    if temp >= 85 || (temp >= 80 && target < 3500) {
        return Err(6);
    }
    Ok(())
}

// Measured RPM is physical readback, not a way to read the OEM control mode.
// A stationary fan during stock idle is valid until a manual command has had
// time to start it. The startup grace never resets when the target changes.
#[derive(Default)]
struct RpmCheck {
    active_since: Option<Instant>,
    deviation_since: Option<Instant>,
    target: u16,
}
impl RpmCheck {
    fn changed(&mut self, target: u16, now: Instant) {
        self.active_since.get_or_insert(now);
        self.target = target;
    }
    fn check(&mut self, rpm: i32, now: Instant) -> Result<(), i32> {
        let Some(active) = self.active_since else {
            return Ok(());
        };
        if rpm < 900 && now.saturating_duration_since(active) >= SPIN_UP {
            return Err(7);
        }
        // Observe the previously acknowledged target, never compare the old
        // measurement against a new command that has not been issued yet.
        if (rpm - i32::from(self.target)).abs() <= 1000 {
            self.deviation_since = None;
        } else if now.saturating_duration_since(active) >= SPIN_UP {
            // Do not restart the grace window on later target changes: a
            // persistently mismatched readback must eventually release control.
            let since = *self.deviation_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= RPM_DEVIATION_LIMIT {
                return Err(7);
            }
        }
        Ok(())
    }
}

fn read_signal(inbox: &(Mutex<Signal>, Condvar)) -> Signal {
    *inbox.0.lock().unwrap_or_else(|e| e.into_inner())
}

// The guard's pipe receives an explicit target and recurring heartbeats. EOF or
// a missed heartbeat causes the guard to attempt the OEM Auto command. This is
// NOT a firmware watchdog: forced guard termination and hung WMI remain limits.
pub fn guard(dry: bool) -> i32 {
    if !sensor::compatible() {
        return 10;
    }
    let Some(_ownership) = Ownership::acquire() else {
        return 12;
    };
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return 11;
    }
    let inbox = Arc::new((Mutex::new(Signal::Waiting), Condvar::new()));
    let reader = Arc::clone(&inbox);
    // A one-slot latest-value mailbox avoids an unbounded queue of old targets.
    // Terminal signals latch immediately and cannot be overwritten by commands.
    std::thread::spawn(move || {
        let mut b = [0u8; 2];
        let mut input = std::io::stdin().lock();
        loop {
            let signal = match input.read_exact(&mut b) {
                Ok(()) if u16::from_le_bytes(b) == 0 => Signal::Stop,
                Ok(()) => Signal::Heartbeat(u16::from_le_bytes(b), Instant::now()),
                Err(_) => Signal::Eof,
            };
            *reader.0.lock().unwrap_or_else(|e| e.into_inner()) = signal;
            reader.1.notify_one();
            if matches!(signal, Signal::Stop | Signal::Eof) {
                break;
            }
        }
    });
    let started = Instant::now();
    let mut attempted = false;
    let mut rpm_check = RpmCheck::default();
    let code = loop {
        let target = match latest_target(read_signal(&inbox), started, Instant::now()) {
            Ok(Some(target)) => target,
            Ok(None) => {
                let signal = inbox.0.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(*signal, Signal::Waiting) {
                    let _wait = inbox.1.wait_timeout(signal, Duration::from_millis(100));
                }
                continue;
            }
            Err(code) => break code,
        };
        let read_started = Instant::now();
        let Ok((rpm, t)) = (unsafe { sensor::read() }) else {
            break 5;
        };
        let now = Instant::now();
        if let Err(code) = valid_sample(rpm, t, target, now.saturating_duration_since(read_started))
        {
            break code;
        }
        if let Err(code) = rpm_check.check(rpm, now) {
            break code;
        }
        // Recheck after the synchronous WMI read. Never send a stale target if
        // the UI suspended, closed, stopped or changed it while WMI was busy.
        let target = match latest_target(read_signal(&inbox), started, now) {
            Ok(Some(target)) => target,
            Ok(None) => continue,
            Err(code) => break code,
        };
        if let Err(code) = valid_sample(rpm, t, target, now.saturating_duration_since(read_started))
        {
            break code;
        }
        if dry {
            break 42;
        }
        if rpm_check.target != target {
            // A failed command might still have changed hardware. From this
            // point every exit path must attempt native return.
            attempted = true;
            if !sensor::set(target) {
                break 8;
            }
            let ack = Instant::now();
            rpm_check.changed(target, ack);
            if ack.saturating_duration_since(now) > READ_BUDGET {
                break 5;
            }
        }
        // Sample at least once per second even if no new target arrives.
        let signal = inbox.0.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(*signal, Signal::Stop | Signal::Eof) {
            let _wait = inbox.1.wait_timeout(signal, Duration::from_secs(1));
        }
    };
    let result = if attempted {
        if native_return() {
            code
        } else {
            9
        }
    } else if code == 42 {
        42
    } else {
        20 + code
    };
    unsafe { CoUninitialize() };
    result
}

pub fn send(child: &mut Child, n: u16) -> bool {
    (n == 0 || valid_target(n))
        && child
            .stdin
            .as_mut()
            .is_some_and(|s| s.write_all(&n.to_le_bytes()).is_ok())
}

pub fn start(n: u16, dry: bool) -> Result<Child, String> {
    if !valid_target(n) {
        return Err("Недопустимые целевые обороты".into());
    }
    if !sensor::compatible() {
        return Err("Плата или BIOS отличаются от проверенной версии".into());
    }
    let mut ch = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
        .arg(if dry { "--probe" } else { "--guard" })
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    if !send(&mut ch, n) {
        // Return the handle to the caller even on transport failure; only it
        // knows when the guard has actually exited and recovery may proceed.
        drop(ch.stdin.take());
    }
    Ok(ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_ack_is_distinct_from_no_write_or_unconfirmed() {
        assert_eq!(exit_outcome(Some(0)), ExitOutcome::NativeAck);
        assert_eq!(exit_outcome(Some(8)), ExitOutcome::NativeAck);
        assert_eq!(exit_outcome(Some(20)), ExitOutcome::NoManualWrite);
        assert_eq!(exit_outcome(Some(25)), ExitOutcome::NoManualWrite);
        assert_eq!(exit_outcome(Some(9)), ExitOutcome::RestoreFailed);
        assert_eq!(exit_outcome(Some(12)), ExitOutcome::OwnershipUnavailable);
        assert_eq!(exit_outcome(None), ExitOutcome::Unknown);
        assert_eq!(exit_outcome(Some(42)), ExitOutcome::ProbeOk);
    }

    #[test]
    fn heartbeat_requires_valid_fresh_target_and_latches_terminal_inputs() {
        let now = Instant::now();
        assert_eq!(latest_target(Signal::Waiting, now, now), Ok(None));
        assert_eq!(
            latest_target(Signal::Heartbeat(3500, now), now, now),
            Ok(Some(3500))
        );
        assert_eq!(
            latest_target(Signal::Heartbeat(3550, now), now, now),
            Err(3)
        );
        assert_eq!(
            latest_target(Signal::Heartbeat(3500, now), now, now + HEARTBEAT_TIMEOUT),
            Err(2)
        );
        assert_eq!(latest_target(Signal::Stop, now, now), Err(0));
        assert_eq!(latest_target(Signal::Eof, now, now), Err(2));
        assert_eq!(
            latest_target(
                Signal::Heartbeat(3500, now + SESSION_LIMIT),
                now,
                now + SESSION_LIMIT
            ),
            Err(4)
        );
    }

    #[test]
    fn sensor_and_thermal_faults_fail_closed() {
        assert_eq!(valid_sample(0, 40, 3500, Duration::ZERO), Ok(()));
        assert_eq!(valid_sample(-1, 40, 3500, Duration::ZERO), Err(5));
        assert_eq!(valid_sample(3500, -1, 3500, Duration::ZERO), Err(5));
        assert_eq!(
            valid_sample(3500, 40, 3500, READ_BUDGET + Duration::from_millis(1)),
            Err(5)
        );
        assert_eq!(valid_sample(3500, 85, 4200, Duration::ZERO), Err(6));
        assert_eq!(valid_sample(3500, 80, 3400, Duration::ZERO), Err(6));
        assert_eq!(valid_sample(3500, 80, 3500, Duration::ZERO), Ok(()));
    }

    #[test]
    fn rpm_check_allows_initial_spinup_but_target_changes_do_not_extend_stall_grace() {
        let now = Instant::now();
        let mut check = RpmCheck::default();
        assert_eq!(check.check(0, now), Ok(()));
        check.changed(3500, now);
        assert_eq!(check.check(0, now + Duration::from_secs(1)), Ok(()));
        check.changed(3600, now + Duration::from_secs(3));
        assert_eq!(check.check(0, now + SPIN_UP), Err(7));
    }

    #[test]
    fn persistent_rpm_deviation_is_detected_by_elapsed_time() {
        let now = Instant::now();
        let mut check = RpmCheck::default();
        check.changed(3500, now);
        assert_eq!(check.check(2000, now + SPIN_UP), Ok(()));
        assert_eq!(
            check.check(2000, now + SPIN_UP + RPM_DEVIATION_LIMIT),
            Err(7)
        );
        assert_eq!(
            check.check(4020, now + SPIN_UP + RPM_DEVIATION_LIMIT),
            Ok(())
        );
    }
}

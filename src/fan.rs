use super::sensor;
use std::{
    io::{Read, Write},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use windows::Win32::System::Com::*;
pub fn auto() -> bool {
    for _ in 0..3 {
        if sensor::set(0) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}
// The controller owns manual mode. EOF or a missed heartbeat restores automatic control.
pub fn guard(dry: bool) -> i32 {
    if !sensor::compatible() {
        return 10;
    }
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return 11;
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut b = [0u8; 2];
        let mut input = std::io::stdin().lock();
        while input.read_exact(&mut b).is_ok() {
            if tx.send(u16::from_le_bytes(b)).is_err() {
                break;
            }
        }
    });
    let mut last = 0;
    let started = Instant::now();
    let mut attempted = false;
    let mut bad = 0;
    let code = loop {
        let Ok(mut target) = rx.recv_timeout(Duration::from_secs(5)) else {
            break 2;
        };
        if target == 0 {
            break 0;
        }
        while let Ok(next) = rx.try_recv() {
            target = next;
            if next == 0 {
                break;
            }
        }
        if target == 0 {
            break 0;
        }
        if !(2800..=4200).contains(&target) || target % 100 != 0 {
            break 3;
        }
        if started.elapsed().as_secs() >= 1800 {
            break 4;
        }
        let Ok((rpm, t)) = (unsafe { sensor::read() }) else {
            break 5;
        };
        if t < 15 || rpm < 0 {
            break 5;
        }
        if t >= 85 || (t >= 80 && target < 3500) {
            break 6;
        }
        if rpm < 900 && started.elapsed().as_secs() > 4 {
            break 7;
        }
        if last != target {
            attempted = true;
            if !dry && !sensor::set(target) {
                break 8;
            }
            last = target;
            bad = 0;
        } else if (rpm - target as i32).abs() > 1000 {
            bad += 1;
            if bad >= 10 {
                break 7;
            }
        } else {
            bad = 0
        }
        if dry {
            break 42;
        }
    };
    if attempted && !dry && !auto() {
        return 9;
    }
    code
}
pub fn send(child: &mut Child, n: u16) -> bool {
    child
        .stdin
        .as_mut()
        .is_some_and(|s| s.write_all(&n.to_le_bytes()).is_ok())
}
pub fn start(n: u16, dry: bool) -> Result<Child, String> {
    if !sensor::compatible() {
        return Err("Плата или BIOS отличаются от проверенной версии".into());
    }
    let mut ch = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
        .arg(if dry { "--probe" } else { "--guard" })
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    if !send(&mut ch, n) {
        return Err("Нет связи с защитой".into());
    }
    Ok(ch)
}

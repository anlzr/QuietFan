//! Portable feature preferences. Never persist an enabled automation or fan command.
use super::{
    automation::{AppRule, AutoConfig},
    smart::{AvoidBand, Config},
};
use std::{path::PathBuf, time::Duration};

fn path() -> Option<PathBuf> {
    Some(
        std::env::current_exe()
            .ok()?
            .with_file_name("quietfan-features.txt"),
    )
}
fn valid_exe(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 260
        && s.to_ascii_lowercase().ends_with(".exe")
        && !s
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | '|' | ':'))
}
pub fn parse(input: &str, defaults: &AutoConfig) -> Option<(AutoConfig, Config)> {
    if input.len() > 32768 {
        return None;
    }
    let mut lines = input.lines();
    if lines.next()? != "QuietFanFeatures 1" {
        return None;
    }
    let mut auto = defaults.clone();
    auto.app_rules.clear();
    let mut smart = Config {
        max_sample_age: Duration::from_secs(5),
        ..Default::default()
    };
    for line in lines {
        let p: Vec<_> = line.split('|').collect();
        match p.as_slice() {
            ["battery", "off"] => auto.battery_mode = None,
            ["battery", m] => {
                let m = m.parse::<usize>().ok()?;
                if m > 2 {
                    return None;
                }
                auto.battery_mode = Some(m);
            }
            ["night", "off"] => auto.night = None,
            ["night", start, end, mode] => {
                let (start, end, mode) = (
                    start.parse::<u16>().ok()?,
                    end.parse::<u16>().ok()?,
                    mode.parse::<usize>().ok()?,
                );
                if start >= 1440 || end >= 1440 || mode > 2 {
                    return None;
                }
                auto.night = Some((start, end, mode));
            }
            ["default", m] => {
                let m = m.parse::<usize>().ok()?;
                if m > 2 {
                    return None;
                }
                auto.default_mode = m;
            }
            ["app", m, exe] => {
                let m = m.parse::<usize>().ok()?;
                if m > 2 || !valid_exe(exe) || auto.app_rules.len() >= 64 {
                    return None;
                }
                auto.app_rules.push(AppRule {
                    exe: exe.to_string(),
                    mode: m,
                });
            }
            ["avoid", l, h] => {
                if smart.avoid_bands.len() >= 8 {
                    return None;
                }
                smart.avoid_bands.push(AvoidBand {
                    low: l.parse().ok()?,
                    high: h.parse().ok()?,
                });
            }
            [""] => {}
            _ => return None,
        }
    }
    smart.valid().then_some((auto, smart))
}
fn encode(auto: &AutoConfig, smart: &Config) -> String {
    let mut out = String::from("QuietFanFeatures 1\n");
    out.push_str(&format!(
        "battery|{}\n",
        auto.battery_mode
            .map(|v| v.to_string())
            .unwrap_or("off".into())
    ));
    match auto.night {
        Some((a, b, m)) => out.push_str(&format!("night|{a}|{b}|{m}\n")),
        None => out.push_str("night|off\n"),
    }
    out.push_str(&format!("default|{}\n", auto.default_mode));
    for r in &auto.app_rules {
        if valid_exe(&r.exe) {
            out.push_str(&format!("app|{}|{}\n", r.mode, r.exe));
        }
    }
    for b in &smart.avoid_bands {
        out.push_str(&format!("avoid|{}|{}\n", b.low, b.high));
    }
    out
}
pub fn load(defaults: &AutoConfig) -> Option<(AutoConfig, Config)> {
    let p = path()?;
    if std::fs::metadata(&p).ok()?.len() > 32768 {
        return None;
    }
    parse(&std::fs::read_to_string(p).ok()?, defaults)
}
pub fn save(auto: &AutoConfig, smart: &Config) -> Result<(), String> {
    let p = path().ok_or("Не найдена папка QuietFan")?;
    let tmp = p.with_extension("tmp");
    let body = encode(auto, smart);
    if parse(&body, auto).is_none() {
        return Err("Некорректные правила".into());
    }
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let mut a = AutoConfig::default();
        a.app_rules.push(AppRule {
            exe: "Game.exe".into(),
            mode: 2,
        });
        a.night = None;
        let mut s = Config::default();
        s.avoid_bands.push(AvoidBand {
            low: 3000,
            high: 3200,
        });
        let (b, t) = parse(&encode(&a, &s), &a).unwrap();
        assert_eq!(b.app_rules[0].exe, "Game.exe");
        assert_eq!(b.night, None);
        assert_eq!(t.avoid_bands, s.avoid_bands);
    }
    #[test]
    fn bad_settings_rejected() {
        let a = AutoConfig::default();
        for bad in [
            "app|99|foo.exe",
            "app|2|../../foo.exe",
            "avoid|4200|3000",
            "night|9999|20|1",
            "enable|true",
        ] {
            assert!(parse(&format!("QuietFanFeatures 1\n{bad}\n"), &a).is_none());
        }
    }
}

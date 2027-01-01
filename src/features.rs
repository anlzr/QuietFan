use super::*;
use std::time::{Duration, Instant};

pub fn default_auto_config() -> automation::AutoConfig {
    let mut cfg = automation::AutoConfig::default();
    cfg.app_rules = [
        "chrome.exe",
        "msedge.exe",
        "firefox.exe",
        "brave.exe",
        "browser.exe",
    ]
    .into_iter()
    .map(|exe| automation::AppRule {
        exe: exe.into(),
        mode: 0,
    })
    .collect();
    cfg
}

const MODE_NAMES: [&str; 3] = ["Тихий", "Баланс", "Игры"];

impl Ui {
    pub(super) fn preview(&self) -> bool {
        std::env::args().any(|a| a == "--preview")
    }

    pub(super) fn fresh_sample(&self) -> bool {
        self.sample_at
            .is_some_and(|t| t.elapsed() <= Duration::from_secs(8))
            && self.data.0 >= 0
            && self.data.1 >= 15
            && self.data.1 < 80
    }

    pub(super) unsafe fn update_advice(&mut self) {
        let sample = if !self.preview() && sensor::compatible() && !self.fan_fault {
            self.sample_at.map(|observed_at| smart::Sample {
                rpm: self.data.0,
                temp: self.data.1,
                observed_at,
            })
        } else {
            None
        };
        self.advice = self.smart.update(Instant::now(), sample, &self.smart_cfg);
    }

    pub(super) unsafe fn notify(&self, title: &str, body: &str) {
        let mut n: NOTIFYICONDATAW = zeroed();
        n.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        n.hWnd = self.h;
        n.uID = 1;
        n.uFlags = NIF_INFO;
        n.dwInfoFlags = NIIF_WARNING;
        fn copy(dst: &mut [u16], src: &str) {
            let v: Vec<_> = src.encode_utf16().take(dst.len() - 1).collect();
            dst[..v.len()].copy_from_slice(&v);
        }
        copy(&mut n.szInfoTitle, title);
        copy(&mut n.szInfo, body);
        Shell_NotifyIconW(NIM_MODIFY, &n);
    }

    // One owner for both automatic modes, with the original Plan's external-change guard.
    unsafe fn restore_auto(&mut self) -> Result<(), String> {
        if self.auto_applied.is_some() {
            if active()? == self.plan.own.unwrap_or(self.plan.base) {
                if let Some(before) = self.auto_before {
                    self.plan.apply(before, false)?;
                } else {
                    self.plan.reset()?;
                }
            } else {
                // Never reselect an earlier scheme over another user's choice.
                self.plan.reset()?;
            }
            self.auto_applied = None;
            self.auto_before = None;
            self.reload()?;
            self.smart_reset();
        }
        Ok(())
    }

    fn smart_reset(&mut self) {
        self.smart.reset();
        self.advice = None;
    }

    pub(super) unsafe fn suspend_automation(&mut self) -> Result<(), String> {
        self.auto_enabled = false;
        self.guard_opt_in = false;
        self.profiles.reset();
        self.restore_auto()?;
        self.auto_reason = "Автопрофили выключены".into();
        Ok(())
    }

    pub(super) unsafe fn feature_tick(&mut self) {
        if self
            .sample_at
            .is_some_and(|t| t.elapsed() > Duration::from_secs(20))
            && self.data != (-1, -1)
        {
            self.data = (-1, -1);
            self.history.push(-1, -1);
            self.tray(NIM_MODIFY);
            if IsWindowVisible(self.h) != 0 {
                InvalidateRect(self.h, null(), 0);
            }
        }
        if self
            .sample_at
            .is_none_or(|t| t.elapsed() > self.smart_cfg.max_sample_age)
        {
            self.advice = None;
            self.smart.reset();
        }
        if self.feature_page == 2 && IsWindowVisible(self.h) != 0 {
            self.process_monitor.poll();
            InvalidateRect(self.h, null(), 0);
        } else {
            self.process_monitor.pause();
        }
        if self.preview() {
            return;
        }
        let context = automation::Context::read();
        let now = Instant::now();
        let old_guard = self.guard_state;
        self.guard_state = self.power_guard.update(now, &context);
        if self.guard_state == automation::GuardState::Discharging && !old_guard.is_discharging() {
            self.notify(
                "Power Guard",
                "Заряд устойчиво снижается при питании от сети. Проверьте блок питания и нагрузку.",
            );
        }
        if self.feature_page == 1 && IsWindowVisible(self.h) != 0 {
            InvalidateRect(self.h, null(), 0);
        }
        if self.guard.is_some()
            || self.recovery.is_some()
            || self.dirty
            || self.pending.is_some()
            || self.exit_wait
        {
            return;
        }
        let choice = if self.auto_enabled {
            self.profiles.update(now, &context, &self.auto_cfg)
        } else {
            None
        };
        let desired = if self.guard_opt_in && self.guard_state.is_discharging() {
            Some((0, "Power Guard"))
        } else {
            choice.map(|c| (c.mode, c.reason.label()))
        };
        let result = (|| -> Result<(), String> {
            if let Some((mode, reason)) = desired {
                if mode >= MODES.len() {
                    return Err("Неверный автопрофиль".into());
                }
                if self.auto_applied != Some(mode) {
                    if self.auto_applied.is_none() {
                        self.auto_before = if self.plan.own.is_some() {
                            Some(values(active()?)?)
                        } else {
                            None
                        };
                    }
                    let prior = self.plan.own;
                    if let Err(e) = self.plan.apply([MODES[mode]; 2], false) {
                        if self.plan.own != prior {
                            self.auto_applied = Some(mode);
                        }
                        return Err(e);
                    }
                    self.auto_applied = Some(mode);
                    self.reload()?;
                    self.smart.reset();
                    self.advice = None;
                }
                self.auto_reason = format!("{} · {}", MODE_NAMES[mode], reason);
            } else if self.auto_applied.is_some() {
                self.restore_auto()?;
                self.auto_reason = if self.auto_enabled {
                    "Ожидание условий"
                } else {
                    "Выключено"
                }
                .into();
            } else if self.auto_enabled {
                self.auto_reason = "Ожидание условий".into();
            }
            Ok(())
        })();
        if let Err(e) = result {
            self.auto_enabled = false;
            self.guard_opt_in = false;
            let rollback = self.restore_auto();
            self.auto_reason = format!("Ошибка автопрофиля: {}", e);
            self.note = match rollback {
                Ok(()) => self.auto_reason.clone(),
                Err(r) => format!("{}; восстановление: {}", self.auto_reason, r),
            };
            self.notify("QuietFan: автопрофили остановлены", &self.note);
        }
    }

    unsafe fn configure_band(&mut self) {
        let existing = self
            .smart_cfg
            .avoid_bands
            .first()
            .map(|b| format!("{}–{} об/мин", b.low, b.high))
            .unwrap_or_else(|| "Нет".into());
        let a = self.menu(&[
            (1, "Убрать запрет".into()),
            (2, format!("Выбрать диапазон (сейчас {})", existing)),
        ]);
        if a == 1 {
            self.smart_cfg.avoid_bands.clear();
        } else if a == 2 {
            let choices = (2800..=4200)
                .step_by(100)
                .enumerate()
                .map(|(i, n)| (100 + i, format!("От {} об/мин", n)))
                .collect::<Vec<_>>();
            let first = self.menu(&choices);
            if first < 100 {
                return;
            }
            let low = 2800 + (first - 100) as u16 * 100;
            let choices = (low..=4200)
                .step_by(100)
                .enumerate()
                .map(|(i, n)| (100 + i, format!("До {} об/мин", n)))
                .collect::<Vec<_>>();
            let last = self.menu(&choices);
            if last < 100 {
                return;
            }
            self.smart_cfg.avoid_bands = vec![smart::AvoidBand {
                low,
                high: low + (last - 100) as u16 * 100,
            }];
        } else {
            return;
        }
        self.smart.reset();
        self.update_advice();
        if let Err(e) = settings::save(&self.auto_cfg, &self.smart_cfg) {
            self.note = format!("Антигул действует до выхода: {}", e);
        }
    }

    unsafe fn configure_app_rules(&mut self) {
        let mut entries = vec![
            (1, "Добавить правило из запущенных программ".into()),
            (2, "Сбросить правила браузеров".into()),
        ];
        entries.extend(self.auto_cfg.app_rules.iter().enumerate().map(|(i, r)| {
            (
                100 + i,
                format!("Удалить {} → {}", r.exe, MODE_NAMES[r.mode]),
            )
        }));
        match self.menu(&entries) {
            1 => {
                let apps = system::apps();
                let mut entries = apps
                    .iter()
                    .enumerate()
                    .map(|(i, a)| (100 + i, a.name.clone()))
                    .collect::<Vec<_>>();
                if entries.is_empty() {
                    entries.push((1, "Нет доступных приложений".into()));
                }
                let id = self.menu(&entries);
                if id < 100 {
                    return;
                }
                let Some(app) = apps.get(id - 100) else {
                    return;
                };
                let mode = self.menu(&[
                    (1, "Тихий".into()),
                    (2, "Баланс".into()),
                    (3, "Игры".into()),
                ]);
                if !(1..=3).contains(&mode) {
                    return;
                }
                self.auto_cfg
                    .app_rules
                    .retain(|r| !r.exe.eq_ignore_ascii_case(&app.name));
                self.auto_cfg.app_rules.insert(
                    0,
                    automation::AppRule {
                        exe: app.name.clone(),
                        mode: mode - 1,
                    },
                );
            }
            2 => self.auto_cfg.app_rules = default_auto_config().app_rules,
            id if id >= 100 && id - 100 < self.auto_cfg.app_rules.len() => {
                self.auto_cfg.app_rules.remove(id - 100);
            }
            _ => return,
        }
        self.profiles.reset();
        self.note = match settings::save(&self.auto_cfg, &self.smart_cfg) {
            Ok(()) => "Правила обновлены и сохранены".into(),
            Err(e) => format!("Правила действуют до выхода: {}", e),
        };
    }

    pub(super) unsafe fn feature_action(&mut self, id: usize) -> Result<(), String> {
        match id {
            79..=81 => {
                self.feature_page = match id {
                    80 => 1,
                    81 => 2,
                    _ => 0,
                };
                self.tools = false;
                ShowWindow(self.edit, SW_HIDE);
                if self.feature_page != 2 {
                    self.process_monitor.pause();
                }
                if self.feature_page == 2 {
                    self.process_monitor.poll();
                }
                if self.feature_page == 1 {
                    self.update_advice();
                }
            }
            82 => {
                self.update_advice();
                let target = self
                    .advice
                    .ok_or("Нет свежей безопасной рекомендации. Оставьте Авто.")?;
                if self.fan_stopping {
                    return Err("Дождитесь возврата в Авто".into());
                }
                self.target = target;
                if self.guard.is_some() {
                    let sent = self.guard.as_mut().is_some_and(|ch| fan::send(ch, target));
                    if !sent {
                        self.stop_fan("нет связи");
                        return Err("Контроллер недоступен".into());
                    }
                } else {
                    self.action(40)?;
                }
            }
            83 => self.configure_band(),
            84 => {
                if self.preview() {
                    return Err("Режим предварительного просмотра".into());
                }
                if self.auto_enabled {
                    self.auto_enabled = false;
                    self.profiles.reset();
                    if !self.guard_opt_in || !self.guard_state.is_discharging() {
                        self.restore_auto()?;
                    }
                    self.auto_reason = "Автопрофили выключены".into();
                } else {
                    if self.dirty || self.pending.is_some() || self.guard.is_some() {
                        return Err(
                            "Сначала завершите ручное управление или сохранение настроек".into(),
                        );
                    }
                    self.auto_enabled = true;
                    self.profiles.reset();
                    self.auto_reason = "Ожидание условий".into();
                }
            }
            85 => self.configure_app_rules(),
            86 => {
                if self.preview() {
                    return Err("Режим предварительного просмотра".into());
                }
                if self.guard_opt_in {
                    self.guard_opt_in = false;
                    if !self.auto_enabled { self.restore_auto()?; }
                } else if MessageBoxW(self.h,wide("При подтвержденном снижении заряда от сети QuietFan временно применит профиль «Тихий». Это может снизить производительность и не гарантирует прекращение разряда. Включить?").as_ptr(),wide("Power Guard").as_ptr(),MB_YESNO|MB_DEFBUTTON2|MB_ICONQUESTION)==IDYES {
                    self.guard_opt_in=true;
                }
            }
            87 => {
                self.chart_minutes = match self.chart_minutes {
                    5 => 15,
                    15 => 60,
                    _ => 5,
                }
            }
            88 => {
                let id = self.menu(&[
                    (1, "Ночь 23:00–07:00 — Тихий".into()),
                    (2, "Ночь 22:00–08:00 — Тихий".into()),
                    (3, "Ночной режим выключен".into()),
                    (4, "Батарея — Тихий".into()),
                    (5, "Батарея — без особого правила".into()),
                ]);
                match id {
                    1 => self.auto_cfg.night = Some((23 * 60, 7 * 60, 0)),
                    2 => self.auto_cfg.night = Some((22 * 60, 8 * 60, 0)),
                    3 => self.auto_cfg.night = None,
                    4 => self.auto_cfg.battery_mode = Some(0),
                    5 => self.auto_cfg.battery_mode = None,
                    _ => {}
                }
                self.profiles.reset();
                if let Err(e) = settings::save(&self.auto_cfg, &self.smart_cfg) {
                    self.note = format!("Правила действуют до выхода: {}", e);
                }
            }
            _ => {}
        }
        Ok(())
    }

    unsafe fn draw_chart(
        &self,
        c: &Canvas,
        y: i32,
        kind: diagnostics::Metric,
        title: &str,
        color: u32,
        range: i32,
    ) {
        c.text(38, y, 230, 21, title, 14, INK, true, false);
        let suffix = if matches!(kind, diagnostics::Metric::Temperature) {
            "°C"
        } else {
            "RPM"
        };
        if let Some(s) = self.history.summary(self.chart_minutes, kind) {
            c.text(
                270,
                y,
                300,
                21,
                &format!(
                    "{} · мин {} · ср {:.0} · макс {} {}",
                    s.current.map(|v| v.to_string()).unwrap_or("—".into()),
                    s.min,
                    s.average,
                    s.max,
                    suffix
                ),
                12,
                SUB,
                false,
                false,
            );
        } else {
            c.text(
                270,
                y,
                300,
                21,
                "Нет данных за интервал",
                12,
                SUB,
                false,
                false,
            );
        }
        let h = 47;
        let width = 530;
        c.panel(38, y + 24, width, h, 5, PALE);
        let left = c.x(38);
        let width_px = (c.x(38 + width) - left).max(1) as usize;
        let pen = CreatePen(PS_SOLID, c.px(1).max(1), color);
        let old = SelectObject(c.dc, pen);
        let mut prev = None;
        for b in self.history.series(self.chart_minutes, width_px, kind) {
            let x = left + b.x as i32;
            let convert = |v: i32| c.y(y + 24 + h - 2 - (h - 4) * v.clamp(0, range) / range);
            let ymin = convert(b.min);
            let ymax = convert(b.max);
            if let Some((px, py)) = prev {
                if !b.gap {
                    MoveToEx(c.dc, px, py, z());
                    LineTo(c.dc, x, ymax);
                }
            }
            MoveToEx(c.dc, x, ymin, z());
            LineTo(c.dc, x, ymax - 1);
            prev = Some((x, ymax));
        }
        SelectObject(c.dc, old);
        DeleteObject(pen);
    }

    pub(super) unsafe fn features_page(&mut self, c: &Canvas) {
        if self.feature_page == 1 {
            c.panel(22, 258, 576, 142, 14, PAPER);
            c.text(
                38,
                267,
                330,
                25,
                "Smart Quiet · рекомендация",
                17,
                INK,
                true,
                false,
            );
            let advisory = self
                .advice
                .map(|n| format!("{} об/мин (цель)", n))
                .unwrap_or_else(|| "Авто · нет рекомендации".into());
            c.text(38, 298, 305, 34, &advisory, 20, INK, true, false);
            self.btn(
                c,
                364,
                297,
                216,
                34,
                "Применить вручную",
                82,
                self.advice.is_some(),
            );
            let band = self
                .smart_cfg
                .avoid_bands
                .first()
                .map(|b| format!("Антигул: {}–{} (цель)", b.low, b.high))
                .unwrap_or_else(|| "Антигул: не задан".into());
            c.text(38, 338, 330, 24, &band, 14, SUB, false, false);
            self.btn(c, 364, 338, 216, 32, "Запретить диапазон", 83, false);
            c.text(
                38,
                372,
                540,
                20,
                "Рекомендации не меняют кулер сами. Фактические RPM могут отличаться.",
                12,
                SUB,
                false,
                false,
            );
            c.panel(22, 410, 576, 138, 14, PAPER);
            c.text(
                38,
                418,
                290,
                27,
                "Автопрофили питания",
                17,
                INK,
                true,
                false,
            );
            self.btn(
                c,
                364,
                417,
                216,
                32,
                if self.auto_enabled {
                    "Выключить"
                } else {
                    "Включить"
                },
                84,
                self.auto_enabled,
            );
            c.text(
                38,
                453,
                540,
                24,
                &self.auto_reason,
                14,
                VIOLET,
                false,
                false,
            );
            self.btn(
                c,
                38,
                484,
                264,
                36,
                &format!("Правила приложений ({})", self.auto_cfg.app_rules.len()),
                85,
                false,
            );
            self.btn(c, 310, 484, 270, 36, "Ночь и батарея", 88, false);
            c.text(
                38,
                521,
                542,
                19,
                "Правила работают с активным окном. Правила сохраняются; включение заново.",
                12,
                SUB,
                false,
                false,
            );
            c.panel(22, 558, 576, 132, 14, PAPER);
            c.text(38, 567, 290, 27, "Power Guard", 17, INK, true, false);
            c.text(
                38,
                599,
                542,
                26,
                self.guard_state.label(),
                14,
                VIOLET,
                true,
                false,
            );
            c.text(
                38,
                631,
                320,
                20,
                "Уведомления о снижении заряда от сети",
                13,
                SUB,
                false,
                false,
            );
            self.btn(
                c,
                364,
                623,
                216,
                36,
                if self.guard_opt_in {
                    "Тихий профиль: вкл"
                } else {
                    "Тихий профиль: выкл"
                },
                86,
                self.guard_opt_in,
            );
            c.text(
                38,
                664,
                540,
                20,
                "Автоматическая смена профиля только по вашему согласию.",
                12,
                SUB,
                false,
                false,
            );
        } else {
            c.panel(22, 258, 576, 208, 14, PAPER);
            c.text(38, 265, 280, 29, "История показаний", 17, INK, true, false);
            self.btn(
                c,
                434,
                266,
                145,
                30,
                &format!("{} мин · сменить", self.chart_minutes),
                87,
                false,
            );
            self.draw_chart(
                c,
                300,
                diagnostics::Metric::Temperature,
                "Температура CPU",
                VIOLET,
                115,
            );
            self.draw_chart(
                c,
                382,
                diagnostics::Metric::Rpm,
                "Обороты вентилятора",
                0x7b7f35,
                12000,
            );
            c.panel(22, 476, 576, 214, 14, PAPER);
            c.text(
                38,
                483,
                540,
                27,
                "Нагрузка процессов CPU",
                17,
                INK,
                true,
                false,
            );
            c.text(
                38,
                511,
                540,
                19,
                "Доля общего CPU · не температура процесса. GPU недоступен.",
                12,
                SUB,
                false,
                false,
            );
            if !self.process_monitor.ready() {
                c.text(38, 541, 540, 23, "Сбор данных…", 14, SUB, false, false);
            } else {
                for (i, p) in self.process_monitor.rows().iter().take(6).enumerate() {
                    let y = 535 + i as i32 * 24;
                    c.text(
                        38,
                        y,
                        380,
                        23,
                        &format!("{}  ·  PID {}", p.name, p.pid),
                        14,
                        INK,
                        false,
                        false,
                    );
                    c.text(
                        438,
                        y,
                        140,
                        23,
                        &format!("{:.1} %", p.cpu_percent),
                        14,
                        VIOLET,
                        true,
                        true,
                    );
                }
            }
        }
        self.btn(c, 22, 723, 139, 36, "В трей", 8, false);
        self.btn(c, 169, 723, 203, 36, "Вернуть схему", 9, false);
        self.btn(c, 380, 723, 218, 36, "Выход", 12, false);
    }
}

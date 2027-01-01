impl Ui {
    unsafe fn tools_page(&mut self, c: &Canvas) {
        let (free, total) = system::ram();
        let used = total.saturating_sub(free);
        let up = system::uptime();
        for (i, (t, v, sub)) in [
            (
                "Процессор",
                format!("{} %", self.load),
                format!("{} ч {} мин работы", up / 60, up % 60),
            ),
            (
                "Свободно ОЗУ",
                format!("{:.1} ГБ", free as f32 / 1024.),
                format!("{}% занято", 100 * used / total.max(1)),
            ),
            (
                "Свободно на C",
                format!("{} ГБ", system::disk()),
                if self.peak > 0 {
                    format!("Пик CPU  {} °C", self.peak)
                } else {
                    "Пик CPU  —".into()
                },
            ),
        ]
        .iter()
        .enumerate()
        {
            let x = 22 + 195 * i as i32;
            c.panel(x, 261, 186, 98, 12, PAPER);
            c.text(x + 15, 271, 160, 20, t, 14, SUB, false, false);
            c.text(x + 15, 292, 165, 33, v, 23, INK, true, false);
            c.text(x + 15, 329, 165, 19, sub, 13, SUB, false, false);
        }
        c.panel(22, 369, 576, 113, 12, PAPER);
        c.text(
            38,
            378,
            525,
            24,
            "Новая схема Windows",
            17,
            INK,
            true,
            false,
        );
        c.text(
            38,
            405,
            535,
            22,
            "Сохранит обе вкладки CPU. Включить можно в списке схем.",
            14,
            SUB,
            false,
            false,
        );
        self.btn(c, 395, 435, 184, 34, "Создать схему", 61, true);
        c.panel(22, 492, 576, 111, 12, PAPER);
        c.text(38, 502, 538, 25, "Программы и память", 17, INK, true, false);
        c.text(38, 530, 532, 20, &self.report, 13, SUB, false, false);
        for (i, t) in ["Очистить ОЗУ", "Закрыть ПО", "Автозапуск"]
            .iter()
            .enumerate()
        {
            self.btn(c, 38 + 183 * i as i32, 558, 175, 33, t, 62 + i, i == 0)
        }
        c.panel(22, 613, 576, 77, 12, PAPER);
        c.text(
            38,
            617,
            540,
            24,
            "Инструменты Windows",
            15,
            INK,
            true,
            false,
        );
        for (i, t) in ["Удалить ПО", "Хранилище", "Режим игры", "Без сна"]
            .iter()
            .enumerate()
        {
            self.btn(
                c,
                38 + 137 * i as i32,
                646,
                130,
                33,
                t,
                65 + i,
                i == 3 && self.awake,
            )
        }
        self.btn(c, 22, 723, 122, 36, "В трей", 8, false);
        self.btn(c, 152, 723, 232, 36, "К настройкам CPU", 60, false);
        self.btn(c, 392, 723, 206, 36, "Выход из QuietFan", 12, false);
    }
    unsafe fn tool(&mut self, id: usize) -> Result<(), String> {
        match id {
            60 => {
                self.feature_page = 0;
                self.process_monitor.pause();
                self.tools = !self.tools;
                ShowWindow(self.edit, if self.tools { SW_SHOW } else { SW_HIDE });
                if self.tools {
                    self.note = "Схемы сохраняются до удаления. Активная схема не изменится.".into()
                } else {
                    self.note = if self.dirty {
                        "Есть неприменённые настройки CPU"
                    } else {
                        "Крестик сворачивает QuietFan в трей"
                    }
                    .into()
                }
            }
            61 => {
                let mut text = [0u16; 64];
                let n = GetWindowTextW(self.edit, text.as_mut_ptr(), 64);
                let label = String::from_utf16_lossy(&text[..n as usize]);
                if self.pending.is_some() {
                    return Err("Подождите завершения сохранения".into());
                }
                let plan = Plan {
                    base: self.plan.base,
                    own: None,
                };
                let vals = self.v;
                self.note = "Сохраняю новую схему питания…".into();
                self.pending = Some(std::thread::spawn(move || {
                    plan.create(vals, &label)
                        .map(|_| format!("Сохранено • {}. Выберите схему на вкладке CPU.", label))
                }));
                SetTimer(self.h, 3, 300, None);
            }
            62 | 63 => {
                let apps = system::apps();
                let mut choices = vec![];
                if id == 62 {
                    choices.push((1, "Только память QuietFan".into()))
                }
                for (i, a) in apps.iter().enumerate() {
                    choices.push((i + 2, format!("{}   •   {} МБ", a.name, a.mb)))
                }
                let idx = self.menu(&choices);
                if idx == 0 {
                    return Ok(());
                }
                let before = system::ram().0;
                if idx == 1 {
                    system::own();
                    self.report = "QuietFan • очищена собственная память".into()
                } else if let Some(app) = apps.get(idx - 2) {
                    let mode = if id == 63 {
                        self.menu(&[
                            (1, format!("Закрыть окна {}", app.name)),
                            (2, format!("Завершить все процессы {}…", app.name)),
                        ])
                    } else {
                        0
                    };
                    if id == 63 && mode == 0 {
                        return Ok(());
                    }
                    if mode==2&&MessageBoxW(self.h,wide(&format!("Принудительно завершить {} (процессов: {})? Несохранённые данные могут быть потеряны.",app.name,app.ids.len())).as_ptr(),wide("QuietFan").as_ptr(),MB_YESNO|MB_DEFBUTTON2|MB_ICONWARNING)!=IDYES{return Ok(())}
                    let n = system::clean(app, mode);
                    self.report = match mode {
                        1 => format!("{} • запрошено закрытие видимых окон", app.name),
                        2 => format!("{} • завершено процессов: {}", app.name, n),
                        _ => format!("{} • очищено процессов: {}", app.name, n),
                    };
                }
                self.measure = Some(before);
                SetTimer(self.h, 4, 1250, None);
                if !self.tools {
                    self.tool(60)?;
                    self.action(11)?;
                }
            }
            64..=67 => {
                let url = [
                    "ms-settings:startupapps",
                    "ms-settings:appsfeatures",
                    "ms-settings:storagesense",
                    "ms-settings:gaming-gamemode",
                ][id - 64];
                if ShellExecuteW(
                    self.h,
                    wide("open").as_ptr(),
                    wide(url).as_ptr(),
                    null(),
                    null(),
                    SW_SHOWNORMAL,
                ) as usize
                    <= 32
                {
                    return Err("Не удалось открыть настройки Windows".into());
                }
                self.note = "Выберите действие в открывшемся окне Windows".into();
            }
            68 => {
                let flags = if self.awake {
                    ES_CONTINUOUS
                } else {
                    ES_CONTINUOUS | ES_SYSTEM_REQUIRED
                };
                if SetThreadExecutionState(flags) == 0 {
                    return Err("Windows не приняла настройку сна".into());
                }
                self.awake = !self.awake;
                self.note = if self.awake {
                    "Автоматический сон приостановлен до выхода из QuietFan"
                } else {
                    "Автоматический сон снова разрешён"
                }
                .into();
            }
            _ => {}
        }
        Ok(())
    }
}

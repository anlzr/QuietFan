#![windows_subsystem = "windows"]
mod automation;
mod diagnostics;
mod fan;
mod features;
mod smart;
mod system;
include!("tools.rs");
mod power;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
mod sensor;
mod settings;
use power::*;
use std::{
    collections::VecDeque,
    mem::zeroed,
    ptr::{null, null_mut as z},
    sync::atomic::{AtomicBool, Ordering},
};
use windows::Win32::System::Com::*;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{LibraryLoader::GetModuleHandleW, Power::*, Threading::CreateMutexW},
    UI::{HiDpi::*, Shell::*, WindowsAndMessaging::*},
};
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
const BG: u32 = 0xfaf8f7;
const PAPER: u32 = 0xffffff;
const INK: u32 = 0x34281f;
const SUB: u32 = 0x786a62;
const VIOLET: u32 = 0xc24156;
const PALE: u32 = 0xfdedee;
const DESIGN_W: i32 = 620;
const DESIGN_H: i32 = 772;
const WINDOW_STYLE: u32 =
    WS_CLIPCHILDREN | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_THICKFRAME;

/// Responsive coordinates fill the whole client; x/y scale independently.
/// Typography, strokes and circular/square assets use the smaller scale so
/// dragging only the horizontal edge expands layout space, never glyphs.
#[derive(Clone, Copy, Debug)]
struct Layout {
    sx: f64,
    sy: f64,
}
impl Layout {
    fn fit(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        Some(Self {
            sx: f64::from(width) / f64::from(DESIGN_W),
            sy: f64::from(height) / f64::from(DESIGN_H),
        })
    }
    /// A uniform physical length used for text, icons, radius and strokes.
    fn px(self, n: i32) -> i32 {
        (f64::from(n) * self.sx.min(self.sy)).round() as i32
    }
    fn x(self, n: i32) -> i32 {
        (f64::from(n) * self.sx).round() as i32
    }
    fn y(self, n: i32) -> i32 {
        (f64::from(n) * self.sy).round() as i32
    }
    fn logical(self, x: i32, y: i32) -> (f64, f64) {
        (f64::from(x) / self.sx, f64::from(y) / self.sy)
    }
    /// Physical bounds for an undistorted square centered on a layout point.
    fn square(self, cx: i32, cy: i32, side: i32) -> (i32, i32, i32) {
        let side = self.px(side).max(1);
        (self.x(cx) - side / 2, self.y(cy) - side / 2, side)
    }
}
/// A preferred DPI-scaled size capped by the available work area's client space.
fn fit_client(width: i32, height: i32, desired_scale: f64) -> (i32, i32) {
    let scale = desired_scale
        .min(f64::from(width.max(1)) / f64::from(DESIGN_W))
        .min(f64::from(height.max(1)) / f64::from(DESIGN_H));
    (
        (f64::from(DESIGN_W) * scale).floor().max(1.0) as i32,
        (f64::from(DESIGN_H) * scale).floor().max(1.0) as i32,
    )
}
unsafe fn work_area(h: HWND) -> RECT {
    let monitor = if h.is_null() {
        MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
    } else {
        MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST)
    };
    let mut info: MONITORINFO = zeroed();
    info.cbSize = size_of::<MONITORINFO>() as u32;
    if !monitor.is_null() && GetMonitorInfoW(monitor, &mut info) != 0 {
        info.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        }
    }
}
unsafe fn frame_size() -> (i32, i32) {
    let mut frame: RECT = zeroed();
    AdjustWindowRect(&mut frame, WINDOW_STYLE, 0);
    (frame.right - frame.left, frame.bottom - frame.top)
}
unsafe fn window_size(h: HWND, desired_scale: f64) -> (i32, i32) {
    let area = work_area(h);
    let (frame_w, frame_h) = frame_size();
    let (width, height) = fit_client(
        area.right - area.left - frame_w,
        area.bottom - area.top - frame_h,
        desired_scale,
    );
    (width + frame_w, height + frame_h)
}
struct Ui {
    tools: bool,
    edit: HWND,
    edit_font: HFONT,
    edit_font_px: i32,
    awake: bool,
    load: u64,
    peak: i32,
    prev: (u64, u64),
    measure: Option<u64>,
    report: String,
    pending: Option<std::thread::JoinHandle<Result<String, String>>>,
    h: HWND,
    icon: HICON,
    layout: Layout,
    plan: Plan,
    v: [V; 2],
    tab: usize,
    note: String,
    data: (i32, i32),
    hist: VecDeque<i32>,
    dirty: bool,
    buttons: Vec<(RECT, usize)>,
    tick: u32,
    guard: Option<std::process::Child>,
    target: u16,
    drag: bool,
    fan_msg: String,
    feature_page: u8,
    smart: smart::SmartQuiet,
    smart_cfg: smart::Config,
    advice: Option<u16>,
    sample_started: Option<std::time::Instant>,
    sample_at: Option<std::time::Instant>,
    history: diagnostics::History,
    process_monitor: diagnostics::ProcessMonitor,
    chart_minutes: u64,
    profiles: automation::AutoProfiles,
    auto_cfg: automation::AutoConfig,
    auto_enabled: bool,
    guard_opt_in: bool,
    power_guard: automation::PowerGuard,
    guard_state: automation::GuardState,
    auto_before: Option<[[u32; 8]; 2]>,
    auto_applied: Option<usize>,
    auto_reason: String,
    fan_stopping: bool,
    stop_started: Option<std::time::Instant>,
    exit_wait: bool,
    fan_fault: bool,
    recovery: Option<std::thread::JoinHandle<bool>>,
    recovery_started: Option<std::time::Instant>,
}
static BUSY: AtomicBool = AtomicBool::new(false);
struct Canvas {
    dc: HDC,
    layout: Layout,
}
impl Canvas {
    /// A physical length, not a position (used for pen, radius and font sizes).
    fn px(&self, n: i32) -> i32 {
        self.layout.px(n)
    }
    fn x(&self, n: i32) -> i32 {
        self.layout.x(n)
    }
    fn y(&self, n: i32) -> i32 {
        self.layout.y(n)
    }
    fn rect(&self, x: i32, y: i32, w: i32, h: i32) -> RECT {
        RECT {
            left: self.x(x),
            top: self.y(y),
            right: self.x(x + w),
            bottom: self.y(y + h),
        }
    }
    unsafe fn rounded_physical(&self, rect: RECT, radius: i32, col: u32) {
        let b = CreateSolidBrush(col);
        let old = SelectObject(self.dc, b);
        let pen = SelectObject(self.dc, GetStockObject(NULL_PEN));
        RoundRect(
            self.dc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            radius,
            radius,
        );
        SelectObject(self.dc, pen);
        SelectObject(self.dc, old);
        DeleteObject(b);
    }
    unsafe fn panel(&self, x: i32, y: i32, w: i32, h: i32, r: i32, col: u32) {
        self.rounded_physical(self.rect(x, y, w, h), self.px(r * 2), col);
    }
    /// Keep the slider track centered and its thickness uniform as the layout stretches.
    unsafe fn horizontal_bar(&self, x: i32, w: i32, cy: i32, thickness: i32, col: u32) {
        let h = self.px(thickness).max(1);
        let y = self.y(cy) - h / 2;
        self.rounded_physical(
            RECT {
                left: self.x(x),
                top: y,
                right: self.x(x + w),
                bottom: y + h,
            },
            h,
            col,
        );
    }
    unsafe fn circle(&self, cx: i32, cy: i32, side: i32, col: u32) {
        let (x, y, side) = self.layout.square(cx, cy, side);
        let b = CreateSolidBrush(col);
        let old = SelectObject(self.dc, b);
        let pen = SelectObject(self.dc, GetStockObject(NULL_PEN));
        Ellipse(self.dc, x, y, x + side, y + side);
        SelectObject(self.dc, pen);
        SelectObject(self.dc, old);
        DeleteObject(b);
    }
    unsafe fn text(
        &self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        t: &str,
        size: i32,
        color: u32,
        bold: bool,
        center: bool,
    ) {
        let font = CreateFontW(
            -self.px(size).max(1),
            0,
            0,
            0,
            if bold { 600 } else { 400 },
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            wide("Segoe UI").as_ptr(),
        );
        let old = SelectObject(self.dc, font);
        SetBkMode(self.dc, TRANSPARENT as i32);
        SetTextColor(self.dc, color);
        DrawTextW(
            self.dc,
            wide(t).as_ptr(),
            -1,
            &mut self.rect(x, y, w, h),
            DT_SINGLELINE
                | DT_VCENTER
                | DT_NOPREFIX
                | DT_END_ELLIPSIS
                | if center { DT_CENTER } else { 0 },
        );
        SelectObject(self.dc, old);
        DeleteObject(font);
    }
}
fn pretty(i: usize, v: u32) -> String {
    match i {
        2 => {
            if v == 0 {
                "Авто".into()
            } else {
                format!("{} МГц", v)
            }
        }
        3 => [
            "Выключен",
            "Включён",
            "Агрессивный",
            "Эффективный",
            "Эфф. агрессивный",
            "Агресс. при лимите",
            "Эфф. при лимите",
        ]
        .get(v as usize)
        .unwrap_or(&"Авто")
        .to_string(),
        7 => {
            if v == 1 {
                "Активное".into()
            } else {
                "Пассивное".into()
            }
        }
        _ => format!("{} %", v),
    }
}
impl Drop for Ui {
    fn drop(&mut self) {
        // If initialization fails, the child can still exist; unselect our font
        // before deleting it. During normal shutdown the child is destroyed first.
        unsafe {
            if !self.edit_font.is_null() {
                if IsWindow(self.edit) != 0 {
                    SendMessageW(
                        self.edit,
                        WM_SETFONT,
                        GetStockObject(DEFAULT_GUI_FONT) as usize,
                        0,
                    );
                }
                DeleteObject(self.edit_font);
            }
        }
    }
}
impl Ui {
    unsafe fn relayout(&mut self) {
        let mut r: RECT = zeroed();
        if GetClientRect(self.h, &mut r) == 0 {
            return;
        }
        let Some(layout) = Layout::fit(r.right - r.left, r.bottom - r.top) else {
            return;
        };
        self.layout = layout;
        // The layout is updated before the next paint; discard old hit regions.
        self.buttons.clear();
        let x = layout.x(38);
        let y = layout.y(435);
        MoveWindow(
            self.edit,
            x,
            y,
            (layout.x(383) - x).max(1),
            (layout.y(469) - y).max(1),
            1,
        );
        let height = layout.px(16).max(1);
        if self.edit_font_px != height || self.edit_font.is_null() {
            let font = CreateFontW(
                -height,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                wide("Segoe UI").as_ptr(),
            );
            if !font.is_null() {
                SendMessageW(self.edit, WM_SETFONT, font as usize, 1);
                if !self.edit_font.is_null() {
                    DeleteObject(self.edit_font);
                }
                self.edit_font = font;
                self.edit_font_px = height;
            }
        }
        InvalidateRect(self.h, null(), 0);
    }
    unsafe fn btn(
        &mut self,
        c: &Canvas,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        t: &str,
        id: usize,
        on: bool,
    ) {
        self.buttons.push((c.rect(x, y, w, h), id));
        c.panel(x, y, w, h, 8, if on { VIOLET } else { PALE });
        c.text(
            x + 2,
            y,
            w - 4,
            h,
            t,
            14,
            if on { PAPER } else { VIOLET },
            true,
            true,
        )
    }
    unsafe fn paint(&mut self) {
        let mut ps = zeroed();
        let dest = BeginPaint(self.h, &mut ps);
        let mut r: RECT = zeroed();
        GetClientRect(self.h, &mut r);
        if dest.is_null() || r.right <= 0 || r.bottom <= 0 {
            EndPaint(self.h, &ps);
            return;
        }
        let dc = CreateCompatibleDC(dest);
        if dc.is_null() {
            EndPaint(self.h, &ps);
            return;
        }
        let bitmap = CreateCompatibleBitmap(dest, r.right, r.bottom);
        if bitmap.is_null() {
            DeleteDC(dc);
            EndPaint(self.h, &ps);
            return;
        }
        let prev = SelectObject(dc, bitmap);
        if prev.is_null() || prev as isize == -1 {
            DeleteObject(bitmap);
            DeleteDC(dc);
            EndPaint(self.h, &ps);
            return;
        }
        // Paint the whole client so no old pixels survive resizing.
        let brush = CreateSolidBrush(BG);
        FillRect(dc, &r, brush);
        DeleteObject(brush);
        let c = Canvas {
            dc,
            layout: self.layout,
        };
        self.buttons.clear();
        let (icon_x, icon_y, icon_side) = c.layout.square(39, 32, 34);
        DrawIconEx(
            dc,
            icon_x,
            icon_y,
            self.icon,
            icon_side,
            icon_side,
            0,
            z(),
            DI_NORMAL,
        );
        c.text(66, 10, 160, 40, "QuietFan", 24, INK, true, false);
        let mut status = zeroed();
        GetSystemPowerStatus(&mut status);
        let source = match status.ACLineStatus {
            1 => "Сеть",
            0 => "АКБ",
            _ => "Питание ?",
        };
        let charge = if status.BatteryLifePercent <= 100 {
            format!("{}%", status.BatteryLifePercent)
        } else {
            "—".into()
        };
        c.text(
            185,
            12,
            118,
            38,
            &format!("{} · {}", source, charge),
            13,
            SUB,
            false,
            true,
        );
        self.btn(
            &c,
            310,
            15,
            58,
            35,
            "CPU",
            79,
            !self.tools && self.feature_page == 0,
        );
        self.btn(&c, 374, 15, 73, 35, "Система", 60, self.tools);
        self.btn(&c, 453, 15, 73, 35, "Умный", 80, self.feature_page == 1);
        self.btn(&c, 532, 15, 66, 35, "График", 81, self.feature_page == 2);
        c.panel(22, 61, 576, 102, 14, PAPER);
        let (rpm, temp) = self.data;
        for (x, label, value) in [
            (
                40,
                "Вентилятор",
                &if rpm < 0 {
                    "—".into()
                } else {
                    format!("{} об/мин", rpm)
                },
            ),
            (
                219,
                "Процессор",
                &if temp < 0 {
                    "—".into()
                } else {
                    format!("{} °C", temp)
                },
            ),
        ] {
            c.text(x, 76, 165, 23, label, 14, SUB, false, false);
            c.text(x, 98, 175, 46, value, 27, INK, true, false)
        }
        c.text(
            360,
            75,
            222,
            22,
            "Обороты  ·  2 минуты",
            13,
            SUB,
            false,
            false,
        );
        let pen = CreatePen(PS_SOLID, c.px(2).max(1), VIOLET);
        let old = SelectObject(dc, pen);
        let max = (*self.hist.iter().max().unwrap_or(&0)).max(3500);
        for (i, &v) in self.hist.iter().enumerate() {
            let logical_x = 575 - (self.hist.len() - 1 - i) as i32 * 215 / 40;
            let logical_y = 144 - 40 * v / max;
            let x = c.x(logical_x);
            let y = c.y(logical_y);
            if i == 0 {
                MoveToEx(dc, x, y, z());
            }
            LineTo(dc, x, y);
            if i == self.hist.len() - 1 {
                c.circle(logical_x, logical_y, 7, VIOLET);
            }
        }
        SelectObject(dc, old);
        DeleteObject(pen);
        c.panel(22, 171, 576, 79, 14, PAPER);
        c.text(
            40,
            178,
            180,
            24,
            &format!("Цель  {} об/мин", self.target),
            15,
            INK,
            true,
            false,
        );
        c.text(216, 178, 363, 24, &self.fan_msg, 13, VIOLET, false, false);
        let knob = 46 + (self.target as i32 - 2800) * 296 / 1400;
        c.horizontal_bar(46, 296, 222, 7, PALE);
        c.horizontal_bar(46, (knob - 46).max(1), 222, 7, VIOLET);
        c.circle(knob, 222, 19, VIOLET);
        c.circle(knob, 222, 9, PAPER);
        self.btn(
            &c,
            367,
            207,
            110,
            32,
            if self.fan_stopping {
                "Остановка"
            } else {
                "Вручную"
            },
            40,
            self.guard.is_some(),
        );
        self.btn(
            &c,
            484,
            207,
            96,
            32,
            "Авто",
            41,
            self.guard.is_none() && !self.fan_fault,
        );
        if self.feature_page > 0 {
            self.features_page(&c)
        } else if self.tools {
            self.tools_page(&c)
        } else {
            c.text(24, 258, 135, 32, "Схема Windows", 15, INK, true, false);
            self.btn(
                &c,
                162,
                258,
                435,
                33,
                &format!("{}   ▾", power::name(self.plan.base)),
                1,
                false,
            );
            for (i, t) in ["Тихий", "Баланс", "Игры"].iter().enumerate() {
                self.btn(
                    &c,
                    22 + 146 * i as i32,
                    303,
                    138,
                    35,
                    t,
                    2 + i,
                    self.v[self.tab] == MODES[i],
                );
            }
            self.btn(&c, 460, 303, 138, 35, "Мой профиль ▾", 5, false);
            c.panel(22, 350, 576, 340, 14, PAPER);
            c.text(
                40,
                361,
                245,
                34,
                "Параметры процессора",
                16,
                INK,
                true,
                false,
            );
            self.btn(&c, 324, 361, 120, 33, "От сети", 6, self.tab == 0);
            self.btn(&c, 450, 361, 130, 33, "Батарея", 7, self.tab == 1);
            for (i, t) in [
                "Минимальное состояние CPU",
                "Максимальное состояние CPU",
                "Лимит частоты",
                "Turbo Boost",
                "Экономия энергии  ·  EPP",
                "Мин. доля активных ядер",
                "Макс. доля активных ядер",
                "Охлаждение Windows",
            ]
            .iter()
            .enumerate()
            {
                let y = 403 + 35 * i as i32;
                c.text(40, y, 280, 30, t, 15, INK, false, false);
                self.btn(&c, 324, y, 36, 29, "−", 20 + i * 2, false);
                c.text(
                    362,
                    y,
                    179,
                    29,
                    &pretty(i, self.v[self.tab][i]),
                    14,
                    INK,
                    true,
                    true,
                );
                self.btn(&c, 544, y, 36, 29, "+", 21 + i * 2, false);
            }
        }
        c.text(
            23,
            692,
            575,
            26,
            &self.note,
            13,
            if self.dirty { VIOLET } else { SUB },
            false,
            false,
        );
        if !self.tools && self.feature_page == 0 {
            self.btn(&c, 22, 723, 139, 36, "В трей", 8, false);
            self.btn(&c, 169, 723, 203, 36, "Вернуть схему", 9, false);
            self.btn(&c, 380, 723, 218, 36, "Применить", 10, true);
        }
        BitBlt(dest, 0, 0, r.right, r.bottom, dc, 0, 0, SRCCOPY);
        SelectObject(dc, prev);
        DeleteObject(bitmap);
        DeleteDC(dc);
        EndPaint(self.h, &ps);
    }
    unsafe fn tray(&self, action: u32) {
        let mut n: NOTIFYICONDATAW = zeroed();
        n.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        n.hWnd = self.h;
        n.uID = 1;
        n.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
        n.hIcon = self.icon;
        n.uCallbackMessage = WM_APP + 1;
        let tip = if self.data.0 >= 0 && self.data.1 >= 0 {
            format!(
                "QuietFan   •   {} об/мин   •   {} °C",
                self.data.0, self.data.1
            )
        } else {
            "QuietFan   •   датчики недоступны".into()
        };
        let profile = if self.auto_applied.is_some() {
            format!(" • {}", self.auto_reason)
        } else {
            String::new()
        };
        let mut t = wide(&format!("{}{}", tip, profile));
        t.truncate(n.szTip.len() - 1);
        n.szTip[..t.len()].copy_from_slice(&t);
        Shell_NotifyIconW(action, &n);
    }
    unsafe fn menu(&self, a: &[(usize, String)]) -> usize {
        let m = CreatePopupMenu();
        for (i, t) in a {
            AppendMenuW(m, MF_STRING, *i, wide(t).as_ptr());
        }
        let mut p = zeroed();
        GetCursorPos(&mut p);
        SetForegroundWindow(self.h);
        let id = TrackPopupMenu(
            m,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            p.x,
            p.y,
            0,
            self.h,
            null(),
        );
        DestroyMenu(m);
        id as usize
    }
    unsafe fn reload(&mut self) -> Result<(), String> {
        self.plan = Plan::current()?;
        self.v = values(active()?)?;
        self.dirty = false;
        self.note = if self.plan.own.is_some() {
            "Действует профиль QuietFan до выхода"
        } else {
            "Настройки CPU действуют до выхода. Крестик сворачивает в трей."
        }
        .into();
        Ok(())
    }
    unsafe fn stop_fan(&mut self, reason: &str) {
        if let Some(ch) = self.guard.as_mut() {
            if !self.fan_stopping {
                let _ = fan::send(ch, 0);
                drop(ch.stdin.take());
                self.fan_stopping = true;
                self.stop_started = Some(std::time::Instant::now());
                self.fan_msg = format!("Возврат в Авто · {}", reason);
            }
        }
    }
    unsafe fn poll_guard(&mut self) {
        let status = match self.guard.as_mut() {
            Some(ch) => ch.try_wait(),
            None => {
                KillTimer(self.h, 2);
                return;
            }
        };
        match status {
            Ok(Some(status)) => {
                self.guard.take();
                KillTimer(self.h, 2);
                self.fan_stopping = false;
                self.stop_started = None;
                let code = status.code();
                let reason = fan::stop_reason(code);
                use fan::ExitOutcome::*;
                self.fan_msg = match fan::exit_outcome(code) {
                    NativeAck => {
                        self.fan_fault = false;
                        format!("Авто: команда принята · {}", reason)
                    }
                    NoManualWrite => {
                        format!("Без ручной записи · {}", reason)
                    }
                    OwnershipUnavailable => {
                        self.fan_fault = true;
                        format!("Нет доступа · {}", reason)
                    }
                    _ => {
                        self.fan_fault = true;
                        format!("Авто не подтверждено · {}", reason)
                    }
                };
                if self.fan_fault {
                    self.notify("Проверьте охлаждение", "Возврат в Авто не подтверждён. Прекратите нагрузку и при необходимости перезагрузите ноутбук.");
                }
                if self.exit_wait {
                    self.exit_wait = false;
                    if let Err(e) = self.action(12) {
                        self.note = e;
                    }
                }
            }
            Ok(None) => {
                if self.fan_stopping {
                    if self
                        .stop_started
                        .is_some_and(|t| t.elapsed() > std::time::Duration::from_secs(8))
                    {
                        self.stop_started = None;
                        self.fan_fault = true;
                        self.fan_msg = "Контроллер не завершился. Авто не подтверждено".into();
                        self.notify("QuietFan: контроллер не отвечает", "Не убивайте контроллер принудительно. Прекратите нагрузку и перезагрузите ноутбук.");
                    }
                } else if IsWindowVisible(self.h) == 0 || !self.fresh_sample() {
                    self.stop_fan("нет свежих данных или окно скрыто");
                } else if !self.drag {
                    if let Some(ch) = self.guard.as_mut() {
                        if !fan::send(ch, self.target) {
                            self.stop_fan("потеря связи");
                        }
                    }
                }
            }
            Err(_) => {
                self.fan_fault = true;
                self.stop_fan("ошибка контроля процесса");
                if self
                    .stop_started
                    .is_some_and(|t| t.elapsed() > std::time::Duration::from_secs(8))
                {
                    self.stop_started = None;
                    self.notify(
                        "QuietFan: нет статуса контроллера",
                        "Не подтверждён возврат. Прекратите нагрузку и перезагрузите ноутбук.",
                    );
                }
            }
        }
        InvalidateRect(self.h, null(), 0);
    }
    unsafe fn action(&mut self, i: usize) -> Result<(), String> {
        if matches!(i, 1..=5 | 9 | 10 | 12 | 20..=35 | 50..=52 | 61) {
            self.suspend_automation()?;
        }
        if matches!(i, 8 | 9 | 10 | 12 | 50..=52) && self.guard.is_some() {
            self.stop_fan("при смене схемы, скрытии или выходе");
            if i == 12 {
                self.exit_wait = true;
                self.note = "Выход после ответа контроллера".into();
                return Ok(());
            }
            if i != 8 {
                return Err("Дождитесь возврата вентилятора в Авто и повторите действие".into());
            }
        }
        if i == 12 && self.recovery.is_some() {
            self.exit_wait = true;
            self.note = "Выход после ответа Huawei".into();
            return Ok(());
        }
        if self.pending.is_some() && matches!(i, 1 | 9 | 10 | 12 | 50..=52) {
            return Err("Дождитесь сохранения схемы".into());
        }
        match i {
            79..=89 => self.feature_action(i)?,
            60 => {
                if self.feature_page != 0 {
                    self.feature_page = 0;
                    self.tools = false;
                }
                self.tool(i)?
            }
            61..=68 => self.tool(i)?,
            40 => {
                if self.guard.is_none() {
                    if !self.fresh_sample()
                        || self.data.1 < 15
                        || self.data.1 >= 80
                        || self.data.0 < 0
                        || self.fan_fault
                        || self.recovery.is_some()
                        || !sensor::compatible()
                        || self.preview()
                    {
                        return Err("Ручной режим недоступен: проверьте модель, температуру, свежесть датчиков и статус защиты".into());
                    }
                    if MessageBoxW(self.h, wide("Ручное охлаждение экспериментальное. Не оставляйте ноутбук без присмотра; выход, скрытие окна или сбой связи запрашивают штатный режим. Другие программы управления вентиляторами должны быть закрыты. Продолжить?").as_ptr(), wide("QuietFan").as_ptr(), MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING) != IDYES { return Ok(()); }
                    self.suspend_automation()?;
                    if SetTimer(self.h, 2, 1000, None) == 0 {
                        return Err("Ошибка таймера".into());
                    }
                    match fan::start(self.target, false) {
                        Ok(c) => self.guard = Some(c),
                        Err(e) => {
                            KillTimer(self.h, 2);
                            return Err(e);
                        }
                    }
                    self.fan_msg = "Ручной режим запрошен · до 30 мин".into();
                }
            }
            41 => {
                if self.guard.is_some() {
                    self.stop_fan("управляет Huawei")
                } else if self.preview() || !sensor::compatible() {
                    self.fan_msg = "Мониторинг · ручной режим недоступен".into();
                } else if self.recovery.is_none() {
                    if SetTimer(self.h, 5, 400, None) == 0 {
                        return Err("Не удалось запустить контроль команды Авто".into());
                    }
                    self.recovery_started = Some(std::time::Instant::now());
                    self.recovery = Some(std::thread::spawn(|| unsafe {
                        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                            return false;
                        }
                        let ok = fan::auto();
                        CoUninitialize();
                        ok
                    }));
                    self.fan_msg = "Авто · ожидается ответ Huawei".into();
                }
            }
            50..=52 => {
                let mut status = zeroed();
                GetSystemPowerStatus(&mut status);
                self.tab = if status.ACLineStatus == 1 { 0 } else { 1 };
                self.v = values(active()?)?;
                self.v[self.tab] = MODES[i - 50];
                self.dirty = true;
                self.action(10)?;
            }
            1 => {
                let schemes = list();
                let mut entries = schemes
                    .iter()
                    .enumerate()
                    .map(|(i, (_, s))| (100 + i, format!("Включить  ·  {}", s)))
                    .collect::<Vec<_>>();
                entries.push((70, "＋ Создать свою схему…".into()));
                if schemes.iter().any(|s| s.1.starts_with("QuietFan • ")) {
                    entries.push((71, "Удалить свою схему…".into()));
                }
                let r = self.menu(&entries);
                if r == 70 {
                    if !self.tools {
                        self.tool(60)?;
                    }
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(self.edit);
                }
                if r == 71 {
                    let items = schemes
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| s.1.starts_with("QuietFan • "))
                        .map(|(i, s)| (100 + i, s.1.clone()))
                        .collect::<Vec<_>>();
                    let which = self.menu(&items);
                    if which >= 100 {
                        if let Some((id, title)) = schemes.get(which - 100) {
                            if MessageBoxW(
                                self.h,
                                wide(&format!("Удалить схему «{}» из Windows?", title)).as_ptr(),
                                wide("QuietFan").as_ptr(),
                                MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
                            ) == IDYES
                            {
                                power::remove_custom(*id, self.plan.base, title)?;
                                self.note = "Схема удалена".into();
                            }
                        }
                    }
                }

                if r >= 100 {
                    if let Some((id, _)) = schemes.get(r - 100) {
                        self.stop_fan("при смене схемы");
                        self.plan.reset()?;
                        select(*id)?;
                        self.reload()?;
                        self.note = "Схема Windows включена и сохранится после выхода".into()
                    }
                }
            }
            2..=4 => {
                self.v[self.tab] = MODES[i - 2];
                self.dirty = true;
                self.note = "Профиль выбран. Нажмите «Применить» для обеих вкладок.".into()
            }
            5 => {
                let path = std::env::current_exe()
                    .unwrap()
                    .with_file_name("profile.txt");
                match self.menu(&[
                    (1, "Сохранить обе вкладки".into()),
                    (2, "Загрузить мой профиль".into()),
                    (3, "Загрузить исходные настройки".into()),
                ]) {
                    1 => {
                        std::fs::write(
                            path,
                            self.v
                                .iter()
                                .flatten()
                                .map(|n| n.to_string())
                                .collect::<Vec<_>>()
                                .join(" "),
                        )
                        .map_err(|e| e.to_string())?;
                        self.note = "Профиль сохранён для сети и батареи".into();
                    }
                    2 => {
                        let txt = std::fs::read_to_string(path)
                            .map_err(|_| "Сначала сохраните профиль")?;
                        let v = txt
                            .split_whitespace()
                            .map(str::parse::<u32>)
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|_| "Неверный профиль")?;
                        if v.len() != 16
                            || v.iter()
                                .enumerate()
                                .any(|(i, &n)| n > [100, 100, 4400, 6, 100, 100, 100, 1][i % 8])
                            || v.chunks(8)
                                .any(|a| a[0] > a[1] || a[1] < 5 || a[5] > a[6] || a[6] < 5)
                        {
                            return Err("Проверьте профиль".into());
                        }
                        self.v[0].copy_from_slice(&v[..8]);
                        self.v[1].copy_from_slice(&v[8..]);
                        self.dirty = true;
                        self.note = "Профиль загружен. Нажмите «Применить»".into();
                    }
                    3 => {
                        self.v = values(self.plan.base)?;
                        self.dirty = true;
                        self.note = "Загружены исходные значения обеих вкладок".into()
                    }
                    _ => {}
                }
            }
            6 | 7 => self.tab = i - 6,
            8 => {
                ShowWindow(self.h, SW_HIDE);
                self.process_monitor.pause();
                self.tick = 0;
            }
            9 => {
                self.plan.reset()?;
                self.reload()?;
            }
            10 => {
                if self.dirty {
                    self.plan.apply(self.v, false)?;
                    self.reload()?
                }
            }
            11 => {
                ShowWindow(self.h, SW_RESTORE);
                SetForegroundWindow(self.h);
                self.refresh();
            }
            12 => {
                if !std::env::args().any(|a| a == "--preview") {
                    self.plan.reset()?;
                }
                self.tray(NIM_DELETE);
                PostQuitMessage(0);
            }
            20..=35 => {
                let j = (i - 20) / 2;
                let d = if i % 2 == 0 { -1 } else { 1 };
                let v = &mut self.v[self.tab];
                let lo = [0, v[0].max(5), 0, 0, 0, 0, v[5].max(5), 0][j];
                let hi = [v[1], 100, 4400, 6, 100, v[6], 100, 1][j];
                let step = [5, 5, 100, 1, 5, 5, 5, 1][j];
                let mut n = (v[j] as i32 + d * step).clamp(lo as i32, hi.max(lo) as i32) as u32;
                if j == 2 && n < 800 {
                    n = if d > 0 { 800 } else { 0 }
                }
                v[j] = n;
                self.dirty = true;
                self.note = [
                    "Минимум CPU в простое. Низкое значение экономит заряд.",
                    "Меньше лимит — ниже нагрев и возможная производительность.",
                    "Авто снимает ограничение по частоте. Шаг 100 МГц.",
                    "Ускорение процессора сверх базовой частоты.",
                    "0% — приоритет скорости, 100% — приоритет экономии.",
                    "100% отключает парковку ядер. Это может увеличить нагрев.",
                    "Ограничивает долю ядер, доступных без парковки.",
                    "Активное — сначала вентилятор, пассивное — снижение частоты.",
                ][j]
                    .into();
            }
            _ => {}
        }
        Ok(())
    }
    unsafe fn refresh(&mut self) {
        if let Ok(id) = active() {
            if id != self.plan.own.unwrap_or(self.plan.base) {
                self.auto_enabled = false;
                self.guard_opt_in = false;
                self.auto_before = None;
                self.auto_applied = None;
                self.profiles.reset();
                self.auto_reason = "Схема изменена вне QuietFan".into();
                let _ = self.plan.reset();
                let _ = self.reload();
            }
        }
        if BUSY.swap(true, Ordering::SeqCst) {
            return;
        }
        self.sample_started = Some(std::time::Instant::now());
        let h = self.h as usize;
        std::thread::spawn(move || unsafe {
            let mut value = (-1, -1);
            if CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() {
                match sensor::read() {
                    Ok(v) => value = v,
                    Err(e) => {
                        if std::env::args().any(|a| a == "--check") {
                            let _ = std::fs::write("sensor-error.txt", format!("{:?}", e));
                        }
                    }
                }
                CoUninitialize();
            }
            PostMessageW(h as HWND, WM_APP + 2, value.0 as usize, value.1 as isize);
            BUSY.store(false, Ordering::SeqCst);
        });
    }
}
unsafe extern "system" fn proc(h: HWND, msg: u32, w: usize, l: isize) -> isize {
    // Windows sends this even while creating the HWND, before Ui exists.
    if msg == WM_GETMINMAXINFO && l != 0 {
        let result = DefWindowProcW(h, msg, w, l);
        let info = &mut *(l as *mut MINMAXINFO);
        let dpi = GetDpiForWindow(h);
        let scale = f64::from(if dpi == 0 { GetDpiForSystem() } else { dpi }) / 96.0;
        let (width, height) = window_size(h, scale * 0.8);
        info.ptMinTrackSize = POINT {
            x: width,
            y: height,
        };
        return result;
    }
    let ptr = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut Ui;
    if ptr.is_null() {
        return DefWindowProcW(h, msg, w, l);
    }
    if msg == WM_ERASEBKGND {
        return 1;
    }
    if !matches!(
        msg,
        WM_LBUTTONDOWN
            | WM_MOUSEMOVE
            | WM_CAPTURECHANGED
            | WM_POWERBROADCAST
            | WM_PAINT
            | WM_TIMER
            | WM_LBUTTONUP
            | WM_CLOSE
            | WM_ENDSESSION
            | WM_SIZE
            | WM_KEYDOWN
    ) && msg != WM_APP + 1
        && msg != WM_APP + 2
        && msg != TASKBAR
    {
        return DefWindowProcW(h, msg, w, l);
    }
    SetWindowLongPtrW(h, GWLP_USERDATA, 0);
    let a = &mut *ptr;
    let mut action = 0;
    match msg {
        WM_PAINT => a.paint(),
        WM_POWERBROADCAST if matches!(w, 4 | 7 | 18) => {
            a.stop_fan("после сна");
            a.smart.reset();
            a.advice = None;
            a.sample_at = None;
            a.profiles.reset();
            a.power_guard.reset();
            a.process_monitor.pause();
            if let Err(e) = a.suspend_automation() {
                a.note = format!("Не удалось вернуть профиль: {}", e);
            }
        }
        WM_CAPTURECHANGED => a.drag = false,
        WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP if msg != WM_LBUTTONUP || a.drag => {
            let (x, y) = a.layout.logical(l as i16 as i32, (l >> 16) as i16 as i32);
            if msg == WM_LBUTTONDOWN && (34.0..=354.0).contains(&x) && (205.0..=244.0).contains(&y)
            {
                a.drag = true;
                SetCapture(h);
            }
            if a.drag {
                a.target =
                    2800 + 100 * (((x - 46.0) / 296.0 * 14.0).round().clamp(0.0, 14.0) as u16);
                if msg == WM_LBUTTONUP {
                    a.drag = false;
                    ReleaseCapture();
                    if let Some(ch) = a.guard.as_mut() {
                        if !a.fan_stopping {
                            let _ = fan::send(ch, a.target);
                        }
                    } else {
                        a.fan_msg = "Авто  ·  для запуска нажмите «Вручную»".into()
                    }
                }
                InvalidateRect(h, null(), 0);
            }
        }
        WM_TIMER if w == 2 => a.poll_guard(),
        WM_TIMER if w == 3 => {
            if a.pending.as_ref().is_some_and(|job| job.is_finished()) {
                KillTimer(h, 3);
                let result = a
                    .pending
                    .take()
                    .unwrap()
                    .join()
                    .unwrap_or_else(|_| Err("Ошибка сохранения".into()));
                if result.is_ok() {
                    SetWindowTextW(a.edit, wide("").as_ptr());
                }
                a.note = result.unwrap_or_else(|e| e);
                InvalidateRect(h, null(), 0);
            }
        }
        WM_TIMER if w == 5 => {
            if a.recovery.as_ref().is_some_and(|job| job.is_finished()) {
                KillTimer(h, 5);
                let ok = a.recovery.take().unwrap().join().unwrap_or(false);
                a.recovery_started = None;
                a.fan_fault = !ok;
                a.fan_msg = if ok {
                    "Авто · команда принята Huawei"
                } else {
                    "Авто не подтверждено"
                }
                .into();
                if !ok {
                    a.notify("QuietFan", "Команда Авто не подтверждена. Прекратите нагрузку и перезагрузите ноутбук.");
                }
                if a.exit_wait {
                    a.exit_wait = false;
                    action = 12;
                }
                InvalidateRect(h, null(), 0);
            } else if a
                .recovery_started
                .is_some_and(|t| t.elapsed() > std::time::Duration::from_secs(8))
            {
                a.recovery_started = None;
                a.fan_fault = true;
                a.fan_msg = "Huawei не отвечает · Авто не подтверждено".into();
                a.notify(
                    "QuietFan",
                    "Нет ответа от Huawei. Прекратите нагрузку и перезагрузите ноутбук.",
                );
                InvalidateRect(h, null(), 0);
            }
        }
        WM_TIMER if w == 4 => {
            KillTimer(h, 4);
            if let Some(before) = a.measure.take() {
                a.note = format!(
                    "Доступно ОЗУ до действия  {} МБ    →    сейчас  {} МБ",
                    before,
                    system::ram().0
                );
                InvalidateRect(h, null(), 0);
            }
        }
        WM_TIMER => {
            let cur = system::sample();
            let elapsed = cur.1.saturating_sub(a.prev.1);
            if elapsed > 0 {
                a.load = 100 - (100 * cur.0.saturating_sub(a.prev.0) / elapsed).min(100);
            }
            a.prev = cur;
            a.tick = a.tick.wrapping_add(1);
            a.feature_tick();
            if a.guard.is_some() || IsWindowVisible(h) != 0 || a.tick % 5 == 0 {
                a.refresh()
            }
        }
        WM_LBUTTONUP => {
            let p = POINT {
                x: l as i16 as i32,
                y: (l >> 16) as i16 as i32,
            };
            action = a
                .buttons
                .iter()
                .find(|(r, _)| PtInRect(r, p) != 0)
                .map(|p| p.1)
                .unwrap_or(0);
        }
        WM_CLOSE => action = 8,
        WM_KEYDOWN if w == 27 => action = 8,
        WM_SIZE if w == SIZE_MINIMIZED as usize => action = 8,
        WM_SIZE => a.relayout(),
        WM_ENDSESSION if w != 0 => action = 12,
        n if n == TASKBAR => a.tray(NIM_ADD),
        n if n == WM_APP + 1 => {
            if l == WM_LBUTTONUP as isize {
                action = 11
            } else if l == WM_RBUTTONUP as isize {
                action = a.menu(&[
                    (11, "Открыть QuietFan".into()),
                    (41, "Вентилятор • Авто".into()),
                    (62, "Очистить ОЗУ…".into()),
                    (50, "CPU • Тихий".into()),
                    (51, "CPU • Баланс".into()),
                    (52, "CPU • Игры".into()),
                    (9, "Вернуть схему Windows".into()),
                    (12, "Выйти и вернуть схему".into()),
                ])
            }
        }
        n if n == WM_APP + 2 => {
            a.data = (w as i32, l as i32);
            a.peak = a.peak.max(a.data.1);
            a.sample_at = a.sample_started.take();
            if a.sample_at
                .is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(8))
            {
                a.data = (-1, -1);
            }
            a.history.push(a.data.0, a.data.1);
            a.update_advice();
            if std::env::args().any(|a| a == "--check") && a.tick < 2 {
                let _ = std::fs::write("data.txt", format!("{:?}", a.data));
            }
            if a.data.0 >= 0 && IsWindowVisible(h) != 0 {
                a.hist.push_back(a.data.0);
                if a.hist.len() > 41 {
                    a.hist.pop_front();
                }
            }
            a.tray(NIM_MODIFY);
            if IsWindowVisible(h) != 0 {
                InvalidateRect(h, null(), 0);
            }
        }
        _ => {}
    }
    if msg == WM_TIMER && a.tick >= 4 && std::env::args().any(|v| v == "--preview") {
        action = 12;
    }
    if action > 0 {
        if let Err(e) = a.action(action) {
            a.note = e.clone();
            if IsWindowVisible(h) == 0 {
                MessageBoxW(
                    h,
                    wide(&e).as_ptr(),
                    wide("QuietFan").as_ptr(),
                    MB_ICONWARNING,
                );
            }
        }
        InvalidateRect(h, null(), 0);
    }
    SetWindowLongPtrW(h, GWLP_USERDATA, ptr as isize);
    0
}
static mut TASKBAR: u32 = 0;
unsafe fn run() -> Result<(), String> {
    let preview = std::env::args().any(|a| a == "--preview");
    let mutex = CreateMutexW(
        null(),
        0,
        wide(if preview {
            "Local\\QuietFan.Preview"
        } else {
            "Local\\QuietFan.MCLF"
        })
        .as_ptr(),
    );
    let class = wide(if preview {
        "QuietFan.Preview"
    } else {
        "QuietFan.Native"
    });
    if mutex.is_null() || GetLastError() == ERROR_ALREADY_EXISTS {
        let h = FindWindowW(class.as_ptr(), null());
        if !h.is_null() {
            PostMessageW(h, WM_APP + 1, 0, WM_LBUTTONUP as isize);
        }
        return Ok(());
    }
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
    let mut plan = Plan::current()?;
    if preview {
        plan.own = None;
        plan.base = active()?;
    } else {
        plan.reset()?;
    }
    let v = values(active()?)?;
    if std::env::args().any(|v| v == "--check") {
        let before = active()?;
        let mut guard = fan::start(3500, true)?;
        let _ = std::fs::write("guard.txt", format!("{:?}", guard.wait()));
        let mut result = format!("{:?} {:?}\n", list(), v);
        if std::env::args().any(|a| a == "--test-plans") {
            for m in MODES {
                result += &format!("{:?}\n", plan.apply([m, m], true));
            }
        }
        result += &format!("unchanged={}\n", active()? == before);
        let _ = std::fs::write("check.txt", result);
    }
    let instance = GetModuleHandleW(null());
    let path = std::env::current_exe().unwrap().with_file_name("fan.ico");
    let icon = LoadImageW(
        z(),
        wide(&path.to_string_lossy()).as_ptr(),
        IMAGE_ICON,
        64,
        64,
        LR_LOADFROMFILE,
    );
    TASKBAR = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
    let mut wc: WNDCLASSW = zeroed();
    wc.hInstance = instance;
    wc.hCursor = LoadCursorW(z(), IDC_ARROW);
    wc.hIcon = icon;
    wc.lpszClassName = class.as_ptr();
    wc.lpfnWndProc = Some(proc);
    RegisterClassW(&wc);
    let (width, height) = window_size(z(), f64::from(GetDpiForSystem().max(96)) / 96.0);
    let h = CreateWindowExW(
        0,
        class.as_ptr(),
        wide("QuietFan  •  Huawei").as_ptr(),
        WINDOW_STYLE,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        width,
        height,
        z(),
        z(),
        instance,
        null(),
    );
    if h.is_null() {
        return Err("Не удалось открыть окно".into());
    }
    let edit = CreateWindowExW(
        WS_EX_CLIENTEDGE,
        wide("EDIT").as_ptr(),
        wide("").as_ptr(),
        WS_CHILD | WS_TABSTOP | ES_AUTOHSCROLL as u32,
        0,
        0,
        1,
        1,
        h,
        z(),
        instance,
        null(),
    );
    if edit.is_null() {
        return Err("Не удалось создать поле имени".into());
    }
    SendMessageW(edit, 0xC5, 40, 0);
    SendMessageW(edit, 0x1501, 1, wide("Название схемы").as_ptr() as isize);
    let mut ui = Box::new(Ui {
        edit,
        edit_font: z(),
        edit_font_px: 0,
        tools: false,
        awake: false,
        load: 0,
        peak: 0,
        prev: system::sample(),
        measure: None,
        report: "Выберите приложение. Очистка без закрытия может дать временный эффект.".into(),
        pending: None,
        h,
        icon,
        layout: Layout::fit(DESIGN_W, DESIGN_H).unwrap(),
        plan,
        v,
        tab: 0,
        note: String::new(),
        data: (-1, -1),
        hist: VecDeque::new(),
        dirty: false,
        buttons: vec![],
        tick: 0,
        guard: None,
        target: 3500,
        drag: false,
        fan_msg: "Авто · штатное управление".into(),
        feature_page: 0,
        smart: Default::default(),
        smart_cfg: smart::Config {
            max_sample_age: std::time::Duration::from_secs(5),
            ..Default::default()
        },
        advice: None,
        sample_started: None,
        sample_at: None,
        history: Default::default(),
        process_monitor: Default::default(),
        chart_minutes: 5,
        profiles: Default::default(),
        auto_cfg: features::default_auto_config(),
        auto_enabled: false,
        guard_opt_in: false,
        power_guard: Default::default(),
        guard_state: automation::GuardState::Unknown,
        auto_before: None,
        auto_applied: None,
        auto_reason: "Выключено".into(),
        fan_stopping: false,
        stop_started: None,
        exit_wait: false,
        fan_fault: false,
        recovery: None,
        recovery_started: None,
    });
    ui.relayout();
    ui.reload()?;
    if let Some((a, s)) = settings::load(&ui.auto_cfg) {
        ui.auto_cfg = a;
        ui.smart_cfg = s;
    }
    if std::env::args().any(|a| a == "--tools") {
        ui.tool(60)?;
    }
    ui.tray(NIM_ADD);
    ui.refresh();
    SetWindowLongPtrW(h, GWLP_USERDATA, (&mut *ui) as *mut Ui as isize);
    SetTimer(h, 1, 3000, None);
    if !std::env::args().any(|v| v == "--tray") {
        ShowWindow(h, SW_SHOW);
    }
    let mut msg = zeroed();
    while GetMessageW(&mut msg, z(), 0, 0) > 0 {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    SetWindowLongPtrW(h, GWLP_USERDATA, 0);
    DestroyWindow(h);
    Ok(())
}
fn main() {
    let args: Vec<_> = std::env::args().collect();
    if args.iter().any(|a| a == "--guard" || a == "--probe") {
        std::process::exit(fan::guard(args.iter().any(|a| a == "--probe")))
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    unsafe {
        if let Err(e) = run() {
            MessageBoxW(
                z(),
                wide(&e).as_ptr(),
                wide("QuietFan").as_ptr(),
                MB_ICONWARNING,
            );
        }
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn width_only_resize_expands_cards_buttons_and_chart_without_gutters() {
        let base = Layout::fit(620, 772).unwrap();
        let wide = Layout::fit(1240, 772).unwrap();
        // CPU card and rightmost action button grow across the larger client.
        assert_eq!(
            (wide.x(22), wide.x(598), wide.x(DESIGN_W)),
            (44, 1196, 1240)
        );
        assert_eq!(wide.x(598) - wide.x(380), 2 * (base.x(598) - base.x(380)));
        assert_eq!(wide.x(568) - wide.x(38), 1060); // diagnostic chart
        assert_eq!((wide.y(723), wide.y(759)), (723, 759));
        assert_eq!((wide.px(16), wide.px(2)), (16, 2)); // font and stroke unchanged
    }
    #[test]
    fn tall_and_both_axis_resize_use_full_client() {
        let tall = Layout::fit(620, 1544).unwrap();
        assert_eq!(
            (tall.x(0), tall.y(0), tall.x(DESIGN_W), tall.y(DESIGN_H)),
            (0, 0, 620, 1544)
        );
        assert_eq!(tall.px(16), 16);
        let twice = Layout::fit(1240, 1544).unwrap();
        assert_eq!(
            (twice.px(16), twice.x(DESIGN_W), twice.y(DESIGN_H)),
            (32, 1240, 1544)
        );
    }
    #[test]
    fn square_assets_stay_square_at_responsive_anchors() {
        let base = Layout::fit(620, 772).unwrap();
        assert_eq!(base.square(39, 32, 34), (22, 15, 34));
        let wide = Layout::fit(1240, 772).unwrap();
        assert_eq!(wide.square(39, 32, 34), (61, 15, 34));
        assert_eq!(wide.square(342, 222, 19), (675, 213, 19));
        let tall = Layout::fit(620, 1544).unwrap();
        assert_eq!(tall.square(342, 222, 19), (333, 435, 19));
    }
    #[test]
    fn inverse_pointer_and_native_edit_use_same_transform() {
        let l = Layout::fit(1366, 800).unwrap();
        for (x, y) in [(46, 219), (342, 219), (38, 435), (383, 469)] {
            let p = l.logical(l.x(x), l.y(y));
            assert!((p.0 - f64::from(x)).abs() <= 0.5 / l.sx + 1e-8);
            assert!((p.1 - f64::from(y)).abs() <= 0.5 / l.sy + 1e-8);
        }
        assert_eq!(l.logical(0, 0), (0.0, 0.0));
        // A width-only resize still places the slider extremes and edit correctly.
        let wide = Layout::fit(1240, 772).unwrap();
        assert_eq!(wide.logical(92, 222), (46.0, 222.0));
        assert_eq!(wide.logical(684, 222), (342.0, 222.0));
        assert_eq!(wide.x(383) - wide.x(38), 690);
    }
    #[test]
    fn client_fit_never_exceeds_work_area_or_produces_zero() {
        for (width, height, scale) in [
            (620, 772, 1.0),
            (1366, 680, 1.25),
            (420, 300, 2.0),
            (1920, 1080, 1.5),
            (1, 1, 1.0),
        ] {
            let (w, h) = fit_client(width, height, scale);
            assert!(w > 0 && h > 0 && w <= width && h <= height);
        }
        assert!(Layout::fit(0, 20).is_none());
        assert!(Layout::fit(20, 0).is_none());
    }
}

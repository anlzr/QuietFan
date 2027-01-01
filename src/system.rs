use super::*;
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::{
    Diagnostics::ToolHelp::*, ProcessStatus::*, RemoteDesktop::ProcessIdToSessionId,
    SystemInformation::*, Threading::*,
};
pub unsafe fn ram() -> (u64, u64) {
    let mut m: MEMORYSTATUSEX = zeroed();
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    GlobalMemoryStatusEx(&mut m);
    (m.ullAvailPhys >> 20, m.ullTotalPhys >> 20)
}
pub unsafe fn disk() -> u64 {
    let mut n = 0;
    GetDiskFreeSpaceExW(wide("C:\\").as_ptr(), &mut n, z(), z());
    n >> 30
}
pub unsafe fn sample() -> (u64, u64) {
    let (mut i, mut k, mut u) = (zeroed(), zeroed(), zeroed());
    GetSystemTimes(&mut i, &mut k, &mut u);
    let ft = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) + t.dwLowDateTime as u64;
    (ft(i), ft(k) + ft(u))
}
pub unsafe fn uptime() -> u64 {
    GetTickCount64() / 60000
}
pub struct App {
    pub name: String,
    pub mb: u64,
    pub ids: Vec<u32>,
}
unsafe fn process(pid: u32, rights: u32) -> Option<(HANDLE, String)> {
    let (mut a, mut b) = (0, 0);
    if ProcessIdToSessionId(GetCurrentProcessId(), &mut a) == 0
        || ProcessIdToSessionId(pid, &mut b) == 0
        || a != b
    {
        return None;
    }
    let h = OpenProcess(PROCESS_QUERY_INFORMATION | rights, 0, pid);
    if h.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut len = 1024;
    if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) == 0 {
        CloseHandle(h);
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    let name = path.rsplit('\\').next().unwrap_or("").to_string();
    let low = path.to_lowercase();
    if low.starts_with(r"c:\windows\")
        || name.eq_ignore_ascii_case("QuietFan.exe")
        || name.eq_ignore_ascii_case("msedgewebview2.exe")
        || name.eq_ignore_ascii_case("steamwebhelper.exe")
        || name.eq_ignore_ascii_case("codex.exe")
        || name.eq_ignore_ascii_case("chatgpt.exe")
    {
        CloseHandle(h);
        return None;
    }
    Some((h, name))
}
pub unsafe fn apps() -> Vec<App> {
    let mut out: Vec<App> = vec![];
    let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if snap == INVALID_HANDLE_VALUE {
        return out;
    }
    let mut e: PROCESSENTRY32W = zeroed();
    e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut next = Process32FirstW(snap, &mut e);
    while next != 0 {
        let pid = e.th32ProcessID;
        if let Some((h, name)) = process(pid, PROCESS_VM_READ) {
            let mut m: PROCESS_MEMORY_COUNTERS = zeroed();
            if K32GetProcessMemoryInfo(h, &mut m, size_of::<PROCESS_MEMORY_COUNTERS>() as u32) != 0
            {
                let mb = (m.WorkingSetSize >> 20) as u64;
                if let Some(a) = out.iter_mut().find(|a| a.name == name) {
                    a.ids.push(pid);
                    a.mb += mb
                } else {
                    out.push(App {
                        name,
                        ids: vec![pid],
                        mb,
                    })
                }
            }
            CloseHandle(h);
        }
        next = Process32NextW(snap, &mut e);
    }
    CloseHandle(snap);
    out.sort_by_key(|a| std::cmp::Reverse(a.mb));
    out.truncate(18);
    out
}
unsafe extern "system" fn close_win(h: HWND, l: LPARAM) -> BOOL {
    let mut pid = 0;
    GetWindowThreadProcessId(h, &mut pid);
    if pid == l as u32 && IsWindowVisible(h) != 0 && GetWindow(h, GW_OWNER).is_null() {
        PostMessageW(h, WM_CLOSE, 0, 0);
    }
    1
}
pub unsafe fn clean(app: &App, mode: usize) -> usize {
    let mut n = 0;
    for &pid in &app.ids {
        if let Some((h, name)) = process(
            pid,
            match mode {
                2 => PROCESS_TERMINATE,
                1 => 0,
                _ => PROCESS_SET_QUOTA,
            },
        ) {
            if name == app.name {
                if mode == 2 {
                    if TerminateProcess(h, 1) != 0 {
                        n += 1
                    }
                } else if mode == 1 {
                    EnumWindows(Some(close_win), pid as isize);
                } else if K32EmptyWorkingSet(h) != 0 {
                    n += 1
                }
            }
            CloseHandle(h);
        }
    }
    n
}
pub unsafe fn own() {
    K32EmptyWorkingSet(GetCurrentProcess());
}
#[cfg(test)]
#[test]
fn memory_test() {
    unsafe {
        let before = ram();
        assert!(before.1 > 0);
        assert!(!apps().is_empty());
        own();
        assert!(ram().1 > 0);
    }
}

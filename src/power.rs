use std::ptr::{null, null_mut as z};
use windows_sys::{
    core::GUID as G,
    Win32::{Foundation::LocalFree, System::Power::*},
};
type R<T> = Result<T, String>;
pub type V = [u32; 8];
pub const MODES: [V; 3] = [
    [5, 65, 0, 0, 85, 10, 100, 1],
    [5, 90, 0, 3, 50, 25, 100, 1],
    [5, 100, 0, 2, 15, 100, 100, 1],
];
const GROUP: G = G::from_u128(0x54533251_82be_4824_96c1_47b60b740d00);
const KEYS: [u128; 8] = [
    0x893dee8e_2bef_41e0_89c6_b55d0929964c,
    0xbc5038f7_23e0_4960_96da_33abaf5935ec,
    0x75b0ae3f_bce0_45a7_8c89_c9611c25e100,
    0xbe337238_0d82_4146_a960_4f3749d470c7,
    0x36687f9e_e3a5_4dbf_b1dc_15eb381c6863,
    0x0cc5b647_c1df_4637_891a_dec35c318583,
    0xea062031_0e34_4ff1_9b6d_eb1059334028,
    0x94d3a615_a899_4ac5_ae2b_e4d8f634367f,
];
fn ok(n: u32) -> R<()> {
    if n == 0 {
        Ok(())
    } else {
        Err(format!("Ошибка Windows {}", n))
    }
}
fn num(g: G) -> u128 {
    (g.data1 as u128) << 96
        | (g.data2 as u128) << 80
        | (g.data3 as u128) << 64
        | u64::from_be_bytes(g.data4) as u128
}
unsafe fn take(p: *mut G) -> u128 {
    let v = num(*p);
    LocalFree(p.cast());
    v
}
pub unsafe fn active() -> R<u128> {
    let mut p = z();
    ok(PowerGetActiveScheme(z(), &mut p))?;
    Ok(take(p))
}
pub unsafe fn name(id: u128) -> String {
    let mut b = [0u16; 256];
    let mut len = 512;
    if PowerReadFriendlyName(
        z(),
        &G::from_u128(id),
        null(),
        null(),
        b.as_mut_ptr().cast(),
        &mut len,
    ) != 0
    {
        return String::new();
    }
    String::from_utf16_lossy(&b[..b.iter().position(|v| *v == 0).unwrap_or(256)])
}
pub unsafe fn list() -> Vec<(u128, String)> {
    let mut a = vec![];
    for i in 0..128 {
        let mut b = G::from_u128(0);
        let mut len = 16;
        if PowerEnumerate(
            z(),
            null(),
            null(),
            ACCESS_SCHEME,
            i,
            (&mut b as *mut G).cast(),
            &mut len,
        ) != 0
        {
            break;
        }
        let id = num(b);
        let s = name(id);
        if !s.starts_with("QuietFan / ") {
            a.push((id, s))
        }
    }
    use windows_sys::Win32::System::Registry::*;
    let mut key = z();
    let path = super::wide(r"SYSTEM\CurrentControlSet\Control\Power\User\PowerSchemes");
    if RegOpenKeyExW(
        HKEY_LOCAL_MACHINE,
        path.as_ptr(),
        0,
        KEY_ENUMERATE_SUB_KEYS,
        &mut key,
    ) == 0
    {
        for i in 0..4096 {
            let mut b = [0u16; 128];
            let mut len = 128;
            if RegEnumKeyExW(key, i, b.as_mut_ptr(), &mut len, z(), z(), z(), z()) != 0 {
                break;
            }
            if let Ok(id) = u128::from_str_radix(
                &String::from_utf16_lossy(&b[..len as usize]).replace("-", ""),
                16,
            ) {
                if a.iter().any(|x| x.0 == id) {
                    continue;
                }
                let title = name(id);
                if title.starts_with("QuietFan • ") {
                    a.push((id, title))
                }
            }
        }
        RegCloseKey(key);
    }
    a
}
unsafe fn get(id: u128, ac: bool, k: u128) -> R<u32> {
    let mut v = 0;
    let f = if ac {
        PowerReadACValueIndex
    } else {
        PowerReadDCValueIndex
    };
    ok(f(z(), &G::from_u128(id), &GROUP, &G::from_u128(k), &mut v))?;
    Ok(v)
}
pub unsafe fn values(id: u128) -> R<[V; 2]> {
    let mut a = [[0; 8]; 2];
    for j in 0..2 {
        for (i, k) in KEYS.iter().enumerate() {
            a[j][i] = get(id, j == 0, *k)?
        }
    }
    Ok(a)
}
pub unsafe fn select(id: u128) -> R<()> {
    ok(PowerSetActiveScheme(z(), &G::from_u128(id)))?;
    if active()? != id {
        return Err("Windows не переключила схему".into());
    }
    Ok(())
}
pub struct Plan {
    pub base: u128,
    pub own: Option<u128>,
}
impl Plan {
    pub unsafe fn current() -> R<Self> {
        let id = active()?;
        if let Some(base) = name(id)
            .strip_prefix("QuietFan / ")
            .and_then(|s| u128::from_str_radix(s, 16).ok())
        {
            if base != id && !name(base).is_empty() {
                return Ok(Self {
                    base,
                    own: Some(id),
                });
            }
        }
        Ok(Self {
            base: id,
            own: None,
        })
    }
    pub unsafe fn reset(&mut self) -> R<()> {
        if let Some(id) = self.own {
            if active()? == id {
                select(self.base)?
            }
            if name(id) == format!("QuietFan / {:032x}", self.base) && active()? != id {
                ok(PowerDeleteScheme(z(), &G::from_u128(id)))?
            }
            self.own = None;
        }
        Ok(())
    }
    pub unsafe fn apply(&mut self, vals: [V; 2], test: bool) -> R<()> {
        let before = active()?;
        if before != self.own.unwrap_or(self.base) {
            return Err("Схема изменилась. Выберите её заново".into());
        }
        let id = self.copy_with(
            vals,
            &format!("QuietFan / {:032x}", self.base),
            !test,
            before,
        )?;
        if test {
            return ok(PowerDeleteScheme(z(), &G::from_u128(id)));
        }
        let old = self.own.replace(id);
        if let Some(old) = old {
            if name(old) == format!("QuietFan / {:032x}", self.base) && active()? != old {
                ok(PowerDeleteScheme(z(), &G::from_u128(old)))?
            }
        }
        Ok(())
    }

    pub unsafe fn create(&self, vals: [V; 2], label: &str) -> R<u128> {
        let label = label.trim();
        if label.is_empty()
            || label.encode_utf16().count() > 40
            || label.to_lowercase().starts_with("quietfan /")
            || label.chars().any(|c| c.is_control() || c == '&')
        {
            return Err("Введите название до 40 символов без знака &".into());
        }
        let label = &format!("QuietFan • {}", label);
        if list()
            .iter()
            .any(|(_, s)| s.to_lowercase() == label.to_lowercase())
        {
            return Err("Это название уже занято".into());
        }
        self.copy_with(vals, label, false, active()?)
    }
    unsafe fn copy_with(&self, vals: [V; 2], label: &str, activate: bool, before: u128) -> R<u128> {
        let mut p = z();
        ok(PowerDuplicateScheme(z(), &G::from_u128(self.base), &mut p))?;
        let id = take(p);
        let g = G::from_u128(id);
        let result = (|| -> R<()> {
            let title = super::wide(label);
            ok(PowerWriteFriendlyName(
                z(),
                &g,
                null(),
                null(),
                title.as_ptr().cast(),
                (title.len() * 2) as u32,
            ))?;
            for (j, a) in vals.iter().enumerate() {
                if a[0] > a[1] || a[5] > a[6] {
                    return Err("Минимум выше максимума".into());
                }
                let f = if j == 0 {
                    PowerWriteACValueIndex
                } else {
                    PowerWriteDCValueIndex
                };
                for (i, &k) in KEYS.iter().enumerate() {
                    for n in 0..=if i == 3 || i == 7 { 0 } else { 1 } {
                        if get(id, j == 0, k + n)? == a[i] {
                            continue;
                        }
                        ok(f(z(), &g, &GROUP, &G::from_u128(k + n), a[i]))?;
                        if get(id, j == 0, k + n)? != a[i] {
                            return Err(format!("Не принят параметр {}", i + 1));
                        }
                    }
                }
            }
            if name(id) != label {
                return Err("Windows не сохранила название".into());
            }
            if activate {
                if active()? != before {
                    return Err("Схема изменилась".into());
                }
                select(id)?
            }
            Ok(())
        })();
        if result.is_err() {
            if active()? != id {
                ok(PowerDeleteScheme(z(), &g))?
            }
            result?;
        }

        Ok(id)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        unsafe {
            let before = active().unwrap();
            let plan = Plan::current().unwrap();
            let title = format!("Тест QuietFan {}", std::process::id());
            let vals = [MODES[2], MODES[0]];
            let id = plan.create(vals, &title).unwrap();
            let result = values(id);
            println!("{} {:?} {:?}", id, title, list());
            std::thread::sleep(std::time::Duration::from_secs(2));
            println!("second {:?}", list());
            let saved = list().contains(&(id, format!("QuietFan • {}", title)));
            let duplicate = saved && plan.create(vals, &title).is_err();
            assert_eq!(active().unwrap(), before);
            assert_eq!(PowerDeleteScheme(z(), &G::from_u128(id)), 0);
            assert_eq!(result.unwrap(), vals);
            assert!(saved && duplicate);
        }
    }
}
#[cfg(test)]
#[test]
fn same_settings_activation() {
    unsafe {
        let before = active().unwrap();
        let plan = Plan::current().unwrap();
        let title = format!("Проверка {}", std::process::id());
        let id = plan.create(values(before).unwrap(), &title).unwrap();
        let selected = select(id);
        if active().unwrap() == id {
            select(before).unwrap();
        }
        assert_eq!(active().unwrap(), before);
        assert_eq!(PowerDeleteScheme(z(), &G::from_u128(id)), 0);
        assert_eq!(selected, Ok(()));
    }
}
pub unsafe fn remove_custom(id: u128, base: u128, title: &str) -> Result<(), String> {
    if !title.starts_with("QuietFan • ") || name(id) != title || active()? == id || base == id {
        return Err("Сначала переключитесь на другую схему".into());
    }
    ok(PowerDeleteScheme(z(), &G::from_u128(id)))
}

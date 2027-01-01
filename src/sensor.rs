use windows::{
    core::*,
    Win32::System::{Com::*, Variant::*, Wmi::*},
};
unsafe fn query(cmd: u8, rpm: u16) -> Result<[u8; 256]> {
    let loc: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
    let e = BSTR::new();
    let s = loc.ConnectServer(&BSTR::from("ROOT\\WMI"), &e, &e, &e, 0, &e, None)?;
    CoSetProxyBlanket(
        &s,
        10,
        0,
        PCWSTR::null(),
        RPC_C_AUTHN_LEVEL_CALL,
        RPC_C_IMP_LEVEL_IMPERSONATE,
        None,
        EOAC_NONE,
    )?;
    let mut cls = None;
    s.GetObject(
        &BSTR::from("OemWMIMethod"),
        WBEM_FLAG_RETURN_WBEM_COMPLETE,
        None,
        Some(&mut cls),
        None,
    )?;
    let mut input = None;
    cls.ok_or_else(Error::from_win32)?.GetMethod(
        w!("OemWMIfun"),
        0,
        &mut input,
        std::ptr::null_mut(),
    )?;
    let input = input.ok_or_else(Error::from_win32)?.SpawnInstance(0)?;

    let mut b = [0u8; 64];
    b[0] = 2;
    b[1] = cmd;
    if cmd == 17 && rpm != 0 {
        b[3] = 1;
        b[4..6].copy_from_slice(&rpm.to_le_bytes());
    }
    let v = InitVariantFromBuffer(b.as_ptr().cast(), 64)?;
    input.Put(w!("u8Input"), 0, &v, 0)?;
    let mut out = None;
    s.ExecMethod(
        &BSTR::from(r#"OemWMIMethod.InstanceName="ACPI\\PNP0C14\\HWMI_0""#),
        &BSTR::from("OemWMIfun"),
        WBEM_FLAG_RETURN_WBEM_COMPLETE,
        None,
        &input,
        Some(&mut out),
        None,
    )?;
    let mut v = VARIANT::default();
    out.ok_or_else(Error::from_win32)?
        .Get(w!("u8Output"), 0, &mut v, None, None)?;
    let mut data = [0u8; 256];
    VariantToBuffer(&v, data.as_mut_ptr().cast(), 256)?;
    Ok(data)
}
pub unsafe fn read() -> Result<(i32, i32)> {
    let f = query(8, 0)?;
    let t = query(2, 0)?;
    let rpm = u16::from_le_bytes([f[1], f[2]]) as i32;
    Ok((
        if f[0] == 0 && rpm <= 12000 { rpm } else { -1 },
        if t[0] == 0 && (1..=115).contains(&t[2]) {
            t[2] as i32
        } else {
            -1
        },
    ))
}
pub fn compatible() -> bool {
    use windows_sys::Win32::System::Registry::*;
    unsafe {
        let check = |key: &str, val: &str| {
            let mut data = [0u16; 80];
            let mut len = 160;
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                super::wide(r"HARDWARE\DESCRIPTION\System\BIOS").as_ptr(),
                super::wide(key).as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                data.as_mut_ptr().cast(),
                &mut len,
            ) == 0
                && data.starts_with(&super::wide(val))
        };
        check("SystemProductName", "MCLF-XX")
            && check("BIOSVersion", "1.13")
            && check("BaseBoardProduct", "MCLF-XX-PCB")
    }
}
pub fn set(rpm: u16) -> bool {
    if !compatible() || (rpm != 0 && (!(2800..=4200).contains(&rpm) || rpm % 100 != 0)) {
        return false;
    }
    unsafe { matches!(query(17,rpm),Ok(x) if x[0]==0) }
}

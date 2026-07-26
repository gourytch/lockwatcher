use windows::core::GUID;
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HLOCAL, LocalFree};
use windows::Win32::System::Power::{
    PowerDuplicateScheme, PowerEnumerate, PowerReadFriendlyName, PowerSetActiveScheme,
    PowerWriteACValueIndex, PowerWriteDCValueIndex, PowerWriteFriendlyName, ACCESS_SCHEME,
};

#[derive(Debug, Clone)]
pub struct PowerScheme {
    pub guid: GUID,
    pub name: String,
}

/// Well-known power-setting GUIDs (Microsoft's published "Power Setting GUIDs" reference) needed
/// to build a low-power scheme — not part of any Win32 metadata the `windows` crate generates
/// bindings for, so declared by hand. Cross-checked against a live system with
/// `powercfg /q SCHEME_BALANCED SUB_PROCESSOR PROCTHROTTLEMAX` (and the SUB_VIDEO/VIDEOIDLE
/// equivalent) rather than trusted from memory alone.
mod setting_guids {
    use windows::core::GUID;

    /// "Processor power management" subgroup (`SUB_PROCESSOR`).
    pub const SUB_PROCESSOR: GUID =
        GUID::from_values(0x54533251, 0x82be, 0x4824, [0x96, 0xc1, 0x47, 0xb6, 0x0b, 0x74, 0x0d, 0x00]);
    /// "Maximum processor state", a percentage 0-100 (`PROCTHROTTLEMAX`).
    pub const PROCTHROTTLEMAX: GUID =
        GUID::from_values(0xbc5038f7, 0x23e0, 0x4960, [0x96, 0xda, 0x33, 0xab, 0xaf, 0x59, 0x35, 0xec]);
    /// "Display" subgroup (`SUB_VIDEO`).
    pub const SUB_VIDEO: GUID =
        GUID::from_values(0x7516b95f, 0xf776, 0x4464, [0x8c, 0x53, 0x06, 0x16, 0x7f, 0x40, 0xcc, 0x99]);
    /// "Turn off display after", in seconds (`VIDEOIDLE`).
    pub const VIDEOIDLE: GUID =
        GUID::from_values(0x3c0bc021, 0xc8a8, 0x4e07, [0xa9, 0x73, 0x6b, 0x14, 0xcb, 0xcb, 0x2b, 0x7e]);
}

pub fn enumerate_schemes() -> anyhow::Result<Vec<PowerScheme>> {
    let mut schemes = Vec::new();
    let mut index: u32 = 0;

    loop {
        let mut guid = GUID::zeroed();
        let mut buffer_size: u32 = std::mem::size_of::<GUID>() as u32;

        let status = unsafe {
            PowerEnumerate(
                None,
                None,
                None,
                ACCESS_SCHEME,
                index,
                Some(&mut guid as *mut GUID as *mut u8),
                &mut buffer_size,
            )
        };

        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        if status != ERROR_SUCCESS {
            anyhow::bail!("PowerEnumerate failed with status {}", status.0);
        }

        let name = read_friendly_name(&guid)?;
        schemes.push(PowerScheme { guid, name });
        index += 1;
    }

    Ok(schemes)
}

fn read_friendly_name(scheme_guid: &GUID) -> anyhow::Result<String> {
    let mut buffer_size: u32 = 0;
    unsafe {
        let _ = PowerReadFriendlyName(None, Some(scheme_guid), None, None, None, &mut buffer_size);
    }
    if buffer_size == 0 {
        anyhow::bail!("PowerReadFriendlyName returned an empty size");
    }

    let mut buffer = vec![0u8; buffer_size as usize];
    let status = unsafe {
        PowerReadFriendlyName(
            None,
            Some(scheme_guid),
            None,
            None,
            Some(buffer.as_mut_ptr()),
            &mut buffer_size,
        )
    };
    if status != ERROR_SUCCESS {
        anyhow::bail!("PowerReadFriendlyName failed with status {}", status.0);
    }

    let (prefix, wide, _) = unsafe { buffer.align_to::<u16>() };
    anyhow::ensure!(prefix.is_empty(), "misaligned friendly-name buffer");
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    Ok(String::from_utf16_lossy(&wide[..end]))
}

pub fn set_active_scheme(guid: &GUID) -> anyhow::Result<()> {
    let status = unsafe { PowerSetActiveScheme(None, Some(guid)) };
    if status != ERROR_SUCCESS {
        anyhow::bail!("PowerSetActiveScheme failed with status {}", status.0);
    }
    Ok(())
}

pub fn find_scheme_by_name(schemes: &[PowerScheme], needle: &str) -> Option<PowerScheme> {
    schemes
        .iter()
        .find(|s| s.name.to_lowercase().contains(&needle.to_lowercase()))
        .cloned()
}

pub fn find_scheme_by_guid(schemes: &[PowerScheme], guid: &GUID) -> Option<PowerScheme> {
    schemes.iter().find(|s| s.guid == *guid).cloned()
}

pub fn guid_to_string(guid: &GUID) -> String {
    format!("{:032X}", guid.to_u128())
}

pub fn guid_from_string(s: &str) -> anyhow::Result<GUID> {
    let value = u128::from_str_radix(s, 16)?;
    Ok(GUID::from_u128(value))
}

/// Duplicates an existing scheme, returning the new scheme's freshly-allocated GUID. The
/// duplicate starts out with identical settings/name to `source`; callers rename and adjust
/// individual settings afterward (see `create_derived_scheme`).
fn duplicate_scheme(source: &GUID) -> anyhow::Result<GUID> {
    let mut dest: *mut GUID = std::ptr::null_mut();
    let status = unsafe { PowerDuplicateScheme(None, source, &mut dest) };
    if status != ERROR_SUCCESS {
        anyhow::bail!("PowerDuplicateScheme failed with status {}", status.0);
    }
    anyhow::ensure!(!dest.is_null(), "PowerDuplicateScheme returned a null GUID");
    let guid = unsafe { *dest };
    // PowerDuplicateScheme allocates the output GUID itself; the caller is documented to free it
    // with LocalFree.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(dest as *mut core::ffi::c_void)));
    }
    Ok(guid)
}

fn set_friendly_name(guid: &GUID, name: &str) -> anyhow::Result<()> {
    let mut wide: Vec<u16> = name.encode_utf16().collect();
    wide.push(0); // matches how PowerReadFriendlyName's own buffers come back NUL-terminated
    let bytes =
        unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    let status = unsafe { PowerWriteFriendlyName(None, guid, None, None, bytes) };
    if status != ERROR_SUCCESS {
        anyhow::bail!("PowerWriteFriendlyName failed with status {}", status.0);
    }
    Ok(())
}

/// Writes the same value to both the AC and DC (battery) side of a setting — `PowerWriteACValueIndex`
/// returns a typed `WIN32_ERROR`, but the `windows` crate's binding for `PowerWriteDCValueIndex`
/// types its return as a raw `u32` instead (an asymmetry in the crate's generated bindings, not a
/// different underlying API — both are `ERROR_SUCCESS`/0 on success).
fn write_ac_dc_value_index(
    scheme: &GUID,
    subgroup: &GUID,
    setting: &GUID,
    value: u32,
    what: &str,
) -> anyhow::Result<()> {
    let ac = unsafe { PowerWriteACValueIndex(None, scheme, Some(subgroup), Some(setting), value) };
    if ac != ERROR_SUCCESS {
        anyhow::bail!("PowerWriteACValueIndex ({what}) failed with status {}", ac.0);
    }
    let dc = unsafe { PowerWriteDCValueIndex(None, scheme, Some(subgroup), Some(setting), value) };
    if dc != ERROR_SUCCESS.0 {
        anyhow::bail!("PowerWriteDCValueIndex ({what}) failed with status {dc}");
    }
    Ok(())
}

/// Duplicates `source` into a new scheme named `name`, with its maximum processor state capped to
/// `max_cpu_percent` and its "turn off display after" timeout set to `monitor_timeout_secs` (both
/// AC and DC) — used to synthesize a real Locked profile on a machine that only has one power
/// scheme installed (see `IpcRequest::EnsureLockedProfile`).
pub fn create_derived_scheme(
    source: &GUID,
    name: &str,
    max_cpu_percent: u32,
    monitor_timeout_secs: u32,
) -> anyhow::Result<PowerScheme> {
    let guid = duplicate_scheme(source)?;
    set_friendly_name(&guid, name)?;
    write_ac_dc_value_index(
        &guid,
        &setting_guids::SUB_PROCESSOR,
        &setting_guids::PROCTHROTTLEMAX,
        max_cpu_percent.min(100),
        "maximum processor state",
    )?;
    write_ac_dc_value_index(
        &guid,
        &setting_guids::SUB_VIDEO,
        &setting_guids::VIDEOIDLE,
        monitor_timeout_secs,
        "turn off display after",
    )?;
    Ok(PowerScheme {
        guid,
        name: name.to_string(),
    })
}

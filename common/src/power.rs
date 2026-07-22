use windows::core::GUID;
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::System::Power::{
    PowerEnumerate, PowerReadFriendlyName, PowerSetActiveScheme, ACCESS_SCHEME,
};

#[derive(Debug, Clone)]
pub struct PowerScheme {
    pub guid: GUID,
    pub name: String,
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

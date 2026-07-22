use windows::core::HSTRING;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

/// Runs `auditpol /set /subcategory:"Other Logon/Logoff Events" /success:enable /failure:enable`
/// elevated (a real UAC prompt is expected and intentional — this is a machine-wide policy
/// change, the same elevation the original PowerShell script always required on every launch).
/// Blocks until the elevated process exits.
pub fn enable_audit_policy_elevated() -> anyhow::Result<()> {
    let verb = HSTRING::from("runas");
    let file = HSTRING::from("auditpol");
    let params = HSTRING::from(
        r#"/set /subcategory:"Other Logon/Logoff Events" /success:enable /failure:enable"#,
    );

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: windows::core::PCWSTR(verb.as_ptr()),
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        lpParameters: windows::core::PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    unsafe {
        ShellExecuteExW(&mut info)?;
        if !info.hProcess.is_invalid() {
            WaitForSingleObject(info.hProcess, INFINITE);
            let _ = CloseHandle(info.hProcess);
        }
    }

    Ok(())
}

use windows::core::GUID;
use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
use windows::Win32::Security::Authentication::Identity::{
    AuditFree, AuditQuerySystemPolicy, AUDIT_POLICY_INFORMATION, POLICY_AUDIT_EVENT_FAILURE,
    POLICY_AUDIT_EVENT_SUCCESS,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    SE_SECURITY_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Querying (or setting) the system audit policy requires `SeSecurityPrivilege` to be enabled in
/// the calling process's token, not merely present — LocalSystem's token has the privilege but it
/// is not enabled by default. Best-effort: if this fails (e.g. an unprivileged user account that
/// doesn't hold the privilege at all), the subsequent `AuditQuerySystemPolicy` call fails with its
/// own clear error instead.
fn enable_security_privilege() -> anyhow::Result<()> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token)?;

        let mut luid = LUID::default();
        let result = LookupPrivilegeValueW(None, SE_SECURITY_NAME, &mut luid);
        if let Err(e) = result {
            let _ = CloseHandle(token);
            return Err(e.into());
        }

        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };

        let result = AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None);
        let _ = CloseHandle(token);
        result?;
    }
    Ok(())
}

/// GUID of the "Other Logon/Logoff Events" audit subcategory (Ntsecapi.h `Audit_Logon_Others`,
/// 0cce921c-69ae-11d9-bed3-505054503030) — the audit policy that must be enabled for Windows to
/// emit Security-log events 4800-4803 at all. Cross-checked against Microsoft's own
/// Ntsecapi.h constants reference (learn.microsoft.com/windows/win32/secauthz/auditing-constants)
/// and an independent third-party subcategory GUID list; both agree.
const OTHER_LOGON_LOGOFF_SUBCATEGORY: GUID = GUID::from_values(
    0x0CCE_921C,
    0x69AE,
    0x11D9,
    [0xBE, 0xD3, 0x50, 0x50, 0x54, 0x50, 0x30, 0x30],
);

/// Queries the machine-wide (not per-user) audit policy for the "Other Logon/Logoff Events"
/// subcategory. Read-only, does not require elevation.
pub fn is_other_logon_logoff_auditing_enabled() -> anyhow::Result<bool> {
    let _ = enable_security_privilege();

    let guids = [OTHER_LOGON_LOGOFF_SUBCATEGORY];
    let mut ptr: *mut AUDIT_POLICY_INFORMATION = std::ptr::null_mut();

    let ok = unsafe { AuditQuerySystemPolicy(&guids, &mut ptr) };
    if !ok {
        anyhow::bail!(
            "AuditQuerySystemPolicy failed: {}",
            std::io::Error::last_os_error()
        );
    }
    anyhow::ensure!(!ptr.is_null(), "AuditQuerySystemPolicy returned a null buffer");

    let info = unsafe { &*ptr };
    let mask = (POLICY_AUDIT_EVENT_SUCCESS | POLICY_AUDIT_EVENT_FAILURE) as u32;
    let enabled = info.AuditingInformation & mask != 0;

    unsafe { AuditFree(ptr as *const _) };
    Ok(enabled)
}

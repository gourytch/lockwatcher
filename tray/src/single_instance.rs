use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;

pub struct SingleInstanceGuard {
    handle: HANDLE,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Returns `Ok(Some(guard))` if this is the only running instance, `Ok(None)` if another
/// instance already holds the lock.
pub fn acquire() -> anyhow::Result<Option<SingleInstanceGuard>> {
    let name = HSTRING::from("Global\\LockWatcherTraySingleInstance");
    let handle = unsafe { CreateMutexW(None, true, &name)? };

    if unsafe { windows::Win32::Foundation::GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Ok(None);
    }

    Ok(Some(SingleInstanceGuard { handle }))
}

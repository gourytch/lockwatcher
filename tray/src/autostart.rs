use winreg::enums::*;
use winreg::RegKey;

const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "LockWatcherTray";

fn run_key() -> anyhow::Result<RegKey> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    Ok(hkcu.open_subkey_with_flags(RUN_KEY_PATH, KEY_READ | KEY_WRITE)?)
}

pub fn is_enabled() -> bool {
    match run_key() {
        Ok(key) => key.get_value::<String, _>(VALUE_NAME).is_ok(),
        Err(_) => false,
    }
}

pub fn enable() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let command = format!("\"{}\"", exe.display());
    run_key()?.set_value(VALUE_NAME, &command)?;
    Ok(())
}

pub fn disable() -> anyhow::Result<()> {
    let key = run_key()?;
    match key.delete_value(VALUE_NAME) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

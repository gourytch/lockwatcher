use std::ffi::OsString;

use windows_service::service::{
    ServiceAccess, ServiceErrorControl, ServiceInfo, ServiceStartType, ServiceType,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

const SERVICE_NAME: &str = "LockWatcher";
const DISPLAY_NAME: &str = "LockWatcher";

pub fn install() -> anyhow::Result<()> {
    let manager_access = ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE;
    let manager = ServiceManager::local_computer(None::<&str>, manager_access)?;

    let executable_path = std::env::current_exe()?;

    let service_info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from(DISPLAY_NAME),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path,
        launch_arguments: vec![],
        dependencies: vec![],
        account_name: None,
        account_password: None,
    };

    let service = manager.create_service(&service_info, ServiceAccess::CHANGE_CONFIG)?;
    service.set_description(
        "Watches for workstation lock/unlock and screen-saver events and switches the active \
         Windows power plan accordingly.",
    )?;

    println!("Service '{SERVICE_NAME}' installed (start type: Automatic).");
    Ok(())
}

pub fn uninstall() -> anyhow::Result<()> {
    let manager_access = ServiceManagerAccess::CONNECT;
    let manager = ServiceManager::local_computer(None::<&str>, manager_access)?;

    let service_access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE;
    let service = manager.open_service(SERVICE_NAME, service_access)?;

    if let Ok(status) = service.query_status() {
        if status.current_state != windows_service::service::ServiceState::Stopped {
            let _ = service.stop();
        }
    }

    service.delete()?;
    println!("Service '{SERVICE_NAME}' removed.");
    Ok(())
}

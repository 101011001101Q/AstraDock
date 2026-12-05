//! Production configuration and instance identity shared with the original AstraDock.

use std::ffi::OsString;
use std::path::PathBuf;

use super::{activation::Activation, instance};

pub const CONFIG_IDENTIFIER: &str = "local.we-dock.poc";
pub const SETTINGS_TITLE: &str = "AstraDock 设置";

/// Use the same roaming configuration as 1.12.2. The shared session mutex below
/// prevents two application versions writing to this directory concurrently.
pub fn config_dir() -> Result<PathBuf, String> {
    roaming_config_dir(std::env::var_os("APPDATA"))
}

fn roaming_config_dir(appdata: Option<OsString>) -> Result<PathBuf, String> {
    appdata
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join(CONFIG_IDENTIFIER))
        .ok_or_else(|| "Windows 用户配置目录不可用（APPDATA）".into())
}

pub enum InstanceClaim {
    Run(instance::InstanceGuard),
    Activated,
    OtherVersionRunning,
}

pub fn claim_instance() -> Result<InstanceClaim, String> {
    match instance::acquire(instance::LEGACY_PRODUCT_KEY) {
        instance::Acquire::Acquired(guard) => Ok(InstanceClaim::Run(guard)),
        instance::Acquire::AlreadyRunning => {
            for attempt in 0..=3 {
                if Activation::notify_existing() {
                    return Ok(InstanceClaim::Activated);
                }
                if attempt < 3 {
                    std::thread::sleep(std::time::Duration::from_millis(40));
                }
            }
            Ok(InstanceClaim::OtherVersionRunning)
        }
        instance::Acquire::Failed(code) => {
            Err(format!("无法保护 AstraDock 配置（单实例锁，Win32 {code}）"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_location_matches_the_legacy_app_identifier() {
        assert_eq!(
            roaming_config_dir(Some(r"C:\Users\Example\AppData\Roaming".into())).unwrap(),
            PathBuf::from(r"C:\Users\Example\AppData\Roaming\local.we-dock.poc"),
        );
        assert!(roaming_config_dir(None).is_err());
        assert!(roaming_config_dir(Some("relative".into())).is_err());
    }
}

//! 对应 assets/icons.rc。两个加载接口都返回由调用方释放的图标。
use std::ptr::{null, null_mut};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{LoadIconMetric, LoadIconWithScaleDown, LIM_SMALL};
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

const ACTIVE: usize = 1;
const PAUSED: usize = 2;

pub struct AppIcon(HICON);

impl AppIcon {
    pub fn tray(recording: bool) -> Result<Self, String> {
        let resource = if recording { ACTIVE } else { PAUSED };
        let mut icon = null_mut();
        let status = unsafe {
            LoadIconMetric(
                GetModuleHandleW(null()),
                resource as *const u16,
                LIM_SMALL,
                &mut icon,
            )
        };
        if status < 0 || icon.is_null() {
            return Err(format!("无法加载托盘图标：{status:#x}"));
        }
        Ok(Self(icon))
    }

    pub fn logo(size: i32) -> Result<Self, String> {
        let mut icon = null_mut();
        let status = unsafe {
            LoadIconWithScaleDown(
                GetModuleHandleW(null()),
                ACTIVE as *const u16,
                size,
                size,
                &mut icon,
            )
        };
        if status < 0 || icon.is_null() {
            return Err(format!("无法加载面板图标：{status:#x}"));
        }
        Ok(Self(icon))
    }

    pub fn handle(&self) -> HICON {
        self.0
    }
}

impl Drop for AppIcon {
    fn drop(&mut self) {
        unsafe { DestroyIcon(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executable_supplies_both_tray_states_and_scaled_panel_icons() {
        let recording = AppIcon::tray(true).unwrap();
        let paused = AppIcon::tray(false).unwrap();
        assert_ne!(recording.handle(), paused.handle());
        for size in [16, 20, 24, 28, 32, 35, 40, 42, 56] {
            AppIcon::logo(size).unwrap();
        }
    }
}

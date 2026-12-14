//! 自启状态以当前用户的 Windows 启动项为准，不在 settings.ini 中保留副本。
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::core::{w, PCWSTR};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::*;

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: PCWSTR = w!("OPaste");

fn command(path: &Path) -> Result<Vec<u16>, String> {
    // 只启动主程序，不转发本次启动的参数。路径可能包含中文和空格。
    let mut value = vec![b'"' as u16];
    value.extend(path.as_os_str().encode_wide());
    value.push(b'"' as u16);
    if value.len() > 260 {
        return Err("程序路径过长，请将 OPaste 移至较短的路径后再开启自启。".into());
    }
    value.push(0);
    Ok(value)
}

pub fn read() -> Result<Option<Vec<u16>>, String> {
    let mut value = [0u16; 261];
    let mut bytes = size_of_val(&value) as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN,
            NAME,
            RRF_RT_REG_SZ,
            null_mut(),
            value.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    match result {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
        ERROR_SUCCESS => Ok(Some(value[..bytes as usize / 2].to_vec())),
        code => Err(format!(
            "无法读取开机自启设置：{}",
            std::io::Error::from_raw_os_error(code as i32)
        )),
    }
}

fn replace(previous: Option<&[u16]>, next: Option<&[u16]>) -> Result<(), String> {
    if read()?.as_deref() != previous {
        return Err("开机自启设置已在外部修改，请重新打开设置。".into());
    }
    let result = unsafe {
        match next {
            Some(value) => RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN,
                NAME,
                REG_SZ,
                value.as_ptr().cast(),
                size_of_val(value) as u32,
            ),
            None => RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME),
        }
    };
    if result != ERROR_SUCCESS {
        return Err(format!(
            "无法更新开机自启设置：{}",
            std::io::Error::from_raw_os_error(result as i32)
        ));
    }
    Ok(())
}

pub fn save(
    previous: Option<&[u16]>,
    enabled: bool,
    confirm_move: impl FnOnce() -> bool,
    save_settings: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let next = if enabled {
        let path = std::env::current_exe().map_err(|e| format!("无法定位 OPaste：{e}"))?;
        Some(command(&path)?)
    } else {
        None
    };
    if previous == next.as_deref() {
        return save_settings();
    }
    // 便携版可能只是临时试用。切换自启路径必须单独确认，拒绝不影响其他设置。
    if previous.is_some() && enabled && !confirm_move() {
        return save_settings();
    }
    replace(previous, next.as_deref())?;
    if let Err(error) = save_settings() {
        // 配置文件保存失败时，恢复打开设置时的原始路径（可能是其他版本）。
        if let Err(rollback) = replace(next.as_deref(), previous) {
            return Err(format!("{error}\n自启设置未能恢复：{rollback}"));
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_command_quotes_the_complete_path_without_arguments() {
        let path = Path::new(r"C:\我的应用\OPaste Release\opaste.exe");
        let value = command(path).unwrap();
        assert_eq!(
            String::from_utf16(&value).unwrap(),
            "\"C:\\我的应用\\OPaste Release\\opaste.exe\"\0"
        );
        assert!(command(Path::new(&"x".repeat(259))).is_err());
    }

    #[test]
    fn unchanged_startup_does_not_touch_the_registry() {
        save(None, false, || panic!("不应询问路径变更"), || Ok(())).unwrap();
        let current = command(&std::env::current_exe().unwrap()).unwrap();
        save(
            Some(&current),
            true,
            || panic!("相同路径无需迁移"),
            || Ok(()),
        )
        .unwrap();
        let existing = command(Path::new(r"C:\OPaste\opaste.exe")).unwrap();
        let mut asked = false;
        assert_eq!(
            save(
                Some(&existing),
                true,
                || {
                    asked = true;
                    false
                },
                || Err("保存失败".into())
            ),
            Err("保存失败".into())
        );
        assert!(asked);
    }
}

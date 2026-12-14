use std::{env, fs, path::PathBuf, process::Command};

fn resource_compiler() -> PathBuf {
    if let Some(rc) = env::var_os("RC") {
        return rc.into();
    }
    // 普通 PowerShell 通常没有继承 VS 开发者终端的 SDK 路径。
    if let Some(root) = env::var_os("ProgramFiles(x86)") {
        let bin = PathBuf::from(root).join("Windows Kits/10/bin");
        if let Ok(versions) = fs::read_dir(bin) {
            if let Some(rc) = versions
                .flatten()
                .map(|entry| entry.path().join("x64/rc.exe"))
                .filter(|path| path.is_file())
                .max()
            {
                return rc;
            }
        }
    }
    "rc.exe".into()
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=RC");
    for file in ["icons.rc", "opaste.ico", "paused.ico"] {
        println!("cargo:rerun-if-changed=assets/{file}");
    }
    // 原生 EDIT 的空输入提示需要 Windows 公共控件 v6。
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
        let res = out.join("icons.res");
        // 设置页、文件属性与交付包共用 Cargo 中的版本号。
        let version = format!(
            "{},{},{},0",
            env!("CARGO_PKG_VERSION_MAJOR"),
            env!("CARGO_PKG_VERSION_MINOR"),
            env!("CARGO_PKG_VERSION_PATCH")
        );
        let script = out.join("opaste.rc");
        let resources = fs::read_to_string("assets/icons.rc")
            .expect("读取资源模板失败")
            .replace("@FILE_VERSION@", &version)
            .replace("@VERSION@", env!("CARGO_PKG_VERSION"));
        fs::write(&script, resources).expect("生成 Windows 版本资源失败");
        let status = Command::new(resource_compiler())
            .args(["/nologo", "/fo"])
            .arg(&res)
            .arg(&script)
            .status()
            .expect("无法启动 Windows SDK 的 rc.exe，可通过 RC 指定完整路径");
        assert!(status.success(), "窗口和图标资源编译失败");
        println!("cargo:rustc-link-arg={}", res.display());
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'");
    }
}

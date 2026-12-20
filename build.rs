use std::env;
use std::path::PathBuf;
use std::process::Command;

/// 把 📝 图标编译成 Windows 资源并链接进 exe（资源管理器 / 桌面快捷方式用）。
/// 目标平台是 x86_64-pc-windows-gnu，windres 产出的 COFF `.res` 可直接交给 GNU 链接器。
fn main() {
    println!("cargo:rerun-if-changed=icon.rc");
    println!("cargo:rerun-if-changed=src/memo_icon.ico");

    let res = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("memo_icon.res");
    let result = Command::new("windres")
        .args(["-i", "icon.rc", "-o"])
        .arg(&res)
        .args(["-O", "coff"])
        .status();

    match result {
        Ok(status) if status.success() => println!("cargo:rustc-link-arg={}", res.display()),
        _ => println!("cargo:warning=windres 不可用，exe 文件图标保持默认"),
    }
}

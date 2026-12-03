//! ZephBar Windows 编译期资源嵌入脚本（零第三方构建依赖）
//!
//! 实现流程：
//! 1. 监听 `assets/zephbar.rc` 与 `assets/zephbar.ico` 变更，确保图标更新后触发增量重编译；
//! 2. 自动定位当前环境或 Windows SDK 中的 `rc.exe`（优先 PATH，其次扫描 Windows Kits 10 最新版本）；
//! 3. 将多分辨率图标（16~256px）与标准 PE `VERSIONINFO` 元数据编译为 `.res` 并链接入 `ZephBar.exe`。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/zephbar.rc");
    println!("cargo:rerun-if-changed=assets/zephbar.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let rc_file = manifest_dir.join("assets").join("zephbar.rc");
    let ico_file = manifest_dir.join("assets").join("zephbar.ico");
    if !rc_file.is_file() || !ico_file.is_file() {
        println!("cargo:warning=未找到 assets/zephbar.rc 或 assets/zephbar.ico，跳过图标资源嵌入");
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let res_file = out_dir.join("zephbar.res");

    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo:warning=未检测到 Windows SDK rc.exe，跳过 PE 图标资源嵌入");
        return;
    };

    let ver_major = env::var("CARGO_PKG_VERSION_MAJOR").unwrap_or_else(|_| "0".into());
    let ver_minor = env::var("CARGO_PKG_VERSION_MINOR").unwrap_or_else(|_| "1".into());
    let ver_patch = env::var("CARGO_PKG_VERSION_PATCH").unwrap_or_else(|_| "0".into());
    let ver_str = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.0".into());

    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg(format!("/dZEPH_VER_MAJOR={ver_major}"))
        .arg(format!("/dZEPH_VER_MINOR={ver_minor}"))
        .arg(format!("/dZEPH_VER_PATCH={ver_patch}"))
        .arg(format!("/dZEPH_VER_STR=\"{ver_str}\""))
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status()
        .unwrap_or_else(|e| panic!("执行 {} 失败: {e}", rc_exe.display()));

    if !status.success() {
        panic!(
            "rc.exe 编译 Windows 资源文件失败（退出码 {:?}）",
            status.code()
        );
    }

    println!("cargo:rustc-link-arg-bin=ZephBar={}", res_file.display());
}

fn find_rc_exe() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }

    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86") => "x86",
        Ok("aarch64") => "arm64",
        _ => "x64",
    };

    let mut kit_roots = Vec::new();
    if let Some(pf86) = env::var_os("ProgramFiles(x86)") {
        kit_roots.push(
            PathBuf::from(pf86)
                .join("Windows Kits")
                .join("10")
                .join("bin"),
        );
    }
    kit_roots.push(PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin"));

    for root in kit_roots {
        if let Some(found) = newest_rc_in_kit_bin(&root, arch) {
            return Some(found);
        }
    }

    None
}

fn newest_rc_in_kit_bin(bin_root: &Path, arch: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(bin_root).ok()?;
    let mut versions: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();

    for ver_dir in versions.into_iter().rev() {
        let candidate = ver_dir.join(arch).join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let fallback = bin_root.join(arch).join("rc.exe");
    fallback.is_file().then_some(fallback)
}

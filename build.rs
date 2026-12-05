use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app.manifest");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let assets_dir = manifest_dir.join("assets");
    let rc_file = assets_dir.join("app.rc");
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let res_file = out_dir.join("app.res");

    let rc_exe = find_rc_exe().expect(
        "Windows SDK rc.exe not found in PATH or C:\\Program Files (x86)\\Windows Kits\\10\\bin",
    );

    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/I")
        .arg(&assets_dir)
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status()
        .unwrap_or_else(|e| panic!("failed to spawn {}: {e}", rc_exe.display()));

    assert!(
        status.success(),
        "rc.exe failed with status {status} while compiling {}",
        rc_file.display()
    );

    println!("cargo:rustc-link-arg-bins={}", res_file.display());
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(path_env) = env::var("PATH") {
        for dir in env::split_paths(&path_env) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let arch_subdir = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86") => "x86",
        Ok("aarch64") => "arm64",
        _ => "x64",
    };

    let kits_root = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let entries = fs::read_dir(kits_root).ok()?;
    let mut versions: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.is_dir())
        .collect();

    // Sort lexicographically descending so the newest 10.0.xxxxx.0 SDK is tried first.
    versions.sort_by(|a, b| b.file_name().cmp(&a.file_name()));

    for ver_dir in versions {
        let candidate = ver_dir.join(arch_subdir).join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let fallback = kits_root.join(arch_subdir).join("rc.exe");
    fallback.is_file().then_some(fallback)
}

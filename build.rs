//! Собирает плагин телеметрии (plugin/) и кладёт DLL в OUT_DIR: программа вшивает её в exe
//! (`include_bytes!`) и сама ставит в bin\win_x64\plugins игры.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let target_dir = out.join("plugin-target");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());

    println!("cargo:rerun-if-changed=plugin/src/lib.rs");
    println!("cargo:rerun-if-changed=plugin/Cargo.toml");

    let status = Command::new(cargo)
        .args(["build", "--release", "--manifest-path"])
        .arg(root.join("plugin").join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir)
        // Настройки сборки основной программы плагину не нужны.
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET")
        .env_remove("CARGO_MAKEFLAGS")
        .status()
        .expect("не удалось запустить cargo для плагина");
    assert!(status.success(), "плагин телеметрии не собрался");

    let dll = target_dir.join("release").join("ets2radio_telemetry.dll");
    std::fs::copy(&dll, out.join("ets2radio_telemetry.dll")).expect("нет собранной DLL плагина");
}

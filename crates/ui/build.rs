//! Embeds Windows executable metadata (`FileVersion`, `ProductName`, `FileDescription`)
//! and the minimalist Velo `.ico` application icon into `velo.exe` on both MSVC
//! (`windows-latest` CI) and GNU MinGW (handling user paths with spaces cleanly).

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=../../assets/velo.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");

    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "gnu" && compile_gnu_windres_relative().is_ok() {
        return;
    }

    let mut res = winresource::WindowsResource::new();
    res.set("ProductName", "Velo")
        .set(
            "FileDescription",
            "Velo - Windows Browser with the Rust velo-web Engine",
        )
        .set("CompanyName", "HeroArtz")
        .set("LegalCopyright", "MIT License");

    let icon_path = std::path::Path::new("../../assets/velo.ico");
    if icon_path.is_file() {
        res.set_icon("../../assets/velo.ico");
    }

    if let Err(err) = res.compile() {
        println!("cargo:warning=Skipping Windows resource embedding: {err}");
    }
}

/// Invokes MinGW `windres` using relative filenames inside `OUT_DIR` so spaces in
/// Windows user profile paths (e.g. `C:\Users\First Last\...`) never break `windres`.
fn compile_gnu_windres_relative() -> Result<(), String> {
    let out_dir = PathBuf::from(env::var("OUT_DIR").map_err(|e| e.to_string())?);
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| String::from("0.1.0"));
    let parts: Vec<u16> = version
        .split('.')
        .take(3)
        .map(|p| p.parse::<u16>().unwrap_or(0))
        .collect();
    let (maj, min, pat) = (
        parts.first().copied().unwrap_or(0),
        parts.get(1).copied().unwrap_or(1),
        parts.get(2).copied().unwrap_or(0),
    );

    let icon_src = PathBuf::from("../../assets/velo.ico");
    let has_icon = icon_src.is_file() && fs::copy(&icon_src, out_dir.join("velo.ico")).is_ok();

    let icon_line = if has_icon {
        "1 ICON \"velo.ico\"\n"
    } else {
        ""
    };

    let rc_content = format!(
        "{icon_line}\
1 VERSIONINFO
FILEVERSION {maj},{min},{pat},0
PRODUCTVERSION {maj},{min},{pat},0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK \"StringFileInfo\"
  BEGIN
    BLOCK \"040904b0\"
    BEGIN
      VALUE \"CompanyName\", \"HeroArtz\\0\"
      VALUE \"FileDescription\", \"Velo - Windows Browser with the Rust velo-web Engine\\0\"
      VALUE \"FileVersion\", \"{version}\\0\"
      VALUE \"InternalName\", \"velo.exe\\0\"
      VALUE \"LegalCopyright\", \"MIT License\\0\"
      VALUE \"OriginalFilename\", \"velo.exe\\0\"
      VALUE \"ProductName\", \"Velo\\0\"
      VALUE \"ProductVersion\", \"{version}\\0\"
    END
  END
  BLOCK \"VarFileInfo\"
  BEGIN
    VALUE \"Translation\", 0x0409, 1200
  END
END
"
    );

    fs::write(out_dir.join("velo.rc"), rc_content).map_err(|e| e.to_string())?;

    let status = Command::new("windres")
        .current_dir(&out_dir)
        .args(["-i", "velo.rc", "-o", "velo_res.o", "-O", "coff"])
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("windres exited with {status}"));
    }

    let ar_status = Command::new("ar")
        .current_dir(&out_dir)
        .args(["rcs", "libvelo_res.a", "velo_res.o"])
        .status()
        .map_err(|e| e.to_string())?;
    if !ar_status.success() {
        return Err(format!("ar exited with {ar_status}"));
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    // `+whole-archive` ensures GNU ld keeps the `.rsrc` resource section (icon + VERSIONINFO)
    // even though no Rust code symbol references it directly.
    println!("cargo:rustc-link-lib=static:+whole-archive=velo_res");
    Ok(())
}

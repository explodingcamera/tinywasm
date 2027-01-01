use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const GUEST_URL: &str = "https://raw.githubusercontent.com/explodingcamera/doomgeneric-wasi/bfd88f9f39b84ebcd2367b737b62a09c745d9f95/doomgeneric.wasm";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=build.rs");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let guest = out_dir.join("doomgeneric.wasm");

    let download = Command::new("curl")
        .args(["--fail", "--silent", "--show-error", "--location", GUEST_URL])
        .output()
        .map_err(|error| format!("could not run curl to download the Doom guest: {error}"))?;
    if !download.status.success() {
        return Err(format!("could not download the Doom guest: {}", String::from_utf8_lossy(&download.stderr)).into());
    }
    let temporary = guest.with_extension("wasm.tmp");
    fs::write(&temporary, download.stdout)?;
    fs::rename(temporary, guest)?;
    Ok(())
}

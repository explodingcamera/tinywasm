use tinywasm_cli::wast::WastRunner;

fn main() -> Result<(), Box<dyn core::error::Error>> {
    let custom_dir = std::path::Path::new("./tests/wasm-custom");
    let files: Vec<std::path::PathBuf> = std::fs::read_dir(custom_dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "wast"))
        .collect();
    Ok(WastRunner::new().run_paths(&files)?)
}

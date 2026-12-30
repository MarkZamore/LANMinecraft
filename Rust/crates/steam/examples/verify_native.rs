//! Load the verified desktop component and resolve its ABI. No Steam login.
fn main() -> Result<(), String> {
    let dll = std::env::args_os()
        .nth(1)
        .ok_or("Передайте полный путь к steam_api64.dll.")?;
    lm_steam::verify_native(std::path::Path::new(&dll))?;
    println!(
        "PASS Steamworks 1.60 x64. Size, SHA-256, module path and all required exports verified without starting a Steam session."
    );
    Ok(())
}

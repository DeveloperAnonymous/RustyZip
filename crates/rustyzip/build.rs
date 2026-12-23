fn main() -> std::io::Result<()> {
    embed_icon()
}

#[cfg(windows)]
fn embed_icon() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=assets/icon.ico");

    winresource::WindowsResource::new().set_icon("assets/icon.ico").compile()
}

#[cfg(not(windows))]
fn embed_icon() -> std::io::Result<()> {
    Ok(())
}

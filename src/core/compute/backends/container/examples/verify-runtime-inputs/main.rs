//! Offline build check for the container add-on. Emit the four binaries.sha256
//! lines only after checking both pinned inputs. These are build checksums,
//! never authorization to install or activate an extension on a node.

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod inputs;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let receipt = inputs::receipt(include_str!("../../runtime-pins.json"), &args)?;
    print!("{receipt}");
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() {
    eprintln!("verify-runtime-inputs requires Linux or macOS");
    std::process::exit(2);
}

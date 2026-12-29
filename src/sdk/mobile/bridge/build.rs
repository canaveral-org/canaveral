use std::{env, fs, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let contract = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?)
        .join("../../../../")
        .join(canaveral_sdk_codegen::CONTRACT);
    println!("cargo:rerun-if-changed={}", contract.display());
    let bindings = canaveral_sdk_codegen::mobile_bindings(&fs::read_to_string(contract)?)?;
    fs::write(
        PathBuf::from(env::var("OUT_DIR")?).join("dispatch.rs"),
        bindings.dispatch,
    )?;
    Ok(())
}

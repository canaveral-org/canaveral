//! Standalone helper entry point for the operator-run Linux test.

#[cfg(target_os = "linux")]
fn main() {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let result = canaveral_vm::qemu::run_helper(&arguments);
    std::process::exit(i32::from(!matches!(result, Some(Ok(())))));
}

#[cfg(not(target_os = "linux"))]
fn main() {}

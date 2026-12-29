#[cfg(unix)]
fn main() -> std::process::ExitCode {
    canaveral_mobile_native::main()
}
#[cfg(not(unix))]
fn main() {
    eprintln!("Mobile native helper requires macOS or Linux.");
    std::process::exit(1);
}

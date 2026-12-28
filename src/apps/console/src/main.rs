fn main() {
    let arguments = std::env::args_os().skip(1);
    let mut arguments = arguments.map(|argument| argument.to_string_lossy().into_owned());
    match arguments.next().as_deref() {
        // The app's own packaging and updater ask this; it opens no window.
        Some("--version") => println!(
            "canaveral-console {}",
            canaveral_console::update::Build::current()
        ),
        Some(canaveral_console::desktop::NOTIFY) => {
            canaveral_console::notify(arguments.collect::<Vec<_>>().join(" "));
        }
        _ => canaveral_console::run(),
    }
}

fn main() {
    // The app's own packaging and updater ask this; it opens no window.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|argument| argument == "--version")
    {
        println!(
            "canaveral-console {}",
            canaveral_console::update::Build::current()
        );
        return;
    }
    canaveral_console::run();
}

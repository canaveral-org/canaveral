#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(target_arch = "wasm32")]
fn main() {}

/// Starts the same Console Shell on GPUI's single-window browser platform, and
/// calls `opened` once it shows, or with the reason why it cannot.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn start(fonts: Vec<js_sys::Uint8Array>, opened: js_sys::Function) {
    use canaveral_console::{api::Connection, kit, shell::Shell, window_options};
    use wasm_bindgen::JsValue;

    gpui_kit::platform::web_init();
    let address = web_sys::window()
        .and_then(|window| window.location().origin().ok())
        .expect("the Console runs in a browser window");
    gpui_kit::platform::single_threaded_web()
        .with_assets(kit::Assets)
        .run(move |cx| {
            cx.text_system()
                .add_fonts(fonts.iter().map(|font| font.to_vec().into()).collect())
                .expect("the page brings fonts that can be read");
            canaveral_console::init(Connection::browser(address), cx)
                .expect("Console canvas kinds are registered");
            let window = gpui_kit::open_window(window_options(), cx, Shell::build);
            cx.spawn(async move |_| {
                let problem = match window.await {
                    Ok(_) => JsValue::NULL,
                    Err(error) => format!("{error:#}").into(),
                };
                let _ = opened.call1(&JsValue::NULL, &problem);
            })
            .detach();
        });
}

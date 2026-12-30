//! The address of the page says which screen it shows, so a reload stays there,
//! a link leads there, and the browser's own Back and Forward work.

use tokio::sync::mpsc;
use wasm_bindgen::{closure::Closure, JsCast as _, JsValue};

use crate::model::route::Route;

fn window() -> web_sys::Window {
    web_sys::window().expect("the Console runs in a page")
}

/// The screen that the address names.
pub fn current() -> Option<Route> {
    let hash = window().location().hash().ok()?;
    Route::at(hash.strip_prefix("#/")?)
}

/// Shows where the person went, as a new entry in the browser's history.
pub fn visit(route: Route) {
    if current() != Some(route) {
        set(route, false);
    }
}

/// Shows where the person is, in place of the entry that is there.
pub fn replace(route: Route) {
    set(route, true);
}

fn set(route: Route, replace: bool) {
    let address = format!("#/{}", route.address());
    // A browser can refuse, such as after very many. The address is then old,
    // and the Console works on.
    let _ = window().history().and_then(|history| {
        if replace {
            history.replace_state_with_url(&JsValue::NULL, "", Some(&address))
        } else {
            history.push_state_with_url(&JsValue::NULL, "", Some(&address))
        }
    });
}

pub fn back() {
    let _ = window().history().and_then(|history| history.back());
}

pub fn forward() {
    let _ = window().history().and_then(|history| history.forward());
}

/// Says each time that the person changed the address: with the browser's
/// buttons, a link or by typing one.
pub fn changes() -> mpsc::UnboundedReceiver<()> {
    let (send, changes) = mpsc::unbounded_channel();
    let changed = Closure::<dyn FnMut()>::new(move || {
        let _ = send.send(());
    });
    let _ = window().add_event_listener_with_callback("popstate", changed.as_ref().unchecked_ref());
    // The page has one window for as long as it is open.
    changed.forget();
    changes
}

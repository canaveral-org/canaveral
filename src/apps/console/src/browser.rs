//! What the browser keeps for this address. The Console on a computer has
//! files for the same things, by the same names.
//!
//! Losing any of it only means a start at home, so a browser that keeps
//! nothing is no failure to show.

use std::path::Path;

use wasm_bindgen::{closure::Closure, JsCast as _};

/// Other programs may one day use the same address.
const PREFIX: &str = "canaveral/";

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok()?
}

fn key(name: &Path) -> Option<String> {
    Some(format!("{PREFIX}{}", name.to_str()?))
}

pub fn read(name: &Path) -> Option<String> {
    storage()?.get_item(&key(name)?).ok()?
}

/// Whether the browser kept it: it can be full, or refuse to keep anything.
pub fn write(name: &Path, text: &str) -> bool {
    let kept = || storage()?.set_item(&key(name)?, text).ok();
    kept().is_some()
}

pub fn remove(name: &Path) {
    if let (Some(storage), Some(key)) = (storage(), key(name)) {
        let _ = storage.remove_item(&key);
    }
}

/// Loads the page anew once another tab changes what is kept by this name.
pub fn reload_after_change(name: &'static str) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let page = window.clone();
    let changed =
        Closure::<dyn FnMut(web_sys::StorageEvent)>::new(move |event: web_sys::StorageEvent| {
            // Without a name, everything was removed at once.
            let changed = event.key();
            if changed.is_none() || changed == key(name.as_ref()) {
                let _ = page.location().reload();
            }
        });
    let _ = window.add_event_listener_with_callback("storage", changed.as_ref().unchecked_ref());
    // The page has one window for as long as it is open.
    changed.forget();
}

/// Every name that starts with `start`.
pub fn names(start: &str) -> Vec<String> {
    let Some(storage) = storage() else {
        return Vec::new();
    };
    (0..storage.length().unwrap_or(0))
        .filter_map(|index| storage.key(index).ok()?)
        .filter_map(|key| Some(key.strip_prefix(PREFIX)?.to_owned()))
        .filter(|name| name.starts_with(start))
        .collect()
}

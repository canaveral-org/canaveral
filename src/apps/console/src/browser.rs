//! What the browser keeps for this address. The Console on a computer has
//! files for the same things, by the same names.
//!
//! Losing any of it only means a start at home, so a browser that keeps
//! nothing is no failure to show.

use std::path::Path;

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

/// Removes everything whose name starts with `start`.
pub fn remove_all(start: &str) {
    let Some(storage) = storage() else {
        return;
    };
    let start = format!("{PREFIX}{start}");
    let names: Vec<_> = (0..storage.length().unwrap_or(0))
        .filter_map(|index| storage.key(index).ok()?)
        .filter(|name| name.starts_with(&start))
        .collect();
    for name in names {
        let _ = storage.remove_item(&name);
    }
}

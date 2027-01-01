//! How large the text is, and with it everything measured by the text: the
//! library's own sizes and what the Console measures with [`points`]. Lines
//! and corners stay as thin as they are.

#[cfg(not(target_arch = "wasm32"))]
use std::{
    fs,
    os::unix::fs::DirBuilderExt as _,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU16, Ordering},
    },
};

#[cfg(target_arch = "wasm32")]
use std::path::PathBuf;

use gpui_kit::{App, Global, Pixels, Rems};

use super::theme;
#[cfg(not(target_arch = "wasm32"))]
use crate::bridge;

/// The sizes a person can choose, in percent of the usual one.
pub const STEPS: [u16; 6] = [100, 110, 125, 150, 175, 200];

/// The height of the usual text, which one rem is at 100%.
pub(super) const TEXT: f32 = super::measure::REM;
/// The same for what programs write.
pub(super) const MONO: f32 = super::measure::MONOSPACE;

/// The size in use.
pub(super) struct TextSize {
    percent: u16,
    /// Where the choice is kept. Without a place it lasts until the end.
    #[cfg(not(target_arch = "wasm32"))]
    kept: Option<Arc<Kept>>,
    #[cfg(target_arch = "wasm32")]
    kept: Option<PathBuf>,
}

#[cfg(not(target_arch = "wasm32"))]
struct Kept {
    file: PathBuf,
    latest: AtomicU16,
    writing: Mutex<()>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Kept {
    /// Writes the latest choice, also when another one is still being written.
    fn write(&self) {
        let _one = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(folder) = self.file.parent() {
            // The profiles are in here too, and need a folder of the person's
            // own.
            let mut private = fs::DirBuilder::new();
            let _ = private.recursive(true).mode(0o700).create(folder);
        }
        let _ = fs::write(&self.file, self.latest.load(Ordering::SeqCst).to_string());
    }
}

impl Global for TextSize {}

/// A size that grows with the text, `n` points at 100%.
pub fn points(n: f32) -> Rems {
    super::measure::scaled(n)
}

/// How many points of the usual size `width` has room for.
pub fn in_points(width: Pixels, cx: &App) -> f32 {
    f32::from(width) / scale(cx)
}

/// The size of the text in percent.
pub fn percent(cx: &App) -> u16 {
    cx.try_global::<TextSize>().map_or(100, |size| size.percent)
}

/// How many times larger than usual the text is.
pub fn scale(cx: &App) -> f32 {
    f32::from(percent(cx)) / 100.
}

/// Uses the size that `file` has kept, and keeps a new choice there. It reads
/// the file at once, so call it before the first window opens.
#[cfg(not(target_arch = "wasm32"))]
pub fn kept_in(file: Option<PathBuf>, cx: &mut App) {
    let saved = file.as_deref().and_then(read);
    let percent = saved.unwrap_or(percent(cx));
    let kept = file.map(|file| {
        Arc::new(Kept {
            file,
            latest: AtomicU16::new(percent),
            writing: Mutex::default(),
        })
    });
    cx.set_global(TextSize { percent, kept });
    theme::refresh(cx);
}

/// Uses the size that the browser has kept, and keeps a new choice there.
#[cfg(target_arch = "wasm32")]
pub fn kept_in(name: Option<PathBuf>, cx: &mut App) {
    let saved = name.as_deref().and_then(crate::browser::read);
    let percent = saved.as_deref().and_then(parse).unwrap_or(percent(cx));
    cx.set_global(TextSize {
        percent,
        kept: name,
    });
    theme::refresh(cx);
}

/// What the file says, unless it is not one of the sizes.
#[cfg(not(target_arch = "wasm32"))]
fn read(file: &Path) -> Option<u16> {
    parse(&fs::read_to_string(file).ok()?)
}

fn parse(text: &str) -> Option<u16> {
    let percent = text.trim().parse().ok()?;
    STEPS.contains(&percent).then_some(percent)
}

/// The size one step larger, or smaller. `None` at the end.
pub fn step(larger: bool, cx: &App) -> Option<u16> {
    let now = percent(cx);
    if larger {
        STEPS.into_iter().find(|step| *step > now)
    } else {
        STEPS.into_iter().rev().find(|step| *step < now)
    }
}

/// Shows every window at this size and keeps the choice for the next start.
pub fn set(percent: u16, cx: &mut App) {
    let kept = cx
        .try_global::<TextSize>()
        .and_then(|size| size.kept.clone());
    cx.set_global(TextSize {
        percent,
        kept: kept.clone(),
    });
    theme::refresh(cx);
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(kept) = kept {
        kept.latest.store(percent, Ordering::SeqCst);
        // The size already applies. When it cannot be kept, the next start has
        // the last one that was, which needs no message now.
        bridge::run_blocking(cx, move || kept.write()).detach();
    }
    #[cfg(target_arch = "wasm32")]
    if let Some(name) = kept {
        crate::browser::write(&name, &percent.to_string());
    }
}

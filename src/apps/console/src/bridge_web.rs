//! Poll the SDK on GPUI's foreground executor in the browser.

use std::{cell::Cell, future::Future, pin::Pin, rc::Rc};

use gpui_kit::{App, Global, Task};

/// A future that [`run`] can run. The page has one thread, and what the browser
/// answers cannot leave it.
pub type Boxed<T> = Pin<Box<dyn Future<Output = T>>>;

pub trait Movable {}
impl<T> Movable for T {}

#[derive(Default)]
struct Pending(Rc<Cell<usize>>);

impl Global for Pending {}

pub fn init(cx: &mut App) {
    if !cx.has_global::<Pending>() {
        cx.set_global(Pending::default());
    }
}

/// Dropping the foreground task cancels the future and releases its count.
pub fn run<T: 'static>(cx: &App, future: impl Future<Output = T> + 'static) -> Task<T> {
    let pending = cx.global::<Pending>().0.clone();
    pending.set(pending.get() + 1);
    let guard = Guard(pending);
    cx.foreground_executor().spawn(async move {
        let result = future.await;
        drop(guard);
        result
    })
}

pub fn listen<T: 'static>(cx: &App, future: impl Future<Output = T> + 'static) -> Task<T> {
    cx.foreground_executor().spawn(future)
}

/// Runs a short piece of work. A page has no other thread to run it on.
pub fn run_blocking<T: 'static>(cx: &App, work: impl FnOnce() -> T + 'static) -> Task<T> {
    run(cx, async move { work() })
}

pub fn pending(cx: &App) -> usize {
    cx.global::<Pending>().0.get()
}

struct Guard(Rc<Cell<usize>>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

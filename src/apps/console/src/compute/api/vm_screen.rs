//! The screen of a virtual machine, for as long as someone looks at it.

use std::sync::Arc;

use canaveral_sdk::{Error, ScreenControls, ScreenInput, ScreenPicture, VmScreen as Connection};
use gpui_kit::{App, AppContext as _, Context, Entity, Task};

use super::{
    changes::{client, report},
    Place,
};
use crate::{
    bridge,
    model::{
        errors::{self, Wording},
        screen_keys::Press,
    },
};

pub type Picture = Arc<ScreenPicture>;

#[derive(Clone, Debug)]
pub enum ScreenState {
    Connecting,
    Shown(Picture),
    /// The connection ended, or was refused.
    Ended(Wording),
}

/// One connection to a screen. Dropping it ends the connection.
pub struct VmScreen {
    state: ScreenState,
    controls: Option<ScreenControls>,
    _task: Task<()>,
}

impl VmScreen {
    pub fn open(place: Place, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self::connect(place, cx))
    }

    fn connect((organisation, project, id): Place, cx: &mut Context<Self>) -> Self {
        let client = match client(cx) {
            Ok(client) => client,
            Err(wording) => {
                return Self {
                    state: ScreenState::Ended(wording),
                    controls: None,
                    _task: Task::ready(()),
                }
            }
        };
        let opened = bridge::run(cx, async move {
            Connection::open(&client, organisation, project, id).await
        });
        let task = cx.spawn(async move |this, cx| {
            let mut screen = match opened.await {
                Ok(screen) => screen,
                Err(error) => return Self::ended(&this, &error, cx),
            };
            let controls = screen.controls();
            if this
                .update(cx, |this, _| this.controls = Some(controls))
                .is_err()
            {
                return;
            }
            loop {
                let next = cx.update(|cx| {
                    bridge::listen(cx, async move {
                        let picture = screen.next().await;
                        (screen, picture)
                    })
                });
                let picture;
                (screen, picture) = next.await;
                match picture {
                    Ok(picture) => {
                        let shown = this.update(cx, |this, cx| {
                            this.state = ScreenState::Shown(picture);
                            cx.notify();
                        });
                        if shown.is_err() {
                            return;
                        }
                    }
                    Err(error) => return Self::ended(&this, &error, cx),
                }
            }
        });
        Self {
            state: ScreenState::Connecting,
            controls: None,
            _task: task,
        }
    }

    fn ended(this: &gpui_kit::WeakEntity<Self>, error: &Error, cx: &mut gpui_kit::AsyncApp) {
        let _ = this.update(cx, |this, cx| {
            this.state = ScreenState::Ended(errors::describe_vm_screen(error));
            this.controls = None;
            cx.notify();
            report(error, cx);
        });
    }

    pub fn state(&self) -> &ScreenState {
        &self.state
    }

    pub fn press(&self, presses: impl IntoIterator<Item = Press>) {
        for (keysym, down) in presses {
            self.send(ScreenInput::Key { keysym, down });
        }
    }

    /// Moves the pointer to a place on the picture, with these buttons held:
    /// 1 for the first, 2 for the middle and 4 for the second one. 8 and 16
    /// are one step of the wheel up and down.
    pub fn point(&self, (x, y): (u16, u16), buttons: u8) {
        self.send(ScreenInput::Pointer { x, y, buttons });
    }

    fn send(&self, input: ScreenInput) {
        if let Some(controls) = &self.controls {
            controls.send(input);
        }
    }
}

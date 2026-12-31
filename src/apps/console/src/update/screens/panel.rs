//! The part of the Connection screen about the Console itself: its version,
//! its track and the update that waits for the person.

use gpui_kit::{
    Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, Subscription, Window,
    div,
};

use super::{Build, State, Track, Updater};
use crate::{kit, model::text::update as text};

pub struct UpdatePanel {
    updater: Entity<Updater>,
    _updater: Subscription,
}

impl UpdatePanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let updater = Updater::global(cx);
        Self {
            _updater: cx.observe(&updater, |_, _, cx| cx.notify()),
            updater,
        }
    }
}

impl Render for UpdatePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let updater = self.updater.read(cx);
        let (state, track) = (updater.state().clone(), updater.track());
        let said = text::state(&state);
        let mut content = div().flex().flex_col().gap_3().child(kit::paragraphs(
            "version",
            [vec![text::version(Build::current())], said.clone()].concat(),
            cx,
        ));
        if !matches!(state, State::Off(_)) {
            let busy = matches!(state, State::Checking | State::Installing(_));
            let options = Track::ALL.map(|track| (track.name().into(), text::track(track).into()));
            let chosen = self.updater.clone();
            content = content.child(kit::choice(
                "update-track",
                text::TRACK,
                options.into(),
                Track::ALL.iter().position(|&one| one == track),
                move |index, _, cx| {
                    chosen.update(cx, |updater, cx| {
                        updater.choose_track(Track::ALL[index], cx);
                    });
                },
                cx,
            ));
            let act = |act: fn(&mut Updater, &mut Context<Updater>)| {
                cx.listener(move |this: &mut Self, _, _, cx| this.updater.update(cx, act))
            };
            content = content.child(if matches!(state, State::Offered(_)) {
                kit::action(
                    "install-update",
                    text::INSTALL,
                    None,
                    true,
                    act(Updater::install),
                )
                .into_any_element()
            } else {
                kit::action(
                    "check-update",
                    text::CHECK,
                    None,
                    !busy,
                    act(Updater::check),
                )
                .into_any_element()
            });
        }
        if let (State::Offered(_) | State::Failed(_), Some(first)) = (&state, said.first()) {
            content = content.child(kit::announcement("update-said", first.clone()));
        }
        kit::section("this-app", text::SECTION, content, cx)
    }
}

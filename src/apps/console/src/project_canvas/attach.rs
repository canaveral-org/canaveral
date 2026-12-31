//! Asks where a service finds the volume that a line was drawn to.

use std::collections::BTreeSet;

use canaveral_sdk::types::ServiceResource;
use gpui_kit::{
    App, AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _,
};

use super::{
    changes::{self, BadFolder, Changes, Folder},
    text as words,
};
use crate::kit::{self, Field, Pick};

/// Hears the folder, or nothing when the dialog was closed without one.
type Done = Box<dyn FnOnce(Option<Folder>, &mut App)>;

pub(super) struct FolderForm {
    intro: String,
    /// Each container, and the folders in it that are not free.
    containers: Vec<(String, BTreeSet<String>)>,
    container: usize,
    path: Field,
    problem: Option<BadFolder>,
    done: Option<Done>,
    _subscriptions: [Subscription; 2],
}

/// Opens the question, with a folder that is free.
pub(super) fn open(
    service: &ServiceResource,
    changes: &Changes,
    done: impl FnOnce(Option<Folder>, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let containers = &service.spec.workload.config.containers;
    let containers: Vec<_> = containers
        .iter()
        .map(|one| {
            let taken = changes::taken(service, &one.name, changes);
            (one.name.clone(), taken)
        })
        .collect();
    let intro = words::where_in(&service.spec.name);
    let form = cx.new(|cx| {
        let path = Field::new("folder", words::FOLDER, false, window, cx);
        if let Some((_, taken)) = containers.first() {
            path.set(&changes::free(taken), window, cx);
        }
        FolderForm {
            intro,
            containers,
            container: 0,
            problem: None,
            done: Some(Box::new(done)),
            _subscriptions: [
                path.on_submit(window, cx, |form: &mut FolderForm, window, cx| {
                    form.submit(window, cx);
                }),
                // However it closed, the line does not stay without a folder.
                cx.on_release(|form: &mut FolderForm, cx| form.finish(None, cx)),
            ],
            path,
        }
    });
    let path = form.read(cx).path.clone();
    kit::open_dialog(words::ATTACH, form.into(), true, window, cx);
    path.focus(window, cx);
}

impl FolderForm {
    fn finish(&mut self, folder: Option<Folder>, cx: &mut App) {
        if let Some(done) = self.done.take() {
            done(folder, cx);
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = self.containers.get(self.container);
        let chosen = chosen.ok_or(BadFolder::Container);
        let folder = chosen.and_then(|(container, taken)| {
            let path = changes::folder(&self.path.value(cx), taken)?;
            let container = container.clone();
            Ok(Folder { container, path })
        });
        match folder {
            Ok(folder) => {
                self.finish(Some(folder), cx);
                kit::close_dialog(window, cx);
            }
            Err(problem) => {
                self.problem = Some(problem);
                kit::announce(words::bad_folder(problem), cx);
                self.path.focus(window, cx);
                cx.notify();
            }
        }
    }
}

impl Render for FolderForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let containers = self.containers.iter().map(|(name, _)| Pick {
            label: name.clone(),
            refused: None,
        });
        let form = cx.weak_entity();
        let choose = move |chosen, _: &mut Window, cx: &mut App| {
            let _ = form.update(cx, |form, cx| {
                form.container = chosen;
                form.problem = None;
                cx.notify();
            });
        };
        let several = self.containers.len() > 1;
        let containers = several.then(|| {
            let chosen = Some(self.container);
            let options = containers.collect();
            kit::pick_field("container", words::CONTAINER, options, chosen, choose, cx)
        });
        let problem = self.problem.map(|problem| {
            let texts = vec![words::bad_folder(problem).to_owned()];
            kit::note("bad-folder", texts, cx)
        });
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(kit::paragraphs("intro", vec![self.intro.clone()], cx))
            .when_some(containers, |form, containers| form.child(containers))
            .child(self.path.render(cx))
            .children(problem)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(kit::main_action(
                        "attach",
                        words::ADD_TO_CHANGES,
                        true,
                        cx.listener(|form, _, window, cx| form.submit(window, cx)),
                    ))
                    .child(kit::button("cancel", words::CANCEL, |_, window, cx| {
                        kit::close_dialog(window, cx);
                    })),
            )
    }
}

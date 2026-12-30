//! The name, detail and state of a thing, as shown by rows, heads and menus.

use canaveral_sdk::types::ServiceResource;
use gpui_kit::{
    div, prelude::FluentBuilder as _, AnyElement, App, IntoElement, ParentElement as _, Styled as _,
};

use super::{measure, symbol_tile, Symbol};
use crate::model::{
    look::{Kind, Tone},
    text::services,
};

#[derive(Clone)]
pub enum Identity {
    Symbol(Symbol),
    Person,
    None,
}

#[derive(Clone)]
pub struct Description {
    pub identity: Identity,
    pub name: String,
    pub detail: String,
    pub state: Option<(Tone, String)>,
}

impl Description {
    pub fn resource(
        kind: Kind,
        name: impl Into<String>,
        detail: impl Into<String>,
        state: Option<(Tone, String)>,
    ) -> Self {
        Self {
            identity: Identity::Symbol(Symbol::Kind(kind)),
            name: name.into(),
            detail: detail.into(),
            state,
        }
    }

    pub fn service(service: &ServiceResource) -> Self {
        let (tone, words, _) = services::standing(service);
        Self::resource(
            Kind::Service,
            service.spec.name.clone(),
            services::ports_of(service).unwrap_or_else(|| Kind::Service.word().into()),
            Some((tone, words)),
        )
    }

    pub fn project(name: impl Into<String>, state: Option<(Tone, String)>) -> Self {
        Self {
            identity: Identity::Symbol(Symbol::Projects),
            name: name.into(),
            detail: String::new(),
            state,
        }
    }

    pub fn machine(
        name: impl Into<String>,
        detail: impl Into<String>,
        state: (Tone, String),
    ) -> Self {
        Self {
            identity: Identity::Symbol(Symbol::Cluster),
            name: name.into(),
            detail: detail.into(),
            state: Some(state),
        }
    }

    pub fn person(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            identity: Identity::Person,
            name: name.into(),
            detail: detail.into(),
            state: None,
        }
    }

    pub fn spoken(&self) -> String {
        let status = self.state.as_ref().map(|(_, word)| word.as_str());
        std::iter::once(self.name.as_str())
            .chain(std::iter::once(self.detail.as_str()))
            .chain(status)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub(super) fn picture(&self, cx: &App) -> Option<AnyElement> {
        match self.identity {
            Identity::Symbol(symbol) => Some(symbol_tile(symbol, cx).into_any_element()),
            Identity::Person => Some(
                super::portrait::avatar(&self.name, measure::BAR_BUTTON, cx).into_any_element(),
            ),
            Identity::None => None,
        }
    }

    pub fn head(&self, id: &'static str, cx: &App) -> impl IntoElement {
        super::line(id, super::Gap::Related)
            .children(self.picture(cx))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(super::card_title(self.name.clone())),
            )
            .when_some(self.state.as_ref(), |this, (tone, words)| {
                this.child(super::status("state", *tone, words.clone(), cx).wraps())
            })
    }
}

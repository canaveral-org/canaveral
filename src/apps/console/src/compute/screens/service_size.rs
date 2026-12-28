//! What the dialog that changes the size of a service shows, and what it
//! sends.

use canaveral_sdk::types::{Id, Node, ServiceSpec};
use gpui_kit::{
    div, px, App, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Window,
};

use super::sizing::{hue, Drawing, Sizing};
use crate::{
    api::Live,
    kit::{self, Field},
    model::{
        errors::{self, Wording},
        service_create::{self as form, Machines, SizeEntry},
    },
};

/// The least width of a card, of which two fit beside each other in a dialog.
const CARD: f32 = 160.;

pub struct SizeForm {
    sizing: Sizing,
    /// What each container had when the form opened, as it would be typed.
    start: Vec<[String; 2]>,
    organisation: Id,
    architecture: String,
    /// The machines, for whoever may know them.
    nodes: Option<Entity<Live<Vec<Node>>>>,
    editing: bool,
    _observing: Option<Subscription>,
}

impl SizeForm {
    pub fn new(
        spec: &ServiceSpec,
        organisation: Id,
        nodes: Option<Entity<Live<Vec<Node>>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sizing = Sizing::of(spec, window, cx);
        Self {
            start: sizing.amounts(cx),
            sizing,
            organisation,
            architecture: spec.workload.config.architecture.as_str().into(),
            _observing: nodes
                .as_ref()
                .map(|nodes| cx.observe(nodes, |_, _, cx| cx.notify())),
            nodes,
            editing: true,
        }
    }

    /// Whether the dialog takes changes now.
    pub fn edit(&mut self, editing: bool) {
        self.editing = editing;
    }

    pub fn sizing(&self) -> &Sizing {
        &self.sizing
    }

    /// Every field that Enter sends the form from.
    pub fn fields(&self) -> Vec<Field> {
        self.sizing.fields().flatten().cloned().collect()
    }

    fn machines(&self, cx: &App) -> Machines {
        let nodes = self.nodes.as_ref();
        let nodes = nodes.and_then(|nodes| nodes.read(cx).state().loaded());
        nodes.map_or_else(Machines::default, |nodes| {
            Machines::of(nodes, &self.architecture, self.organisation)
        })
    }

    /// What was chosen and typed, checked. A container that stays as it is
    /// keeps what it has, also when it is nothing that could be typed here.
    pub fn entry(&self, cx: &App) -> Result<SizeEntry, Wording> {
        let amounts = self.sizing.amounts(cx);
        let each = amounts.iter().zip(&self.start).map(|(now, before)| {
            let [cpu, memory] = now;
            let changed = (now != before).then(|| form::size(cpu, memory));
            changed.transpose()
        });
        let each: Vec<_> = each.collect::<Result<_, _>>()?;
        let sum = amounts.iter().fold((0_u64, 0_u64), |sum, [cpu, memory]| {
            let (cpu, memory) = form::size(cpu, memory).unwrap_or_default();
            (sum.0.saturating_add(cpu), sum.1.saturating_add(memory))
        });
        if each.iter().any(Option::is_some) && !self.machines(cx).fit(sum) {
            return Err(errors::NO_MACHINE_FITS);
        }
        Ok((self.sizing.copies(), each))
    }
}

impl Render for SizeForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let machines = self.machines(cx);
        let drawing = Drawing {
            machines: &machines,
            editing: self.editing,
            of: |this: &mut Self| this.editing.then_some(&mut this.sizing),
            width: CARD,
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            // The cards show on what they lie on in the form of a new service.
            .p_3()
            .rounded(px(12.))
            .bg(hue(kit::palette(cx).card))
            .children(drawing.parts(&self.sizing, cx))
    }
}

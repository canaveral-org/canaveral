//! A surface holds its reads while GPUI keeps the surface in a painted frame.

use std::{cell::RefCell, collections::HashSet, rc::Rc};

use gpui_kit::{
    AnyElement, App, Bounds, Element, ElementId, EntityId, GlobalElementId, InspectorElementId,
    LayoutId, Pixels, Window,
};

use super::followers::{self, Follow, Guard, Scope};

type Reads = Rc<RefCell<HashSet<EntityId>>>;

thread_local! {
    static DRAWING: RefCell<Option<Reads>> = const { RefCell::new(None) };
}

pub(super) fn read(owner: EntityId) {
    DRAWING.with(|drawing| {
        if let Some(reads) = drawing.borrow().as_ref() {
            reads.borrow_mut().insert(owner);
        }
    });
}

/// Collects the reads used to build and paint a shell or a standalone panel.
/// A panel drawn inside the shell is already part of that surface.
pub(crate) fn surface(
    owner: EntityId,
    scope: Option<Scope>,
    render: impl FnOnce() -> AnyElement,
) -> AnyElement {
    if DRAWING.with(|drawing| drawing.borrow().is_some()) {
        return render();
    }
    collect(owner, Follow::Screen(scope), render)
}

/// Find can show reads from several organisations in the same dialog.
pub(crate) fn directory(owner: EntityId, render: impl FnOnce() -> AnyElement) -> AnyElement {
    collect(owner, Follow::Directory, render)
}

pub(crate) fn overview(
    owner: EntityId,
    scope: Option<Scope>,
    render: impl FnOnce() -> AnyElement,
) -> AnyElement {
    collect(owner, Follow::Overview(scope), render)
}

pub(crate) fn map(
    owner: EntityId,
    scope: Option<Scope>,
    render: impl FnOnce() -> AnyElement,
) -> AnyElement {
    collect(owner, Follow::Map(scope), render)
}

fn collect(owner: EntityId, follow: Follow, render: impl FnOnce() -> AnyElement) -> AnyElement {
    let reads = Reads::default();
    let child = drawing(&reads, render);
    Surface {
        owner,
        follow,
        reads,
        child,
    }
    .into_any()
}

fn drawing<R>(reads: &Reads, draw: impl FnOnce() -> R) -> R {
    struct Drawing(Option<Reads>);
    impl Drop for Drawing {
        fn drop(&mut self) {
            DRAWING.replace(self.0.take());
        }
    }

    let _drawing = Drawing(DRAWING.replace(Some(reads.clone())));
    draw()
}

struct Surface {
    owner: EntityId,
    follow: Follow,
    reads: Reads,
    child: AnyElement,
}

impl Element for Surface {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::NamedInteger(
            "displayed-reads".into(),
            self.owner.as_u64(),
        ))
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (
            drawing(&self.reads, || self.child.request_layout(window, cx)),
            (),
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        drawing(&self.reads, || self.child.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        drawing(&self.reads, || self.child.paint(window, cx));
        let reads = std::mem::take(&mut *self.reads.borrow_mut());
        let id = window.with_element_state(id.expect("a reading surface has an ID"), |guard, _| {
            let guard = guard.unwrap_or_else(|| Guard::new(cx));
            (guard.id, guard)
        });
        let follow = self.follow;
        cx.defer(move |cx| followers::shown(id, follow, reads, cx));
    }
}

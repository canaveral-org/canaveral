//! The picture of one block, beside the block itself.

use gpui_kit::{
    div,
    test::{TestQueryExt as _, TestWindowExt as _},
    App, AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Size, StatefulInteractiveElement as _, Styled as _, TestAppContext,
    TestSupportExt as _, Window,
};

use crate::model::palette::Appearance;

use super::{view::stage, *};

/// A place that is not a canvas, with the picture of one block.
struct Page(BlockKind, BlockVisual, Appearance);

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let picture = picture(&self.0, self.1.clone(), self.2);
        let around = div().id("picture").test_support().aria_label("picture");
        div().flex().items_start().child(around.child(picture))
    }
}

/// A picture is as large as the block that a canvas shows for the same
/// answer.
#[gpui_kit::test]
fn a_picture_is_as_large_as_the_block(cx: &mut TestAppContext) {
    let mut blocks = Vec::new();
    stage(cx, |stage, _, cx: &mut App| {
        let view = stage.view.read(cx);
        for id in [COUNTER, READOUT] {
            let canvas = view.canvas();
            let Some(BlockView::Known(visual)) = canvas.view(id, Zoom::Normal) else {
                panic!("the block is known");
            };
            let known = canvas.kind(id).unwrap();
            for appearance in [Appearance::Light, Appearance::Dark] {
                let kind = BlockKind {
                    name: known.name,
                    icon: known.icon,
                    color: known.color,
                    ports: known.ports,
                };
                let page = Page(kind, visual.clone(), appearance);
                blocks.push((page, view.block_bounds(id).unwrap().size));
            }
        }
    });
    let different = |(_, one): &(Page, Size<_>), (_, other): &(Page, Size<_>)| one != other;
    assert!(different(&blocks[0], &blocks[2]), "two sizes are compared");
    for (page, block) in blocks {
        let window = cx.add_window(|_, _| page);
        let size = cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            let elements = window.elements();
            let drawn = elements.iter().find(|one| one.label() == Some("picture"));
            drawn.unwrap().bounds().size
        });
        assert_eq!(size.unwrap(), block);
    }
}

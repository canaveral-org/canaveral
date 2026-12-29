use canaveral_console::canvas::Zoom;
use gpui_kit::{test::TestWindowExt as _, TestAppContext};

use super::*;

#[test]
fn frame_summary_reports_median_nearest_ranks_and_a_strict_refresh_deadline() {
    let mut samples = (1..=100)
        .rev()
        .map(Duration::from_millis)
        .collect::<Vec<_>>();
    assert_eq!(
        summary(&mut samples, Some(Duration::from_millis(95))),
        "100 frames, median 50.50 ms, p95 95.00 ms, p99 99.00 ms, worst 100.00 ms, later than one refresh 5.0% (5/100)"
    );
    assert!(summary(&mut samples, None).ends_with("one refresh n/a"));
    assert_eq!(summary(&mut [], None), "No frame intervals");
}

#[gpui_kit::test]
fn the_window_script_drives_all_four_phases_through_gpui_input(cx: &mut TestAppContext) {
    cx.update(kit::init);
    let sample = crate::samples::many(BLOCKS, LINES);
    assert_eq!(
        sample.canvas.display_nodes(Zoom::Overview).count(),
        BLOCKS as usize
    );
    assert_eq!(sample.canvas.visible_connections().count(), LINES as usize);
    let window = cx.add_window(|window, cx| CanvasView::new(sample.canvas, window, cx));
    cx.simulate_window_resize(window.into(), size(px(WIDTH), px(HEIGHT)));
    let view = window.root(cx).unwrap();
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        let started = Instant::now();
        let initial = block(view.read(cx), COUNTER);
        let mut script = Script::new(&view, started, window, cx);
        let (mut panned, mut zoomed_in, mut zoomed_out) = (false, false, false);
        for step in 1..=130 {
            let now = started + Duration::from_millis(step * 100);
            if !script.tick(&view, now, window, cx) {
                break;
            }
            window.render_frame(cx);
            let block = block(view.read(cx), COUNTER);
            if script.phase == 0 {
                panned |= block.origin != initial.origin;
            } else if script.phase == 1 {
                zoomed_in |= block.size.width > px(BLOCK_WIDTH);
                zoomed_out |= zoomed_in && block.size.width < px(BLOCK_WIDTH);
            }
        }
        assert_eq!(script.phase, PHASES.len());
        assert!(panned && zoomed_in && zoomed_out);
        assert!(script.times.iter().all(|times| !times.is_empty()));
        script.verify(view.read(cx)).unwrap();
    })
    .unwrap();
}

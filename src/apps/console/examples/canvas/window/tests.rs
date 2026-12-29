use canaveral_console::canvas::Zoom;
use gpui_kit::{test::TestWindowExt as _, TestAppContext};

use super::*;

#[test]
fn frame_summary_reports_median_and_nearest_ranks() {
    let mut samples = (1..=100)
        .rev()
        .map(Duration::from_millis)
        .collect::<Vec<_>>();
    assert_eq!(
        summary(&mut samples, Some(Duration::from_millis(60))),
        "100 frames, median 50.50 ms, p95 95.00 ms, p99 99.00 ms, worst 100.00 ms, over 1.5 intervals at maximum refresh 10.0% (10/100), over 25 ms (60 fps) 75.0% (75/100)"
    );
    assert!(summary(&mut samples, None).contains("maximum refresh n/a"));
    assert_eq!(summary(&mut [], None), "No frame intervals");
}

#[test]
fn refresh_jitter_and_variable_rate_have_separate_deadlines() {
    let mut jitter = [16_600, 16_900, 17_200, 25_000, 25_020, 33_367].map(Duration::from_micros);
    let at_5994 = summary(&mut jitter, Some(Duration::from_secs_f64(1. / 59.94)));
    assert!(at_5994.contains("maximum refresh 16.7% (1/6)"));
    assert!(at_5994.ends_with("60 fps) 33.3% (2/6)"));

    let mut variable = [8_300, 8_500, 16_700, 17_200].map(Duration::from_micros);
    let at_120 = summary(&mut variable, Some(Duration::from_secs_f64(1. / 120.)));
    assert!(at_120.contains("maximum refresh 50.0% (2/4)"));
    assert!(at_120.ends_with("60 fps) 0.0% (0/4)"));
}

#[test]
fn exit_status_reports_errors_before_shutdown() {
    let mut stderr = Vec::new();
    assert_eq!(exit_status(Ok(()), &mut stderr), 0);
    assert!(stderr.is_empty());
    assert_eq!(
        exit_status(Err(io::Error::other("window closed").into()), &mut stderr),
        1
    );
    assert_eq!(stderr, b"Canvas measurement failed: window closed\n");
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

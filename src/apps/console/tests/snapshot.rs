//! The development renderer in `examples/snapshot`. It needs the main thread,
//! so this is a program and not a set of `#[test]` functions.

// The test draws two of the fake sessions, and the example offers all of them.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[allow(dead_code)]
#[path = "../examples/snapshot/render.rs"]
mod render;

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[allow(dead_code)]
#[path = "../examples/canvas/render.rs"]
mod canvas;

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[allow(dead_code)]
#[path = "../examples/canvas/samples/mod.rs"]
mod samples;

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn main() {
    use std::collections::HashSet;

    use canaveral_console::model::{
        look::{Kind, Tone},
        palette::{Appearance, Contrast, Palette, Rgb},
        route::Route,
    };
    use render::{render, render_pieces, FakeService, FakeSession, Snapshot, Step};

    let mut images = Vec::new();
    for (appearance, scale, session) in [
        (Appearance::Light, 1., FakeSession::SignedIn),
        (Appearance::Dark, 2., FakeSession::SignedOut),
    ] {
        let image = render(&Snapshot {
            route: Route::Account,
            appearance,
            contrast: Contrast::Usual,
            session,
            service: FakeService::Mixed,
            panel: false,
            logs: false,
            offline_logs: false,
            text_size: 100,
            size: (800, 600),
            scale,
            machines: None,
            projects: None,
            steps: Vec::new(),
            blocks: 12,
            reported: false,
            vms: 0,
            lone: false,
            canvas_databases: false,
        })
        .unwrap();
        let pixels = scale as u32;
        assert_eq!(image.dimensions(), (800 * pixels, 600 * pixels));

        // An empty corner shows the canvas of the palette that was asked for.
        let Rgb(canvas) = Palette::of(appearance, Contrast::Usual).canvas;
        let [_, red, green, blue] = canvas.to_be_bytes();
        let corner = image.get_pixel(image.width() - 1, image.height() - 1);
        assert_eq!(corner.0, [red, green, blue, 255], "{appearance:?}");

        // Text has many shades at its edges, and plain surfaces only a few.
        let shades: HashSet<_> = image.pixels().collect();
        assert!(shades.len() > 50, "{appearance:?}: {} shades", shades.len());
        images.push(image);
    }
    use canaveral_console::model::themes::BuiltIn;
    for (appearance, choice, id) in [
        (Appearance::Light, BuiltIn::Clay, "Clay"),
        (Appearance::Dark, BuiltIn::Harbour, "Harbour"),
    ] {
        let snapshot = Snapshot {
            route: Route::Appearance,
            appearance,
            contrast: Contrast::Usual,
            session: FakeSession::SignedIn,
            service: FakeService::Mixed,
            panel: false,
            logs: false,
            offline_logs: false,
            text_size: 100,
            size: (1000, 700),
            scale: 1.,
            machines: None,
            projects: None,
            steps: vec![Step::Click(id.into())],
            blocks: 12,
            reported: false,
            vms: 0,
            lone: false,
            canvas_databases: false,
        };
        let image = render(&snapshot).unwrap();
        let expected = Palette::derive(&choice.theme(), Contrast::Usual).palette;
        let [_, r, g, b] = expected.canvas.0.to_be_bytes();
        assert_eq!(image.get_pixel(999, 699).0, [r, g, b, 255]);
        let [_, r, g, b] = expected.action.0.to_be_bytes();
        assert!(image.pixels().any(|pixel| pixel.0 == [r, g, b, 255]));
        images.push(image);
    }
    // The sheet of shared pieces has every kind and every state on it, each in
    // the colour that the palette in use gives it.
    for appearance in [Appearance::Light, Appearance::Dark] {
        let image = render_pieces(&Snapshot {
            route: Route::Projects,
            appearance,
            contrast: Contrast::Usual,
            session: FakeSession::SignedOut,
            service: FakeService::Mixed,
            panel: false,
            logs: false,
            offline_logs: false,
            text_size: 100,
            size: (1300, 860),
            scale: 1.,
            machines: None,
            projects: None,
            steps: Vec::new(),
            blocks: 12,
            reported: false,
            vms: 0,
            lone: false,
            canvas_databases: false,
        })
        .unwrap();
        let shown: HashSet<_> = image.pixels().map(|pixel| pixel.0).collect();
        let palette = Palette::of(appearance, Contrast::Usual);
        let kinds = Kind::ALL.map(|kind| (kind.word(), kind.color(palette)));
        let tones = Tone::ALL.map(|tone| ("a state", tone.mark(palette)));
        for (name, Rgb(color)) in kinds.into_iter().chain(tones) {
            let [_, red, green, blue] = color.to_be_bytes();
            assert!(
                shown.contains(&[red, green, blue, 255]),
                "{appearance:?} does not show {name} in {color:06x}"
            );
        }
        images.push(image);
    }
    // With nothing selected on it, the canvas shows that it has the focus.
    let edge = |steps: Vec<Step>| {
        let appearance = Appearance::Light;
        let image = render(&Snapshot {
            route: render::detail("canvas").unwrap(),
            appearance,
            contrast: Contrast::Usual,
            session: FakeSession::SignedIn,
            service: FakeService::Mixed,
            panel: false,
            logs: false,
            offline_logs: false,
            text_size: 100,
            size: (1000, 700),
            scale: 1.,
            machines: None,
            projects: None,
            steps,
            blocks: 12,
            reported: false,
            vms: 0,
            lone: false,
            canvas_databases: false,
        })
        .unwrap();
        *image.get_pixel(999, 400)
    };
    let focused = edge(vec![Step::Press("tab".into())]);
    assert_ne!(edge(Vec::new()), focused, "the canvas hides the focus");
    let service = |logs| {
        render(&Snapshot {
            route: render::detail("service").unwrap(),
            appearance: Appearance::Dark,
            contrast: Contrast::Usual,
            session: FakeSession::SignedIn,
            service: FakeService::Mixed,
            panel: false,
            logs,
            offline_logs: false,
            text_size: 200,
            canvas_databases: false,
            size: (720, 480),
            scale: 1.,
            machines: None,
            projects: None,
            steps: Vec::new(),
            blocks: 12,
            reported: false,
            vms: 0,
            lone: false,
        })
        .unwrap()
    };
    let overview = service(false);
    let logs = service(true);
    assert_eq!(logs.dimensions(), (720, 480));
    assert!(
        overview != logs,
        "the service still draws Overview after choosing Logs"
    );
    assert!(
        logs.enumerate_pixels()
            .filter(|(x, y, _)| *x > 180 && *y > 335)
            .map(|(_, _, rgba)| rgba.0)
            .collect::<HashSet<_>>()
            .len()
            > 25,
        "the log body at 200% is blank"
    );
    images.push(logs);
    println!("snapshot: drew {} images", images.len() + 2);
    canvas_pictures();
    project_pictures();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn project_pictures() {
    use canaveral_console::model::palette::{Appearance, Contrast};
    use render::{render, FakeService, FakeSession, Snapshot, Step};

    let output = std::env::var_os("CANAVERAL_CANVAS_SNAPSHOTS").map(std::path::PathBuf::from);
    if let Some(output) = &output {
        std::fs::create_dir_all(output).unwrap();
    }
    for (appearance, theme) in [(Appearance::Light, "light"), (Appearance::Dark, "dark")] {
        let mut images = Vec::new();
        for (session, name, size, text_size, steps) in [
            (
                FakeSession::SignedIn,
                "databases",
                (1100, 720),
                100,
                Vec::new(),
            ),
            (
                FakeSession::SignedIn,
                "databases-200",
                (720, 480),
                200,
                Vec::new(),
            ),
            (
                FakeSession::Member,
                "project-refused",
                (720, 480),
                200,
                Vec::new(),
            ),
            (
                FakeSession::SignedIn,
                "database-details",
                (1100, 720),
                100,
                vec![Step::SelectDatabase],
            ),
            (
                FakeSession::SignedIn,
                "database-details-200",
                (1000, 800),
                200,
                vec![Step::SelectDatabase],
            ),
            (
                FakeSession::SignedIn,
                "managed-service",
                (1100, 720),
                100,
                vec![Step::SelectManagedService],
            ),
            (
                FakeSession::SignedIn,
                "service-head-200",
                (720, 480),
                200,
                vec![Step::SelectManagedService],
            ),
            (
                FakeSession::SignedIn,
                "managed-service-200",
                (1000, 800),
                200,
                vec![Step::SelectManagedService],
            ),
            (
                FakeSession::SignedIn,
                "take-over",
                (1100, 720),
                100,
                vec![
                    Step::SelectManagedService,
                    Step::Focus("Take over by hand".into()),
                    Step::Press("enter".into()),
                ],
            ),
            (
                FakeSession::SignedIn,
                "take-over-200",
                (1000, 800),
                200,
                vec![
                    Step::SelectManagedService,
                    Step::Focus("Take over by hand".into()),
                    Step::Press("enter".into()),
                ],
            ),
            (
                FakeSession::SignedIn,
                "checking-access",
                (1100, 720),
                100,
                vec![Step::RecheckAccess],
            ),
            (
                FakeSession::SignedIn,
                "checking-access-200",
                (720, 480),
                200,
                vec![Step::RecheckAccess],
            ),
        ] {
            let image = render(&Snapshot {
                route: render::detail("canvas").unwrap(),
                appearance,
                contrast: Contrast::Usual,
                session,
                service: FakeService::Mixed,
                panel: false,
                logs: false,
                offline_logs: false,
                size,
                scale: 1.,
                machines: None,
                projects: None,
                steps,
                blocks: 3,
                reported: false,
                vms: 0,
                lone: false,
                canvas_databases: true,
                text_size,
            })
            .unwrap();
            assert_eq!(image.dimensions(), (size.0.into(), size.1.into()));
            assert!(
                image
                    .pixels()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    > 50
            );
            if let Some(output) = &output {
                image
                    .save(output.join(format!("{name}-{theme}.png")))
                    .unwrap();
            }
            images.push(image);
        }
        assert_ne!(
            images[1], images[2],
            "the member sees the admin view in {theme}"
        );
    }
    println!("snapshot: drew projects with databases and member access in both appearances");
}

/// Two kinds of block and their lines, drawn by the canvas itself.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn canvas_pictures() {
    use canaveral_console::model::palette::{Appearance, Contrast, Palette, Rgb};
    use canvas::Moment;

    let colour = |Rgb(value): Rgb| {
        let [_, red, green, blue] = value.to_be_bytes();
        [red, green, blue, 255]
    };
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("canvas.png");
    for (appearance, scale) in [(Appearance::Light, 1.), (Appearance::Dark, 2.)] {
        let palette = Palette::of(appearance, Contrast::Usual);
        let card = colour(palette.raised);
        let readout = match appearance {
            Appearance::Light => Rgb(0x99500f),
            Appearance::Dark => Rgb(0xeda06a),
        };
        let readout = palette.firm(Contrast::Usual, readout);
        for moment in [Moment::Rest, Moment::Fits] {
            canvas::render(samples::sample(), moment, appearance, (1000, 720), scale)
                .unwrap()
                .save(&file)
                .unwrap();
            let image = image::open(&file).unwrap().into_rgba8();
            let pixels = scale as u32;
            assert_eq!(image.dimensions(), (1000 * pixels, 720 * pixels));
            let at = |x: u32, y: u32| image.get_pixel(x * pixels, y * pixels).0;
            let context = format!("{appearance:?} {moment:?}");
            assert_eq!(at(999, 719), colour(palette.canvas), "{context}");
            // The first counter and the first readout, right of its name.
            for (x, y) in [(380, 90), (810, 150)] {
                let faded = moment == Moment::Fits && x == 380;
                assert_eq!(at(x, y) == card, !faded, "{context} at {x}, {y}");
            }
            // The meter of the first readout has the colour of its kind.
            assert_eq!(at(700, 239), colour(readout), "{context}");
            // The line that is being drawn leaves the third counter.
            let drawn = at(450, 490) == colour(palette.focus);
            assert_eq!(drawn, moment == Moment::Fits, "{context}");
        }
    }
    println!("snapshot: drew the canvas in both appearances");
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() {
    println!("snapshot: not run, because the renderer is only tried on macOS and Linux");
}

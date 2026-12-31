//! The development renderer in `examples/snapshot`. It needs the main thread,
//! so this is a program and not a set of `#[test]` functions.

// The test draws two of the fake sessions, and the example offers all of them.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[allow(dead_code, reason = "each test program and example uses a part of it")]
#[path = "../examples/snapshot/render.rs"]
mod render;

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[allow(dead_code, reason = "each test program and example uses a part of it")]
#[path = "../examples/canvas/render.rs"]
mod canvas;

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[allow(dead_code, reason = "each test program and example uses a part of it")]
#[path = "../examples/canvas/samples/mod.rs"]
mod samples;

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn main() {
    if std::env::var_os("CANAVERAL_WAITING_PIXELS_ONLY").is_some() {
        waiting_pictures();
        return;
    }
    use std::collections::HashSet;

    use canaveral_console::model::{
        look::{Kind, Tone},
        palette::{Appearance, Contrast, Palette, Rgb},
        route::Route,
    };
    use render::{FakeService, FakeSession, Snapshot, Step, render, render_pieces};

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
            refuse_edit: false,
        })
        .unwrap();
        let pixels = scale as u32;
        assert_eq!(image.dimensions(), (800 * pixels, 600 * pixels));

        // The outside corner lies on the surround, and the inset work is deeper.
        let palette = Palette::of(appearance, Contrast::Usual);
        let [_, red, green, blue] = palette.chrome.0.to_be_bytes();
        let corner = image.get_pixel(image.width() - 1, image.height() - 1);
        assert_eq!(corner.0, [red, green, blue, 255], "{appearance:?}");
        let [_, red, green, blue] = palette.canvas.0.to_be_bytes();
        assert_eq!(
            image.get_pixel(780 * pixels, 580 * pixels).0,
            [red, green, blue, 255]
        );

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
            refuse_edit: false,
        };
        let image = render(&snapshot).unwrap();
        let expected = Palette::derive(&choice.theme(), Contrast::Usual).palette;
        let [_, r, g, b] = expected.chrome.0.to_be_bytes();
        assert_eq!(image.get_pixel(999, 699).0, [r, g, b, 255]);
        let [_, r, g, b] = expected.action.0.to_be_bytes();
        assert!(image.pixels().any(|pixel| pixel.0 == [r, g, b, 255]));
        images.push(image);
    }
    // At 2x, the narrow rail can be compared directly to the full frame.
    let output = std::env::var_os("CANAVERAL_CONSOLE_SNAPSHOTS").map(std::path::PathBuf::from);
    let frame_view = |route, appearance| Snapshot {
        route,
        appearance,
        contrast: Contrast::Usual,
        session: FakeSession::SignedIn,
        service: FakeService::Mixed,
        panel: false,
        logs: false,
        offline_logs: false,
        text_size: 100,
        size: (1056, 688),
        scale: 2.,
        machines: None,
        projects: (route == Route::Projects).then_some(4),
        steps: Vec::new(),
        blocks: 12,
        reported: false,
        vms: 0,
        lone: false,
        canvas_databases: false,
        refuse_edit: false,
    };
    for appearance in [Appearance::Light, Appearance::Dark] {
        let canvas = render::detail("canvas").unwrap();
        let image = render(&frame_view(canvas, appearance)).unwrap();
        let palette = Palette::of(appearance, Contrast::Usual);
        let [_, r, g, b] = palette.chrome.0.to_be_bytes();
        assert_eq!(image.get_pixel(12, 144).0, [r, g, b, 255]);
        let [_, r, g, b] = palette.selected.0.to_be_bytes();
        assert_eq!(image.get_pixel(25, 144).0, [r, g, b, 255]);
        if let Some(output) = &output {
            use canaveral_console::model::text::frame;
            let file = |name| output.join(format!("{name}-{appearance:?}-2x.png"));
            let save = |name, snapshot| {
                render(&snapshot)
                    .unwrap_or_else(|error| panic!("{name}: {error}"))
                    .save(file(name))
                    .unwrap();
            };
            image.save(file("project-frame")).unwrap();
            save("projects-frame", frame_view(Route::Projects, appearance));

            let mut cluster = frame_view(Route::Projects, appearance);
            cluster.steps.push(Step::Click(frame::cluster(
                canaveral_console::model::session::THIS_COMPUTER,
                frame::CONNECTED,
            )));
            save("cluster-menu", cluster);
            let mut person = frame_view(Route::Projects, appearance);
            person
                .steps
                .push(Step::Click(frame::account("Ada Example")));
            save("person-menu", person);
            let mut project = frame_view(canvas, appearance);
            project
                .steps
                .push(Step::Click(frame::project("Example Website")));
            save("project-menu", project);
            let mut tooltip = frame_view(canvas, appearance);
            tooltip.steps.push(Step::Focus(frame::CANVAS.into()));
            save("rail-tooltip", tooltip);

            for (file, query) in [("find-results", "appearance"), ("find-empty", "zzzzzz")] {
                let mut find = frame_view(Route::Connection, appearance);
                find.session = FakeSession::SignedOut;
                find.steps
                    .extend([Step::Press("secondary-k".into()), Step::Type(query.into())]);
                save(file, find);
            }
            for (file, height) in [("service-logs", 688), ("service-logs-low", 280)] {
                let mut logs = frame_view(render::detail("service").unwrap(), appearance);
                logs.service = FakeService::Healthy;
                logs.logs = true;
                logs.size.1 = height;
                save(file, logs);
            }
        }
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
            refuse_edit: false,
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
            refuse_edit: false,
        })
        .unwrap();
        (*image.get_pixel(500, 48), *image.get_pixel(500, 50))
    };
    let (outer, inner) = edge(Vec::new());
    let (focused_outer, focused_inner) = edge(vec![Step::Focus("Canvas".into())]);
    assert_eq!(
        outer, focused_outer,
        "the outline extends to the outside edge"
    );
    assert_ne!(inner, focused_inner, "the canvas hides the focus");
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
            refuse_edit: false,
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
    joined_panel_pictures();
    waiting_pictures();
    service_pictures();
    reviewed_service_pictures();
    parts_picture();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn parts_picture() {
    use canaveral_console::model::{
        palette::{Appearance, Contrast},
        route::Route,
    };
    use render::{FakeService, FakeSession, Snapshot, render_parts};
    let image = render_parts(&Snapshot {
        route: Route::Projects,
        appearance: Appearance::Light,
        contrast: Contrast::Usual,
        session: FakeSession::SignedOut,
        service: FakeService::Mixed,
        panel: false,
        logs: false,
        offline_logs: false,
        text_size: 100,
        size: (1320, 3600),
        scale: 1.,
        machines: None,
        projects: None,
        steps: Vec::new(),
        blocks: 0,
        reported: false,
        vms: 0,
        lone: false,
        canvas_databases: false,
        refuse_edit: false,
    })
    .unwrap();
    let tones: std::collections::HashSet<_> = image.pixels().map(|pixel| pixel.0).collect();
    assert!(tones.len() > 25, "The catalogue did not draw its examples");
    println!("snapshot: drew the shared parts catalogue");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn service_pictures() {
    use canaveral_console::model::palette::{Appearance, Contrast};
    use render::{FakeService, FakeSession, Snapshot, Step, render};
    let output = std::env::var_os("CANAVERAL_CANVAS_SNAPSHOTS").map(std::path::PathBuf::from);
    for (name, appearance, contrast, text_size, size, tab) in [
        (
            "deployments-light",
            Appearance::Light,
            Contrast::Usual,
            100,
            (524, 760),
            "Deployments",
        ),
        (
            "deployments-dark",
            Appearance::Dark,
            Contrast::Usual,
            100,
            (524, 760),
            "Deployments",
        ),
        (
            "variables",
            Appearance::Dark,
            Contrast::Usual,
            100,
            (720, 660),
            "Variables",
        ),
        (
            "metrics",
            Appearance::Light,
            Contrast::Usual,
            100,
            (720, 660),
            "Metrics",
        ),
        (
            "logs-200",
            Appearance::Dark,
            Contrast::More,
            200,
            (720, 480),
            "Logs",
        ),
        (
            "settings-200",
            Appearance::Light,
            Contrast::More,
            200,
            (720, 480),
            "Settings",
        ),
    ] {
        let image = render(&Snapshot {
            route: render::detail("service").unwrap(),
            appearance,
            contrast,
            text_size,
            size,
            session: FakeSession::SignedIn,
            service: if tab == "Deployments" {
                FakeService::Broken
            } else {
                FakeService::Healthy
            },
            panel: true,
            logs: tab == "Logs",
            offline_logs: false,
            scale: 1.,
            machines: None,
            projects: None,
            steps: if tab == "Logs" {
                Vec::new()
            } else {
                vec![Step::Click(tab.into())]
            },
            blocks: 12,
            reported: false,
            vms: 0,
            lone: false,
            canvas_databases: false,
            refuse_edit: false,
        })
        .unwrap();
        assert_eq!(image.dimensions(), (u32::from(size.0), u32::from(size.1)));
        if let Some(output) = &output {
            std::fs::create_dir_all(output).unwrap();
            image
                .save(output.join(format!("service-{name}.png")))
                .unwrap();
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn reviewed_service_pictures() {
    use canaveral_console::model::palette::{Appearance, Contrast, Palette, Rgb};
    use canaveral_console::service_panel::model::text as words;
    use render::{FakeService, FakeSession, Snapshot, Step, render};

    let press = |key: &str| Step::Press(key.into());
    let focus = |name: &str| Step::Focus(name.into());
    let cases = [
        (
            "canvas",
            true,
            false,
            100,
            (1200, 780),
            FakeService::Healthy,
            false,
            vec![Step::SelectManagedService],
        ),
        (
            "canvas-waiting-200",
            true,
            false,
            200,
            (720, 480),
            FakeService::Healthy,
            false,
            vec![
                focus("Canvas"),
                Step::SelectVolumeBlock,
                press("l"),
                press("delete"),
                Step::SelectManagedService,
                focus("Review changes"),
            ],
        ),
        (
            "volume-warning",
            false,
            false,
            100,
            (560, 740),
            FakeService::Filling,
            false,
            vec![],
        ),
        (
            "rollback-one-copy",
            false,
            false,
            100,
            (700, 740),
            FakeService::Single,
            false,
            vec![focus(&words::rollback_label(2)), press("enter")],
        ),
        (
            "managed-settings",
            true,
            true,
            100,
            (1240, 800),
            FakeService::Healthy,
            false,
            vec![Step::SelectManagedService, Step::ClickTab("Settings")],
        ),
        (
            "remove-200",
            false,
            false,
            200,
            (720, 480),
            FakeService::Healthy,
            false,
            vec![
                focus("Deployments"),
                press("end"),
                press("enter"),
                focus("Go to a setting, Image"),
                press("enter"),
                Step::MenuItem(words::SETTING_NAMES[8]),
                press("tab"),
                press("enter"),
            ],
        ),
        (
            "logs-error",
            false,
            false,
            100,
            (720, 660),
            FakeService::Healthy,
            true,
            vec![],
        ),
    ];
    let output = std::env::var_os("CANAVERAL_CANVAS_SNAPSHOTS").map(|path| {
        let path = std::path::PathBuf::from(path).join("fixed");
        std::fs::create_dir_all(&path).unwrap();
        path
    });
    for (name, canvas, managed, text_size, size, service, logs, steps) in cases {
        let panel = !canvas && name != "remove-200";
        let image = render(&Snapshot {
            route: render::detail(if canvas { "canvas" } else { "service" }).unwrap(),
            appearance: Appearance::Dark,
            contrast: Contrast::Usual,
            size,
            text_size,
            service,
            steps,
            panel,
            logs,
            session: FakeSession::SignedIn,
            offline_logs: false,
            scale: 1.,
            machines: None,
            projects: None,
            blocks: 3,
            reported: false,
            vms: 0,
            lone: false,
            canvas_databases: managed,
            refuse_edit: false,
        })
        .unwrap();
        if let Some(output) = &output {
            image.save(output.join(format!("{name}.png"))).unwrap();
        }
        if name == "logs-error" {
            let Rgb(danger) = Palette::of(Appearance::Dark, Contrast::Usual).danger;
            let [_, r, g, b] = danger.to_be_bytes();
            assert!(
                (22..40).any(|x| (200..615)
                    .any(|y| (y..y + 8).all(|row| image.get_pixel(x, row).0 == [r, g, b, 255]))),
                "the error line has no danger edge"
            );
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn joined_panel_pictures() {
    use canaveral_console::model::palette::{Appearance, Contrast};
    use render::{FakeService, FakeSession, Snapshot, Step, render};

    let output = std::env::var_os("CANAVERAL_CANVAS_SNAPSHOTS").map(|path| {
        let path = std::path::PathBuf::from(path).join("joined");
        std::fs::create_dir_all(&path).unwrap();
        path
    });
    let mut images = Vec::new();
    let panel = |appearance, scale| Snapshot {
        route: render::detail("canvas").unwrap(),
        appearance,
        contrast: Contrast::Usual,
        size: (1240, 800),
        scale,
        text_size: 100,
        service: FakeService::Healthy,
        steps: vec![Step::SelectManagedService],
        panel: false,
        logs: false,
        session: FakeSession::SignedIn,
        offline_logs: false,
        machines: None,
        projects: None,
        blocks: 3,
        reported: false,
        vms: 0,
        lone: false,
        canvas_databases: false,
        refuse_edit: false,
    };
    for (appearance, name) in [(Appearance::Light, "light"), (Appearance::Dark, "dark")] {
        let image = render(&panel(appearance, 2.)).unwrap();
        assert_eq!(image.dimensions(), (2480, 1600));
        if let Some(output) = &output {
            image
                .save(output.join(format!("canvas-panel-{name}@2x.png")))
                .unwrap();
        }
        images.push(image);
    }
    assert_ne!(images[0], images[1]);

    let Some(output) = std::env::var_os("CANAVERAL_PANEL_SNAPSHOTS").map(std::path::PathBuf::from)
    else {
        return;
    };
    std::fs::create_dir_all(&output).unwrap();
    let save = |name, snapshot: &Snapshot| {
        let image = render(snapshot).unwrap_or_else(|error| panic!("{name}: {error}"));
        let scale = snapshot.scale as u32;
        assert_eq!(
            image.dimensions(),
            (
                u32::from(snapshot.size.0) * scale,
                u32::from(snapshot.size.1) * scale
            )
        );
        image.save(output.join(name)).unwrap();
    };
    for (appearance, name) in [(Appearance::Light, "light"), (Appearance::Dark, "dark")] {
        for scale in [1., 2.] {
            for tab in ["Deployments", "Variables", "Metrics", "Logs", "Settings"] {
                let mut snapshot = panel(appearance, scale);
                snapshot.canvas_databases = true;
                match tab {
                    "Logs" | "Metrics" => {
                        snapshot.logs = tab == "Logs";
                        snapshot.steps.push(Step::Click(tab.into()));
                    }
                    _ => snapshot.steps.push(Step::ClickTab(tab)),
                }
                let filename = format!("{}-{name}@{scale}x.png", tab.to_lowercase());
                save(filename, &snapshot);
            }
            let mut narrow = panel(appearance, scale);
            narrow.size = (720, 480);
            narrow.text_size = 200;
            narrow.steps = vec![
                Step::Focus("Canvas".into()),
                Step::SelectVolumeBlock,
                Step::Press("l".into()),
                Step::Press("delete".into()),
                Step::SelectManagedService,
                Step::Focus("Review changes".into()),
            ];
            save(format!("narrow-waiting-{name}@{scale}x.png"), &narrow);
            narrow
                .steps
                .extend([Step::Focus("Close".into()), Step::Press("enter".into())]);
            save(format!("narrow-back-{name}@{scale}x.png"), &narrow);
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn project_pictures() {
    use canaveral_console::model::palette::{Appearance, Contrast};
    use render::{FakeService, FakeSession, Snapshot, Step, render};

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
                refuse_edit: false,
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
        let card = colour(palette.chrome);
        let readout = match appearance {
            Appearance::Light => Rgb(0x0099_500f),
            Appearance::Dark => Rgb(0x00ed_a06a),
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
            assert_eq!(at(700, 225), colour(readout), "{context}");
            // The line that is being drawn leaves the third counter.
            let drawn = at(450, 481) == colour(palette.focus);
            assert_eq!(drawn, moment == Moment::Fits, "{context}");

            if moment == Moment::Rest {
                let columns = |(x, y): (u32, u32), color: fn([u8; 4]) -> bool| {
                    let mut found = (x * pixels..(x + 25) * pixels).filter(|&x| {
                        (y * pixels..(y + 22) * pixels).any(|y| color(image.get_pixel(x, y).0))
                    });
                    let first = found.next().expect("the mark is visible");
                    let last = found.next_back().unwrap_or(first);
                    (first as f32 / scale, last as f32 / scale)
                };
                let blue =
                    |[r, g, b, _]: [u8; 4]| b > r.saturating_add(28) && b > g.saturating_add(24);
                let green =
                    |[r, g, b, _]: [u8; 4]| g > r.saturating_add(28) && g > b.saturating_add(19);
                let amber =
                    |[r, g, b, _]: [u8; 4]| r > b.saturating_add(42) && g > b.saturating_add(32);
                for (icon, mark, expected) in [
                    (columns((199, 84), blue), columns((199, 198), green), 212.),
                    (columns((619, 142), amber), columns((619, 263), amber), 632.),
                ] {
                    let middle = |(left, right)| f32::midpoint(left, right);
                    let (icon, mark) = (middle(icon), middle(mark));
                    assert!(
                        (icon - expected).abs() <= 1.,
                        "{context}: icon centre {icon}"
                    );
                    assert!(
                        (mark - expected).abs() <= 1.,
                        "{context}: state mark centre {mark}"
                    );
                }
                let ink: fn([u8; 4]) -> bool = match appearance {
                    Appearance::Light => |[r, g, b, _]| r.max(g).max(b) < 140,
                    Appearance::Dark => |[r, g, b, _]| r.min(g).min(b) > 148,
                };
                for (name, state, expected) in [
                    (
                        columns((231, 84), ink).0,
                        columns((231, 198), green).0,
                        234.,
                    ),
                    (
                        columns((651, 142), ink).0,
                        columns((651, 263), amber).0,
                        654.,
                    ),
                ] {
                    assert!(
                        (name - expected).abs() <= 1.5,
                        "{context}: name starts at {name}"
                    );
                    assert!(
                        (state - expected).abs() <= 1.5,
                        "{context}: state starts at {state}"
                    );
                }
            }
        }
    }
    println!("snapshot: drew the canvas in both appearances");
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() {
    println!("snapshot: not run, because the renderer is only tried on macOS and Linux");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn waiting_pictures() {
    use canaveral_console::{
        canvas::ConnectionState,
        kit,
        model::{
            palette::{Appearance, Contrast, Palette, Rgb},
            route::Route,
            text::appearance as words,
            themes::BuiltIn,
        },
    };
    use gpui_kit::test::TestWindowExt as _;
    use render::{FakeService, FakeSession, Snapshot, Step, render};

    let output = std::env::var_os("CANAVERAL_THEME_SNAPSHOTS").map(std::path::PathBuf::from);
    if let Some(output) = &output {
        std::fs::create_dir_all(output).unwrap();
    }
    let save = |image: &image::RgbaImage, name: &str| {
        if let Some(output) = &output {
            image.save(output.join(name)).unwrap();
        }
    };
    let rgba = |Rgb(value): Rgb| {
        let [_, r, g, b] = value.to_be_bytes();
        [r, g, b, 255]
    };
    let appearance = Appearance::Dark;
    let change = rgba(Palette::of(appearance, Contrast::Usual).change);
    for selected in [false, true] {
        let (mut cx, window, view) =
            canvas::open(samples::sample(), appearance, (1000, 720)).unwrap();
        let change = cx.update(|cx| rgba(kit::palette(cx).change));
        cx.simulate_window_scale_factor_change(window, 2.);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                let canvas = view.canvas();
                let start = canvas
                    .visible_connections()
                    .find_map(|(id, line)| {
                        matches!(canvas.connection_state(id), Some(ConnectionState::Draft))
                            .then_some(line.start.block)
                    })
                    .expect("the sample has one waiting connection");
                view.select(selected.then_some(start), cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        let image = cx.capture_screenshot(window).unwrap();
        let name = if selected {
            "selected waiting line"
        } else {
            "waiting line"
        };
        assert!(
            image.pixels().any(|pixel| pixel.0 == change),
            "{name} lacks the change colour"
        );
    }

    let route = render::detail("canvas").unwrap();
    let mut snapshot = Snapshot {
        route,
        appearance,
        contrast: Contrast::Usual,
        session: FakeSession::SignedIn,
        service: FakeService::Healthy,
        panel: false,
        logs: false,
        offline_logs: false,
        text_size: 100,
        size: (1400, 900),
        scale: 1.,
        machines: None,
        projects: None,
        steps: ["New service", "Look up", "Add to the canvas"]
            .into_iter()
            .enumerate()
            .flat_map(|(i, label)| {
                let click = Step::Click(label.into());
                if i == 0 {
                    vec![click, Step::Type("nginx:1.29".into())]
                } else {
                    vec![click]
                }
            })
            .collect(),
        blocks: 3,
        reported: false,
        vms: 0,
        lone: false,
        canvas_databases: false,
        refuse_edit: false,
    };
    let queued = render(&snapshot).unwrap();
    save(&queued, "waiting-neutral-dark.png");
    let matches = |x, y| queued.get_pixel(x, y).0 == change;
    assert!(
        (76..92).any(|y| (568..585).any(|x| matches(x, y))),
        "waiting bar mark lacks the change colour"
    );
    let points = queued
        .enumerate_pixels()
        .filter(|(_, y, pixel)| *y >= 112 && pixel.0 == change)
        .map(|(x, y, _)| (x, y))
        .collect::<Vec<_>>();
    let (left, right) = (
        points.iter().map(|(x, _)| *x).min().unwrap_or_default(),
        points.iter().map(|(x, _)| *x).max().unwrap_or_default(),
    );
    assert!(
        right.saturating_sub(left) > 40,
        "waiting block edge lacks the change colour"
    );
    let bottom = points.iter().map(|(_, y)| *y).max().unwrap();
    let (middle, mark) = (left + 26, bottom - 23);
    let orange = |x, y| {
        let [red, green, blue, _] = queued.get_pixel(x, y).0;
        red > green.saturating_add(70) && green > blue.saturating_add(20)
    };
    assert!(
        (middle - 4..middle + 4).all(|x| orange(x, mark)),
        "the plus has a horizontal stroke"
    );
    assert!(
        (mark - 4..mark + 4).all(|y| orange(middle, y)),
        "the plus has a vertical stroke"
    );

    if output.is_none() {
        return;
    }
    snapshot.appearance = Appearance::Light;
    snapshot.steps.insert(0, Step::Theme(BuiltIn::Clay));
    save(&render(&snapshot).unwrap(), "waiting-clay.png");

    snapshot.route = render::detail("service").unwrap();
    snapshot.steps.clear();
    snapshot.service = FakeService::Filling;
    save(&render(&snapshot).unwrap(), "light-service-charts.png");

    snapshot.route = Route::Appearance;
    snapshot.service = FakeService::Mixed;
    snapshot.steps = vec![Step::DamagedAppearance, Step::Click(words::CLAY.into())];
    save(&render(&snapshot).unwrap(), "appearance-damaged.png");

    snapshot.appearance = Appearance::Dark;
    snapshot.steps = vec![
        Step::Click(words::ADD.into()),
        Step::Type("Evening".into()),
        Step::Focus(words::ACCENT.into()),
        Step::Type("#e6501b".into()),
        Step::Focus(words::SAVE.into()),
        Step::Press("enter".into()),
    ];
    save(&render(&snapshot).unwrap(), "editor-refused-orange.png");
    snapshot.size = (720, 480);
    snapshot.text_size = 200;
    snapshot.contrast = Contrast::More;
    snapshot.steps[0] = Step::Focus(words::ADD.into());
    snapshot.steps.insert(1, Step::Press("enter".into()));
    save(&render(&snapshot).unwrap(), "failed-save-200.png");
}

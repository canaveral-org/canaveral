//! Writes a screen of the Console to a PNG file.

mod render;

use std::{env, error::Error, process::ExitCode};

use canaveral_console::model::{
    palette::{Appearance, Contrast},
    route::Route,
};
use render::{
    DetailRead, FakeApp, FakeService, FakeSession, Snapshot, Step, render, render_parts,
    render_pieces,
};

const USAGE: &str = "\
Usage: cargo run --example snapshot -- <file.png> [options]

  --route <name>         The screen, such as cluster or virtual-machines, or
                         parts for the shared-kit catalogue, pieces for the
                         original sample sheet, or
                         placement, organisation, canvas, project, service,
                         new-service, vm, request, simulator or route for one
                         of the fake
                         API's, or node:ID, project:ID/ID, canvas:ID/ID and so
                         on for a real one
                         [connection]
  --appearance <name>    light or dark [light]
  --theme <name>         neutral-light, neutral-dark, clay, harbour or moss
  --private-app <state>  Show one dashboard app, closed, connecting, open or failed
  --contrast <name>      usual or more [usual]
  --session <name>       first-use, signed-out, signed-in, member, project-admin,
                         connecting, expired or unreachable, from a fake API, or saved for the
                         sign-in that the application would use [signed-out]
  --service <name>       How the service does: mixed, healthy, single (one
                         copy with a volume), filling, starting, broken,
                         waiting, stopping or stopped. An image that is looked
                         up is ready to run with healthy, and is not found with
                         broken [mixed]
  --panel <service>      Draw only the panel of the service, in that state
  --view <name>          logs or logs-offline on the service screen or panel
  --text-size <percent>  Text size from 100 to 200 [100]
  --detail-read <case>  loading, missing, refused, failed, ready, trouble, long or many on
                         a supported screen with a fake signed-in session
  --size <w>x<h>         The size of the content, in points [1280x800]
  --scale <number>       Pixels for each point [1]
  --blocks <number>      The blocks on the canvas of a project, besides
                         two secrets [12]
  --reported             A member said that a service on the canvas does not
                         work
  --vms <number>         The virtual machines beside those blocks [0]
  --lone <true|false>    A service and a volume that nothing uses as well [false]
  --canvas-databases     A canvas with two databases and a managed service
  --canvas-reference     The design's four blocks beside web's panel
  --canvas-reference-long  The reference with a long address and image
  --canvas-drafts <n>    Restore this many local volume drafts in the project
  --canvas-saved-places  Open the project with overlapping saved places
  --refuse-edit         The fake API refuses a service edit
  --machines <number>    So many made-up machines on the Cluster screen
  --projects <number>    So many made-up projects on the Projects screen

Before the screen is drawn, in the order given:
  --keys <key,key>       Press keys, such as tab,down
  --focus <name>        Tab until the named control has focus
  --click <name>         Click the control with this name
  --right-click <x>,<y>  Open the menu of what is there, in points
  --create               Apply the changes in the review, which make one service
                         that the fake API then has
  --type <text>          Type into the field with the focus, or @file for
                         what that file holds";

fn main() -> ExitCode {
    match run(env::args().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}\n\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let mut file = None;
    let mut pieces = false;
    let mut parts = false;
    let mut snapshot = Snapshot {
        route: Route::Connection,
        appearance: Appearance::Light,
        contrast: Contrast::Usual,
        session: FakeSession::SignedOut,
        service: FakeService::Mixed,
        panel: false,
        logs: false,
        offline_logs: false,
        text_size: 100,
        size: (1280, 800),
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
    };
    while let Some(argument) = arguments.next() {
        if !argument.starts_with("--") {
            file = Some(argument);
            continue;
        }
        if argument == "--create" {
            snapshot.steps.push(Step::Create);
            continue;
        }
        if argument == "--reported" {
            snapshot.reported = true;
            continue;
        }
        if argument == "--canvas-databases" {
            snapshot.canvas_databases = true;
            continue;
        }
        if matches!(
            argument.as_str(),
            "--canvas-reference" | "--canvas-reference-long"
        ) {
            snapshot.steps.push(Step::CanvasReference);
            if argument == "--canvas-reference-long" {
                snapshot.steps.push(Step::LongPanelWords);
            }
            continue;
        }
        if argument == "--canvas-saved-places" {
            snapshot.steps.push(Step::CanvasSavedPlaces);
            continue;
        }
        if argument == "--refuse-edit" {
            snapshot.refuse_edit = true;
            continue;
        }
        let value = arguments
            .next()
            .ok_or_else(|| format!("{argument} needs a value."))?;
        let unknown = || format!("{argument} does not accept {value}.");
        match argument.as_str() {
            "--canvas-drafts" => snapshot.steps.push(Step::CanvasDrafts(value.parse()?)),
            "--route" if value == "pieces" => pieces = true,
            "--route" if value == "parts" => parts = true,
            "--route" => {
                snapshot.route = Route::all()
                    .find(|route| route.title().to_lowercase().replace(' ', "-") == value)
                    .or_else(|| render::detail(&value))
                    .ok_or_else(unknown)?;
            }
            "--appearance" => {
                snapshot.appearance = match value.as_str() {
                    "light" => Appearance::Light,
                    "dark" => Appearance::Dark,
                    _ => return Err(unknown().into()),
                }
            }
            "--theme" => {
                use canaveral_console::model::themes::BuiltIn;
                let theme = BuiltIn::ALL
                    .into_iter()
                    .find(|theme| theme.key() == value)
                    .ok_or_else(unknown)?;
                snapshot.appearance = theme.theme().appearance();
                snapshot.steps.push(Step::Theme(theme));
            }
            "--contrast" => {
                snapshot.contrast = match value.as_str() {
                    "usual" => Contrast::Usual,
                    "more" => Contrast::More,
                    _ => return Err(unknown().into()),
                }
            }
            "--detail-read" => snapshot.steps.push(Step::DetailRead(match value.as_str() {
                "loading" => DetailRead::Loading,
                "missing" => DetailRead::Missing,
                "refused" => DetailRead::Refused,
                "failed" => DetailRead::Failed,
                "ready" => DetailRead::Ready,
                "trouble" => DetailRead::Trouble,
                "long" => DetailRead::Long,
                "many" => DetailRead::Many,
                _ => return Err(unknown().into()),
            })),
            "--session" => {
                snapshot.session = match value.as_str() {
                    "first-use" => FakeSession::FirstUse,
                    "signed-out" => FakeSession::SignedOut,
                    "signed-in" => FakeSession::SignedIn,
                    "member" => FakeSession::Member,
                    "project-admin" => FakeSession::ProjectAdmin,
                    "connecting" => FakeSession::Connecting,
                    "expired" => FakeSession::Expired,
                    "unreachable" => FakeSession::Unreachable,
                    "saved" => FakeSession::Saved,
                    _ => return Err(unknown().into()),
                }
            }
            "--private-app" => {
                snapshot.session = FakeSession::PrivateApp(match value.as_str() {
                    "closed" => FakeApp::Closed,
                    "connecting" => FakeApp::Connecting,
                    "open" => FakeApp::Open,
                    "failed" => FakeApp::Failed,
                    _ => return Err(unknown().into()),
                });
                snapshot.route = Route::Dashboard;
            }
            "--service" | "--panel" => {
                snapshot.service = match value.as_str() {
                    "mixed" => FakeService::Mixed,
                    "healthy" => FakeService::Healthy,
                    "filling" => FakeService::Filling,
                    "single" => FakeService::Single,
                    "starting" => FakeService::Starting,
                    "broken" => FakeService::Broken,
                    "waiting" => FakeService::Waiting,
                    "stopping" => FakeService::Stopping,
                    "stopped" => FakeService::Stopped,
                    _ => return Err(unknown().into()),
                };
                if argument == "--panel" {
                    snapshot.panel = true;
                    snapshot.session = FakeSession::SignedIn;
                }
            }
            "--size" => {
                let (width, height) = value.split_once('x').ok_or_else(unknown)?;
                snapshot.size = (
                    width.parse().map_err(|_| unknown())?,
                    height.parse().map_err(|_| unknown())?,
                );
            }
            "--view" if value == "logs" => snapshot.logs = true,
            "--view" if value == "logs-offline" => {
                snapshot.logs = true;
                snapshot.offline_logs = true;
            }
            "--text-size" => {
                snapshot.text_size = value.parse().map_err(|_| unknown())?;
                if !canaveral_console::kit::text_size::STEPS.contains(&snapshot.text_size) {
                    return Err(unknown().into());
                }
            }
            "--scale" => snapshot.scale = value.parse().map_err(|_| unknown())?,
            "--projects" => snapshot.projects = Some(value.parse().map_err(|_| unknown())?),
            "--blocks" => snapshot.blocks = value.parse().map_err(|_| unknown())?,
            "--vms" => snapshot.vms = value.parse().map_err(|_| unknown())?,
            "--lone" => snapshot.lone = value.parse().map_err(|_| unknown())?,
            "--machines" => snapshot.machines = Some(value.parse().map_err(|_| unknown())?),
            "--keys" => snapshot
                .steps
                .extend(value.split(',').map(|key| Step::Press(key.into()))),
            "--focus" => snapshot.steps.push(Step::Focus(value)),
            "--right-click" => {
                let (x, y) = value.split_once(',').ok_or_else(unknown)?;
                snapshot.steps.push(Step::RightClick(
                    x.parse().map_err(|_| unknown())?,
                    y.parse().map_err(|_| unknown())?,
                ));
            }
            "--click" => snapshot.steps.push(Step::Click(value)),
            "--type" => snapshot.steps.push(Step::Type(value)),
            _ => return Err(format!("{argument} is not an option.").into()),
        }
    }
    let file = file.ok_or("Name the file to write.")?;
    let image = if parts {
        render_parts(&snapshot)?
    } else if pieces {
        render_pieces(&snapshot)?
    } else {
        render(&snapshot)?
    };
    image.save(file)?;
    Ok(())
}

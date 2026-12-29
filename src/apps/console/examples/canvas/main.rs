//! Writes a picture of the canvas with sample blocks, or measures how long
//! its frames take.

mod measure;
mod render;
mod samples;
mod window;

use std::{env, error::Error, process::ExitCode};

use canaveral_console::model::palette::Appearance;
use render::Moment;

const USAGE: &str = "\
Usage: cargo run --example canvas -- <file.png> [options]
       cargo run --release --example canvas -- measure
       cargo run --release --example canvas -- window

  --moment <name>        rest, selected, drag, fits, refused, menu,
                         groups, map, find or arranged [rest]
  --appearance <name>    light or dark [light]
  --size <w>x<h>         Points [1000x720]
  --scale <number>       Pixels for each point [2]
  --blocks <number>      This many blocks, with two lines for each";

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
    let file = arguments.next().ok_or("Name the file to write.")?;
    if file == "measure" {
        return Ok(measure::run()?);
    }
    if file == "window" {
        return Ok(window::run()?);
    }
    let mut moment = Moment::Rest;
    let mut appearance = Appearance::Light;
    let mut size = (1000, 720);
    let mut scale = 2.;
    let mut blocks = None;
    while let Some(argument) = arguments.next() {
        let value = arguments
            .next()
            .ok_or_else(|| format!("{argument} needs a value."))?;
        let unknown = || format!("{argument} does not accept {value}.");
        match argument.as_str() {
            "--moment" => moment = Moment::named(&value).ok_or_else(unknown)?,
            "--appearance" => {
                appearance = match value.as_str() {
                    "light" => Appearance::Light,
                    "dark" => Appearance::Dark,
                    _ => return Err(unknown().into()),
                }
            }
            "--size" => {
                let (width, height) = value.split_once('x').ok_or_else(unknown)?;
                size = (width.parse()?, height.parse()?);
            }
            "--scale" => scale = value.parse()?,
            "--blocks" => blocks = Some(value.parse()?),
            _ => return Err(format!("{argument} is not an option.").into()),
        }
    }
    let sample = match blocks {
        Some(blocks) => samples::many(blocks, blocks * 2),
        None => samples::sample(),
    };
    render::render(sample, moment, appearance, size, scale)?.save(file)?;
    Ok(())
}

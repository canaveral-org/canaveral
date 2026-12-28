#![forbid(unsafe_code)]

mod cli;

use clap::Parser;
use cli::{render::Format, Args, Failure, Output};
use std::{
    io::{ErrorKind, Write},
    process::ExitCode,
};

fn main() -> ExitCode {
    cli::completion::answer();
    start()
}

#[tokio::main]
async fn start() -> ExitCode {
    let mut args = Args::parse();
    if args.json {
        args.output = Output::Json;
    }
    let (output, view) = (args.output, args.view());
    match cli::run(args).await {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some(value)) => {
            let text = view.render(&value, Format::detect(output));
            match std::io::stdout().write_all(text.as_bytes()) {
                // The reader of a pipe, such as head, has seen enough.
                Err(error) if error.kind() != ErrorKind::BrokenPipe => {
                    eprintln!("could not print the result");
                    ExitCode::from(2)
                }
                _ => ExitCode::SUCCESS,
            }
        }
        Err(Failure::Command(code)) => ExitCode::from(code),
        Err(failure) => {
            if matches!(output, Output::Json) {
                eprintln!("{}", failure.json());
            } else {
                eprintln!("{failure}");
            }
            ExitCode::from(failure.exit_code())
        }
    }
}

fn local(message: &'static str) -> Failure {
    Failure::Local(message)
}

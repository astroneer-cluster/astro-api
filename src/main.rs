use std::{env, ffi::OsStr, path::Path, process::ExitCode};

mod adapters;
mod application;
mod domain;

#[tokio::main]
async fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    match (args.next().as_deref(), args.next()) {
        (None, None) => help(),
        (Some(flag), None) if flag == OsStr::new("--help") => help(),
        (Some(command), Some(flag)) if command == OsStr::new("serve") && flag == "--config" => {
            match (args.next(), args.next()) {
                (Some(path), None) => match adapters::serve(Path::new(&path)).await {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => {
                        eprintln!("astro-api: {error}");
                        ExitCode::FAILURE
                    }
                },
                _ => usage_error(),
            }
        }
        _ => usage_error(),
    }
}

fn help() -> ExitCode {
    println!(
        "Usage: astro-api [--help]\n       astro-api serve --config <path>\n\nSee docs/SPEC.md for the management API and configuration."
    );
    ExitCode::SUCCESS
}

fn usage_error() -> ExitCode {
    eprintln!("astro-api: use --help or serve --config <path>");
    ExitCode::FAILURE
}

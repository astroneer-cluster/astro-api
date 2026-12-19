use std::{env, ffi::OsStr, process::ExitCode};

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    match (args.next().as_deref(), args.next()) {
        (None, None) => help(),
        (Some(flag), None) if flag == OsStr::new("--help") => help(),
        _ => {
            eprintln!("astro-api: the management API is planned in docs/SPEC.md");
            ExitCode::FAILURE
        }
    }
}

fn help() -> ExitCode {
    println!(
        "Usage: astro-api [--help]\n\nManagement API scaffold. See docs/SPEC.md for the planned routes."
    );
    ExitCode::SUCCESS
}

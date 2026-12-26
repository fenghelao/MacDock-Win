mod case_fan_control;

use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use clap::Parser;

use case_fan_control::{CaseFanChannel, Result, control};

#[derive(Parser)]
struct Arguments {
    helper: PathBuf,
    stop_request: PathBuf,
    control_id: String,
    fan_id: String,
    temperature_id: String,
}

fn run(args: &Arguments) -> Result<()> {
    let channel = CaseFanChannel {
        control_id: &args.control_id,
        fan_id: &args.fan_id,
        temperature_id: &args.temperature_id,
        required_temperature_name: None,
    };
    control(
        &args.helper,
        &channel,
        || Ok(args.stop_request.try_exists()?),
        |status| {
            let mut stdout = io::stdout().lock();
            serde_json::to_writer(&mut stdout, &status)?;
            writeln!(stdout)?;
            stdout.flush()?;
            Ok(())
        },
    )
}

fn main() -> ExitCode {
    match run(&Arguments::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Hardware monitor controller: {error}");
            ExitCode::FAILURE
        }
    }
}

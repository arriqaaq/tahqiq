use clap::{Parser, Subcommand};
use std::process::ExitCode;
mod cmd;
mod driver_check;
mod exit;
#[derive(Debug, Parser)]
#[command(name = "tahqiq", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Debug, Subcommand)]
enum Command {
    Inspect(cmd::inspect::Args),
    Run(cmd::run::Args),
    Check(cmd::check::Args),
    Reproduce(cmd::reproduce::Args),
    Shrink(cmd::shrink::Args),
    Causes(cmd::causes::Args),
    Enumerate(cmd::enumerate::Args),
    Regress(cmd::regress::Args),
    Handoff(cmd::handoff::Args),
    Export(cmd::export::Args),
    Report(cmd::report::Args),
    Matrix(cmd::matrix::Args),
    Selftest(cmd::selftest::Args),
    DriverCheck(driver_check::Args),
}
fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            let _ = e.print();
            return ExitCode::from(if e.use_stderr() { exit::USAGE } else { exit::PASS });
        }
    };
    match cli.command {
        Command::Run(a) => cmd::run::main(&a),
        Command::Check(a) => cmd::check::main(&a),
        Command::Inspect(a) => cmd::inspect::main(&a),
        Command::Reproduce(a) => cmd::reproduce::main(&a),
        Command::Shrink(a) => cmd::shrink::main(&a),
        Command::Causes(a) => cmd::causes::main(&a),
        Command::Enumerate(a) => cmd::enumerate::main(&a),
        Command::Regress(a) => cmd::regress::main(&a),
        Command::Handoff(a) => cmd::handoff::main(&a),
        Command::Export(a) => cmd::export::main(&a),
        Command::Report(a) => cmd::report::main(&a),
        Command::Matrix(a) => cmd::matrix::main(&a),
        Command::Selftest(a) => cmd::selftest::main(&a),
        Command::DriverCheck(args) => driver_check::run(&args),
    }
}

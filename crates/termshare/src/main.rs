mod cli;
mod daemon;
mod ipc;
mod mcp;
mod pty;
mod terminal;

fn main() -> std::process::ExitCode {
    cli::run()
}

mod cli;
mod daemon;
mod ipc;
mod mcp;
mod pty;
mod terminal;

#[tokio::main(worker_threads = 2)]
async fn main() -> std::process::ExitCode {
    cli::run().await
}

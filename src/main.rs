mod config;
mod reply;
mod server;

use rmcp::{ServiceExt, service::QuitReason, transport::stdio_pipes};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let server = server::Server::new(config::Config::from_env());
        let running = server.serve(stdio_pipes()).await?;
        if let QuitReason::JoinError(error) = running.waiting().await? {
            return Err(error.into());
        }
        Ok(())
    })
}

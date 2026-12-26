//! Stdio bridge whose lifetime is independent of each session.

mod errors;
mod tools;
pub(crate) mod types;

use rmcp::{ServiceExt, transport::stdio_pipes};

pub async fn serve(label: String) -> anyhow::Result<()> {
    let bridge = tools::Bridge::new(label).await;
    bridge.serve(stdio_pipes()).await?.waiting().await?;
    Ok(())
}

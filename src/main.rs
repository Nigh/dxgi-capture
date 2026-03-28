mod api;
mod app;
mod capture;
mod error;
mod image_util;
mod models;

use anyhow::Result;
use tracing::info;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

#[tokio::main]
async fn main() -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "dxgi_capture=info,tower_http=info".into()),
        )
        .init();

    let state = app::build_state()?;
    let router = app::build_router(state);
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], 3000));

    info!("DXGI capture service listening on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, router).await?;
    Ok(())
}

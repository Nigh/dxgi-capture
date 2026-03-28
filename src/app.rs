use std::sync::{Arc, Mutex};

use anyhow::Result;
use axum::{Router, routing::get};
use tower_http::trace::TraceLayer;

use crate::{api, capture::CaptureManager};

pub struct AppState {
    pub capture_manager: Mutex<CaptureManager>,
}

pub fn build_state() -> Result<Arc<AppState>> {
    Ok(Arc::new(AppState {
        capture_manager: Mutex::new(CaptureManager::initialize()?),
    }))
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(api::health))
        .route("/monitors", get(api::list_monitors))
        .route("/capture/full", get(api::capture_full))
        .route("/capture/region", get(api::capture_region))
        .with_state(state)
        .layer(TraceLayer::new_for_http())
}

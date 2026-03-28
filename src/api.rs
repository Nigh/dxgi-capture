use std::sync::Arc;

use axum::{Json, body::Body, extract::{Query, State}, http::Response, response::IntoResponse};
use tracing::error;

use crate::{
    error::ApiError,
    image_util::{crop_rgba, encode_png_response},
    models::{FullCaptureQuery, RegionCaptureQuery},
};

pub type AppState = Arc<crate::app::AppState>;

pub async fn health() -> impl IntoResponse {
    Json(serde_json::json!({ "status": "ok" }))
}

pub async fn list_monitors(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.capture_manager.monitors().to_vec())
}

pub async fn capture_full(State(state): State<AppState>, Query(query): Query<FullCaptureQuery>) -> Result<Response<Body>, ApiError> {
    capture_png(&state, query.display_id, None)
}

pub async fn capture_region(State(state): State<AppState>, Query(query): Query<RegionCaptureQuery>) -> Result<Response<Body>, ApiError> {
    if query.width == 0 || query.height == 0 {
        return Err(ApiError::bad_request("width and height must be greater than 0"));
    }
    capture_png(&state, query.display_id, Some((query.x, query.y, query.width, query.height)))
}

fn capture_png(state: &AppState, display_id: u32, region: Option<(u32, u32, u32, u32)>) -> Result<Response<Body>, ApiError> {
    let image = state.capture_manager.capture(display_id).map_err(|err| {
        error!("capture failed: {err:#}");
        ApiError::internal(err.to_string())
    })?;
    let image = if let Some((x, y, width, height)) = region {
        crop_rgba(&image, x, y, width, height).map_err(ApiError::from)?
    } else {
        image
    };
    encode_png_response(&image).map_err(ApiError::from)
}

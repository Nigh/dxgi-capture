use std::io::Cursor;
use std::net::SocketAddr;

use anyhow::{Context, Result, bail};
use axum::{
    Json, Router,
    body::Body,
    extract::Query,
    http::{HeaderValue, Response, StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use image::{ColorType, ImageEncoder, codecs::png::PngEncoder};
use serde::{Deserialize, Serialize};
use tower_http::trace::TraceLayer;
use tracing::{error, info};
use windows::{
    core::Interface,
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0},
            Direct3D11::{
                D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                D3D11_CREATE_DEVICE_SINGLETHREADED, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
                D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
                D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource,
                ID3D11Texture2D,
            },
            Dxgi::{
                Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
                CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
                DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTPUT_DESC, IDXGIAdapter, IDXGIAdapter1,
                IDXGIFactory1, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
            },
        },
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx},
    },
};

#[derive(Debug, Serialize)]
struct ApiError {
    error: String,
}

impl ApiError {
    fn bad_request(message: impl Into<String>) -> (StatusCode, Json<ApiError>) {
        (
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: message.into(),
            }),
        )
    }

    fn internal(message: impl Into<String>) -> (StatusCode, Json<ApiError>) {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError {
                error: message.into(),
            }),
        )
    }
}

#[derive(Debug, Clone, Serialize)]
struct MonitorInfo {
    id: u32,
    name: String,
    width: i32,
    height: i32,
    left: i32,
    top: i32,
    is_primary: bool,
}

#[derive(Debug, Deserialize)]
struct FullCaptureQuery {
    display_id: u32,
}

#[derive(Debug, Deserialize)]
struct RegionCaptureQuery {
    display_id: u32,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

#[derive(Debug, Clone)]
struct RawImage {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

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

    let app = Router::new()
        .route("/health", get(health))
        .route("/monitors", get(list_monitors))
        .route("/capture/full", get(capture_full))
        .route("/capture/region", get(capture_region))
        .layer(TraceLayer::new_for_http());

    let addr = SocketAddr::from(([127, 0, 0, 1], 3000));
    info!("DXGI capture service listening on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn health() -> impl IntoResponse {
    Json(serde_json::json!({ "status": "ok" }))
}

async fn list_monitors() -> impl IntoResponse {
    match enumerate_monitors() {
        Ok(monitors) => Json(monitors).into_response(),
        Err(err) => {
            error!("list monitors failed: {err:#}");
            ApiError::internal(err.to_string()).into_response()
        }
    }
}

async fn capture_full(Query(query): Query<FullCaptureQuery>) -> impl IntoResponse {
    match capture_monitor_png(query.display_id, None) {
        Ok(response) => response,
        Err(err) => {
            error!("full capture failed: {err:#}");
            ApiError::internal(err.to_string()).into_response()
        }
    }
}

async fn capture_region(Query(query): Query<RegionCaptureQuery>) -> impl IntoResponse {
    if query.width == 0 || query.height == 0 {
        return ApiError::bad_request("width and height must be greater than 0").into_response();
    }

    match capture_monitor_png(
        query.display_id,
        Some((query.x, query.y, query.width, query.height)),
    ) {
        Ok(response) => response,
        Err(err) => {
            error!("region capture failed: {err:#}");
            ApiError::internal(err.to_string()).into_response()
        }
    }
}

fn capture_monitor_png(
    display_id: u32,
    region: Option<(u32, u32, u32, u32)>,
) -> Result<Response<Body>> {
    let image = capture_monitor(display_id)?;
    let cropped = if let Some((x, y, width, height)) = region {
        crop_rgba(&image, x, y, width, height)?
    } else {
        image
    };

    let mut png = Vec::new();
    PngEncoder::new(Cursor::new(&mut png)).write_image(
        &cropped.rgba,
        cropped.width,
        cropped.height,
        ColorType::Rgba8.into(),
    )?;

    let mut response = Response::new(Body::from(png));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("image/png"),
    );
    Ok(response)
}

fn crop_rgba(image: &RawImage, x: u32, y: u32, width: u32, height: u32) -> Result<RawImage> {
    let right = x.checked_add(width).context("region x + width overflow")?;
    let bottom = y.checked_add(height).context("region y + height overflow")?;
    if right > image.width || bottom > image.height {
        bail!(
            "capture region out of bounds: image={}x{}, region=({}, {}) {}x{}",
            image.width,
            image.height,
            x,
            y,
            width,
            height
        );
    }

    let stride = image.width as usize * 4;
    let row_bytes = width as usize * 4;
    let mut out = vec![0u8; width as usize * height as usize * 4];
    for row in 0..height as usize {
        let src_offset = (y as usize + row) * stride + x as usize * 4;
        let dst_offset = row * row_bytes;
        out[dst_offset..dst_offset + row_bytes]
            .copy_from_slice(&image.rgba[src_offset..src_offset + row_bytes]);
    }

    Ok(RawImage {
        width,
        height,
        rgba: out,
    })
}

fn enumerate_monitors() -> Result<Vec<MonitorInfo>> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut monitors = Vec::new();
    let mut adapter_index = 0;
    let mut monitor_index = 0u32;

    loop {
        let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(adapter_index) } {
            Ok(adapter) => adapter,
            Err(_) => break,
        };

        let mut output_index = 0;
        loop {
            let output: IDXGIOutput = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => output,
                Err(_) => break,
            };
            let desc: DXGI_OUTPUT_DESC = unsafe { output.GetDesc()? };
            let name = utf16_to_string(&desc.DeviceName);
            let desktop = desc.DesktopCoordinates;
            monitors.push(MonitorInfo {
                id: monitor_index,
                name,
                width: desktop.right - desktop.left,
                height: desktop.bottom - desktop.top,
                left: desktop.left,
                top: desktop.top,
                is_primary: desktop.left == 0 && desktop.top == 0,
            });
            output_index += 1;
            monitor_index += 1;
        }
        adapter_index += 1;
    }

    if monitors.is_empty() {
        bail!("no DXGI outputs detected")
    }

    Ok(monitors)
}

fn capture_monitor(display_id: u32) -> Result<RawImage> {
    let (device, context, output) = create_device_for_output(display_id)?;
    let output1: IDXGIOutput1 = output.cast()?;
    let duplication = unsafe { output1.DuplicateOutput(&device)? };

    acquire_frame_as_rgba(&device, &context, &duplication)
}

fn create_device_for_output(display_id: u32) -> Result<(ID3D11Device, ID3D11DeviceContext, IDXGIOutput)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut adapter_index = 0;
    let mut current_display = 0u32;

    loop {
        let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(adapter_index) } {
            Ok(adapter) => adapter,
            Err(_) => break,
        };

        let mut output_index = 0;
        loop {
            let output: IDXGIOutput = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => output,
                Err(_) => break,
            };

            if current_display == display_id {
                let mut device = None;
                let mut context = None;
                let adapter_for_device: IDXGIAdapter = adapter.cast()?;
                unsafe {
                    D3D11CreateDevice(
                        Some(&adapter_for_device),
                        D3D_DRIVER_TYPE_UNKNOWN,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED,
                        Some(&[D3D_FEATURE_LEVEL_11_0]),
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )
                    .ok()
                    .context("D3D11CreateDevice failed")?;
                }
                return Ok((
                    device.context("D3D11 device was not created")?,
                    context.context("D3D11 device context was not created")?,
                    output,
                ));
            }

            output_index += 1;
            current_display += 1;
        }

        adapter_index += 1;
    }

    bail!("display_id {} not found", display_id)
}

fn acquire_frame_as_rgba(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    duplication: &IDXGIOutputDuplication,
) -> Result<RawImage> {
    let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
    let mut desktop_resource: Option<IDXGIResource> = None;

    unsafe {
        match duplication.AcquireNextFrame(500, &mut frame_info, &mut desktop_resource) {
            Ok(_) => {}
            Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                bail!("timed out waiting for next frame")
            }
            Err(err) if err.code() == DXGI_ERROR_ACCESS_LOST => {
                bail!("desktop duplication access lost, retry request")
            }
            Err(err) => return Err(err.into()),
        }
    }

    let resource = desktop_resource.context("desktop resource missing")?;
    let texture: ID3D11Texture2D = resource.cast()?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe {
        texture.GetDesc(&mut desc);
    }

    if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
        unsafe {
            let _ = duplication.ReleaseFrame();
        }
        bail!("unsupported frame pixel format: {:?}", desc.Format);
    }

    let staging_desc = D3D11_TEXTURE2D_DESC {
        Width: desc.Width,
        Height: desc.Height,
        MipLevels: 1,
        ArraySize: 1,
        Format: desc.Format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };

    let mut staging = None;
    unsafe {
        device.CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
    }
    let staging: ID3D11Texture2D = staging.context("failed to create staging texture")?;
    let staging_resource: ID3D11Resource = staging.cast()?;
    let texture_resource: ID3D11Resource = texture.cast()?;
    unsafe {
        context.CopyResource(&staging_resource, &texture_resource);
    }

    let mapped = map_texture(context, &staging)?;
    let width = desc.Width as usize;
    let height = desc.Height as usize;
    let row_pitch = mapped.RowPitch as usize;
    let src = mapped.pData as *const u8;

    let mut rgba = vec![0u8; width * height * 4];
    for y in 0..height {
        let src_row = unsafe { std::slice::from_raw_parts(src.add(y * row_pitch), width * 4) };
        let dst_row = &mut rgba[y * width * 4..(y + 1) * width * 4];
        for x in 0..width {
            let i = x * 4;
            dst_row[i] = src_row[i + 2];
            dst_row[i + 1] = src_row[i + 1];
            dst_row[i + 2] = src_row[i];
            dst_row[i + 3] = src_row[i + 3];
        }
    }

    unsafe {
        context.Unmap(&staging_resource, 0);
        duplication.ReleaseFrame()?;
    }

    Ok(RawImage {
        width: desc.Width,
        height: desc.Height,
        rgba,
    })
}

fn map_texture(
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
) -> Result<D3D11_MAPPED_SUBRESOURCE> {
    let resource: ID3D11Resource = texture.cast()?;
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        context.Map(&resource, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
    }
    Ok(mapped)
}

fn utf16_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

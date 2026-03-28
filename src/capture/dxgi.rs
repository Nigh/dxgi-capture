use anyhow::{Context, Result, bail};
use half::f16;
use tracing::{info, warn};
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
                Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC},
                CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
                DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTPUT_DESC, IDXGIAdapter, IDXGIAdapter1,
                IDXGIFactory1, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
            },
        },
    },
};

use crate::models::{MonitorInfo, MonitorKey, RawImage};

#[derive(Debug, Clone)]
pub struct OutputEntry {
    pub monitor: MonitorInfo,
    pub key: MonitorKey,
    adapter_index: u32,
    output_index: u32,
}

pub struct MonitorSession {
    display_id: u32,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
}

impl MonitorSession {
    pub fn new(entry: &OutputEntry) -> Result<Self> {
        let (device, context, output) = create_device_for_entry(entry)?;
        let output1: IDXGIOutput1 = output.cast()?;
        let duplication = unsafe { output1.DuplicateOutput(&device) }
            .with_context(|| format!(
                "DuplicateOutput failed for monitor {} (adapter={}, output={})",
                entry.monitor.name, entry.adapter_index, entry.output_index
            ))?;
        info!(
            display_id = entry.monitor.id,
            monitor = %entry.monitor.name,
            adapter_index = entry.adapter_index,
            output_index = entry.output_index,
            "monitor session initialized"
        );
        Ok(Self {
            display_id: entry.monitor.id,
            device,
            context,
            duplication,
        })
    }

    pub fn capture_frame(&mut self) -> Result<RawImage> {
        match self.capture_frame_inner() {
            Ok(image) => Ok(image),
            Err(err) if err.to_string().contains("access lost") => {
                warn!(display_id = self.display_id, "session reset required after access lost");
                bail!("topology changed: desktop duplication access lost")
            }
            Err(err) => Err(err),
        }
    }

    fn capture_frame_inner(&mut self) -> Result<RawImage> {
        let (texture, desc) = acquire_desktop_texture(&self.duplication)?;
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM && desc.Format != DXGI_FORMAT_R16G16B16A16_FLOAT {
            unsafe {
                let _ = self.duplication.ReleaseFrame();
            }
            bail!("unsupported frame pixel format: {:?}", desc.Format)
        }

        let capture_desc = build_capture_desc(&desc)?;
        info!(display_id = self.display_id, format = ?desc.Format, width = desc.Width, height = desc.Height, "capturing frame with current desktop format");

        let mut staging = None;
        unsafe {
            self.device.CreateTexture2D(&capture_desc, None, Some(&mut staging))?;
        }
        let staging: ID3D11Texture2D = staging.context("failed to create staging texture")?;
        let staging_resource: ID3D11Resource = staging.cast()?;
        let texture_resource: ID3D11Resource = texture.cast()?;
        unsafe {
            self.context.CopyResource(&staging_resource, &texture_resource);
        }

        let mapped = map_texture(&self.context, &staging)?;
        let image = match desc.Format {
            DXGI_FORMAT_B8G8R8A8_UNORM => decode_bgra8(desc.Width as usize, desc.Height as usize, mapped),
            DXGI_FORMAT_R16G16B16A16_FLOAT => decode_rgba16f_hdr_to_sdr(
                desc.Width as usize,
                desc.Height as usize,
                mapped,
            ),
            _ => unreachable!(),
        };
        unsafe {
            self.context.Unmap(&staging_resource, 0);
            self.duplication.ReleaseFrame()?;
        }
        Ok(image)
    }
}

fn build_capture_desc(desc: &D3D11_TEXTURE2D_DESC) -> Result<D3D11_TEXTURE2D_DESC> {
    if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM && desc.Format != DXGI_FORMAT_R16G16B16A16_FLOAT {
        bail!("unsupported frame pixel format: {:?}", desc.Format);
    }
    Ok(D3D11_TEXTURE2D_DESC {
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
    })
}

fn acquire_desktop_texture(duplication: &IDXGIOutputDuplication) -> Result<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC)> {
    let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
    let mut desktop_resource: Option<IDXGIResource> = None;
    unsafe {
        match duplication.AcquireNextFrame(500, &mut frame_info, &mut desktop_resource) {
            Ok(_) => {}
            Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => bail!("timed out waiting for next frame"),
            Err(err) if err.code() == DXGI_ERROR_ACCESS_LOST => bail!("desktop duplication access lost"),
            Err(err) => return Err(err.into()),
        }
    }
    let resource = desktop_resource.context("desktop resource missing")?;
    let texture: ID3D11Texture2D = resource.cast()?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    Ok((texture, desc))
}

fn map_texture(context: &ID3D11DeviceContext, texture: &ID3D11Texture2D) -> Result<D3D11_MAPPED_SUBRESOURCE> {
    let resource: ID3D11Resource = texture.cast()?;
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        context.Map(&resource, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
    }
    Ok(mapped)
}

fn decode_bgra8(width: usize, height: usize, mapped: D3D11_MAPPED_SUBRESOURCE) -> RawImage {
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
    RawImage {
        width: width as u32,
        height: height as u32,
        rgba,
    }
}

fn decode_rgba16f_hdr_to_sdr(
    width: usize,
    height: usize,
    mapped: D3D11_MAPPED_SUBRESOURCE,
) -> RawImage {
    let row_pitch = mapped.RowPitch as usize;
    let src = mapped.pData as *const u8;
    let mut rgba = vec![0u8; width * height * 4];

    for y in 0..height {
        let src_row = unsafe { std::slice::from_raw_parts(src.add(y * row_pitch), width * 8) };
        let dst_row = &mut rgba[y * width * 4..(y + 1) * width * 4];

        for x in 0..width {
            let i16 = x * 8;
            let r = read_f16(&src_row[i16..i16 + 2]);
            let g = read_f16(&src_row[i16 + 2..i16 + 4]);
            let b = read_f16(&src_row[i16 + 4..i16 + 6]);
            let a = read_f16(&src_row[i16 + 6..i16 + 8]);

            let mapped_r = linear_to_srgb8(aces_tonemap(r.max(0.0)));
            let mapped_g = linear_to_srgb8(aces_tonemap(g.max(0.0)));
            let mapped_b = linear_to_srgb8(aces_tonemap(b.max(0.0)));
            let mapped_a = (a.clamp(0.0, 1.0) * 255.0).round() as u8;

            let i8 = x * 4;
            dst_row[i8] = mapped_r;
            dst_row[i8 + 1] = mapped_g;
            dst_row[i8 + 2] = mapped_b;
            dst_row[i8 + 3] = mapped_a;
        }
    }

    RawImage {
        width: width as u32,
        height: height as u32,
        rgba,
    }
}

fn read_f16(bytes: &[u8]) -> f32 {
    let raw = u16::from_le_bytes([bytes[0], bytes[1]]);
    f16::from_bits(raw).to_f32()
}

fn aces_tonemap(x: f32) -> f32 {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    ((x * (a * x + b)) / (x * (c * x + d) + e)).clamp(0.0, 1.0)
}

fn linear_to_srgb8(x: f32) -> u8 {
    let srgb = if x <= 0.003_130_8 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
}

pub fn enumerate_outputs() -> Result<Vec<OutputEntry>> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut outputs = Vec::new();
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
            let desktop = desc.DesktopCoordinates;
            let name = utf16_to_string(&desc.DeviceName);
            let width = desktop.right - desktop.left;
            let height = desktop.bottom - desktop.top;
            outputs.push(OutputEntry {
                monitor: MonitorInfo {
                    id: monitor_index,
                    name: name.clone(),
                    width,
                    height,
                    left: desktop.left,
                    top: desktop.top,
                    is_primary: desktop.left == 0 && desktop.top == 0,
                    available: false,
                    last_error: None,
                },
                key: MonitorKey {
                    name,
                    left: desktop.left,
                    top: desktop.top,
                    width,
                    height,
                },
                adapter_index,
                output_index,
            });
            output_index += 1;
            monitor_index += 1;
        }
        adapter_index += 1;
    }
    if outputs.is_empty() { bail!("no DXGI outputs detected") }
    Ok(outputs)
}

fn create_device_for_entry(entry: &OutputEntry) -> Result<(ID3D11Device, ID3D11DeviceContext, IDXGIOutput)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let adapter: IDXGIAdapter1 = unsafe { factory.EnumAdapters1(entry.adapter_index) }
        .with_context(|| format!("EnumAdapters1 failed for adapter {}", entry.adapter_index))?;
    let output: IDXGIOutput = unsafe { adapter.EnumOutputs(entry.output_index) }
        .with_context(|| format!("EnumOutputs failed for adapter {} output {}", entry.adapter_index, entry.output_index))?;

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
        ).ok().context("D3D11CreateDevice failed")?;
    }
    Ok((
        device.context("D3D11 device was not created")?,
        context.context("D3D11 device context was not created")?,
        output,
    ))
}

fn utf16_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

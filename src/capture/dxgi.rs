use anyhow::{Context, Result, anyhow, bail};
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

use crate::models::{MonitorInfo, RawImage};

pub struct MonitorSession {
    display_id: u32,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    capture_desc: D3D11_TEXTURE2D_DESC,
}

impl MonitorSession {
    pub fn new(display_id: u32) -> Result<Self> {
        let (device, context, output) = create_device_for_output(display_id)?;
        let output1: IDXGIOutput1 = output.cast()?;
        let duplication = unsafe { output1.DuplicateOutput(&device)? };
        let capture_desc = detect_capture_desc(&duplication)?;
        info!(display_id, format = ?capture_desc.Format, "monitor session initialized");
        Ok(Self { display_id, device, context, duplication, capture_desc })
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
        if desc.Format != self.capture_desc.Format {
            unsafe {
                let _ = self.duplication.ReleaseFrame();
            }
            bail!(
                "topology changed: detected frame format changed from {:?} to {:?}",
                self.capture_desc.Format,
                desc.Format
            )
        }
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            unsafe { let _ = self.duplication.ReleaseFrame(); }
            bail!(
                "unsupported HDR/advanced color capture path for frame pixel format: {:?}",
                desc.Format
            )
        }

        let mut staging = None;
        unsafe {
            self.device.CreateTexture2D(&self.capture_desc, None, Some(&mut staging))?;
        }
        let staging: ID3D11Texture2D = staging.context("failed to create staging texture")?;
        let staging_resource: ID3D11Resource = staging.cast()?;
        let texture_resource: ID3D11Resource = texture.cast()?;
        unsafe {
            self.context.CopyResource(&staging_resource, &texture_resource);
        }

        let mapped = map_texture(&self.context, &staging)?;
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
            self.context.Unmap(&staging_resource, 0);
            self.duplication.ReleaseFrame()?;
        }
        Ok(RawImage { width: desc.Width, height: desc.Height, rgba })
    }
}

fn detect_capture_desc(duplication: &IDXGIOutputDuplication) -> Result<D3D11_TEXTURE2D_DESC> {
    let mut last_err = None;
    for _ in 0..8 {
        match acquire_desktop_texture(duplication) {
            Ok((_texture, desc)) => {
                unsafe { duplication.ReleaseFrame()?; }
                if desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM || desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                    return Ok(D3D11_TEXTURE2D_DESC {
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
                    });
                }
                last_err = Some(anyhow!("unsupported frame pixel format: {:?}", desc.Format));
            }
            Err(err) => last_err = Some(err),
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Err(last_err.unwrap_or_else(|| anyhow!("unable to detect capture format during startup")))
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

pub fn enumerate_monitors() -> Result<Vec<MonitorInfo>> {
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
            let desktop = desc.DesktopCoordinates;
            monitors.push(MonitorInfo {
                id: monitor_index,
                name: utf16_to_string(&desc.DeviceName),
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
    if monitors.is_empty() { bail!("no DXGI outputs detected") }
    Ok(monitors)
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
                    ).ok().context("D3D11CreateDevice failed")?;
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

fn utf16_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

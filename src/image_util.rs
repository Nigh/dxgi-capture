use std::io::Cursor;

use anyhow::{Context, Result, bail};
use axum::{body::Body, http::{HeaderValue, Response, header}};
use image::{ColorType, ImageEncoder, codecs::png::PngEncoder};

use crate::models::RawImage;

pub fn encode_png_response(image: &RawImage) -> Result<Response<Body>> {
    let mut png = Vec::new();
    PngEncoder::new(Cursor::new(&mut png)).write_image(
        &image.rgba,
        image.width,
        image.height,
        ColorType::Rgba8.into(),
    )?;

    let mut response = Response::new(Body::from(png));
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    Ok(response)
}

pub fn crop_rgba(image: &RawImage, x: u32, y: u32, width: u32, height: u32) -> Result<RawImage> {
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
    Ok(RawImage { width, height, rgba: out })
}

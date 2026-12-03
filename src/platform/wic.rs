//! Windows 原生 WIC (Windows Imaging Component) 图像解码、缩放与多格式编解码封装
//!
//! 实现流程：
//! 1. 不引入第三方 `image` crate（节省 1MB+ 产物体积），直接调用系统 `CLSID_WICImagingFactory`；
//! 2. 支持解码任意 WIC 图像文件（PNG/JPG/WEBP/BMP/TIFF/GIF/ICO）为统一 32-bit BGRA 像素块，
//!    并按需经 `IWICBitmapScaler`（Fant 插值）缩放；
//! 3. 支持编码落盘或编码到内存 `Vec<u8>`（PNG / JPEG / BMP），其中 JPEG 编码自动将透明像素合成至纯白底并转为 24bpp BGR；
//! 4. 所有 COM 对象仅在调用线程创建并随函数作用域即时释放，绝不跨线程共享裸指针。

use std::fs;
use std::path::Path;

use windows::Win32::Foundation::{GENERIC_READ, HGLOBAL};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatBmp, GUID_ContainerFormatJpeg,
    GUID_ContainerFormatPng, GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppBGRA, IWICBitmap,
    IWICBitmapDecoder, IWICBitmapEncoder, IWICBitmapFrameEncode, IWICBitmapScaler,
    IWICBitmapSource, IWICFormatConverter, IWICImagingFactory, IWICStream, WICBitmapDitherTypeNone,
    WICBitmapEncoderNoCache, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, GetHGlobalFromStream, IPropertyBag2,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    IStream,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::core::{GUID, HSTRING, Interface};

use crate::error::{ZephError, ZephResult};

/// WIC 输出目标容器格式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WicOutputFormat {
    Png,
    Jpeg,
    Bmp,
}

impl WicOutputFormat {
    fn container_guid(self) -> &'static GUID {
        match self {
            Self::Png => &GUID_ContainerFormatPng,
            Self::Jpeg => &GUID_ContainerFormatJpeg,
            Self::Bmp => &GUID_ContainerFormatBmp,
        }
    }
}

/// 原始 32-bit BGRA 图像像素块
#[derive(Debug, Clone)]
pub struct BgraImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// 等比计算缩放后的目标尺寸（不超过 `max_dim`）
pub fn compute_scaled_dimensions(width: u32, height: u32, max_dim: u32) -> (u32, u32) {
    if width == 0 || height == 0 || max_dim == 0 {
        return (1, 1);
    }
    let max_side = width.max(height);
    if max_side <= max_dim {
        return (width, height);
    }
    let ratio = max_dim as f64 / max_side as f64;
    let dst_w = ((width as f64) * ratio).round().max(1.0) as u32;
    let dst_h = ((height as f64) * ratio).round().max(1.0) as u32;
    (dst_w, dst_h)
}

/// 使用系统 WIC 解码任意图片文件（PNG/JPG/WEBP/BMP/TIFF/GIF/ICO）为统一 32-bit BGRA 像素块
pub fn decode_image_file_to_bgra(path: &Path) -> ZephResult<BgraImage> {
    // SAFETY: 在当前工作线程初始化 COM MTA 并在返回前成对卸载；解码尺寸与缓冲边界均做校验。
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res: ZephResult<BgraImage> = (|| {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let wide_path = HSTRING::from(path.as_os_str());
            let decoder: IWICBitmapDecoder = factory.CreateDecoderFromFilename(
                &wide_path,
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )?;
            let frame = decoder.GetFrame(0)?;
            let mut w = 0u32;
            let mut h = 0u32;
            frame.GetSize(&raw mut w, &raw mut h)?;
            if w == 0 || h == 0 || w > 16_384 || h > 16_384 {
                return Err(ZephError::Init(format!("图片尺寸异常 ({w}×{h})")));
            }
            let converter: IWICFormatConverter = factory.CreateFormatConverter()?;
            converter.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            let stride = w
                .checked_mul(4)
                .ok_or_else(|| ZephError::Init("图片步长溢出".to_string()))?;
            let total = (stride as usize)
                .checked_mul(h as usize)
                .ok_or_else(|| ZephError::Init("图片像素缓冲溢出".to_string()))?;
            let mut pixels = vec![0u8; total];
            converter.CopyPixels(core::ptr::null(), stride, &mut pixels)?;
            Ok(BgraImage {
                width: w,
                height: h,
                pixels,
            })
        })();
        if com_ok {
            CoUninitialize();
        }
        res
    }
}

/// 将 32-bit BGRA 像素编码保存到磁盘（支持 PNG / JPEG / BMP）
pub fn save_bgra_with_format(
    img: &BgraImage,
    out_path: &Path,
    format: WicOutputFormat,
    max_dim: Option<u32>,
) -> ZephResult<(u32, u32, u64)> {
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ZephError::Init(format!("创建图片输出目录失败: {e}")))?;
    }
    let (dst_w, dst_h, bytes) = encode_bgra_to_memory(img, format, max_dim)?;
    fs::write(out_path, &bytes)
        .map_err(|e| ZephError::Init(format!("写入图片 {} 失败: {e}", out_path.display())))?;
    Ok((dst_w, dst_h, bytes.len() as u64))
}

/// 在内存中将 32-bit BGRA 编码为 PNG / JPEG / BMP 字节流（零临时文件，供 PDF 与 ICO 打包复用）
pub fn encode_bgra_to_memory(
    img: &BgraImage,
    format: WicOutputFormat,
    max_dim: Option<u32>,
) -> ZephResult<(u32, u32, Vec<u8>)> {
    if img.width == 0 || img.height == 0 {
        return Err(ZephError::Init("无效的空图片尺寸".to_string()));
    }
    let expected_len = (img.width as usize)
        .saturating_mul(img.height as usize)
        .saturating_mul(4);
    if img.pixels.len() < expected_len {
        return Err(ZephError::Init("图像像素缓冲长度不足".to_string()));
    }

    let (dst_w, dst_h) = match max_dim {
        Some(limit) => compute_scaled_dimensions(img.width, img.height, limit),
        None => (img.width, img.height),
    };

    // JPEG / BMP 不保留透明通道时预先合成至纯白底，避免透明 PNG 转 JPG 变黑底
    let flattened_pixels: Option<Vec<u8>> = if format == WicOutputFormat::Jpeg {
        let mut flat = Vec::with_capacity(expected_len);
        for px in img.pixels[..expected_len].as_chunks::<4>().0 {
            let a = px[3] as u32;
            let inv = 255 - a;
            let b = ((px[0] as u32 * a + 255 * inv) / 255) as u8;
            let g = ((px[1] as u32 * a + 255 * inv) / 255) as u8;
            let r = ((px[2] as u32 * a + 255 * inv) / 255) as u8;
            flat.extend_from_slice(&[b, g, r, 255]);
        }
        Some(flat)
    } else {
        None
    };
    let src_slice = flattened_pixels
        .as_deref()
        .unwrap_or(&img.pixels[..expected_len]);
    let stride = img.width * 4;

    // SAFETY: 在当前线程配对初始化/卸载 COM；通过 CreateStreamOnHGlobal(..., true) 由 IStream 自动托管内存释放。
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res: ZephResult<Vec<u8>> = (|| {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let src_bmp: IWICBitmap = factory.CreateBitmapFromMemory(
                img.width,
                img.height,
                &GUID_WICPixelFormat32bppBGRA,
                stride,
                src_slice,
            )?;

            let scaled: IWICBitmapSource = if dst_w != img.width || dst_h != img.height {
                let scaler: IWICBitmapScaler = factory.CreateBitmapScaler()?;
                scaler.Initialize(&src_bmp, dst_w, dst_h, WICBitmapInterpolationModeFant)?;
                scaler.cast()?
            } else {
                src_bmp.cast()?
            };

            let (source_to_write, mut target_fmt) = if format == WicOutputFormat::Jpeg {
                let conv: IWICFormatConverter = factory.CreateFormatConverter()?;
                conv.Initialize(
                    &scaled,
                    &GUID_WICPixelFormat24bppBGR,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )?;
                (
                    conv.cast::<IWICBitmapSource>()?,
                    GUID_WICPixelFormat24bppBGR,
                )
            } else {
                (scaled, GUID_WICPixelFormat32bppBGRA)
            };

            let istream: IStream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
            let wic_stream: IWICStream = factory.CreateStream()?;
            wic_stream.InitializeFromIStream(&istream)?;

            let encoder: IWICBitmapEncoder =
                factory.CreateEncoder(format.container_guid(), core::ptr::null())?;
            encoder.Initialize(&wic_stream, WICBitmapEncoderNoCache)?;

            let mut frame: Option<IWICBitmapFrameEncode> = None;
            let mut props: Option<IPropertyBag2> = None;
            encoder.CreateNewFrame(&raw mut frame, &raw mut props)?;
            let frame = frame.ok_or_else(|| ZephError::Init("创建 WIC 编码帧失败".to_string()))?;

            frame.Initialize(props.as_ref())?;
            frame.SetSize(dst_w, dst_h)?;
            frame.SetPixelFormat(&raw mut target_fmt)?;
            frame.WriteSource(&source_to_write, core::ptr::null())?;
            frame.Commit()?;
            encoder.Commit()?;

            let hglobal = GetHGlobalFromStream(&istream)?;
            let byte_len = GlobalSize(hglobal);
            if byte_len == 0 {
                return Err(ZephError::Init("WIC 编码输出为空".to_string()));
            }
            let ptr = GlobalLock(hglobal);
            if ptr.is_null() {
                return Err(ZephError::Init("锁定 WIC 内存流失败".to_string()));
            }
            let copied = core::slice::from_raw_parts(ptr.cast::<u8>(), byte_len).to_vec();
            let _ = GlobalUnlock(hglobal);
            Ok(copied)
        })();
        if com_ok {
            CoUninitialize();
        }
        let data = res?;
        Ok((dst_w, dst_h, data))
    }
}

/// 使用系统 WIC 将 BGRA 像素缩放（若超限）并编码保存为 PNG，返回落盘字节大小与最终宽高
pub fn save_bgra_as_png(
    img: &BgraImage,
    out_path: &Path,
    max_dim: u32,
) -> ZephResult<(u32, u32, u64)> {
    save_bgra_with_format(img, out_path, WicOutputFormat::Png, Some(max_dim))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_scaled_dimensions_should_handle_zero_small_and_extreme_aspect_ratios() {
        assert_eq!(compute_scaled_dimensions(0, 100, 320), (1, 1));
        assert_eq!(compute_scaled_dimensions(100, 0, 320), (1, 1));
        assert_eq!(compute_scaled_dimensions(100, 100, 0), (1, 1));

        // 小于最大边保持原尺寸不变
        assert_eq!(compute_scaled_dimensions(200, 150, 320), (200, 150));

        // 横图与竖图等比缩放
        assert_eq!(compute_scaled_dimensions(1920, 1080, 320), (320, 180));
        assert_eq!(compute_scaled_dimensions(1080, 1920, 320), (180, 320));

        // 极端细长比例不得缩为 0
        assert_eq!(compute_scaled_dimensions(4000, 1, 100), (100, 1));
    }
}

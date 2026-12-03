//! Windows 原生 WIC (Windows Imaging Component) 图像缩放与 PNG 编解码封装
//!
//! 实现流程：
//! 1. 不引入第三方 `image` crate（节省 1MB+ 产物体积），直接调用系统 `CLSID_WICImagingFactory`；
//! 2. 将从剪贴板捕获的原始 BGRA 像素块包装为 `IWICBitmap`，若宽高超过阈值则通过
//!    `IWICBitmapScaler`（Fant 插值）按比例生成轻量缩略图，再经 `IWICBitmapEncoder(GUID_ContainerFormatPng)` 落盘；
//! 3. 所有 COM 对象仅在调用线程创建并随函数作用域即时释放，绝不跨线程共享裸指针。

use std::fs;
use std::path::Path;

use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA, IWICBitmap,
    IWICBitmapEncoder, IWICBitmapFrameEncode, IWICBitmapScaler, IWICBitmapSource,
    IWICImagingFactory, IWICStream, WICBitmapEncoderNoCache, WICBitmapInterpolationModeFant,
};
use windows::Win32::System::Com::StructuredStorage::IPropertyBag2;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::{HSTRING, Interface};

use crate::error::{ZephError, ZephResult};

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

/// 使用系统 WIC 将 BGRA 像素缩放（若超限）并编码保存为 PNG，返回落盘字节大小与最终宽高
pub fn save_bgra_as_png(
    img: &BgraImage,
    out_path: &Path,
    max_dim: u32,
) -> ZephResult<(u32, u32, u64)> {
    if img.width == 0 || img.height == 0 {
        return Err(ZephError::Init("无效的空图片尺寸".to_string()));
    }
    let expected_len = (img.width as usize)
        .saturating_mul(img.height as usize)
        .saturating_mul(4);
    if img.pixels.len() < expected_len {
        return Err(ZephError::Init("图像像素缓冲长度不足".to_string()));
    }

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ZephError::Init(format!("创建图片缓存目录失败: {e}")))?;
    }

    let (dst_w, dst_h) = compute_scaled_dimensions(img.width, img.height, max_dim);
    let stride = img.width * 4;

    // SAFETY: 在当前线程初始化 COM 并在函数结束时成对卸载，所有 WIC COM 调用参数边界已校验。
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res: ZephResult<()> = (|| {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let src_bmp: IWICBitmap = factory.CreateBitmapFromMemory(
                img.width,
                img.height,
                &GUID_WICPixelFormat32bppBGRA,
                stride,
                &img.pixels[..expected_len],
            )?;

            let source_to_write: IWICBitmapSource = if dst_w != img.width || dst_h != img.height {
                let scaler: IWICBitmapScaler = factory.CreateBitmapScaler()?;
                scaler.Initialize(&src_bmp, dst_w, dst_h, WICBitmapInterpolationModeFant)?;
                scaler.cast()?
            } else {
                src_bmp.cast()?
            };

            let stream: IWICStream = factory.CreateStream()?;
            let wide_path = HSTRING::from(out_path.as_os_str());
            stream.InitializeFromFilename(&wide_path, GENERIC_WRITE.0)?;

            let encoder: IWICBitmapEncoder =
                factory.CreateEncoder(&GUID_ContainerFormatPng, core::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;

            let mut frame: Option<IWICBitmapFrameEncode> = None;
            let mut props: Option<IPropertyBag2> = None;
            encoder.CreateNewFrame(&raw mut frame, &raw mut props)?;
            let frame = frame.ok_or_else(|| ZephError::Init("创建 WIC PNG 帧失败".to_string()))?;

            frame.Initialize(props.as_ref())?;
            frame.SetSize(dst_w, dst_h)?;
            let mut fmt = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&raw mut fmt)?;
            frame.WriteSource(&source_to_write, core::ptr::null())?;
            frame.Commit()?;
            encoder.Commit()?;
            Ok(())
        })();

        if com_ok {
            CoUninitialize();
        }
        res?;
    }

    let file_size = fs::metadata(out_path).map(|m| m.len()).unwrap_or(0);
    Ok((dst_w, dst_h, file_size))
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

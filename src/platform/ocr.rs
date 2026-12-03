//! Windows 10/11 原生离线光学字符识别（`Windows.Media.Ocr` WinRT 引擎）
//!
//! 实现流程：
//! 1. 将剪贴板 32-bit BGRA 内存位图（零磁盘开销封装为标准 top-down 32bpp BMP 字节流）或本地图片文件字节写入
//!    WinRT `InMemoryRandomAccessStream`，交由 `BitmapDecoder` 解码为 `SoftwareBitmap`；
//! 2. 优先按用户系统首选语言创建 `OcrEngine::TryCreateFromUserProfileLanguages()`，若不可用则自动回退探测
//!    系统已安装的简体中文 (`zh-Hans-CN`) / 英文 (`en-US`) 语言包；
//! 3. 对识别出的多行文本执行「汉字间多余空格智能消融」，消除 Windows OCR 在中文字符间偶发插入的空格，同时保留英文单词间距。

use std::fs;
use std::path::{Path, PathBuf};

use windows::Globalization::Language;
use windows::Graphics::Imaging::BitmapDecoder;
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::core::HSTRING;

use crate::error::{ZephError, ZephResult};
use crate::platform::wic::BgraImage;

/// 待执行 OCR 识图的图片来源
#[derive(Debug, Clone)]
pub enum OcrImageSource {
    /// 来自剪贴板 `CF_BITMAP` 的内存 32-bit BGRA 位图
    Bitmap(BgraImage),
    /// 来自剪贴板 `CF_HDROP` 或磁盘的图片文件路径
    File(PathBuf),
}

/// 将内存 32-bit BGRA 图像封装为标准 Top-Down BMP 字节流（零压缩开销、零临时文件）
pub fn encode_bgra_to_bmp_bytes(img: &BgraImage) -> ZephResult<Vec<u8>> {
    if img.width == 0 || img.height == 0 {
        return Err(ZephError::Init("无效的空图片尺寸".to_string()));
    }
    let pixel_bytes = (img.width as usize)
        .checked_mul(img.height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| ZephError::Init("图片尺寸溢出".to_string()))?;
    if img.pixels.len() < pixel_bytes {
        return Err(ZephError::Init("图片像素缓冲区长度不足".to_string()));
    }

    let total_size = 54usize
        .checked_add(pixel_bytes)
        .ok_or_else(|| ZephError::Init("BMP 体积溢出".to_string()))?;
    let total_u32 = u32::try_from(total_size)
        .map_err(|_| ZephError::Init("图片过大，无法编码为 BMP 流".to_string()))?;
    let width_i32 =
        i32::try_from(img.width).map_err(|_| ZephError::Init("图片宽度超限".to_string()))?;
    let neg_height_i32 =
        -(i32::try_from(img.height).map_err(|_| ZephError::Init("图片高度超限".to_string()))?);

    let mut out = Vec::with_capacity(total_size);
    // 14 字节 BITMAPFILEHEADER
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&total_u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    // 40 字节 BITMAPINFOHEADER（负高度表示 top-down 顺序，与 BgraImage 行序完全一致）
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&width_i32.to_le_bytes());
    out.extend_from_slice(&neg_height_i32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]); // 分辨率与调色板置 0
    out.extend_from_slice(&img.pixels[..pixel_bytes]);
    Ok(out)
}

/// 识别图片来源（剪贴板位图或磁盘图片文件）中的文字，在后台 IO 线程中调用
pub fn recognize_source(source: &OcrImageSource) -> ZephResult<String> {
    match source {
        OcrImageSource::Bitmap(img) => {
            let bmp = encode_bgra_to_bmp_bytes(img)?;
            recognize_encoded_image_bytes(&bmp)
        }
        OcrImageSource::File(path) => recognize_image_file(path),
    }
}

/// 读取任意 Windows WIC 支持的本地图片文件并执行系统原生离线 OCR
pub fn recognize_image_file(path: &Path) -> ZephResult<String> {
    let bytes = fs::read(path)?;
    if bytes.is_empty() {
        return Err(ZephError::Init("图片文件为空".to_string()));
    }
    recognize_encoded_image_bytes(&bytes)
}

/// 对任意编码格式图像字节（BMP / PNG / JPG / WEBP / TIFF）执行 WinRT 离线 OCR
pub fn recognize_encoded_image_bytes(image_bytes: &[u8]) -> ZephResult<String> {
    // SAFETY: 在后台工作线程初始化 WinRT MTA 套间并在作用域结束时配对释放。
    let ro_inited = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
    let res = recognize_encoded_inner(image_bytes);
    if ro_inited {
        // SAFETY: 与本次成功调用的 RoInitialize 配对卸载。
        unsafe {
            RoUninitialize();
        }
    }
    res
}

fn recognize_encoded_inner(image_bytes: &[u8]) -> ZephResult<String> {
    let stream = InMemoryRandomAccessStream::new()
        .map_err(|e| ZephError::Init(format!("创建 WinRT 内存流失败: {e}")))?;
    let writer = DataWriter::CreateDataWriter(&stream)
        .map_err(|e| ZephError::Init(format!("创建 WinRT DataWriter 失败: {e}")))?;
    writer
        .WriteBytes(image_bytes)
        .map_err(|e| ZephError::Init(format!("写入图像字节流失败: {e}")))?;
    writer
        .StoreAsync()
        .map_err(|e| ZephError::Init(format!("提交图像流失败: {e}")))?
        .join()
        .map_err(|e| ZephError::Init(format!("等待图像流提交失败: {e}")))?;
    let _ = writer.DetachStream();
    stream
        .Seek(0)
        .map_err(|e| ZephError::Init(format!("重置图像流偏移失败: {e}")))?;

    let decoder = BitmapDecoder::CreateAsync(&stream)
        .map_err(|e| ZephError::Init(format!("创建 WinRT 图像解码器失败: {e}")))?
        .join()
        .map_err(|e| ZephError::Init(format!("解码截图位图失败: {e}")))?;
    let bitmap = decoder
        .GetSoftwareBitmapAsync()
        .map_err(|e| ZephError::Init(format!("获取 SoftwareBitmap 失败: {e}")))?
        .join()
        .map_err(|e| ZephError::Init(format!("转换 SoftwareBitmap 失败: {e}")))?;

    let engine = create_best_ocr_engine()?;
    let ocr_result = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| ZephError::Init(format!("启动系统 OCR 失败: {e}")))?
        .join()
        .map_err(|e| ZephError::Init(format!("执行系统 OCR 失败: {e}")))?;

    let lines_view = ocr_result
        .Lines()
        .map_err(|e| ZephError::Init(format!("读取 OCR 文本行失败: {e}")))?;
    let count = lines_view.Size().unwrap_or(0);
    let mut lines = Vec::with_capacity(count as usize);
    for idx in 0..count {
        if let Ok(line) = lines_view.GetAt(idx)
            && let Ok(text) = line.Text()
        {
            lines.push(text.to_string_lossy());
        }
    }

    let cleaned = normalize_ocr_lines(&lines);
    if cleaned.is_empty() {
        return Err(ZephError::Init("未在截图中识别到文字内容".to_string()));
    }
    Ok(cleaned)
}

fn create_best_ocr_engine() -> ZephResult<OcrEngine> {
    if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() {
        return Ok(engine);
    }
    for tag in ["zh-Hans-CN", "zh-CN", "en-US"] {
        if let Ok(lang) = Language::CreateLanguage(&HSTRING::from(tag))
            && OcrEngine::IsLanguageSupported(&lang).unwrap_or(false)
            && let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang)
        {
            return Ok(engine);
        }
    }
    if let Ok(langs) = OcrEngine::AvailableRecognizerLanguages()
        && langs.Size().unwrap_or(0) > 0
        && let Ok(first) = langs.GetAt(0)
        && let Ok(engine) = OcrEngine::TryCreateFromLanguage(&first)
    {
        return Ok(engine);
    }
    Err(ZephError::Init(
        "当前 Windows 未安装可用的系统 OCR 语言包".to_string(),
    ))
}

/// 清理 Windows `Media.Ocr` 在中文字符间插入的多余空格，同时保留英文词间正常空格
pub fn normalize_ocr_lines(lines: &[String]) -> String {
    let mut cleaned_lines = Vec::with_capacity(lines.len());
    for raw in lines {
        let line = collapse_cjk_inner_spaces(raw);
        if !line.is_empty() {
            cleaned_lines.push(line);
        }
    }
    cleaned_lines.join("\n")
}

fn collapse_cjk_inner_spaces(line: &str) -> String {
    let chars: Vec<char> = line.trim().chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == ' ' {
            let prev = out.chars().next_back();
            let mut next_idx = i + 1;
            while next_idx < chars.len() && chars[next_idx] == ' ' {
                next_idx += 1;
            }
            let next = chars.get(next_idx).copied();
            if matches!((prev, next), (Some(p), Some(n)) if is_cjk_char(p) && is_cjk_char(n)) {
                i = next_idx;
                continue;
            }
            out.push(' ');
            i = next_idx;
        } else {
            out.push(ch);
            i += 1;
        }
    }
    out.trim().to_string()
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3000..=0x303F
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_ocr_lines_should_remove_cjk_inner_spaces_while_keeping_english_spaces() {
        let lines = vec![
            "你 好  ZephBar 闪 念 世 界 ！".to_string(),
            "Hello   world   from Rust".to_string(),
            "   ".to_string(),
        ];
        assert_eq!(
            normalize_ocr_lines(&lines),
            "你好 ZephBar 闪念世界！\nHello world from Rust"
        );
    }

    #[test]
    fn encode_bgra_to_bmp_bytes_should_produce_valid_top_down_header() {
        let img = BgraImage {
            width: 4,
            height: 2,
            pixels: vec![0xFF; 4 * 2 * 4],
        };
        let bmp = encode_bgra_to_bmp_bytes(&img).unwrap();
        assert_eq!(&bmp[0..2], b"BM");
        assert_eq!(bmp.len(), 54 + 32);
        let h = i32::from_le_bytes([bmp[22], bmp[23], bmp[24], bmp[25]]);
        assert_eq!(h, -2);
    }
}

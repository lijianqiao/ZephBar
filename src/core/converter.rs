//! 离线格式转换路由、防覆盖唯一命名、纯 Rust PDF 1.4 封装与多尺寸 ICO 容器（Pure Safe Rust）
//!
//! 实现流程：
//! 1. 根据输入文件路径列表的扩展名与数量，推断所有可靠的目标转换方案（图片互转、多图合并 PDF、PDF 转图片、
//!    Office/WPS 文档转 PDF 及 Microsoft Word PDF 转 `.docx`）；明确舍弃易乱码的 PDF → Excel/PPT；
//! 2. `resolve_unique_output_path` / `resolve_unique_output_dir` 在目标已存在时自动追加 `(1)`、`(2)` 序号，绝不覆盖原文件；
//! 3. 纯 Rust 实现标准 PDF 1.4 `/DCTDecode` 图像封装器与 PNG-in-ICO 多尺寸图标打包器，零第三方重型库体积。

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::error::{ZephError, ZephResult};

/// 支持的离线格式转换目标
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertTarget {
    Png,
    Jpg,
    Bmp,
    Ico,
    /// 单张或多张图片合并封装为标准 PDF
    ImagesToPdf,
    /// PDF 逐页导出为高清 PNG
    PdfToPng,
    /// PDF 逐页导出为高清 JPG
    PdfToJpg,
    /// 调用本机 Microsoft Word 将文字型 PDF 转为 `.docx`
    PdfToDocx,
    /// 调用本机 Microsoft Office / WPS 将 Word/Excel/PPT 转为 PDF
    OfficeToPdf,
}

impl ConvertTarget {
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Png => "转为 PNG",
            Self::Jpg => "转为 JPG",
            Self::Bmp => "转为 BMP",
            Self::Ico => "转为 ICO",
            Self::ImagesToPdf => "转为 PDF",
            Self::PdfToPng => "导出为 PNG",
            Self::PdfToJpg => "导出为 JPG",
            Self::PdfToDocx => "转为 Word",
            Self::OfficeToPdf => "转为 PDF",
        }
    }
}

/// 单条可执行的格式转换候选项
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertSuggestion {
    pub sources: Vec<PathBuf>,
    pub target: ConvertTarget,
    pub title: String,
    pub subtitle: String,
}

pub fn is_image_path(path: &Path) -> bool {
    ext_lower(path).is_some_and(|ext| {
        matches!(
            ext.as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "bmp" | "tif" | "tiff" | "gif" | "ico"
        )
    })
}

pub fn is_pdf_path(path: &Path) -> bool {
    ext_lower(path).is_some_and(|ext| ext == "pdf")
}

pub fn is_office_path(path: &Path) -> bool {
    ext_lower(path).is_some_and(|ext| {
        matches!(
            ext.as_str(),
            "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx"
        )
    })
}

/// 根据文件列表推断全部可用转换动作（供 10 秒剪贴板感知、`/conv` 与 `Tab` 二级菜单共用）
pub fn suggest_conversions(paths: &[PathBuf]) -> Vec<ConvertSuggestion> {
    let valid: Vec<PathBuf> = paths.iter().filter(|p| p.is_file()).cloned().collect();
    if valid.is_empty() {
        return Vec::new();
    }

    // 1. 多张图片（2..=100）：合并为单个 PDF 或批量互转
    if valid.len() > 1 && valid.len() <= 100 && valid.iter().all(|p| is_image_path(p)) {
        let count = valid.len();
        return vec![
            ConvertSuggestion {
                sources: valid.clone(),
                target: ConvertTarget::ImagesToPdf,
                title: format!("合并 {count} 张图片为单个 PDF"),
                subtitle: "纯离线原生封装，保存至首张图片所在目录（绝不覆盖原文件）".to_string(),
            },
            ConvertSuggestion {
                sources: valid.clone(),
                target: ConvertTarget::Png,
                title: format!("批量转换 {count} 张图片为 PNG"),
                subtitle: "使用 Windows 原生 WIC 离线转换至同目录".to_string(),
            },
            ConvertSuggestion {
                sources: valid,
                target: ConvertTarget::Jpg,
                title: format!("批量转换 {count} 张图片为 JPG"),
                subtitle: "使用 Windows 原生 WIC 离线转换至同目录（透明底自动白底合成）"
                    .to_string(),
            },
        ];
    }

    // 2. 单文件精准匹配
    let first = &valid[0];
    let name = first
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("文件")
        .to_string();
    let ext = ext_lower(first).unwrap_or_default();

    if is_image_path(first) {
        let mut out = Vec::new();
        if ext != "png" {
            out.push(ConvertSuggestion {
                sources: vec![first.clone()],
                target: ConvertTarget::Png,
                title: format!("将 {name} 转换为 PNG"),
                subtitle: "Windows 原生 WIC 无损离线转换 · 输出至原目录".to_string(),
            });
        }
        if ext != "jpg" && ext != "jpeg" {
            out.push(ConvertSuggestion {
                sources: vec![first.clone()],
                target: ConvertTarget::Jpg,
                title: format!("将 {name} 转换为 JPG"),
                subtitle: "Windows 原生 WIC 离线转换 · 输出至原目录".to_string(),
            });
        }
        out.push(ConvertSuggestion {
            sources: vec![first.clone()],
            target: ConvertTarget::ImagesToPdf,
            title: format!("将 {name} 转换为 PDF"),
            subtitle: "纯原生离线封装标准 PDF · 输出至原目录".to_string(),
        });
        if ext != "ico" {
            out.push(ConvertSuggestion {
                sources: vec![first.clone()],
                target: ConvertTarget::Ico,
                title: format!("将 {name} 转换为 ICO 多尺寸图标"),
                subtitle: "自动生成 16/32/48/256px 标准 Windows 图标 · 输出至原目录".to_string(),
            });
        }
        if ext != "bmp" {
            out.push(ConvertSuggestion {
                sources: vec![first.clone()],
                target: ConvertTarget::Bmp,
                title: format!("将 {name} 转换为 BMP"),
                subtitle: "Windows 原生 WIC 离线转换 · 输出至原目录".to_string(),
            });
        }
        return out;
    }

    if is_pdf_path(first) {
        return vec![
            ConvertSuggestion {
                sources: vec![first.clone()],
                target: ConvertTarget::PdfToPng,
                title: format!("将 {name} 逐页导出为 PNG 图片"),
                subtitle: "调用系统原生 Windows.Data.Pdf 2× 高清渲染 · 输出至同名 _pages 目录"
                    .to_string(),
            },
            ConvertSuggestion {
                sources: vec![first.clone()],
                target: ConvertTarget::PdfToJpg,
                title: format!("将 {name} 逐页导出为 JPG 图片"),
                subtitle: "调用系统原生 Windows.Data.Pdf 高清渲染 · 输出至同名 _pages 目录"
                    .to_string(),
            },
            ConvertSuggestion {
                sources: vec![first.clone()],
                target: ConvertTarget::PdfToDocx,
                title: format!("将 {name} 转换为 Word (.docx)"),
                subtitle: "后台静默调用本机 Microsoft Word PDF 重排引擎（适合文字型 PDF）"
                    .to_string(),
            },
        ];
    }

    if is_office_path(first) {
        return vec![ConvertSuggestion {
            sources: vec![first.clone()],
            target: ConvertTarget::OfficeToPdf,
            title: format!("将 {name} 转换为 PDF"),
            subtitle: "后台无窗口调用本机 Microsoft Office / WPS 原样排版导出至同目录".to_string(),
        }];
    }

    Vec::new()
}

/// 生成绝不覆盖已有文件的唯一目标文件路径（例如 `a.pdf` 已存在则返回 `a (1).pdf`）
pub fn resolve_unique_output_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let clean_ext = ext.trim_start_matches('.');
    let first = dir.join(format!("{stem}.{clean_ext}"));
    if !first.exists() {
        return first;
    }
    for n in 1u32..=9999 {
        let candidate = dir.join(format!("{stem} ({n}).{clean_ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}_out.{clean_ext}"))
}

/// 生成绝不覆盖已有目录的唯一输出文件夹路径（供 PDF 多页导出使用）
pub fn resolve_unique_output_dir(parent: &Path, folder_name: &str) -> PathBuf {
    let first = parent.join(folder_name);
    if !first.exists() {
        return first;
    }
    for n in 1u32..=9999 {
        let candidate = parent.join(format!("{folder_name} ({n})"));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{folder_name}_out"))
}

/// 纯 Rust 构建标准 PDF 1.4 文档：将一组 `(px_w, px_h, jpeg_bytes)` 页面按原比例封装为 `/DCTDecode` 图像页
pub fn build_jpeg_pdf(pages: &[(u32, u32, Vec<u8>)]) -> ZephResult<Vec<u8>> {
    if pages.is_empty() {
        return Err(ZephError::Init("没有可写入 PDF 的图片页面".to_string()));
    }

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let mut offsets: Vec<usize> = Vec::with_capacity(2 + pages.len() * 3);
    offsets.push(0); // 对象 0（xref 空闲头）

    let push_obj = |buf: &mut Vec<u8>, offs: &mut Vec<usize>, id: usize, body: &[u8]| {
        offs.push(buf.len());
        let header = format!("{id} 0 obj\n");
        buf.extend_from_slice(header.as_bytes());
        buf.extend_from_slice(body);
        buf.extend_from_slice(b"\nendobj\n");
    };

    // 对象 1: Catalog
    push_obj(
        &mut pdf,
        &mut offsets,
        1,
        b"<< /Type /Catalog /Pages 2 0 R >>",
    );

    // 对象 2: Pages（每页占 3 个对象：Page, Content, Image XObject，起始 ID 为 3）
    let mut kids = String::new();
    for idx in 0..pages.len() {
        let page_obj_id = 3 + idx * 3;
        let _ = write!(&mut kids, "{page_obj_id} 0 R ");
    }
    let pages_dict = format!("<< /Type /Pages /Kids [ {kids}] /Count {} >>", pages.len());
    push_obj(&mut pdf, &mut offsets, 2, pages_dict.as_bytes());

    for (idx, (px_w, px_h, jpeg)) in pages.iter().enumerate() {
        let w = (*px_w).max(1) as f64;
        let h = (*px_h).max(1) as f64;
        // 统一以 A4 宽度 595.28pt 为上限按原图长宽比计算页面逻辑点数，避免超长图被裁切
        let page_w = w.min(595.28);
        let page_h = page_w * (h / w);

        let page_id = 3 + idx * 3;
        let content_id = page_id + 1;
        let img_id = page_id + 2;

        let page_body = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_w:.2} {page_h:.2}] \
             /Resources << /XObject << /Im0 {img_id} 0 R >> >> /Contents {content_id} 0 R >>"
        );
        push_obj(&mut pdf, &mut offsets, page_id, page_body.as_bytes());

        let draw_cmd = format!("q {page_w:.2} 0 0 {page_h:.2} 0 0 cm /Im0 Do Q");
        let content_body = format!(
            "<< /Length {} >>\nstream\n{draw_cmd}\nendstream",
            draw_cmd.len()
        );
        push_obj(&mut pdf, &mut offsets, content_id, content_body.as_bytes());

        let mut img_body = Vec::with_capacity(160 + jpeg.len());
        let img_header = format!(
            "<< /Type /XObject /Subtype /Image /Width {} /Height {} \
             /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            (*px_w).max(1),
            (*px_h).max(1),
            jpeg.len()
        );
        img_body.extend_from_slice(img_header.as_bytes());
        img_body.extend_from_slice(jpeg);
        img_body.extend_from_slice(b"\nendstream");
        push_obj(&mut pdf, &mut offsets, img_id, &img_body);
    }

    let xref_offset = pdf.len();
    let xref_header = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len());
    pdf.extend_from_slice(xref_header.as_bytes());
    for &off in &offsets[1..] {
        let entry = format!("{off:010} 00000 n \n");
        pdf.extend_from_slice(entry.as_bytes());
    }

    let trailer = format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
        offsets.len()
    );
    pdf.extend_from_slice(trailer.as_bytes());
    Ok(pdf)
}

/// 将多尺寸 PNG 字节层打包为标准 Windows `.ico` 图标文件（Vista+ / Win10 / Win11 原生 PNG-in-ICO 格式）
pub fn encode_png_layers_as_ico(layers: &[(u32, Vec<u8>)]) -> ZephResult<Vec<u8>> {
    if layers.is_empty() {
        return Err(ZephError::Init("ICO 图标图层不能为空".to_string()));
    }
    let count =
        u16::try_from(layers.len()).map_err(|_| ZephError::Init("ICO 图层数量超限".to_string()))?;
    let header_len = 6usize + layers.len() * 16;
    let total_payload: usize = layers.iter().map(|(_, b)| b.len()).sum();
    let mut out = Vec::with_capacity(header_len + total_payload);

    // ICONDIR (6 bytes)
    out.extend_from_slice(&0u16.to_le_bytes()); // Reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // Type = 1 (ICO)
    out.extend_from_slice(&count.to_le_bytes());

    let mut data_offset = header_len as u32;
    for &(dim, ref png_bytes) in layers {
        let dim_byte = if dim >= 256 { 0u8 } else { dim as u8 };
        let size_u32 = u32::try_from(png_bytes.len())
            .map_err(|_| ZephError::Init("单个 ICO 图层体积过大".to_string()))?;
        out.push(dim_byte); // Width
        out.push(dim_byte); // Height
        out.push(0); // ColorCount
        out.push(0); // Reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // Planes
        out.extend_from_slice(&32u16.to_le_bytes()); // BitCount
        out.extend_from_slice(&size_u32.to_le_bytes());
        out.extend_from_slice(&data_offset.to_le_bytes());
        data_offset = data_offset
            .checked_add(size_u32)
            .ok_or_else(|| ZephError::Init("ICO 偏移溢出".to_string()))?;
    }

    for (_, png_bytes) in layers {
        out.extend_from_slice(png_bytes);
    }
    Ok(out)
}

fn ext_lower(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn unique_output_path_should_increment_without_overwriting() {
        let dir = std::env::temp_dir().join(format!("zephbar_conv_uniq_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let p0 = resolve_unique_output_path(&dir, "report", "pdf");
        assert_eq!(p0.file_name().unwrap(), "report.pdf");
        fs::write(&p0, b"v0").unwrap();

        let p1 = resolve_unique_output_path(&dir, "report", "pdf");
        assert_eq!(p1.file_name().unwrap(), "report (1).pdf");
        fs::write(&p1, b"v1").unwrap();

        let p2 = resolve_unique_output_path(&dir, "report", "pdf");
        assert_eq!(p2.file_name().unwrap(), "report (2).pdf");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_jpeg_pdf_and_ico_should_emit_valid_headers_and_xref() {
        let fake_jpg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9];
        let pdf = build_jpeg_pdf(&[(800, 600, fake_jpg.clone()), (400, 800, fake_jpg)]).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.starts_with("%PDF-1.4"));
        assert!(text.contains("/Count 2"));
        assert!(text.contains("/Filter /DCTDecode"));
        assert!(text.ends_with("%%EOF\n"));

        let ico = encode_png_layers_as_ico(&[(32, vec![0x89, 0x50, 0x4E, 0x47])]).unwrap();
        assert_eq!(&ico[0..6], &[0, 0, 1, 0, 1, 0]);
        assert_eq!(ico[6], 32);
    }
}

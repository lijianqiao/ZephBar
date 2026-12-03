//! Windows 原生离线格式转换执行器（WIC 图像互转 / PDF 封装 / `Windows.Data.Pdf` 渲染 / 本机 Office & WPS COM 静默导出）
//!
//! 实现流程：
//! 1. 图片互转与 ICO 打包：完全复用系统 WIC 解码与编码，零外部依赖，透明图转 JPG 自动白底合成；
//! 2. 单图/多图转 PDF：在内存中将每张图编码为标准 JPEG 流后调用 `core::converter::build_jpeg_pdf` 零落盘封装；
//! 3. PDF 逐页导出图片：调用 Windows 10/11 原生 `Windows.Data.Pdf.PdfDocument`（2× 高清倍率渲染）至防覆盖独立目录；
//! 4. Office/WPS 文档转 PDF 及 PDF 转 Word：通过受 Job Object 与 60 秒超时保护的无黑框 PowerShell 静默调用本机 COM 接口，
//!    自动按 Microsoft Office → WPS Office 顺序探测，未安装时返回明确中文提示。

use std::fs;
use std::path::{Path, PathBuf};

use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Storage::Streams::{DataReader, DataWriter, InMemoryRandomAccessStream};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

use crate::core::converter::{
    ConvertTarget, build_jpeg_pdf, encode_png_layers_as_ico, resolve_unique_output_dir,
    resolve_unique_output_path,
};
use crate::error::{ZephError, ZephResult};
use crate::platform::process::run_hidden_process;
use crate::platform::wic::{
    WicOutputFormat, decode_image_file_to_bgra, encode_bgra_to_memory, save_bgra_with_format,
};

/// 转换完成结果（含输出路径供在资源管理器中定位高亮）
#[derive(Debug, Clone)]
pub struct ConvertOutcome {
    pub output_path: PathBuf,
    pub summary: String,
}

/// 在后台 IO 线程中执行离线格式转换（严格遵循不覆盖原文件原则）
pub fn execute_conversion(
    sources: &[PathBuf],
    target: ConvertTarget,
) -> ZephResult<ConvertOutcome> {
    if sources.is_empty() {
        return Err(ZephError::Init("未提供待转换的源文件".to_string()));
    }
    match target {
        ConvertTarget::Png => convert_images_to_wic(sources, WicOutputFormat::Png, "png"),
        ConvertTarget::Jpg => convert_images_to_wic(sources, WicOutputFormat::Jpeg, "jpg"),
        ConvertTarget::Bmp => convert_images_to_wic(sources, WicOutputFormat::Bmp, "bmp"),
        ConvertTarget::Ico => convert_image_to_ico(&sources[0]),
        ConvertTarget::ImagesToPdf => convert_images_to_pdf(sources),
        ConvertTarget::PdfToPng => render_pdf_to_images(&sources[0], false),
        ConvertTarget::PdfToJpg => render_pdf_to_images(&sources[0], true),
        ConvertTarget::OfficeToPdf => convert_office_to_pdf(&sources[0]),
        ConvertTarget::PdfToDocx => convert_pdf_to_docx(&sources[0]),
    }
}

fn parent_and_stem(path: &Path) -> ZephResult<(&Path, String)> {
    let parent = path
        .parent()
        .ok_or_else(|| ZephError::Init("无法解析源文件所在目录".to_string()))?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("output")
        .to_string();
    Ok((parent, stem))
}

fn convert_images_to_wic(
    sources: &[PathBuf],
    format: WicOutputFormat,
    ext: &str,
) -> ZephResult<ConvertOutcome> {
    let mut last_out = PathBuf::new();
    for src in sources {
        let (dir, stem) = parent_and_stem(src)?;
        let out_path = resolve_unique_output_path(dir, &stem, ext);
        let bgra = decode_image_file_to_bgra(src)?;
        let _ = save_bgra_with_format(&bgra, &out_path, format, None)?;
        last_out = out_path;
    }
    let summary = if sources.len() == 1 {
        let name = last_out
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("输出图片");
        format!("已转换：{name}")
    } else {
        format!(
            "已批量转换 {} 张图片为 {}",
            sources.len(),
            ext.to_uppercase()
        )
    };
    Ok(ConvertOutcome {
        output_path: last_out,
        summary,
    })
}

fn convert_image_to_ico(src: &Path) -> ZephResult<ConvertOutcome> {
    let (dir, stem) = parent_and_stem(src)?;
    let bgra = decode_image_file_to_bgra(src)?;
    let mut layers = Vec::with_capacity(4);
    for dim in [16u32, 32, 48, 256] {
        let (_, _, png_bytes) = encode_bgra_to_memory(&bgra, WicOutputFormat::Png, Some(dim))?;
        layers.push((dim, png_bytes));
    }
    let ico_bytes = encode_png_layers_as_ico(&layers)?;
    let out_path = resolve_unique_output_path(dir, &stem, "ico");
    fs::write(&out_path, ico_bytes)?;
    let name = out_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("icon.ico");
    Ok(ConvertOutcome {
        output_path: out_path.clone(),
        summary: format!("已生成多尺寸图标：{name}"),
    })
}

fn convert_images_to_pdf(sources: &[PathBuf]) -> ZephResult<ConvertOutcome> {
    let (dir, stem) = parent_and_stem(&sources[0])?;
    let mut pages = Vec::with_capacity(sources.len());
    for src in sources {
        let bgra = decode_image_file_to_bgra(src)?;
        let (w, h, jpg_bytes) = encode_bgra_to_memory(&bgra, WicOutputFormat::Jpeg, None)?;
        pages.push((w, h, jpg_bytes));
    }
    let pdf_bytes = build_jpeg_pdf(&pages)?;
    let out_stem = if sources.len() > 1 {
        format!("{stem}_merged")
    } else {
        stem
    };
    let out_path = resolve_unique_output_path(dir, &out_stem, "pdf");
    fs::write(&out_path, pdf_bytes)?;
    let name = out_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("output.pdf");
    Ok(ConvertOutcome {
        output_path: out_path.clone(),
        summary: format!("已生成 PDF（{} 页）：{name}", pages.len()),
    })
}

fn render_pdf_to_images(src: &Path, as_jpg: bool) -> ZephResult<ConvertOutcome> {
    let (dir, stem) = parent_and_stem(src)?;
    let pdf_bytes = fs::read(src)?;
    if pdf_bytes.is_empty() {
        return Err(ZephError::Init("PDF 文件为空".to_string()));
    }

    // SAFETY: 在后台工作线程初始化 WinRT MTA 并在退出函数前配对卸载。
    let ro_inited = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
    let res = render_pdf_inner(&pdf_bytes, dir, &stem, as_jpg);
    if ro_inited {
        // SAFETY: 与本次成功调用的 RoInitialize 配对。
        unsafe {
            RoUninitialize();
        }
    }
    res
}

fn render_pdf_inner(
    pdf_bytes: &[u8],
    parent_dir: &Path,
    stem: &str,
    as_jpg: bool,
) -> ZephResult<ConvertOutcome> {
    let in_stream = InMemoryRandomAccessStream::new()
        .map_err(|e| ZephError::Init(format!("创建 PDF 内存流失败: {e}")))?;
    let writer = DataWriter::CreateDataWriter(&in_stream)
        .map_err(|e| ZephError::Init(format!("创建 PDF DataWriter 失败: {e}")))?;
    writer
        .WriteBytes(pdf_bytes)
        .map_err(|e| ZephError::Init(format!("写入 PDF 流失败: {e}")))?;
    writer
        .StoreAsync()
        .map_err(|e| ZephError::Init(format!("提交 PDF 流失败: {e}")))?
        .join()
        .map_err(|e| ZephError::Init(format!("等待 PDF 流提交失败: {e}")))?;
    let _ = writer.DetachStream();
    in_stream
        .Seek(0)
        .map_err(|e| ZephError::Init(format!("重置 PDF 流偏移失败: {e}")))?;

    let doc = PdfDocument::LoadFromStreamAsync(&in_stream)
        .map_err(|e| ZephError::Init(format!("加载 PDF 文档失败: {e}")))?
        .join()
        .map_err(|e| ZephError::Init(format!("解析 PDF 失败（可能受密码保护）: {e}")))?;
    let page_count = doc
        .PageCount()
        .map_err(|e| ZephError::Init(format!("读取 PDF 页数失败: {e}")))?;
    if page_count == 0 {
        return Err(ZephError::Init("PDF 不包含任何页面".to_string()));
    }
    let clamped_pages = page_count.min(200);
    let out_dir = resolve_unique_output_dir(parent_dir, &format!("{stem}_pages"));
    fs::create_dir_all(&out_dir)?;

    let ext = if as_jpg { "jpg" } else { "png" };
    let mut first_page_path = out_dir.clone();

    for idx in 0..clamped_pages {
        let page = doc
            .GetPage(idx)
            .map_err(|e| ZephError::Init(format!("获取 PDF 第 {} 页失败: {e}", idx + 1)))?;
        let size = page
            .Size()
            .map_err(|e| ZephError::Init(format!("读取 PDF 页尺寸失败: {e}")))?;
        let opts = PdfPageRenderOptions::new()
            .map_err(|e| ZephError::Init(format!("创建 PDF 渲染选项失败: {e}")))?;
        let dst_w = ((size.Width * 2.0).round() as u32).clamp(1, 4096);
        let dst_h = ((size.Height * 2.0).round() as u32).clamp(1, 4096);
        let _ = opts.SetDestinationWidth(dst_w);
        let _ = opts.SetDestinationHeight(dst_h);

        let page_stream = InMemoryRandomAccessStream::new()
            .map_err(|e| ZephError::Init(format!("创建页输出流失败: {e}")))?;
        page.RenderWithOptionsToStreamAsync(&page_stream, &opts)
            .map_err(|e| ZephError::Init(format!("渲染 PDF 第 {} 页失败: {e}", idx + 1)))?
            .join()
            .map_err(|e| ZephError::Init(format!("等待 PDF 第 {} 页渲染失败: {e}", idx + 1)))?;

        let stream_len = page_stream.Size().unwrap_or(0) as usize;
        page_stream
            .Seek(0)
            .map_err(|e| ZephError::Init(format!("重置页输出流失败: {e}")))?;
        let reader = DataReader::CreateDataReader(&page_stream)
            .map_err(|e| ZephError::Init(format!("创建页读取器失败: {e}")))?;
        reader
            .LoadAsync(stream_len as u32)
            .map_err(|e| ZephError::Init(format!("读取渲染流失败: {e}")))?
            .join()
            .map_err(|e| ZephError::Init(format!("等待读取渲染流失败: {e}")))?;
        let mut png_buf = vec![0u8; stream_len];
        reader
            .ReadBytes(&mut png_buf)
            .map_err(|e| ZephError::Init(format!("拷贝页图像字节失败: {e}")))?;
        let _ = reader.DetachStream();

        let page_file = out_dir.join(format!("page_{:03}.{ext}", idx + 1));
        if as_jpg {
            let tmp_png = out_dir.join(format!(".tmp_page_{:03}.png", idx + 1));
            fs::write(&tmp_png, &png_buf)?;
            let bgra = decode_image_file_to_bgra(&tmp_png);
            let _ = fs::remove_file(&tmp_png);
            let _ = save_bgra_with_format(&bgra?, &page_file, WicOutputFormat::Jpeg, None)?;
        } else {
            fs::write(&page_file, &png_buf)?;
        }
        if idx == 0 {
            first_page_path = page_file;
        }
    }

    Ok(ConvertOutcome {
        output_path: first_page_path,
        summary: format!(
            "已导出 PDF 共 {clamped_pages} 页为 {}（{}_pages）",
            ext.to_uppercase(),
            stem
        ),
    })
}

fn ps_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn convert_office_to_pdf(src: &Path) -> ZephResult<ConvertOutcome> {
    let (dir, stem) = parent_and_stem(src)?;
    let out_path = resolve_unique_output_path(dir, &stem, "pdf");
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let src_q = ps_single_quote(&src.display().to_string());
    let dst_q = ps_single_quote(&out_path.display().to_string());

    let script = match ext.as_str() {
        "doc" | "docx" => format!(
            "$ErrorActionPreference='Stop'; \
             $app=$null; $doc=$null; \
             foreach ($id in @('Word.Application','KWPS.Application')) {{ \
               try {{ $app = New-Object -ComObject $id; break }} catch {{}} \
             }}; \
             if ($null -eq $app) {{ Write-Error 'NO_OFFICE'; exit 42 }}; \
             try {{ \
               $app.Visible = $false; \
               try {{ $app.DisplayAlerts = 0 }} catch {{}}; \
               $doc = $app.Documents.Open({src_q}, $false, $true); \
               $doc.ExportAsFixedFormat({dst_q}, 17); \
             }} finally {{ \
               if ($doc) {{ try {{ $doc.Close($false) }} catch {{}} }}; \
               if ($app) {{ try {{ $app.Quit() }} catch {{}} }}; \
             }}"
        ),
        "xls" | "xlsx" => format!(
            "$ErrorActionPreference='Stop'; \
             $app=$null; $wb=$null; \
             foreach ($id in @('Excel.Application','KET.Application')) {{ \
               try {{ $app = New-Object -ComObject $id; break }} catch {{}} \
             }}; \
             if ($null -eq $app) {{ Write-Error 'NO_OFFICE'; exit 42 }}; \
             try {{ \
               $app.Visible = $false; \
               try {{ $app.DisplayAlerts = $false }} catch {{}}; \
               $wb = $app.Workbooks.Open({src_q}, 0, $true); \
               $wb.ExportAsFixedFormat(0, {dst_q}); \
             }} finally {{ \
               if ($wb) {{ try {{ $wb.Close($false) }} catch {{}} }}; \
               if ($app) {{ try {{ $app.Quit() }} catch {{}} }}; \
             }}"
        ),
        "ppt" | "pptx" => format!(
            "$ErrorActionPreference='Stop'; \
             $app=$null; $pres=$null; \
             foreach ($id in @('PowerPoint.Application','KWPP.Application')) {{ \
               try {{ $app = New-Object -ComObject $id; break }} catch {{}} \
             }}; \
             if ($null -eq $app) {{ Write-Error 'NO_OFFICE'; exit 42 }}; \
             try {{ \
               $pres = $app.Presentations.Open({src_q}, -1, 0, 0); \
               $pres.SaveAs({dst_q}, 32); \
             }} finally {{ \
               if ($pres) {{ try {{ $pres.Close() }} catch {{}} }}; \
               if ($app) {{ try {{ $app.Quit() }} catch {{}} }}; \
             }}"
        ),
        _ => return Err(ZephError::Init("不支持的 Office 文档格式".to_string())),
    };

    let args: Vec<String> = [
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        &script,
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let out = run_hidden_process("powershell.exe", &args, Some(dir), 60_000)?;

    if out.timed_out {
        return Err(ZephError::Init("调用 Office/WPS 导出 PDF 超时".to_string()));
    }
    if out.exit_code == Some(42) || out.stderr.contains("NO_OFFICE") {
        return Err(ZephError::Init(
            "未检测到本机 Microsoft Office 或 WPS，无法离线转换此文档".to_string(),
        ));
    }
    if !out.success || !out_path.is_file() {
        return Err(ZephError::Init(
            "Office/WPS 导出 PDF 失败，请确认文档未被独占锁定".to_string(),
        ));
    }

    let name = out_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("output.pdf");
    Ok(ConvertOutcome {
        output_path: out_path.clone(),
        summary: format!("已原样导出 PDF：{name}"),
    })
}

fn convert_pdf_to_docx(src: &Path) -> ZephResult<ConvertOutcome> {
    let (dir, stem) = parent_and_stem(src)?;
    let out_path = resolve_unique_output_path(dir, &stem, "docx");
    let src_q = ps_single_quote(&src.display().to_string());
    let dst_q = ps_single_quote(&out_path.display().to_string());

    let script = format!(
        "$ErrorActionPreference='Stop'; \
         $app=$null; $doc=$null; \
         try {{ $app = New-Object -ComObject 'Word.Application' }} catch {{}}; \
         if ($null -eq $app) {{ Write-Error 'NO_WORD'; exit 42 }}; \
         try {{ \
           $app.Visible = $false; \
           try {{ $app.DisplayAlerts = 0 }} catch {{}}; \
           $doc = $app.Documents.Open({src_q}, $false, $true); \
           $doc.SaveAs([ref]{dst_q}, [ref]16); \
         }} finally {{ \
           if ($doc) {{ try {{ $doc.Close($false) }} catch {{}} }}; \
           if ($app) {{ try {{ $app.Quit() }} catch {{}} }}; \
         }}"
    );

    let args: Vec<String> = [
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        &script,
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let out = run_hidden_process("powershell.exe", &args, Some(dir), 60_000)?;

    if out.timed_out {
        return Err(ZephError::Init(
            "调用 Microsoft Word 转换 PDF 超时".to_string(),
        ));
    }
    if out.exit_code == Some(42) || out.stderr.contains("NO_WORD") {
        return Err(ZephError::Init(
            "PDF 转 Word 需要本机已安装 Microsoft Word (2013+)".to_string(),
        ));
    }
    if !out.success || !out_path.is_file() {
        return Err(ZephError::Init(
            "Microsoft Word 转换此 PDF 失败".to_string(),
        ));
    }

    let name = out_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("output.docx");
    Ok(ConvertOutcome {
        output_path: out_path.clone(),
        summary: format!("已转换 Word 文档：{name}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::wic::{BgraImage, save_bgra_as_png};

    #[test]
    fn native_image_and_pdf_roundtrip_conversion_should_work_end_to_end() {
        let dir = std::env::temp_dir().join(format!("zephbar_conv_e2e_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 1. 生成测试 PNG 源图
        let mut pixels = vec![0u8; 64 * 48 * 4];
        for px in pixels.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[240, 120, 40, 255]); // 暖蓝色 BGRA
        }
        let img = BgraImage {
            width: 64,
            height: 48,
            pixels,
        };
        let src_png = dir.join("sample.png");
        save_bgra_as_png(&img, &src_png, 256).unwrap();

        // 2. PNG → JPG / BMP / ICO
        let jpg_res =
            execute_conversion(std::slice::from_ref(&src_png), ConvertTarget::Jpg).unwrap();
        assert!(jpg_res.output_path.is_file());
        let bmp_res =
            execute_conversion(std::slice::from_ref(&src_png), ConvertTarget::Bmp).unwrap();
        assert!(bmp_res.output_path.is_file());
        let ico_res =
            execute_conversion(std::slice::from_ref(&src_png), ConvertTarget::Ico).unwrap();
        assert!(ico_res.output_path.is_file());

        // 3. 多图合并 → PDF
        let pdf_res = execute_conversion(
            &[src_png.clone(), jpg_res.output_path.clone()],
            ConvertTarget::ImagesToPdf,
        )
        .unwrap();
        assert!(pdf_res.output_path.is_file());

        // 4. WinRT Windows.Data.Pdf 回读刚刚生成的 2 页 PDF 并逐页渲染回 PNG
        let back_png = execute_conversion(
            std::slice::from_ref(&pdf_res.output_path),
            ConvertTarget::PdfToPng,
        )
        .unwrap();
        assert!(back_png.output_path.is_file());
        let pages_dir = back_png.output_path.parent().unwrap();
        assert!(pages_dir.join("page_001.png").is_file());
        assert!(pages_dir.join("page_002.png").is_file());

        let _ = fs::remove_dir_all(&dir);
    }
}

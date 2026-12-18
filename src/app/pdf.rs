//! PDF pages drawn as pictures for the viewer (F3) and quick view, by the PDF
//! renderer built into Windows 10+ (`Windows.Data.Pdf`): nothing to ship with the app.
//! The document is read from memory, so PDFs inside ZIP folders and on remote
//! drives work too.

use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering};

/// A page is drawn at most this many pixels on its longer side: sharp up to about
/// 300 % on an A4 page, and quick to render (each page change draws again).
const MAX_RENDER: u32 = 2560;

/// One drawn page.
pub(super) struct Page {
    pub pixels: egui::ColorImage,
    /// The page's own size in pixels at 96 DPI (what "100 %" shows).
    pub dimensions: (u32, u32),
    /// Pages in the document.
    pub pages: u32,
}

pub(super) fn is_pdf_extension(ext: &str) -> bool {
    ext == "pdf"
}

fn interrupted() -> Box<dyn std::error::Error> {
    std::io::Error::from(std::io::ErrorKind::Interrupted).into()
}

/// Draw page `index` (from 0) of the PDF in `data`, at most `max_side` px on the longer side.
#[cfg(windows)]
pub(super) fn render(data: &[u8], index: u32, max_side: u32, cancel: &AtomicBool) -> Result<Page, Box<dyn std::error::Error>> {
    use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
    use windows::Storage::Streams::{DataReader, DataWriter, InMemoryRandomAccessStream};
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

    // Background threads only: blocking on the async calls below is fine there.
    // Already initialised (or in another mode) is not an error for us.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };

    let input = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&input)?;
    writer.WriteBytes(data)?;
    writer.StoreAsync()?.join()?;
    writer.FlushAsync()?.join()?;
    writer.DetachStream()?;
    input.Seek(0)?;
    let document = PdfDocument::LoadFromStreamAsync(&input)?.join().map_err(|_| cannot_open())?;
    let pages = document.PageCount()?;
    if pages == 0 {
        return Err(cannot_open().into());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(interrupted());
    }
    let page = document.GetPage(index.min(pages - 1))?;
    // the size after the page's rotation, in DIPs (1/96 inch)
    let size = page.Size()?;
    let (width, height) = (size.Width.max(1.0), size.Height.max(1.0));
    let longest = max_side.clamp(1, MAX_RENDER) as f32;
    let scale = longest / width.max(height);
    let options = PdfPageRenderOptions::new()?;
    options.SetDestinationWidth(((width * scale).round() as u32).max(1))?;
    options.SetDestinationHeight(((height * scale).round() as u32).max(1))?;
    // PNG by default
    let output = InMemoryRandomAccessStream::new()?;
    page.RenderWithOptionsToStreamAsync(&output, &options)?.join()?;
    if cancel.load(Ordering::Relaxed) {
        return Err(interrupted());
    }
    let length = u32::try_from(output.Size()?)?;
    let reader = DataReader::CreateDataReader(&output.GetInputStreamAt(0)?)?;
    reader.LoadAsync(length)?.join()?;
    let mut png = vec![0u8; length as usize];
    reader.ReadBytes(&mut png)?;
    let rgba = image::load_from_memory_with_format(&png, image::ImageFormat::Png)?.into_rgba8();
    let pixels = egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
    Ok(Page { pixels, dimensions: (width.round() as u32, height.round() as u32), pages })
}

#[cfg(not(windows))]
pub(super) fn render(_: &[u8], _: u32, _: u32, _: &AtomicBool) -> Result<Page, Box<dyn std::error::Error>> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        quokka_domain::tr!("Просмотр PDF есть только в Windows", "PDF preview is available on Windows only"),
    )
    .into())
}

#[cfg(windows)]
fn cannot_open() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        quokka_domain::tr!(
            "Не удалось открыть PDF: файл повреждён или защищён паролем",
            "Cannot open the PDF: the file is damaged or password-protected"
        ),
    )
}

#[cfg(all(test, windows))]
pub(super) mod tests {
    use super::*;

    /// A small valid PDF: `pages` pages of 200 × 100 pt, each filled with red.
    pub(in crate::app) fn sample(pages: usize) -> Vec<u8> {
        let content = b"1 0 0 rg 0 0 200 100 re f";
        let mut objects: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {pages} >>",
                (0..pages).map(|i| format!("{} 0 R", 4 + i)).collect::<Vec<_>>().join(" ")
            ),
            format!("<< /Length {} >>\nstream\n{}\nendstream", content.len(), std::str::from_utf8(content).unwrap()),
        ];
        for _ in 0..pages {
            objects.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 3 0 R >>".into());
        }
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).bytes());
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for o in offsets {
            out.extend(format!("{o:010} 00000 n \n").bytes());
        }
        out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).bytes());
        out
    }

    #[test]
    fn draws_pages_of_a_pdf() {
        let cancel = AtomicBool::new(false);
        let data = sample(3);
        let page = render(&data, 1, 4096, &cancel).unwrap();
        assert_eq!(page.pages, 3);
        // 200 × 100 pt = 267 × 133 px at 96 DPI
        assert_eq!(page.dimensions, (267, 133));
        assert_eq!(page.pixels.size, [2560, 1280], "drawn large to stay sharp when zoomed");
        let middle = page.pixels.pixels[640 * 2560 + 1280];
        assert!(middle.r() > 200 && middle.g() < 60 && middle.b() < 60, "{middle:?}");
        assert_eq!(render(&data, 0, 512, &cancel).unwrap().pixels.size, [512, 256], "never above the limit");
        assert_eq!(render(&data, 99, 512, &cancel).unwrap().pages, 3, "a page past the end shows the last one");
        assert!(render(b"plain text", 0, 512, &cancel).is_err());
        cancel.store(true, Ordering::Relaxed);
        assert!(render(&data, 0, 512, &cancel).is_err());
    }
}

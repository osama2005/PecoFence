//! Decodes one explicitly selected on-disk image or first PDF page to bounded pixels.
//! No shell preview extensions, WebView, external commands, networking or output files.

use crate::bindings::*;
use crate::preview_pdf_bindings::{DataReader, DataWriter, InMemoryRandomAccessStream, PdfDocument, PdfPageRenderOptions};
use crate::shell::{ShellImage, is_on_fixed_drive, wic_to_bgra};
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf, Prefix};
use windows_core::{Error, GUID, Interface, Result};

const MAX_INPUT: u64 = 24 * 1024 * 1024;
const MAX_DECODE_PIXELS: u64 = 20_000_000;
const MAX_OUTPUT_SIDE: u32 = 1_536;
const MAX_RENDERED_BYTES: u64 = 12 * 1024 * 1024;
const REPARSE_OR_OFFLINE: u32 = 0x400 | 0x1000 | 0x0004_0000 | 0x0040_0000;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const SHARE_READ: u32 = 1;
const FILE_READ_ATTRIBUTES: u32 = 0x80;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Format {
    Png,
    Jpeg,
    Bmp,
    Gif,
    Pdf,
}

impl Format {
    pub(crate) fn for_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "bmp" => Some(Self::Bmp),
            "gif" => Some(Self::Gif),
            "pdf" => Some(Self::Pdf),
            _ => None,
        }
    }

    fn matches(self, bytes: &[u8]) -> bool {
        match self {
            Self::Png => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            Self::Jpeg => bytes.starts_with(b"\xff\xd8\xff"),
            Self::Bmp => bytes.starts_with(b"BM"),
            Self::Gif => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
            Self::Pdf => bytes.starts_with(b"%PDF-"),
        }
    }

    fn decoder(self) -> Option<GUID> {
        // Microsoft OS WIC codec CLSIDs; never discover codecs by registry association.
        Some(GUID::from_u128(match self {
            Self::Png => 0x389ea17b_5078_4cde_b6ef_25c15175c751,
            Self::Jpeg => 0x9456a480_e88b_43ea_9e73_0b2d9b71b1ca,
            Self::Bmp => 0x6b462062_7cbf_400d_9fdb_813dd10f2778,
            Self::Gif => 0x381dda3c_9ce9_4834_a23e_1f98f8fc52be,
            Self::Pdf => return None,
        }))
    }
}

pub(crate) struct Picture {
    pub image: ShellImage,
    pub pdf_pages: Option<u32>,
}

pub(crate) fn read(path: &Path, format: Format) -> Result<Picture> {
    let mut bytes = open_local(path).map_err(|error| {
        // Only error kinds are logged by the caller; a pathname is never persisted.
        Error::new(E_FAIL, error.kind().to_string())
    })?;
    decode(format, &mut bytes)
}

fn refused() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidInput)
}

fn normal_name(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else { return false };
    if name.is_empty() || name.ends_with(['.', ' '])
        || name.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    {
        return false;
    }
    let first = name.split('.').next().unwrap_or_default();
    let first = first.trim_end().to_ascii_uppercase();
    if matches!(first.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return false;
    }
    !["COM", "LPT"].iter().any(|prefix| {
        first.strip_prefix(*prefix).is_some_and(|suffix| {
            matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        })
    })
}

fn lexical_local_path(path: &Path) -> Option<(PathBuf, Vec<&std::ffi::OsStr>)> {
    let mut parts = path.components();
    let Some(Component::Prefix(disk)) = parts.next() else { return None };
    if !matches!(disk.kind(), Prefix::Disk(_)) || parts.next() != Some(Component::RootDir) {
        return None; // no UNC, extended device addresses, network shares or relative paths
    }
    let mut children = Vec::new();
    for part in parts {
        let Component::Normal(name) = part else { return None };
        if !normal_name(name) || children.len() >= 64 {
            return None;
        }
        children.push(name);
    }
    if children.is_empty() { return None; }
    let mut root = PathBuf::from(disk.as_os_str());
    root.push(r"\");
    Some((root, children))
}

/// Opens each component without following reparse points, retaining read-only directory
/// handles that deny write/delete sharing until the byte read completes. A file that is
/// online-only, on a mapped/removable drive, or under a junction is intentionally unavailable.
fn open_local(path: &Path) -> io::Result<Vec<u8>> {
    let (mut at, children) = lexical_local_path(path).ok_or_else(refused)?;
    if !is_on_fixed_drive(&at) { return Err(refused()); }
    let (file_name, directories) = children.split_last().ok_or_else(refused)?;
    let mut anchors = Vec::with_capacity(directories.len() + 1);
    let anchor = |dir: &Path| {
        let handle = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(SHARE_READ)
            .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
            .open(dir)?;
        let metadata = handle.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & REPARSE_OR_OFFLINE != 0 {
            return Err(refused());
        }
        Ok(handle)
    };
    anchors.push(anchor(&at)?);
    for dir in directories {
        at.push(dir);
        anchors.push(anchor(&at)?);
    }
    at.push(file_name);
    let file: File = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(&at)?;
    let metadata = file.metadata()?;
    let size = metadata.len();
    if !metadata.is_file() || metadata.file_attributes() & REPARSE_OR_OFFLINE != 0
        || size == 0 || size > MAX_INPUT
    {
        return Err(refused());
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(MAX_INPUT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != size {
        return Err(refused());
    }
    drop(anchors);
    Ok(bytes)
}

fn decode(format: Format, bytes: &mut [u8]) -> Result<Picture> {
    if bytes.len() as u64 > MAX_INPUT || !format.matches(bytes) {
        return Err(Error::from_hresult(E_INVALIDARG));
    }
    let _apartment = crate::com::MtaGuard::init()?;
    if format != Format::Pdf {
        return Ok(Picture {
            image: decode_wic(format, bytes)?,
            pdf_pages: None,
        });
    }

    let input = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&input.GetOutputStreamAt(0)?)?;
    writer.WriteBytes(bytes)?;
    if writer.StoreAsync()?.join()? as usize != bytes.len() {
        return Err(Error::from_hresult(E_FAIL));
    }
    writer.DetachStream()?;
    input.Seek(0)?;
    let doc = PdfDocument::LoadFromStreamAsync(&input)?.join()?;
    let count = doc.PageCount()?;
    if count == 0 {
        return Err(Error::from_hresult(E_INVALIDARG));
    }
    let page = doc.GetPage(0)?;
    let size = page.Size()?;
    let (w, h) = (size.Width, size.Height);
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return Err(Error::from_hresult(E_INVALIDARG));
    }
    let scale = MAX_OUTPUT_SIDE as f32 / w.max(h);
    let options = PdfPageRenderOptions::new()?;
    options.SetDestinationWidth((w * scale).round().clamp(1.0, MAX_OUTPUT_SIDE as f32) as u32)?;
    options.SetDestinationHeight((h * scale).round().clamp(1.0, MAX_OUTPUT_SIDE as f32) as u32)?;
    // Windows Graphics Imaging's PNG encoder; the output remains in memory.
    options.SetBitmapEncoderId(GUID::from_u128(0x27949969_876a_41d7_9447_568f6a35a4dc))?;
    let output = InMemoryRandomAccessStream::new()?;
    page.RenderWithOptionsToStreamAsync(&output, &options)?.join()?;
    let size = output.Size()?;
    if size == 0 || size > MAX_RENDERED_BYTES {
        return Err(Error::from_hresult(E_FAIL));
    }
    let reader = DataReader::CreateDataReader(&output.GetInputStreamAt(0)?)?;
    if reader.LoadAsync(size as u32)?.join()? as u64 != size {
        return Err(Error::from_hresult(E_FAIL));
    }
    let mut png = vec![0u8; size as usize];
    reader.ReadBytes(&mut png)?;
    Ok(Picture {
        image: decode_wic(Format::Png, &mut png)?,
        pdf_pages: Some(count),
    })
}

fn decode_wic(format: Format, bytes: &mut [u8]) -> Result<ShellImage> {
    if !format.matches(bytes) || bytes.len() as u64 > MAX_INPUT {
        return Err(Error::from_hresult(E_INVALIDARG));
    }
    let decoder_id = format.decoder().ok_or_else(|| Error::from_hresult(E_INVALIDARG))?;
    // SAFETY: the calling worker initialized COM. The buffer outlives the stream, decoder and
    // frame, is bounded and is only decoded by the specific OS codec for this file format.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(bytes.as_ptr(), bytes.len() as u32).ok()?;
        let input: IStream = stream.cast()?;
        let decoder: IWICBitmapDecoder = CoCreateInstance(&decoder_id, None, CLSCTX_INPROC_SERVER)?;
        decoder.Initialize(&input, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame: IWICBitmapSource = decoder.GetFrame(0)?.cast()?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_DECODE_PIXELS {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        wic_to_bgra(&factory, frame, MAX_OUTPUT_SIDE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_unc_devices_alternate_streams_and_parent_traversal() {
        for name in [
            r"\\server\folder\test.pdf", r"\\?\C:\test.pdf", r"C:relative.pdf",
            r"C:\temp\..\test.pdf", r"C:\test.pdf:secret.png", r"C:\temp\NUL.png",
            r"C:\temp\LPT².png", r"C:\temp\test.pdf ",
        ] {
            assert!(lexical_local_path(Path::new(name)).is_none(), "{name}");
        }
        assert!(lexical_local_path(Path::new(r"C:\مشاريعي\تقرير.pdf")).is_some());
    }

    #[test]
    fn refuses_extension_spoof_and_oversize_before_decoding() {
        assert!(decode(Format::Png, b"<html>not an image</html>".to_vec().as_mut_slice()).is_err());
        assert!(decode(Format::Pdf, b"not a PDF".to_vec().as_mut_slice()).is_err());
        let mut oversize = vec![b' '; MAX_INPUT as usize + 1];
        oversize[..5].copy_from_slice(b"%PDF-");
        assert!(decode(Format::Pdf, &mut oversize).is_err());
    }

    #[test]
    fn windows_wic_renders_a_real_bitmap_from_memory() {
        // One pixel, packed little-endian RGB24, red with one row-padding byte.
        let mut bytes = vec![
            0x42, 0x4d, 58, 0, 0, 0, 0, 0, 0, 0, 54, 0, 0, 0,
            40, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 24, 0,
            0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 0,
        ];
        let p = decode(Format::Bmp, &mut bytes).expect("WIC RGB24 bitmap");
        assert_eq!((p.image.width, p.image.height, p.pdf_pages), (1, 1, None));
        assert_eq!(p.image.bgra, [0, 0, 255, 255]);
    }

    #[test]
    fn windows_pdf_renders_first_page_to_bounded_pixels_from_memory() {
        let body = "0 0 1 rg\n0 0 64 32 re f\n";
        let second = "1 0 0 rg\n0 0 64 32 re f\n";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 32] /Resources << >> /Contents 4 0 R >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{body}endstream", body.len()),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 32] /Resources << >> /Contents 6 0 R >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{second}endstream", second.len()),
        ];
        let mut pdf = "%PDF-1.4\n".to_owned();
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
        }
        let xref = pdf.len();
        let count = offsets.len() + 1;
        pdf.push_str(&format!("xref\n0 {count}\n0000000000 65535 f \n"));
        for offset in offsets {
            pdf.push_str(&format!("{offset:010} 00000 n \n"));
        }
        pdf.push_str(&format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"));
        let p = decode(Format::Pdf, &mut pdf.into_bytes()).expect("Windows PDF first page");
        assert_eq!(p.pdf_pages, Some(2));
        assert_eq!(p.image.width, MAX_OUTPUT_SIDE);
        assert_eq!(p.image.height, MAX_OUTPUT_SIDE / 2);
        let i = ((p.image.height / 2 * p.image.width + p.image.width / 2) * 4) as usize;
        assert!(p.image.bgra[i] > 225 && p.image.bgra[i + 2] < 30, "expected a blue page center");
    }
}

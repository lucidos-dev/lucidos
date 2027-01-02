use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::contained_path::pin_under;
use super::data_access::{check_data_read, check_data_write};
use super::pinned_path::PinnedPath;
use super::repository_lock::WorkspaceRepoLock;

pub const BLOBS_SUBDIR: &str = "data/blobs";

pub const ALLOWED_IMAGE_MIME_EXT: &[(&str, &str)] = &[
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/webp", "webp"),
    ("image/gif", "gif"),
    ("image/heic", "heic"),
    ("image/tiff", "tiff"),
    ("image/bmp", "bmp"),
    ("image/x-icon", "ico"),
    ("image/avif", "avif"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBlob {
    pub hash: String,
    pub mime: String,
    pub byte_size: u64,
    pub path: PinnedPath,
}

pub fn compute_hash(bytes: &[u8]) -> String {
    lucidos_events::core::hex::hex_lower(&Sha256::digest(bytes))
}

pub fn blob_path(workspace: &Path, hash: &str, ext: &str) -> PathBuf {
    workspace.join(BLOBS_SUBDIR).join(fan_out(hash, ext))
}

fn fan_out(hash: &str, ext: &str) -> String {
    format!("{}/{hash}.{ext}", &hash[..2])
}

/// INVARIANT: Agents can write `data/blobs/`, so a link out of it is no blob.
/// The whole folder may still sit on another disk.
fn pin_blob(workspace: &Path, hash: &str, ext: &str) -> std::io::Result<PinnedPath> {
    let folder = PinnedPath::resolve(workspace.join(BLOBS_SUBDIR))?;
    pin_under(&folder, fan_out(hash, ext)).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the image links outside data/blobs/",
        )
    })
}

pub fn resolve_blob(workspace: &Path, hash: &str) -> Option<ResolvedBlob> {
    if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    for &(mime, ext) in ALLOWED_IMAGE_MIME_EXT {
        if !blob_path(workspace, hash, ext).exists() {
            continue;
        }
        return match open_blob(workspace, hash, ext) {
            Ok((path, byte_size)) => Some(ResolvedBlob {
                hash: hash.to_string(),
                mime: mime.to_string(),
                byte_size,
                path,
            }),
            Err(e) => {
                crate::log_legacy!("[Blobs] refused {hash}.{ext}: {e}");
                None
            }
        };
    }
    None
}

fn open_blob(workspace: &Path, hash: &str, ext: &str) -> std::io::Result<(PinnedPath, u64)> {
    let path = pin_blob(workspace, hash, ext)?;
    check_data_read(workspace, &path)?;
    let byte_size = path.open()?.metadata()?.len();
    Ok((path, byte_size))
}

pub fn read_blob_as_base64(workspace: &Path, hash: &str) -> Option<(String, String)> {
    use base64::Engine as _;
    let ResolvedBlob { mime, path, .. } = resolve_blob(workspace, hash)?;
    let bytes = path.read().ok()?;
    Some((
        base64::engine::general_purpose::STANDARD.encode(&bytes),
        mime,
    ))
}

pub const UNSUPPORTED_IMAGE_FORMATS: &[(&str, &str)] =
    &[("SVG", "an SVG vector image"), ("PDF", "a PDF document")];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsupportedImage {
    Empty,
    Named(&'static str),
    Unknown,
}

impl std::fmt::Display for UnsupportedImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UnsupportedImage::Empty => {
                write!(f, "unsupported image: the upload was empty (0 bytes)")
            }
            UnsupportedImage::Named(label) => write!(
                f,
                "unsupported image: that's {label}, save it as PNG or JPEG first"
            ),
            UnsupportedImage::Unknown => write!(
                f,
                "unsupported image: those bytes are not an image Lucidos can read"
            ),
        }
    }
}

#[derive(Debug)]
pub enum BlobError {
    UnsupportedMime(UnsupportedImage),
    UndecodableImage(String),
    BadEncoding(String),
    Io(std::io::Error),
}

impl std::fmt::Display for BlobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BlobError::UnsupportedMime(found) => write!(f, "{found}"),
            BlobError::UndecodableImage(detail) => write!(f, "{detail}"),
            BlobError::BadEncoding(detail) => write!(f, "invalid base64 in image: {detail}"),
            BlobError::Io(e) => write!(f, "blob io error: {e}"),
        }
    }
}

impl std::error::Error for BlobError {}

impl From<std::io::Error> for BlobError {
    fn from(e: std::io::Error) -> Self {
        BlobError::Io(e)
    }
}

pub fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes[..3] == [0xFF, 0xD8, 0xFF] {
        return Some("image/jpeg");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.starts_with(b"II\x2a\x00") || bytes.starts_with(b"MM\x00\x2a") {
        return Some("image/tiff");
    }
    if bytes.starts_with(b"BM") {
        return Some("image/bmp");
    }
    if bytes.starts_with(b"\x00\x00\x01\x00") {
        return Some("image/x-icon");
    }
    sniff_ftyp(bytes)
}

const HEIC_BRANDS: &[&[u8; 4]] = &[b"heic", b"heix", b"hevc", b"hevx", b"mif1", b"msf1"];
const AVIF_BRANDS: &[&[u8; 4]] = &[b"avif", b"avis"];

fn sniff_ftyp(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let size = u32::from_be_bytes(bytes[..4].try_into().ok()?) as usize;
    let (major_offset, end) = match size {
        0 => (8, bytes.len()),
        1 => {
            let size = u64::from_be_bytes(bytes.get(8..16)?.try_into().ok()?);
            (16, usize::try_from(size).ok()?.min(bytes.len()))
        }
        _ => (8, size.min(bytes.len())),
    };
    let payload = bytes.get(major_offset..end)?;
    let major = payload.get(..4)?;
    let compatible = payload.get(8..).unwrap_or_default().chunks_exact(4);
    let mut heic = false;
    for brand in std::iter::once(major).chain(compatible) {
        let brand: &[u8; 4] = brand.try_into().ok()?;
        if AVIF_BRANDS.contains(&brand) {
            return Some("image/avif");
        }
        heic |= HEIC_BRANDS.contains(&brand);
    }
    heic.then_some("image/heic")
}

const SVG_SNIFF_LIMIT: usize = 512;

/// INVARIANT: Name a format we refuse, so the rejection can say what the bytes really
/// are. Diagnosis only: every id here stays a refusal. Mirrored by
/// `describeUnsupportedImage` in `utils/imageBytes.ts`.
pub fn describe_unsupported_image(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"%PDF-") {
        return Some("PDF");
    }
    if looks_like_svg(bytes) {
        return Some("SVG");
    }
    None
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(SVG_SNIFF_LIMIT)]).to_lowercase();
    let start = head.trim_start();
    start.starts_with("<svg") || (start.starts_with("<?xml") && head.contains("<svg"))
}

pub fn classify_unsupported_image(bytes: &[u8]) -> UnsupportedImage {
    if bytes.is_empty() {
        return UnsupportedImage::Empty;
    }
    match describe_unsupported_image(bytes) {
        Some(id) => UNSUPPORTED_IMAGE_FORMATS
            .iter()
            .find_map(|(known, label)| (*known == id).then_some(UnsupportedImage::Named(label)))
            .unwrap_or(UnsupportedImage::Unknown),
        None => UnsupportedImage::Unknown,
    }
}

pub fn ext_for_mime(mime: &str) -> Option<&'static str> {
    ALLOWED_IMAGE_MIME_EXT
        .iter()
        .find_map(|(m, ext)| (*m == mime).then_some(*ext))
}

/// Legacy uploads sniffed `mif1`/`msf1` AVIF files as `image/heic` and stored
/// them under `.heic`. Accept that stored pair when verifying blob integrity.
pub fn stored_mime_matches(stored_mime: &str, sniffed_mime: &str) -> bool {
    stored_mime == sniffed_mime || (stored_mime == "image/heic" && sniffed_mime == "image/avif")
}

/// INVARIANT: Write `bytes` to the content-addressed location under
/// `<workspace>/data/blobs/`. Idempotent — if the file already exists at
/// the canonical path with its size, it is left untouched. A file that a
/// command emptied is written again.
///
/// Returns `BlobError::UnsupportedMime` for bytes outside the image
/// allowlist (so the upload endpoint can reject with 415 before any
/// disk write).
///
/// The write is atomic, so a crash leaves no half-written blob.
///
/// The caller holds the workspace repo lock, so an earlier wipe of the uploads
/// is repaired before this one lands.
pub fn write_blob(
    _held: &WorkspaceRepoLock,
    workspace: &Path,
    bytes: &[u8],
) -> Result<ResolvedBlob, BlobError> {
    let mime = sniff_image_mime(bytes)
        .ok_or_else(|| BlobError::UnsupportedMime(classify_unsupported_image(bytes)))?;
    let ext = ext_for_mime(mime).ok_or(BlobError::UnsupportedMime(UnsupportedImage::Unknown))?;
    let hash = compute_hash(bytes);
    let path = pin_blob(workspace, &hash, ext)?;
    check_data_write(workspace, &path)?;

    let stored = std::fs::metadata(path.real()).is_ok_and(|m| m.len() == bytes.len() as u64);
    if !stored {
        path.write_atomic(bytes)?;
    }

    Ok(ResolvedBlob {
        hash,
        mime: mime.to_string(),
        byte_size: bytes.len() as u64,
        path,
    })
}

#[cfg(any(test, feature = "test-support"))]
pub fn write_blob_for_test(workspace: &Path, bytes: &[u8]) -> Result<ResolvedBlob, BlobError> {
    write_blob(&super::repository_lock::held_for_test(), workspace, bytes)
}

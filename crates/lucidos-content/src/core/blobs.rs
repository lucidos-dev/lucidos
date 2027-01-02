use std::path::{Path, PathBuf};
use std::sync::Arc;

use lucidos_events::engine::chat_image::is_llm_supported_image_mime;

use super::image_decode;
use super::pinned_path::PinnedPath;
use super::repository_lock::WorkspaceRepoLock;

#[cfg(any(test, feature = "test-support"))]
pub use lucidos_store::core::blobs::write_blob_for_test;
pub use lucidos_store::core::blobs::{
    blob_path, classify_unsupported_image, compute_hash, describe_unsupported_image, ext_for_mime,
    read_blob_as_base64, resolve_blob, sniff_image_mime, stored_mime_matches, write_blob,
    BlobError, ResolvedBlob, UnsupportedImage, ALLOWED_IMAGE_MIME_EXT, BLOBS_SUBDIR,
    UNSUPPORTED_IMAGE_FORMATS,
};

const PREVIEWS_SUBDIR: &str = ".lucidos/blob-previews";

/// INVARIANT: Long-edge cap for browser-facing previews. iOS Safari/WebKit silently
/// fails to render images whose decoded bitmap exceeds its per-image
/// memory budget — the symptom is an `<img>` element that loads and then
/// renders fully black. 2048 px keeps the decoded RGBA bitmap at ~16 MB
/// (well inside WebKit's budget on iPhone) while still giving comfortable
/// headroom for the popup viewer's pinch-zoom.
pub const PREVIEW_MAX_EDGE: u32 = 2048;

const PREVIEW_MIME: &str = "image/jpeg";
const PREVIEW_EXT: &str = "jpg";
const PREVIEW_JPEG_QUALITY: u8 = 85;

/// INVARIANT: JPEG files from phone cameras store pixels in the sensor's native
/// orientation (usually landscape) and use an EXIF tag to indicate how
/// to rotate for correct display. Browsers handle this automatically
/// when consuming the original bytes, but `image::load_from_memory()`
/// ignores EXIF — so any path that decodes + re-encodes (LLM-bound
/// compression, browser-facing preview) must rotate the pixels itself
/// or the re-encoded image will be sideways.
pub fn apply_exif_orientation(raw: &[u8], img: image::DynamicImage) -> image::DynamicImage {
    let mut cursor = std::io::Cursor::new(raw);
    let exif = match exif::Reader::new().read_from_container(&mut cursor) {
        Ok(exif) => exif,
        Err(_) => return img,
    };

    let orientation = match exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY) {
        Some(field) => match field.value.get_uint(0) {
            Some(v) => v,
            None => return img,
        },
        None => return img,
    };

    match orientation {
        1 => img,
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

pub fn decode_image_with_orientation(
    bytes: &[u8],
) -> Result<(&'static str, Arc<image::DynamicImage>), BlobError> {
    let mime = sniff_image_mime(bytes)
        .ok_or_else(|| BlobError::UnsupportedMime(classify_unsupported_image(bytes)))?;
    let image = image_decode::decode(bytes, mime).map_err(BlobError::UndecodableImage)?;
    Ok((mime, image))
}

pub fn validate_upload_bytes(bytes: &[u8]) -> Result<(), BlobError> {
    decode_image_with_orientation(bytes).map(drop)
}

fn preview_cache_path(workspace: &Path, hash: &str, max_edge: u32) -> PathBuf {
    workspace
        .join(PREVIEWS_SUBDIR)
        .join(&hash[..2])
        .join(format!("{hash}-{max_edge}.{PREVIEW_EXT}"))
}

fn preview_blob(path: PinnedPath, hash: &str, byte_size: u64) -> ResolvedBlob {
    ResolvedBlob {
        hash: hash.to_string(),
        mime: PREVIEW_MIME.to_string(),
        byte_size,
        path,
    }
}

pub fn get_or_create_preview(
    workspace: &Path,
    hash: &str,
    max_edge: u32,
) -> Result<Option<ResolvedBlob>, BlobError> {
    let original = match resolve_blob(workspace, hash) {
        Some(r) => r,
        None => return Ok(None),
    };

    let cache_path = PinnedPath::resolve(preview_cache_path(workspace, hash, max_edge))?;
    if let Ok(meta) = std::fs::metadata(cache_path.real()) {
        return Ok(Some(preview_blob(cache_path, hash, meta.len())));
    }

    let original_bytes = original.path.read()?;
    let (mime, img) = match decode_image_with_orientation(&original_bytes) {
        Ok(decoded) => decoded,
        Err(_) => return Ok(Some(original)),
    };
    let oversized = img.width().max(img.height()) > max_edge;
    if !oversized && is_llm_supported_image_mime(mime) {
        return Ok(Some(original));
    }

    let rgb = if oversized {
        img.resize(max_edge, max_edge, image::imageops::FilterType::Lanczos3)
            .to_rgb8()
    } else {
        img.to_rgb8()
    };

    let mut buf: Vec<u8> = Vec::new();
    {
        use image::codecs::jpeg::JpegEncoder;
        use image::{ColorType, ImageEncoder};
        JpegEncoder::new_with_quality(&mut buf, PREVIEW_JPEG_QUALITY)
            .write_image(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                ColorType::Rgb8.into(),
            )
            .map_err(|e| BlobError::Io(std::io::Error::other(e)))?;
    }

    cache_path.write_atomic(&buf)?;

    Ok(Some(preview_blob(cache_path, hash, buf.len() as u64)))
}

pub fn write_blob_from_base64(
    held: &WorkspaceRepoLock,
    workspace: &Path,
    base64_str: &str,
) -> Result<ResolvedBlob, BlobError> {
    write_blob(held, workspace, &decode_base64(base64_str)?)
}

pub fn write_uploaded_blobs_from_base64<'a>(
    held: &WorkspaceRepoLock,
    workspace: &Path,
    images: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<String>, BlobError> {
    // Validate the whole batch before creating any content-addressed file.
    let batch = images
        .into_iter()
        .map(|encoded| {
            let bytes = decode_base64(encoded)?;
            validate_upload_bytes(&bytes)?;
            Ok(bytes)
        })
        .collect::<Result<Vec<_>, BlobError>>()?;
    batch
        .iter()
        .map(|bytes| write_blob(held, workspace, bytes).map(|blob| blob.hash))
        .collect()
}

fn decode_base64(encoded: &str) -> Result<Vec<u8>, BlobError> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|e| BlobError::BadEncoding(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_bytes() -> Vec<u8> {
        vec![
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00,
        ]
    }

    fn jpeg_bytes() -> Vec<u8> {
        vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F']
    }

    fn webp_bytes() -> Vec<u8> {
        let mut v = b"RIFF\x24\x00\x00\x00WEBPVP8 ".to_vec();
        v.extend_from_slice(&[0x00; 16]);
        v
    }

    fn gif_bytes() -> Vec<u8> {
        b"GIF89a".to_vec()
    }

    fn heic_bytes() -> Vec<u8> {
        let mut v = vec![0x00, 0x00, 0x00, 0x18];
        v.extend_from_slice(b"ftyp");
        v.extend_from_slice(b"heic");
        v.extend_from_slice(&[0x00; 12]);
        v
    }

    #[test]
    fn compute_hash_returns_lowercase_hex_sha256_for_known_input() {
        assert_eq!(
            compute_hash(b"hello"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn compute_hash_returns_64_hex_chars_for_arbitrary_input() {
        let h = compute_hash(b"any random bytes here");
        assert_eq!(h.len(), 64);
        assert!(h
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn sniff_image_mime_recognizes_png() {
        assert_eq!(sniff_image_mime(&png_bytes()), Some("image/png"));
    }

    #[test]
    fn sniff_image_mime_recognizes_jpeg() {
        assert_eq!(sniff_image_mime(&jpeg_bytes()), Some("image/jpeg"));
    }

    #[test]
    fn sniff_image_mime_recognizes_webp() {
        assert_eq!(sniff_image_mime(&webp_bytes()), Some("image/webp"));
    }

    #[test]
    fn sniff_image_mime_recognizes_gif() {
        assert_eq!(sniff_image_mime(&gif_bytes()), Some("image/gif"));
    }

    #[test]
    fn sniff_image_mime_recognizes_heic_brand() {
        assert_eq!(sniff_image_mime(&heic_bytes()), Some("image/heic"));
    }

    #[test]
    fn sniff_image_mime_rejects_ftyp_without_heic_brand() {
        let mut v = vec![0x00, 0x00, 0x00, 0x18];
        v.extend_from_slice(b"ftypmp42");
        v.extend_from_slice(&[0x00; 12]);
        assert_eq!(sniff_image_mime(&v), None);
    }

    #[test]
    fn sniff_image_mime_rejects_text() {
        assert_eq!(sniff_image_mime(b"this is not an image"), None);
    }

    #[test]
    fn sniff_image_mime_rejects_too_short() {
        assert_eq!(sniff_image_mime(b""), None);
        assert_eq!(sniff_image_mime(&[0x89, 0x50]), None);
    }

    #[test]
    fn ext_for_mime_returns_jpg_for_jpeg() {
        assert_eq!(ext_for_mime("image/jpeg"), Some("jpg"));
    }

    #[test]
    fn ext_for_mime_returns_none_for_unknown() {
        assert_eq!(ext_for_mime("application/pdf"), None);
    }

    #[test]
    fn write_blob_writes_at_fan_out_path_and_returns_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = png_bytes();
        let resolved = write_blob_for_test(dir.path(), &bytes).expect("write_blob");

        let expected_hash = compute_hash(&bytes);
        assert_eq!(resolved.hash, expected_hash);
        assert_eq!(resolved.mime, "image/png");
        assert_eq!(resolved.byte_size, bytes.len() as u64);

        let expected_path = dir
            .path()
            .join("data/blobs")
            .join(&expected_hash[..2])
            .join(format!("{expected_hash}.png"));
        assert_eq!(resolved.path.named(), expected_path);
        assert!(expected_path.exists(), "blob file must exist on disk");
        let on_disk = std::fs::read(&expected_path).unwrap();
        assert_eq!(on_disk, bytes, "on-disk bytes must equal input");
    }

    #[test]
    fn write_blob_is_idempotent_on_repeat() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = png_bytes();
        let first = write_blob_for_test(dir.path(), &bytes).unwrap();
        let second = write_blob_for_test(dir.path(), &bytes).unwrap();
        assert_eq!(first, second, "second write returns identical Resolved");
        assert!(first.path.real().exists());
        let parent = first.path.real().parent().unwrap();
        let entries: Vec<_> = std::fs::read_dir(parent)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().into_string().unwrap())
            .collect();
        assert!(
            !entries.iter().any(|n| n.starts_with(".tmp-")),
            "no .tmp-* files after idempotent write: {entries:?}"
        );
    }

    #[test]
    fn write_blob_survives_concurrent_identical_writes() {
        use std::sync::{Arc, Barrier};
        let bytes = png_bytes();
        let hash = compute_hash(&bytes);
        for _ in 0..25 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().to_path_buf();
            let n = 6;
            let barrier = Arc::new(Barrier::new(n));
            let mut handles = Vec::new();
            for _ in 0..n {
                let path = path.clone();
                let bytes = bytes.clone();
                let barrier = Arc::clone(&barrier);
                handles.push(std::thread::spawn(move || {
                    barrier.wait();
                    write_blob_for_test(&path, &bytes)
                }));
            }
            for h in handles {
                h.join()
                    .unwrap()
                    .expect("concurrent identical write must succeed");
            }
            assert!(resolve_blob(&path, &hash).is_some());
        }
    }

    #[test]
    fn write_blob_rejects_non_image_bytes_with_unsupported_mime() {
        let dir = tempfile::tempdir().unwrap();
        let result = write_blob_for_test(dir.path(), b"plain text not an image");
        assert!(matches!(
            result,
            Err(BlobError::UnsupportedMime(UnsupportedImage::Unknown))
        ));
        assert!(
            !dir.path().join("data/blobs").exists(),
            "rejected upload must not create the blobs directory"
        );
    }

    #[test]
    fn sniff_image_mime_prefers_compatible_avif_but_stays_inside_ftyp() {
        assert_eq!(
            sniff_image_mime(b"\x00\x00\x00\x14ftypmif1\0\0\0\0avif"),
            Some("image/avif")
        );
        assert_eq!(
            sniff_image_mime(b"\x00\x00\x00\x10ftypmif1\0\0\0\0avif"),
            Some("image/heic")
        );
    }

    #[test]
    fn upload_gate_rejects_corrupt_images_with_recognized_signatures() {
        assert!(matches!(
            validate_upload_bytes(&png_bytes()),
            Err(BlobError::UndecodableImage(_))
        ));
        assert!(matches!(
            validate_upload_bytes(&heic_bytes()),
            Err(BlobError::UndecodableImage(_))
        ));
    }

    #[test]
    fn every_allowlisted_format_has_a_real_fixture_and_jpeg_previews_for_non_llm_formats() {
        use std::io::Cursor;
        let dir = tempfile::tempdir().unwrap();
        let pixels = image::DynamicImage::new_rgba8(4, 2);
        for &(mime, ext) in ALLOWED_IMAGE_MIME_EXT {
            let bytes = match mime {
                "image/heic" | "image/avif" if !cfg!(target_os = "macos") => continue,
                "image/heic" => include_bytes!("image-fixtures/grid.heic").to_vec(),
                "image/avif" => include_bytes!("image-fixtures/still.avif").to_vec(),
                _ => {
                    let mut buffer = Cursor::new(Vec::new());
                    let format = image::ImageFormat::from_extension(ext).unwrap();
                    if format == image::ImageFormat::Jpeg {
                        pixels.to_rgb8().write_to(&mut buffer, format).unwrap();
                    } else {
                        pixels.write_to(&mut buffer, format).unwrap();
                    }
                    buffer.into_inner()
                }
            };
            let (sniffed, _) = decode_image_with_orientation(&bytes).unwrap();
            assert_eq!(mime, sniffed);
            let original = write_blob_for_test(dir.path(), &bytes).unwrap();
            let preview = get_or_create_preview(dir.path(), &original.hash, PREVIEW_MAX_EDGE)
                .unwrap()
                .unwrap();
            if is_llm_supported_image_mime(mime) {
                assert_eq!(preview, original);
            } else {
                assert_eq!(preview.mime, "image/jpeg");
                assert_eq!(
                    sniff_image_mime(&preview.path.read().unwrap()),
                    Some("image/jpeg")
                );
            }
        }
    }

    #[test]
    fn write_blob_calls_an_empty_upload_empty_rather_than_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let err = write_blob_for_test(dir.path(), b"").expect_err("empty bytes must be refused");
        assert!(matches!(
            err,
            BlobError::UnsupportedMime(UnsupportedImage::Empty)
        ));
        assert_eq!(
            err.to_string(),
            "unsupported image: the upload was empty (0 bytes)"
        );
    }

    #[test]
    fn write_blob_names_pdf_instead_of_reciting_the_allowlist() {
        let dir = tempfile::tempdir().unwrap();
        let err = write_blob_for_test(dir.path(), b"%PDF-1.7").expect_err("PDF must be refused");
        assert_eq!(
            err.to_string(),
            "unsupported image: that's a PDF document, save it as PNG or JPEG first"
        );
        assert!(
            !err.to_string().contains("allowed:"),
            "the rejection must not recite the allowlist"
        );
    }

    #[test]
    fn write_blob_reports_unplaceable_bytes_as_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let err = write_blob_for_test(dir.path(), &[0x13, 0x37, 0x42, 0x99])
            .expect_err("must be refused");
        assert_eq!(
            err.to_string(),
            "unsupported image: those bytes are not an image Lucidos can read"
        );
    }

    #[test]
    fn describe_unsupported_image_names_the_formats_in_the_table() {
        assert_eq!(describe_unsupported_image(b"%PDF-1.7\n"), Some("PDF"));
        assert_eq!(
            describe_unsupported_image(b"<svg width=\"1\"/>"),
            Some("SVG")
        );
        assert_eq!(
            describe_unsupported_image(b"<?xml version=\"1.0\"?><svg/>"),
            Some("SVG")
        );
    }

    #[test]
    fn describe_unsupported_image_never_names_a_format_we_store() {
        for accepted in [
            png_bytes(),
            jpeg_bytes(),
            webp_bytes(),
            gif_bytes(),
            heic_bytes(),
        ] {
            assert_eq!(describe_unsupported_image(&accepted), None);
        }
    }

    #[test]
    fn unsupported_image_ids_all_have_a_label() {
        for (id, label) in UNSUPPORTED_IMAGE_FORMATS {
            assert!(!label.is_empty(), "{id} has no label");
            assert!(
                label.starts_with("a ") || label.starts_with("an "),
                "{id}'s label must read as a noun phrase, got {label:?}"
            );
        }
    }

    #[test]
    fn write_blob_stores_the_uploaded_bytes_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = png_bytes();
        let written = write_blob_for_test(dir.path(), &bytes).unwrap();
        let on_disk = written.path.read().unwrap();
        assert_eq!(compute_hash(&on_disk), compute_hash(&bytes));
    }

    #[test]
    fn resolve_blob_round_trips_after_write() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = png_bytes();
        let written = write_blob_for_test(dir.path(), &bytes).unwrap();
        let resolved = resolve_blob(dir.path(), &written.hash).expect("resolve after write");
        assert_eq!(resolved, written);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_file_is_no_stored_image_but_a_moved_folder_still_holds_them() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let hidden = outside.path().join("hidden.txt");
        std::fs::write(&hidden, "hidden words").unwrap();
        let hash = "a".repeat(64);
        let planted = blob_path(dir.path(), &hash, "png");
        std::fs::create_dir_all(planted.parent().unwrap()).unwrap();
        symlink(&hidden, &planted).unwrap();
        assert!(resolve_blob(dir.path(), &hash).is_none());
        assert!(read_blob_as_base64(dir.path(), &hash).is_none());
        assert!(matches!(
            get_or_create_preview(dir.path(), &hash, 2048),
            Ok(None)
        ));

        let bytes = png_bytes();
        let planted = blob_path(dir.path(), &compute_hash(&bytes), "png");
        std::fs::create_dir_all(planted.parent().unwrap()).unwrap();
        symlink(outside.path().join("new.png"), &planted).unwrap();
        assert!(write_blob_for_test(dir.path(), &bytes).is_err());
        assert!(!outside.path().join("new.png").exists());
        std::fs::remove_file(&planted).unwrap();

        let blobs = dir.path().join(BLOBS_SUBDIR);
        std::fs::rename(&blobs, outside.path().join("disk")).unwrap();
        symlink(outside.path().join("disk"), &blobs).unwrap();
        let written = write_blob_for_test(dir.path(), &bytes).unwrap();
        assert_eq!(resolve_blob(dir.path(), &written.hash), Some(written));
    }

    #[cfg(unix)]
    #[test]
    fn no_stored_image_is_read_or_written_through_a_swapped_folder() {
        let bytes = png_bytes();
        let hash = compute_hash(&bytes);
        for write in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let file = blob_path(dir.path(), &hash, "png");
            let folder = file.parent().unwrap().to_path_buf();
            std::fs::create_dir_all(&folder).unwrap();
            if !write {
                write_blob_for_test(dir.path(), &bytes).unwrap();
                std::fs::write(outside.path().join(format!("{hash}.png")), "hidden").unwrap();
            }
            let (link, target) = (folder.clone(), outside.path().to_path_buf());
            crate::core::pinned_path::swap_hook::before_next_use(&file, move || {
                std::fs::rename(&link, link.with_extension("aside")).unwrap();
                std::os::unix::fs::symlink(target, link).unwrap();
            });
            let refused = match write {
                true => write_blob_for_test(dir.path(), &bytes).is_err(),
                false => read_blob_as_base64(dir.path(), &hash).is_none(),
            };
            assert!(folder.is_symlink(), "write={write}: the swap never ran");
            assert!(refused, "write={write}");
            let left = std::fs::read_dir(outside.path()).unwrap().count();
            assert_eq!(left, usize::from(!write), "write={write}");
        }
    }

    #[test]
    fn resolve_blob_returns_none_for_unknown_hash() {
        let dir = tempfile::tempdir().unwrap();
        assert!(resolve_blob(dir.path(), &"a".repeat(64)).is_none());
    }

    #[test]
    fn resolve_blob_returns_none_for_malformed_hash() {
        let dir = tempfile::tempdir().unwrap();
        assert!(resolve_blob(dir.path(), "short").is_none());
        assert!(resolve_blob(dir.path(), "..").is_none());
        assert!(resolve_blob(dir.path(), &"g".repeat(64)).is_none());
    }

    fn encoded_jpeg(width: u32, height: u32) -> Vec<u8> {
        use image::codecs::jpeg::JpegEncoder;
        use image::{ColorType, ImageEncoder};
        let pixels = vec![128u8; (width * height * 3) as usize];
        let mut buf: Vec<u8> = Vec::new();
        let encoder = JpegEncoder::new_with_quality(&mut buf, 70);
        encoder
            .write_image(&pixels, width, height, ColorType::Rgb8.into())
            .expect("encode jpeg");
        buf
    }

    #[test]
    fn get_or_create_preview_returns_original_when_image_within_max_edge() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = encoded_jpeg(800, 600);
        let written = write_blob_for_test(dir.path(), &bytes).unwrap();

        let preview = get_or_create_preview(dir.path(), &written.hash, 2048)
            .expect("Ok for known small image")
            .expect("Some for known small image");

        assert_eq!(preview.path, written.path, "small image: serve original");
        assert_eq!(preview.mime, written.mime);
        assert_eq!(preview.byte_size, written.byte_size);
    }

    #[test]
    fn get_or_create_preview_downscales_long_edge_to_max_when_image_exceeds_it() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = encoded_jpeg(4000, 3000);
        let written = write_blob_for_test(dir.path(), &bytes).unwrap();

        let preview = get_or_create_preview(dir.path(), &written.hash, 2048)
            .expect("Ok for known large image")
            .expect("Some for known large image");

        assert_ne!(
            preview.path, written.path,
            "large image: distinct preview file"
        );
        assert_eq!(preview.mime, "image/jpeg", "preview is always JPEG");
        assert!(
            preview.path.real().exists(),
            "preview file must exist on disk"
        );
        assert!(
            preview.byte_size < written.byte_size,
            "preview should be smaller than original ({} >= {})",
            preview.byte_size,
            written.byte_size
        );

        let preview_bytes = preview.path.read().unwrap();
        let img = image::load_from_memory(&preview_bytes).expect("decode preview jpeg");
        assert_eq!(
            (img.width(), img.height()),
            (2048, 1536),
            "long edge clamped, aspect preserved"
        );
    }

    #[test]
    fn get_or_create_preview_caches_result_on_disk_for_second_call() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = encoded_jpeg(4000, 3000);
        let written = write_blob_for_test(dir.path(), &bytes).unwrap();

        let first = get_or_create_preview(dir.path(), &written.hash, 2048)
            .unwrap()
            .unwrap();
        let mtime_first = std::fs::metadata(first.path.real())
            .unwrap()
            .modified()
            .unwrap();

        std::thread::sleep(std::time::Duration::from_millis(20));

        let second = get_or_create_preview(dir.path(), &written.hash, 2048)
            .unwrap()
            .unwrap();
        let mtime_second = std::fs::metadata(second.path.real())
            .unwrap()
            .modified()
            .unwrap();

        assert_eq!(first.path, second.path);
        assert_eq!(
            mtime_first, mtime_second,
            "second call must serve from cache, not re-encode"
        );
    }

    #[test]
    fn get_or_create_preview_returns_none_for_unknown_hash() {
        let dir = tempfile::tempdir().unwrap();
        match get_or_create_preview(dir.path(), &"a".repeat(64), 2048) {
            Ok(None) => {}
            other => panic!("expected Ok(None) for unknown hash, got {other:?}"),
        }
    }

    #[test]
    fn get_or_create_preview_falls_back_to_original_when_decode_fails() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = heic_bytes();
        let written = write_blob_for_test(dir.path(), &bytes).unwrap();

        let preview = get_or_create_preview(dir.path(), &written.hash, 2048)
            .expect("must not error on undecodable bytes")
            .expect("Some for an existing hash");

        assert_eq!(preview.path, written.path, "fallback: serve original bytes");
        assert_eq!(preview.mime, "image/heic");
    }
}

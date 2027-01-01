use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use image::{DynamicImage, ImageFormat, ImageReader};

use super::blobs::{apply_exif_orientation, compute_hash};

const GRID_HEIC: &[u8] = include_bytes!("image-fixtures/grid.heic");
const STILL_AVIF: &[u8] = include_bytes!("image-fixtures/still.avif");
const CONVERTER_TIMEOUT: Duration = Duration::from_secs(15);
const CACHE_MAX_BYTES: usize = 128 * 1024 * 1024;
const CACHE_MAX_ENTRIES: usize = 16;
const MAX_CONVERTED_FILE_BYTES: u64 = 64 * 1024 * 1024;

pub(super) fn decode(bytes: &[u8], mime: &str) -> Result<Arc<DynamicImage>, String> {
    match mime {
        "image/heic" => decode_external(bytes, "HEIC", "heic", GRID_HEIC, &HEIC_CONVERTERS),
        "image/avif" => decode_external(bytes, "AVIF", "avif", STILL_AVIF, &AVIF_CONVERTERS),
        _ => {
            let format = ImageFormat::from_mime_type(mime)
                .ok_or_else(|| format!("Unsupported image type: {mime}"))?;
            decode_raster(bytes, format).map(Arc::new).map_err(|_| {
                format!("Could not decode {mime} image. Check that the file is intact.")
            })
        }
    }
}

fn decode_raster(bytes: &[u8], format: ImageFormat) -> image::ImageResult<DynamicImage> {
    let image = ImageReader::with_format(Cursor::new(bytes), format).decode()?;
    Ok(apply_exif_orientation(bytes, image))
}

#[derive(Default)]
struct DecodedCache {
    entries: VecDeque<(String, Arc<DynamicImage>)>,
    bytes: usize,
}

impl DecodedCache {
    fn get(&mut self, hash: &str) -> Option<Arc<DynamicImage>> {
        let pos = self.entries.iter().position(|(key, _)| key == hash)?;
        let entry = self.entries.remove(pos)?;
        let image = Arc::clone(&entry.1);
        self.entries.push_back(entry);
        Some(image)
    }

    fn insert(&mut self, hash: String, image: Arc<DynamicImage>) {
        let size = image.as_bytes().len();
        if size > CACHE_MAX_BYTES || self.get(&hash).is_some() {
            return;
        }
        while self.entries.len() >= CACHE_MAX_ENTRIES || self.bytes + size > CACHE_MAX_BYTES {
            if let Some((_, evicted)) = self.entries.pop_front() {
                self.bytes -= evicted.as_bytes().len();
            }
        }
        self.bytes += size;
        self.entries.push_back((hash, image));
    }
}

static CACHE: Mutex<DecodedCache> = Mutex::new(DecodedCache {
    entries: VecDeque::new(),
    bytes: 0,
});

struct Candidate {
    path: PathBuf,
    available: OnceLock<bool>,
}

impl Candidate {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            available: OnceLock::new(),
        }
    }

    fn supports(&self, probe: impl FnOnce() -> bool) -> bool {
        *self.available.get_or_init(probe)
    }
}

struct Converter {
    program: &'static str,
    candidates: OnceLock<Vec<Candidate>>,
}

impl Converter {
    const fn new(program: &'static str) -> Self {
        Self {
            program,
            candidates: OnceLock::new(),
        }
    }

    fn candidates(&self, resolve: impl FnOnce() -> Vec<PathBuf>) -> &[Candidate] {
        self.candidates
            .get_or_init(|| resolve().into_iter().map(Candidate::new).collect())
    }
}

#[cfg(target_os = "macos")]
static HEIC_CONVERTERS: [Converter; 1] = [Converter::new("/usr/bin/sips")];
#[cfg(target_os = "macos")]
static AVIF_CONVERTERS: [Converter; 1] = [Converter::new("/usr/bin/sips")];

#[cfg(not(target_os = "macos"))]
static HEIC_CONVERTERS: [Converter; 3] = [
    Converter::new("heif-convert"),
    Converter::new("magick"),
    Converter::new("convert"),
];
#[cfg(not(target_os = "macos"))]
static AVIF_CONVERTERS: [Converter; 4] = [
    Converter::new("heif-convert"),
    Converter::new("avifdec"),
    Converter::new("magick"),
    Converter::new("convert"),
];

fn decode_external(
    bytes: &[u8],
    label: &str,
    extension: &str,
    fixture: &[u8],
    converters: &[Converter],
) -> Result<Arc<DynamicImage>, String> {
    let hash = compute_hash(bytes);
    if let Some(image) = CACHE.lock().unwrap().get(&hash) {
        return Ok(image);
    }
    let image = try_converters(
        converters,
        |program| resolve_converter_candidates(program, std::env::var_os("PATH").as_deref()),
        |program, binary, probe| {
            convert_image(program, binary, extension, if probe { fixture } else { bytes })
        },
    )
    .map_err(|available| {
        if available {
            format!("Could not decode this {label} image. Save it as PNG or JPEG and try again.")
        } else if cfg!(target_os = "macos") {
            format!("This Mac cannot decode {label}. Save the image as PNG or JPEG and try again.")
        } else {
            format!("This server cannot decode {label}. Install libheif-examples or save the image as PNG or JPEG.")
        }
    })?;
    let mut cache = CACHE.lock().unwrap();
    if let Some(cached) = cache.get(&hash) {
        return Ok(cached);
    }
    let image = Arc::new(image);
    cache.insert(hash, Arc::clone(&image));
    Ok(image)
}

fn try_converters<T>(
    converters: &[Converter],
    mut candidates_for: impl FnMut(&str) -> Vec<PathBuf>,
    mut attempt: impl FnMut(&str, &Path, bool) -> std::io::Result<T>,
) -> Result<T, bool> {
    let mut available = false;
    for converter in converters {
        for candidate in converter.candidates(|| candidates_for(converter.program)) {
            if candidate.supports(|| attempt(converter.program, &candidate.path, true).is_ok()) {
                available = true;
                if let Ok(image) = attempt(converter.program, &candidate.path, false) {
                    return Ok(image);
                }
            }
        }
    }
    Err(available)
}

fn convert_image(
    program: &str,
    binary: &Path,
    extension: &str,
    bytes: &[u8],
) -> std::io::Result<DynamicImage> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join(format!("source.{extension}"));
    let output = dir.path().join("converted.jpg");
    std::fs::write(&input, bytes)?;
    let command = converter_command(program, binary, extension, &input, &output)?;
    wait_for_converter(spawn_converter(command)?, CONVERTER_TIMEOUT)?;
    let mut jpeg = Vec::new();
    std::fs::File::open(output)?
        .take(MAX_CONVERTED_FILE_BYTES + 1)
        .read_to_end(&mut jpeg)?;
    if jpeg.len() as u64 > MAX_CONVERTED_FILE_BYTES {
        return Err(std::io::Error::other("converted image too large"));
    }
    // Some converters leave orientation metadata on their JPEG output.
    decode_raster(&jpeg, ImageFormat::Jpeg).map_err(std::io::Error::other)
}

fn resolve_converter_candidates(program: &str, path_env: Option<&OsStr>) -> Vec<PathBuf> {
    let program_path = Path::new(program);
    if program_path.is_absolute() {
        return if program_path.is_file() {
            vec![program_path.to_path_buf()]
        } else {
            Vec::new()
        };
    }
    let mut candidates = Vec::new();
    let path_dirs = path_env
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| !dir.as_os_str().is_empty());
    let fallback_dirs = [PathBuf::from("/usr/local/bin"), PathBuf::from("/usr/bin")];
    for dir in path_dirs.chain(fallback_dirs) {
        let candidate = dir.join(program);
        if candidate.is_file() && !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    candidates
}

fn converter_command(
    program: &str,
    binary: &Path,
    extension: &str,
    input: &Path,
    output: &Path,
) -> std::io::Result<Command> {
    let binary = binary
        .to_str()
        .ok_or_else(|| std::io::Error::other("the converter's path is not text"))?;
    let mut command = lucidos_home::programs::unprivileged(binary)?;
    match program {
        "/usr/bin/sips" => {
            command
                .args(["-s", "format", "jpeg"])
                .arg(input)
                .arg("--out")
                .arg(output);
        }
        "magick" | "convert" => {
            let mut first_frame = std::ffi::OsString::from(format!("{extension}:"));
            first_frame.push(input);
            first_frame.push("[0]");
            command.arg(first_frame).arg("-auto-orient").arg(output);
        }
        _ => {
            command.arg(input).arg(output);
        }
    }
    Ok(command)
}

fn spawn_converter(mut command: Command) -> std::io::Result<Child> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn wait_for_converter(mut child: Child, timeout: Duration) -> std::io::Result<()> {
    let deadline = Instant::now() + timeout;
    let error = loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(std::io::Error::other(format!(
                    "converter exited with {status}"
                )))
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                break std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "image converter timed out",
                )
            }
            Err(error) => break error,
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_once_per_candidate_and_falls_back_for_the_submitted_image() {
        let converters = [
            Converter::new("missing"),
            Converter::new("partial"),
            Converter::new("working"),
        ];
        let mut calls = Vec::new();
        for _ in 0..2 {
            let result = try_converters(
                &converters,
                |program| vec![PathBuf::from(format!("/fake/{program}"))],
                |program, _binary, probe| {
                    calls.push((program.to_string(), probe));
                    match (program, probe) {
                        ("partial", true) | ("working", _) => Ok(42),
                        _ => Err(std::io::Error::other("cannot decode")),
                    }
                },
            );
            assert_eq!(result, Ok(42));
        }
        assert_eq!(calls.iter().filter(|(_, probe)| *probe).count(), 3);
        assert_eq!(calls.iter().filter(|(_, probe)| !probe).count(), 4);
    }

    #[test]
    fn resolve_converter_candidates_prefers_path_order_before_system_fallbacks() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let first_bin = first.path().join("lucidos-test-converter");
        let second_bin = second.path().join("lucidos-test-converter");
        std::fs::write(&first_bin, b"").unwrap();
        std::fs::write(&second_bin, b"").unwrap();

        let joined = std::env::join_paths([first.path(), second.path(), first.path()]).unwrap();
        let candidates = resolve_converter_candidates("lucidos-test-converter", Some(&joined));
        assert_eq!(candidates, vec![first_bin, second_bin]);
    }

    #[test]
    fn try_converters_probes_later_candidate_for_same_program_when_earlier_fails() {
        let converters = [Converter::new("convert")];
        let distro = PathBuf::from("/usr/bin/convert");
        let custom = PathBuf::from("/opt/im/bin/convert");
        let mut probed = Vec::new();
        let mut decoded_with = Vec::new();
        for _ in 0..2 {
            let result = try_converters(
                &converters,
                |_| vec![distro.clone(), custom.clone()],
                |_program, binary, probe| {
                    if probe {
                        probed.push(binary.to_path_buf());
                    } else {
                        decoded_with.push(binary.to_path_buf());
                    }
                    if binary == custom {
                        Ok(99)
                    } else {
                        Err(std::io::Error::other("missing delegate"))
                    }
                },
            );
            assert_eq!(result, Ok(99));
        }
        assert_eq!(probed, vec![distro, custom.clone()]);
        assert_eq!(decoded_with, vec![custom.clone(), custom]);
    }

    #[test]
    fn try_converters_falls_through_to_later_candidate_for_same_program_on_decode_failure() {
        let converters = [Converter::new("heif-convert")];
        let path_bin = PathBuf::from("/usr/local/bin/heif-convert");
        let system_bin = PathBuf::from("/usr/bin/heif-convert");
        let mut probed = Vec::new();
        let mut decoded_with = Vec::new();
        for _ in 0..2 {
            let result = try_converters(
                &converters,
                |_| vec![path_bin.clone(), system_bin.clone()],
                |_program, binary, probe| {
                    if probe {
                        probed.push(binary.to_path_buf());
                        Ok(1)
                    } else {
                        decoded_with.push(binary.to_path_buf());
                        if binary == system_bin {
                            Ok(99)
                        } else {
                            Err(std::io::Error::other("unsupported variant"))
                        }
                    }
                },
            );
            assert_eq!(result, Ok(99));
        }
        assert_eq!(probed, vec![path_bin.clone(), system_bin.clone()]);
        assert_eq!(
            decoded_with,
            vec![path_bin.clone(), system_bin.clone(), path_bin, system_bin,]
        );
    }

    #[test]
    fn cache_evicts_least_recently_used_images() {
        let mut cache = DecodedCache::default();
        let image = Arc::new(DynamicImage::new_rgb8(2, 2));
        for index in 0..CACHE_MAX_ENTRIES {
            cache.insert(index.to_string(), Arc::clone(&image));
        }
        assert!(Arc::ptr_eq(&cache.get("0").unwrap(), &image));
        cache.insert("new".into(), Arc::clone(&image));
        assert!(cache.get("0").is_some());
        assert!(cache.get("1").is_none());
        assert_eq!(cache.bytes, CACHE_MAX_ENTRIES * image.as_bytes().len());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn converter_timeout_kills_and_reaps_without_blocking_the_runtime() {
        assert_converter_timeout("exec sleep 30").await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn converter_timeout_before_startup_completes() {
        // A stopped shell cannot publish its PID or finish startup at any deadline.
        assert_converter_timeout("kill -STOP $$; exec sleep 30").await;
    }

    #[cfg(unix)]
    async fn assert_converter_timeout(script: &'static str) {
        const TIMEOUT: Duration = Duration::from_millis(500);
        let (started, spawned) = tokio::sync::oneshot::channel();
        let worker = tokio::task::spawn_blocking(move || {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            let child = spawn_converter(command).unwrap();
            let pid = libc::pid_t::try_from(child.id()).unwrap();
            started.send(pid).unwrap();
            let start = Instant::now();
            let error = wait_for_converter(child, TIMEOUT).unwrap_err();
            assert!(start.elapsed() >= TIMEOUT);
            error.kind()
        });
        let pid = spawned.await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!worker.is_finished());
        assert_eq!(worker.await.unwrap(), std::io::ErrorKind::TimedOut);
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
    }

    #[test]
    fn converter_output_exif_is_applied_once() {
        let image = DynamicImage::new_rgb8(4, 2);
        let mut jpeg = Cursor::new(Vec::new());
        image.write_to(&mut jpeg, ImageFormat::Jpeg).unwrap();
        let mut jpeg = jpeg.into_inner();
        let exif = b"\xff\xe1\x00\x22Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        jpeg.splice(2..2, exif.iter().copied());
        let upright = decode_raster(&jpeg, ImageFormat::Jpeg).unwrap();
        assert_eq!((upright.width(), upright.height()), (2, 4));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn sips_preserves_exif_until_decoder_rotates_the_output() {
        let bytes = include_bytes!("image-fixtures/orientation-6.heic");
        let image =
            convert_image("/usr/bin/sips", Path::new("/usr/bin/sips"), "heic", bytes).unwrap();
        assert_eq!((image.width(), image.height()), (24, 40));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn sips_decodes_real_grid_heic_and_avif_and_caches_the_pixels() {
        for (bytes, mime, dims) in [
            (GRID_HEIC, "image/heic", (1150, 1050)),
            (STILL_AVIF, "image/avif", (6, 4)),
        ] {
            let image = decode(bytes, mime).unwrap();
            assert_eq!((image.width(), image.height()), dims);
            assert!(Arc::ptr_eq(&image, &decode(bytes, mime).unwrap()));
        }
    }
}

use super::{data_api::resolve_data_read, ApiError, AppState};
use axum::{
    extract::{Query, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Seek, SeekFrom};

#[derive(Deserialize)]
pub(super) struct ShapeQuery {
    path: String,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Shape {
    width: u32,
    height: u32,
}

pub(super) async fn shape(
    State(state): State<AppState>,
    Query(query): Query<ShapeQuery>,
) -> Result<Json<Option<Shape>>, ApiError> {
    let data = state.workspace_path.join(crate::core::DATA_DIR);
    tokio::task::spawn_blocking(move || {
        let missing = || ApiError::with_code(404, "Media not found");
        let path = resolve_data_read(&data, &query.path)
            .filter(|p| p.is_file())
            .ok_or_else(missing)?;
        let mut file = std::fs::File::open(path).map_err(|_| missing())?;
        probe(&mut file)
            .map(Json)
            .map_err(|_| ApiError::with_code(500, "Cannot read media header"))
    })
    .await
    .map_err(|_| ApiError::with_code(500, "Media reader failed"))?
}

const MAX_BOXES: usize = 1024;

fn read<const N: usize>(file: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn probe(file: &mut (impl Read + Seek)) -> io::Result<Option<Shape>> {
    let end = file.seek(SeekFrom::End(0))?;
    scan(file, 0, end, b"moov", &mut { MAX_BOXES })
}

fn scan(
    file: &mut (impl Read + Seek),
    mut start: u64,
    end: u64,
    wanted: &[u8; 4],
    remaining: &mut usize,
) -> io::Result<Option<Shape>> {
    while end - start >= 8 && *remaining > 0 {
        *remaining -= 1;
        file.seek(SeekFrom::Start(start))?;
        let size = u32::from_be_bytes(read(file)?);
        let kind = read::<4>(file)?;
        let (length, header) = match size {
            0 => (end - start, 8),
            1 if end - start >= 16 => (u64::from_be_bytes(read(file)?), 16),
            n => (u64::from(n), 8),
        };
        if length < header || length > end - start {
            break;
        }
        let next = start + length;
        if &kind == wanted {
            let found = match wanted {
                b"moov" => scan(file, start + header, next, b"trak", remaining)?,
                b"trak" => scan(file, start + header, next, b"tkhd", remaining)?,
                _ => track_shape(file, length - header)?,
            };
            if found.is_some() {
                return Ok(found);
            }
        }
        start = next;
    }
    Ok(None)
}

fn track_shape(file: &mut (impl Read + Seek), length: u64) -> io::Result<Option<Shape>> {
    if length < 84 {
        return Ok(None);
    }
    match read::<1>(file)?[0] {
        0 => file.seek(SeekFrom::Current(39))?,
        1 if length >= 96 => file.seek(SeekFrom::Current(51))?,
        _ => return Ok(None),
    };
    let matrix = read::<36>(file)?;
    let mut width = u32::from_be_bytes(read(file)?) >> 16;
    let mut height = u32::from_be_bytes(read(file)?) >> 16;
    if width == 0 || height == 0 {
        return Ok(None);
    }
    if matrix[0..4] == [0; 4]
        && matrix[16..20] == [0; 4]
        && matrix[4..8] != [0; 4]
        && matrix[12..16] != [0; 4]
    {
        std::mem::swap(&mut width, &mut height);
    }
    Ok(Some(Shape { width, height }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn atom(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        [
            ((8 + payload.len()) as u32).to_be_bytes().as_slice(),
            kind,
            payload,
        ]
        .concat()
    }

    fn track(version: u8, matrix: [i32; 4]) -> Vec<u8> {
        let mut body = vec![0; if version == 1 { 52 } else { 40 }];
        body[0] = version;
        let [a, b, c, d] = matrix;
        for value in [a, b, 0, c, d, 0, 0, 0, 16384, 1920, 1080] {
            body.extend_from_slice(&(value << 16).to_be_bytes());
        }
        atom(b"trak", &atom(b"tkhd", &body))
    }

    #[test]
    fn applies_phone_rotation_for_both_header_versions() {
        for version in [0, 1] {
            for matrix in [[0, 1, -1, 0], [0, -1, 1, 0]] {
                let bytes = atom(b"moov", &track(version, matrix));
                assert_eq!(
                    probe(&mut Cursor::new(bytes)).unwrap(),
                    Some(Shape {
                        width: 1080,
                        height: 1920
                    })
                );
            }
        }
    }

    #[test]
    fn seeks_over_large_payload_and_rejects_invalid_bounds() {
        let mut file = tempfile::tempfile().unwrap();
        let offset = 1_u64 << 33;
        use std::io::Write;
        file.write_all(b"\0\0\0\x01mdat").unwrap();
        file.write_all(&offset.to_be_bytes()).unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        let mut movie = atom(b"moov", &track(0, [1, 0, 0, 1]));
        file.write_all(&movie).unwrap();
        assert_eq!(
            probe(&mut file).unwrap(),
            Some(Shape {
                width: 1920,
                height: 1080
            })
        );
        movie.pop();
        assert_eq!(probe(&mut Cursor::new(movie)).unwrap(), None);
        let mut many = atom(b"free", &[]).repeat(MAX_BOXES);
        many.extend(atom(b"moov", &track(0, [1, 0, 0, 1])));
        assert_eq!(probe(&mut Cursor::new(many)).unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_absolute_parent_and_unreadable_link_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        std::fs::create_dir_all(data.join("artifacts")).unwrap();
        std::fs::create_dir(data.join("postgres")).unwrap();
        for (name, target) in [
            ("out", tmp.path().join("clip")),
            ("hidden", data.join("postgres/clip")),
        ] {
            std::fs::write(&target, []).unwrap();
            std::os::unix::fs::symlink(target, data.join("artifacts").join(name)).unwrap();
        }
        for path in [
            "/clip",
            "../clip",
            "artifacts/../clip",
            "artifacts/out",
            "artifacts/hidden",
        ] {
            assert!(resolve_data_read(&data, path).is_none(), "{path}");
        }
    }
}

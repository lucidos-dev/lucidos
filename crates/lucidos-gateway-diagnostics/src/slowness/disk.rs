use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

const CRITICAL_FREE_BYTES: u64 = 2_000_000_000;

const READ_CEILING: Duration = Duration::from_secs(1);

pub fn is_critical(free_bytes: u64) -> bool {
    free_bytes < CRITICAL_FREE_BYTES
}

#[derive(Default)]
pub struct DiskReader {
    in_flight: Arc<AtomicBool>,
}

impl DiskReader {
    pub fn lowest_free_bytes(&self, volumes: &[PathBuf]) -> Option<u64> {
        self.read_bounded(volumes.to_vec(), READ_CEILING, |volumes| {
            volumes
                .iter()
                .filter_map(|v| fs2::available_space(v).ok())
                .min()
        })
    }

    fn read_bounded<F>(&self, volumes: Vec<PathBuf>, ceiling: Duration, read: F) -> Option<u64>
    where
        F: FnOnce(&[PathBuf]) -> Option<u64> + Send + 'static,
    {
        if self.in_flight.swap(true, Ordering::AcqRel) {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        let in_flight = self.in_flight.clone();
        let spawned = std::thread::Builder::new()
            .name("slowness-disk".into())
            .spawn(move || {
                let free = read(&volumes);
                in_flight.store(false, Ordering::Release);
                let _ = tx.send(free);
            });
        if spawned.is_err() {
            self.in_flight.store(false, Ordering::Release);
            return None;
        }
        rx.recv_timeout(ceiling).ok().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn critical_means_under_two_gigabytes() {
        assert!(is_critical(0));
        assert!(is_critical(1_999_999_999));
        assert!(!is_critical(2_000_000_000));
    }

    #[test]
    fn a_readable_volume_reports_its_free_space() {
        let dir = tempfile::tempdir().unwrap();
        let free = DiskReader::default().lowest_free_bytes(&[dir.path().to_path_buf()]);
        assert!(free.is_some());
    }

    #[test]
    fn a_missing_volume_reports_nothing() {
        let free = DiskReader::default().lowest_free_bytes(&["/no/such/volume".into()]);
        assert_eq!(free, None);
    }

    #[test]
    fn the_lowest_volume_wins() {
        let reader = DiskReader::default();
        for _ in 0..2 {
            let free = reader.read_bounded(vec![], READ_CEILING, |_| [7, 3, 9].into_iter().min());
            assert_eq!(free, Some(3));
        }
    }

    #[test]
    fn a_hung_read_gives_up_in_time_and_never_piles_up() {
        let reader = DiskReader::default();
        let (release, held) = mpsc::channel::<()>();
        let first = reader.read_bounded(vec![], Duration::from_millis(50), move |_| {
            let _ = held.recv_timeout(Duration::from_secs(5));
            Some(1)
        });
        assert_eq!(first, None);

        let second = reader.read_bounded(vec![], Duration::from_secs(2), |_| Some(5));
        assert_eq!(second, None, "timing out does not release the active read");
        drop(release);

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut recovered = None;
        while std::time::Instant::now() < deadline {
            if let Some(bytes) = reader.read_bounded(vec![], READ_CEILING, |_| Some(5)) {
                recovered = Some(bytes);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            recovered,
            Some(5),
            "completing the timed-out read releases the active guard"
        );
    }
}

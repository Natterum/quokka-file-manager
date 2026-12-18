//! Cancellable background folder size scans for one tab, and the cache of their
//! results shared by all tabs.

use crate::ports::{Services, Size};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// How long a calculated folder size is shown again without a new calculation.
/// Changes made by Quokka itself drop the affected sizes at once; this bounds how
/// stale a size can get from changes made by other programs deep inside the folder.
pub const SIZE_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
/// Folders the cache remembers; past that, expired ones are dropped, then all.
const SIZE_CACHE_MAX: usize = 50_000;

struct Cached {
    size: Size,
    /// The folder's own modification time when it was measured: it changes when
    /// items are added, removed or renamed directly inside it.
    modified: Option<SystemTime>,
    at: Instant,
}

/// Folder sizes calculated during this session (Alt+Enter), kept in memory only,
/// so coming back to a folder or opening it in another tab shows them at once.
#[derive(Clone, Default)]
pub struct SizeCache(Arc<Mutex<HashMap<String, Cached>>>);

/// Case-insensitive key without trailing separators (Windows paths).
fn key(path: &Path) -> String {
    path.to_string_lossy().trim_end_matches(['\\', '/']).replace('/', "\\").to_lowercase()
}

impl SizeCache {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Cached>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn put(&self, path: &Path, size: Size, modified: Option<SystemTime>) {
        let mut map = self.map();
        if map.len() >= SIZE_CACHE_MAX {
            map.retain(|_, c| c.at.elapsed() < SIZE_CACHE_TTL);
            if map.len() >= SIZE_CACHE_MAX {
                map.clear();
            }
        }
        map.insert(key(path), Cached { size, modified, at: Instant::now() });
    }

    /// The remembered size of `path`, if it is recent and the folder's own
    /// modification time (`modified`, from the listing) has not changed since.
    pub fn get(&self, path: &Path, modified: Option<SystemTime>) -> Option<Size> {
        let k = key(path);
        let mut map = self.map();
        let c = map.get(&k)?;
        if c.at.elapsed() < SIZE_CACHE_TTL && c.modified == modified {
            Some(c.size)
        } else {
            map.remove(&k);
            None
        }
    }

    /// Something changed directly inside `dir`: its size and those of all folders
    /// above it are no longer right.
    pub fn changed_in(&self, dir: &Path) {
        let mut map = self.map();
        for a in dir.ancestors() {
            map.remove(&key(a));
        }
    }

    /// `path` was removed or replaced: forget it, everything inside it and the
    /// folders above it.
    pub fn removed(&self, path: &Path) {
        let k = key(path);
        let prefix = format!("{k}\\");
        let mut map = self.map();
        map.retain(|other, _| !other.starts_with(&prefix));
        drop(map);
        self.changed_in(path);
    }

    pub fn clear(&self) {
        self.map().clear();
    }
}

#[derive(Default)]
pub struct FolderSizes {
    pub sizes: HashMap<PathBuf, Size>,
    pub pending: HashSet<PathBuf>,
    rx: Option<mpsc::Receiver<(PathBuf, Size)>>,
    cancel: Arc<AtomicBool>,
}

impl FolderSizes {
    pub fn stop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.rx = None;
        self.pending.clear();
    }

    pub fn clear(&mut self) {
        self.stop();
        self.sizes.clear();
    }

    pub fn start(&mut self, paths: Vec<PathBuf>, services: &Services) {
        self.stop();
        if paths.is_empty() {
            return;
        }
        for path in &paths {
            self.sizes.remove(path);
        }
        self.pending.extend(paths.iter().cloned());
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let (fs, waker) = (services.fs.clone(), services.waker.clone());
        std::thread::spawn(move || {
            for path in paths {
                let Some(size) = fs.tree_size(&path, &cancel) else { break };
                if tx.send((path, size)).is_err() {
                    break;
                }
                waker.wake();
            }
        });
    }

    pub fn poll(&mut self) -> Vec<(PathBuf, Size)> {
        let mut updates = Vec::new();
        if let Some(rx) = &self.rx {
            while let Ok((path, size)) = rx.try_recv() {
                self.pending.remove(&path);
                self.sizes.insert(path.clone(), size);
                updates.push((path, size));
            }
        }
        if self.pending.is_empty() {
            self.rx = None;
        }
        updates
    }
}

impl Drop for FolderSizes {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeFs;
    use std::path::Path;
    use std::time::Duration;

    fn drain(fsz: &mut FolderSizes) -> Vec<(PathBuf, Size)> {
        let mut all = Vec::new();
        for _ in 0..500 {
            all.extend(fsz.poll());
            if fsz.pending.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        all
    }

    #[test]
    fn scans_each_folder_once() {
        let fs = FakeFs::new();
        fs.file("/a/x", 10);
        fs.file("/a/sub/y", 5);
        fs.file("/b/z", 7);
        let mut fsz = FolderSizes::default();
        fsz.start(vec!["/a".into(), "/b".into()], &fs.services());
        assert_eq!(fsz.pending.len(), 2);
        let updates = drain(&mut fsz);
        assert_eq!(updates.len(), 2);
        assert_eq!(fsz.sizes[Path::new("/a")].bytes, 15);
        assert_eq!(fsz.sizes[Path::new("/b")].bytes, 7);
        assert!(fsz.pending.is_empty());
    }

    #[test]
    fn rescan_replaces_old_size_and_clear_forgets() {
        let fs = FakeFs::new();
        fs.file("/a/x", 10);
        let mut fsz = FolderSizes::default();
        fsz.start(vec!["/a".into()], &fs.services());
        drain(&mut fsz);
        fs.file("/a/y", 1);
        fsz.start(vec!["/a".into()], &fs.services());
        assert!(!fsz.sizes.contains_key(Path::new("/a")), "stale size is dropped while rescanning");
        drain(&mut fsz);
        assert_eq!(fsz.sizes[Path::new("/a")].bytes, 11);
        fsz.clear();
        assert!(fsz.sizes.is_empty() && fsz.pending.is_empty());
    }

    #[test]
    fn cache_checks_modified_time_and_forgets_changed_folders() {
        let cache = SizeCache::default();
        let size = |bytes| Size { bytes, skipped: 0 };
        let t1 = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1));
        let t2 = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(2));
        cache.put(Path::new("C:\\r\\a"), size(10), t1);
        cache.put(Path::new("C:\\r"), size(30), None);
        cache.put(Path::new("C:\\r\\a\\deep"), size(4), None);
        cache.put(Path::new("C:\\r\\b"), size(20), None);
        assert_eq!(cache.get(Path::new("c:/R/A/"), t1), Some(size(10)), "case and separators do not matter");
        assert_eq!(cache.get(Path::new("C:\\r\\a"), t2), None, "the folder changed since");
        assert_eq!(cache.get(Path::new("C:\\r\\a"), t1), None, "and is forgotten");
        // a change inside a/deep: deep, a (already gone) and r are wrong now, b is not
        cache.changed_in(Path::new("C:\\r\\a\\deep"));
        assert_eq!(cache.get(Path::new("C:\\r\\a\\deep"), None), None);
        assert_eq!(cache.get(Path::new("C:\\r"), None), None);
        assert_eq!(cache.get(Path::new("C:\\r\\b"), None), Some(size(20)));
        // removing a folder forgets what was inside it
        cache.put(Path::new("C:\\r\\b\\in"), size(5), None);
        cache.put(Path::new("C:\\r\\bb"), size(6), None);
        cache.removed(Path::new("C:\\r\\b"));
        assert_eq!(cache.get(Path::new("C:\\r\\b\\in"), None), None);
        assert_eq!(cache.get(Path::new("C:\\r\\bb"), None), Some(size(6)), "a sibling with a longer name stays");
    }

    #[test]
    fn empty_start_and_stop_leave_nothing_pending() {
        let fs = FakeFs::new();
        let mut fsz = FolderSizes::default();
        fsz.start(Vec::new(), &fs.services());
        assert!(fsz.pending.is_empty() && fsz.poll().is_empty());
        fsz.start(vec!["/a".into()], &fs.services());
        fsz.stop();
        assert!(fsz.pending.is_empty());
        assert!(fsz.poll().is_empty(), "results of a stopped scan are ignored");
    }
}

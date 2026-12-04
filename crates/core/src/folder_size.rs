//! Cancellable background folder size scans for one tab.

use crate::ports::{Services, Size};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc};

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

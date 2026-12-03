//! Path rules shared by navigation and the UI.

use std::path::{Path, PathBuf};

/// Short label for a root such as `C:\` → `C:`.
pub fn root_label(p: &Path) -> String {
    if crate::remote::is_device(p) {
        if let Some((site, _)) = crate::remote::split(p) {
            return site.host;
        }
    }
    let s = p.display().to_string();
    let t = s.trim_end_matches(['\\', '/']);
    if t.is_empty() {
        s
    } else {
        t.to_string()
    }
}

/// Parent of a path; the parent of a drive root is "This PC" (empty path) on Windows.
pub fn parent_of(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    if crate::remote::is_remote(path) {
        // above the server root is "This PC", like above a drive
        return Some(crate::remote::parent(path).unwrap_or_default());
    }
    match path.parent() {
        Some(p) => Some(p.to_path_buf()),
        None if cfg!(windows) => Some(PathBuf::new()),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_labels() {
        assert_eq!(root_label(Path::new("/")), "/");
        assert_eq!(root_label(Path::new("mtp://Pixel 7/")), "Pixel 7");
        #[cfg(windows)]
        {
            assert_eq!(root_label(Path::new(r"C:\")), "C:");
            assert_eq!(root_label(Path::new(r"\server\share\")), r"\server\share");
        }
    }

    #[test]
    fn parents() {
        assert_eq!(parent_of(Path::new("")), None, "nothing above This PC");
        assert_eq!(parent_of(Path::new("sftp://u@h/a/b")), Some(PathBuf::from("sftp://u@h/a")));
        assert_eq!(parent_of(Path::new("sftp://u@h/")), Some(PathBuf::new()), "server root → This PC");
        assert_eq!(parent_of(Path::new("/a/b")), Some(PathBuf::from("/a")));
        #[cfg(windows)]
        assert_eq!(parent_of(Path::new(r"C:\")), Some(PathBuf::new()), "drive root → This PC");
    }
}

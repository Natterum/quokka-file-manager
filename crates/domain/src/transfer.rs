//! Rules for dropping files: copy or move, and where a drop is allowed.
//!
//! A drop copies by default — on the same drive too, so dragging never takes a file
//! away from where it was by accident. Shift moves; Ctrl always copies.

use std::path::{Path, PathBuf};

/// Copy or move for a drop with the given keys held.
pub fn is_move(ctrl: bool, shift: bool) -> bool {
    shift && !ctrl
}

/// Whether `sources` may be dropped into `dest`: not into a source itself or one of
/// its subfolders, and not back into the folder they already are in.
pub fn can_drop(sources: &[PathBuf], dest: &Path) -> bool {
    if dest.as_os_str().is_empty() || sources.is_empty() {
        return false;
    }
    let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    let d = lower(dest);
    let all_here = sources.iter().all(|s| s.parent().is_some_and(|p| lower(p) == d));
    !all_here && !sources.iter().any(|s| d.starts_with(lower(s)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(p: &str) -> Vec<PathBuf> {
        vec![PathBuf::from(p)]
    }

    #[test]
    fn copy_unless_shift() {
        assert!(!is_move(false, false), "no key — copy, even on one drive");
        assert!(!is_move(true, false), "Ctrl — copy");
        assert!(is_move(false, true), "Shift — move");
        assert!(!is_move(true, true), "Ctrl wins over Shift");
    }

    #[test]
    fn drop_rules() {
        assert!(can_drop(&v("/a/x"), Path::new("/b")));
        assert!(!can_drop(&v("/a/x"), Path::new("/a")), "same folder");
        assert!(!can_drop(&v("/a/x"), Path::new("/a/x/sub")), "into itself");
        assert!(!can_drop(&v("/a/x"), Path::new("")), "This PC");
        assert!(!can_drop(&[], Path::new("/b")), "nothing to drop");
        assert!(can_drop(&v("sftp://u@h/a/x"), Path::new("sftp://u@h/b")));
    }

    #[cfg(windows)]
    #[test]
    fn windows_drop_rules_ignore_case() {
        assert!(can_drop(&v(r"C:\a\x"), Path::new(r"D:\b")));
        assert!(!can_drop(&v(r"C:\a\x"), Path::new(r"C:\A")), "same folder");
        assert!(!can_drop(&v(r"C:\a\x"), Path::new(r"c:\A\X\sub")), "into itself");
    }
}

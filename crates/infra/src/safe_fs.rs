//! Guards for writing names we did not choose (server listings, archive entries) to the
//! local disk: a name must stay one plain file name, and a write must never pass
//! through an existing symbolic link or junction below the folder the user picked.

use quokka_domain::trf;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Whether `name` is exactly one valid Windows file name: no separators, no drive or
/// stream (`:`), no characters Windows rejects, no trailing dot or space, and not a
/// device name. Applied on every platform, so a name accepted here is safe on Windows.
pub fn is_plain_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.len() > 255 {
        return false;
    }
    if name.chars().any(|c| c < ' ' || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')) {
        return false;
    }
    if name.ends_with(['.', ' ']) {
        return false;
    }
    // Windows treats "NUL.txt" and "nul .txt" like the device itself
    let base = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ((base.starts_with("COM") || base.starts_with("LPT"))
            && matches!(&base[3..], "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"));
    !device
}

/// Whether `name` from one server's listing is one entry of a remote folder, so that
/// joining it to a remote path cannot leave that folder on the same or another server:
/// not empty, not `.` or `..`, and no `/`, `\` or NUL. Other characters follow the
/// server's own rules (`a:b` is a fine name on a Unix server).
pub fn is_remote_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

/// Error for a listing name refused by [`is_plain_name`] or [`is_remote_name`].
pub fn bad_name(name: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, trf!("Недопустимое имя файла: «{}»", "Invalid file name: “{}”", name.escape_debug()))
}

/// `dir` joined with `name`, refusing a `name` that is not one plain file name.
pub fn child(dir: &Path, name: &str) -> io::Result<PathBuf> {
    if is_plain_name(name) {
        Ok(dir.join(name))
    } else {
        Err(bad_name(name))
    }
}

/// A symbolic link or a junction (std reports both as symlinks on Windows).
pub fn is_link(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

pub fn link_error(p: &Path) -> io::Error {
    io::Error::other(trf!(
        "Запись через ссылку запрещена: {}",
        "Refusing to write through a link: {}",
        p.display()
    ))
}

/// Fail if `p` itself is a link.
pub fn ensure_not_link(p: &Path) -> io::Result<()> {
    if is_link(p) {
        Err(link_error(p))
    } else {
        Ok(())
    }
}

/// Create the folders of `rel` under `root` one level at a time and return
/// `root.join(rel)`. Fails, before writing anything below it, when a level already
/// exists as a link, a junction or a file. `root` itself is the user's choice and is
/// trusted; `rel` must be relative and free of `..`.
pub fn create_dirs_below(root: &Path, rel: &Path) -> io::Result<PathBuf> {
    let mut cur = root.to_path_buf();
    for c in rel.components() {
        let Component::Normal(part) = c else {
            return Err(bad_name(&rel.to_string_lossy()));
        };
        cur.push(part);
        loop {
            match fs::symlink_metadata(&cur) {
                Ok(m) if m.file_type().is_symlink() => return Err(link_error(&cur)),
                Ok(m) if m.is_dir() => break,
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        trf!("Вместо папки существует файл: {}", "A file exists where a folder is expected: {}", cur.display()),
                    ))
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => match fs::create_dir(&cur) {
                    Ok(()) => break,
                    // created concurrently: look at what it is now
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                },
                Err(e) => return Err(e),
            }
        }
    }
    Ok(cur)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A directory junction (Windows) or symlink (elsewhere) at `link` pointing to `target`.
    /// Junctions need no admin rights or developer mode.
    pub(crate) fn make_dir_link(target: &Path, link: &Path) {
        #[cfg(windows)]
        {
            // cmd's mklink does not accept forward slashes
            let win = |p: &Path| p.to_string_lossy().replace('/', "\\");
            let ok = std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(win(link))
                .arg(win(target))
                .output()
                .expect("run mklink")
                .status
                .success();
            assert!(ok, "mklink /J failed");
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[test]
    fn plain_names() {
        for ok in ["a.txt", "Привет", ".hidden", "a..b", "console", "COM0", "COM10", "LPT", "x y", "nul-ish"] {
            assert!(is_plain_name(ok), "{ok}");
        }
        for bad in [
            "", ".", "..", "..\\..\\evil.txt", "../evil", "a/b", "a\\b", "C:evil", "C:\\Windows\\x", "file.txt:stream",
            "\\\\server\\share", "a\0b", "a\nb", "a*", "a?", "a|b", "a<b", "a>b", "a\"b", "trail.", "trail ", "CON",
            "nul.txt", "Aux", "COM1", "lpt9.log", "COM¹", "CONOUT$", "NUL .txt", "con.d",
        ] {
            assert!(!is_plain_name(bad), "{bad:?}");
        }
        assert!(!is_plain_name(&"a".repeat(256)));
    }

    #[test]
    fn child_rejects_paths() {
        let d = Path::new("dest");
        assert_eq!(child(d, "a.txt").unwrap(), d.join("a.txt"));
        assert!(child(d, "..\\..\\evil.txt").is_err());
        assert!(child(d, "C:\\evil.txt").is_err());
    }

    #[test]
    fn dirs_stop_at_links() {
        let dir = std::env::temp_dir().join("quokka-safe-fs-links");
        let _ = fs::remove_dir_all(&dir);
        let (root, outside) = (dir.join("root"), dir.join("outside"));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();

        assert_eq!(create_dirs_below(&root, Path::new("a/b")).unwrap(), root.join("a/b"));
        assert!(root.join("a/b").is_dir());
        create_dirs_below(&root, Path::new("a/b")).unwrap(); // existing folders are fine

        make_dir_link(&outside, &root.join("a/link"));
        assert!(is_link(&root.join("a/link")));
        assert!(create_dirs_below(&root, Path::new("a/link/x")).is_err());
        assert!(!outside.join("x").exists());

        fs::write(root.join("f"), b"").unwrap();
        assert!(create_dirs_below(&root, Path::new("f/x")).is_err());
        assert!(create_dirs_below(&root, Path::new("../x")).is_err());
        let _ = fs::remove_dir_all(root.join("a/link"));
        let _ = fs::remove_dir_all(&dir);
    }
}

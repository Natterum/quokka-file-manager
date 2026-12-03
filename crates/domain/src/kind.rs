//! File categories derived from the extension.

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum FileKind {
    Folder,
    Document,
    Image,
    Video,
    Audio,
    Archive,
    Code,
    Executable,
    Other,
}

/// Lower-case extension of a file name; empty for names without one and for
/// dot-files such as `.gitignore`.
pub fn ext_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, e)) if !stem.is_empty() => e.to_ascii_lowercase(),
        _ => String::new(),
    }
}

impl FileKind {
    pub fn from_name(name: &str) -> Self {
        Self::from_ext(&ext_of(name))
    }

    pub fn from_ext(ext: &str) -> Self {
        match ext {
            "" => FileKind::Other,
            "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg" | "ico" | "tif" | "tiff" | "heic" | "psd"
            | "ai" | "raw" | "avif" => FileKind::Image,
            "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "wma" | "opus" | "mid" => FileKind::Audio,
            "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "flv" | "m4v" | "mpg" | "mpeg" => FileKind::Video,
            "txt" | "md" | "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp"
            | "rtf" | "csv" | "epub" | "log" | "djvu" => FileKind::Document,
            "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "iso" | "cab" | "zst" | "tgz" => FileKind::Archive,
            "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "cpp" | "h" | "hpp" | "cs" | "java" | "go"
            | "html" | "htm" | "css" | "scss" | "json" | "toml" | "yaml" | "yml" | "xml" | "sh" | "ps1" | "bat"
            | "cmd" | "lua" | "kt" | "swift" | "sql" | "ini" | "cfg" | "vue" | "php" | "rb" | "lock" => FileKind::Code,
            "exe" | "msi" | "dll" | "app" | "dmg" | "deb" | "rpm" | "apk" | "com" | "sys" => FileKind::Executable,
            _ => FileKind::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions() {
        assert_eq!(ext_of("photo.JPG"), "jpg");
        assert_eq!(ext_of("archive.tar.gz"), "gz");
        assert_eq!(ext_of(".gitignore"), "");
        assert_eq!(ext_of("README"), "");
        assert_eq!(ext_of("trailing."), "");
    }

    #[test]
    fn kinds_from_names() {
        assert_eq!(FileKind::from_name("a.PNG"), FileKind::Image);
        assert_eq!(FileKind::from_name("song.flac"), FileKind::Audio);
        assert_eq!(FileKind::from_name("clip.mkv"), FileKind::Video);
        assert_eq!(FileKind::from_name("report.docx"), FileKind::Document);
        assert_eq!(FileKind::from_name("backup.7z"), FileKind::Archive);
        assert_eq!(FileKind::from_name("main.rs"), FileKind::Code);
        assert_eq!(FileKind::from_name("Cargo.lock"), FileKind::Code);
        assert_eq!(FileKind::from_name("setup.exe"), FileKind::Executable);
        assert_eq!(FileKind::from_name("data.xyz"), FileKind::Other);
        assert_eq!(FileKind::from_name("Makefile"), FileKind::Other);
        assert_eq!(FileKind::from_name(".bashrc"), FileKind::Other);
    }
}

//! What a file is, judged by its name: decides the icon and colour of its tile.

use crate::JobInput;

/// The kinds of file the apps tell apart at a glance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileKind {
    /// Films, clips.
    Video,
    /// Music, podcasts.
    Audio,
    /// Pictures.
    Image,
    /// Text, PDF, books, tables.
    Document,
    /// Compressed archives.
    Archive,
    /// Disk images.
    Disc,
    /// Programs and installers.
    App,
    /// AI models and data sets.
    Model,
    /// A download with several files of different kinds.
    Folder,
    /// Anything else.
    Other,
}

impl FileKind {
    /// Kind of a file name or path.
    pub fn of(name: &str) -> Self {
        if let Some(t) = ndm_types::media::media_type(name) {
            return if t.starts_with("video/") {
                Self::Video
            } else {
                Self::Audio
            };
        }
        let Some((_, ext)) = name.rsplit_once('.') else {
            return Self::Other;
        };
        match ext.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif" | "heic" | "bmp" | "tif" | "tiff"
            | "svg" | "psd" | "raw" => Self::Image,
            "pdf" | "txt" | "md" | "doc" | "docx" | "odt" | "rtf" | "epub" | "mobi" | "azw3"
            | "xls" | "xlsx" | "ods" | "csv" | "ppt" | "pptx" | "odp" | "json" | "xml" | "html"
            | "srt" | "sub" => Self::Document,
            "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "txz" | "zst" | "lz4"
            | "br" => Self::Archive,
            "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "qcow2" | "ova" => Self::Disc,
            "exe" | "msi" | "deb" | "rpm" | "apk" | "xapk" | "dmg" | "pkg" | "appimage"
            | "flatpak" | "snap" | "jar" | "run" => Self::App,
            "gguf" | "ggml" | "safetensors" | "onnx" | "pt" | "pth" | "ckpt" | "parquet"
            | "arrow" | "h5" | "npz" | "tflite" => Self::Model,
            _ => Self::Other,
        }
    }

    /// Kind of a whole download. A torrent whose chosen files are of one kind (leaving
    /// out documents such as subtitles and notes) counts as that kind.
    pub fn of_job(i: &JobInput, name: &str) -> Self {
        let Some(t) = &i.torrent else {
            return Self::of(name);
        };
        let mut found = None;
        for f in t.files.iter().filter(|f| f.selected) {
            match (Self::of(&f.path), found) {
                (Self::Document | Self::Other, _) => {}
                (k, None) => found = Some(k),
                (k, Some(old)) if k == old => {}
                _ => return Self::Folder,
            }
        }
        found.unwrap_or(match t.files.as_slice() {
            [one] => Self::of(&one.path),
            _ => Self::Folder,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_tell_the_kind() {
        for (name, kind) in [
            ("Film.MKV", FileKind::Video),
            ("song.flac", FileKind::Audio),
            ("scan.pdf", FileKind::Document),
            ("linux-6.12.tar.xz", FileKind::Archive),
            ("debian-13.iso", FileKind::Disc),
            ("setup.exe", FileKind::App),
            ("Llama-Q4_K_M.gguf", FileKind::Model),
            ("README", FileKind::Other),
            ("data.unknown", FileKind::Other),
        ] {
            assert_eq!(FileKind::of(name), kind, "{name}");
        }
    }
}

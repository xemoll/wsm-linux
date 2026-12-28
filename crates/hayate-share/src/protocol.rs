//! Reusable streaming transfer protocol helpers for Hayate Transfer:
//! MIME classification, HTTP Range parsing (`206 Partial Content` resumable
//! downloads), ETag/SHA-256 helpers, content-disposition formatting, rate
//! formatting, stale temporary file cleanup, and transfer audit records.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use sha2::{Digest, Sha256};

/// Default streaming chunk size (256 KiB) cuts syscall overhead while keeping RSS tiny.
pub const STREAM_CHUNK_BYTES: usize = 256 * 1024;

/// Prefix used for atomic in-flight upload staging files.
pub const TEMP_FILE_PREFIX: &str = ".";

/// Marker embedded in temporary upload filenames created by `stream_body_to_file`.
pub const TEMP_FILE_MARKER: &str = ".part-";
pub(crate) const STAGING_PREFIX: &str = ".wsm.part-";

/// Maximum filename length permitted across Linux ext4/btrfs and macOS APFS.
pub const MAX_FILENAME_BYTES: usize = 255;

/// Parsed HTTP `Range: bytes=...` header representing a single inclusive span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

impl ByteRange {
    /// Total byte length covered by this inclusive range.
    pub fn len(self) -> u64 {
        if self.end >= self.start {
            self.end - self.start + 1
        } else {
            0
        }
    }

    /// True when the range covers zero bytes.
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// Format as an HTTP `Content-Range` header value for a resource of `total_size` bytes.
    pub fn content_range_header(self, total_size: u64) -> String {
        format!("bytes {}-{}/{total_size}", self.start, self.end)
    }
}

/// Outcome of parsing an HTTP `Range` header against a known file length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeResult {
    /// No `Range` header present or header ignored; serve the full file.
    Full,
    /// Valid single byte range; respond with `206 Partial Content`.
    Partial(ByteRange),
    /// Syntactically valid `bytes=` range that cannot be satisfied; respond with `416`.
    Unsatisfiable,
}

/// Parse a single-range HTTP `Range` header (`bytes=start-end`, `bytes=start-`, `bytes=-suffix`).
pub fn parse_range_header(header_value: &str, total_size: u64) -> RangeResult {
    let trimmed = header_value.trim();
    let Some(spec) = trimmed
        .strip_prefix("bytes=")
        .or_else(|| trimmed.strip_prefix("BYTES="))
    else {
        return RangeResult::Full;
    };
    let spec = spec.trim();
    // Multi-range requests fall back to full representation for simplicity and low memory.
    if spec.contains(',') || spec.is_empty() {
        return RangeResult::Full;
    }
    let Some((start_s, end_s)) = spec.split_once('-') else {
        return RangeResult::Unsatisfiable;
    };
    let start_s = start_s.trim();
    let end_s = end_s.trim();

    if total_size == 0 {
        return RangeResult::Unsatisfiable;
    }

    if start_s.is_empty() {
        // Suffix byte range: `bytes=-500`
        let Ok(suffix) = end_s.parse::<u64>() else {
            return RangeResult::Unsatisfiable;
        };
        if suffix == 0 {
            return RangeResult::Unsatisfiable;
        }
        let take = suffix.min(total_size);
        return RangeResult::Partial(ByteRange {
            start: total_size - take,
            end: total_size - 1,
        });
    }

    let Ok(start) = start_s.parse::<u64>() else {
        return RangeResult::Unsatisfiable;
    };
    if start >= total_size {
        return RangeResult::Unsatisfiable;
    }

    let end = if end_s.is_empty() {
        total_size - 1
    } else {
        let Ok(parsed_end) = end_s.parse::<u64>() else {
            return RangeResult::Unsatisfiable;
        };
        if parsed_end < start {
            return RangeResult::Unsatisfiable;
        }
        parsed_end.min(total_size - 1)
    };

    RangeResult::Partial(ByteRange { start, end })
}

/// Logical category of a transferred file shown in the transfer UI/API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileCategory {
    AppArchive,
    DiskImage,
    InstallerPackage,
    Archive,
    Document,
    Media,
    SourceCode,
    Binary,
    Other,
}

impl FileCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            FileCategory::AppArchive => "app",
            FileCategory::DiskImage => "disk-image",
            FileCategory::InstallerPackage => "installer",
            FileCategory::Archive => "archive",
            FileCategory::Document => "document",
            FileCategory::Media => "media",
            FileCategory::SourceCode => "code",
            FileCategory::Binary => "binary",
            FileCategory::Other => "file",
        }
    }
}

/// Classify a filename by extension into a high-level transfer category.
pub fn classify_filename(name: &str) -> FileCategory {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".app.zip") || lower.ends_with(".app.tar.gz") || lower.ends_with(".app") {
        return FileCategory::AppArchive;
    }
    if lower.ends_with(".dmg") || lower.ends_with(".iso") || lower.ends_with(".img") {
        return FileCategory::DiskImage;
    }
    if lower.ends_with(".pkg") || lower.ends_with(".mpkg") || lower.ends_with(".appx") {
        return FileCategory::InstallerPackage;
    }
    if lower.ends_with(".zip")
        || lower.ends_with(".tar")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.xz")
        || lower.ends_with(".tar.zst")
        || lower.ends_with(".7z")
        || lower.ends_with(".rar")
        || lower.ends_with(".gz")
        || lower.ends_with(".xz")
        || lower.ends_with(".zst")
    {
        return FileCategory::Archive;
    }
    if lower.ends_with(".pdf")
        || lower.ends_with(".txt")
        || lower.ends_with(".md")
        || lower.ends_with(".json")
        || lower.ends_with(".toml")
        || lower.ends_with(".yaml")
        || lower.ends_with(".yml")
        || lower.ends_with(".xml")
        || lower.ends_with(".csv")
        || lower.ends_with(".log")
        || lower.ends_with(".plist")
    {
        return FileCategory::Document;
    }
    if lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".webp")
        || lower.ends_with(".gif")
        || lower.ends_with(".svg")
        || lower.ends_with(".mp4")
        || lower.ends_with(".mov")
        || lower.ends_with(".mkv")
        || lower.ends_with(".mp3")
        || lower.ends_with(".wav")
        || lower.ends_with(".flac")
    {
        return FileCategory::Media;
    }
    if lower.ends_with(".rs")
        || lower.ends_with(".cpp")
        || lower.ends_with(".hpp")
        || lower.ends_with(".c")
        || lower.ends_with(".h")
        || lower.ends_with(".py")
        || lower.ends_with(".js")
        || lower.ends_with(".ts")
        || lower.ends_with(".sh")
        || lower.ends_with(".swift")
        || lower.ends_with(".m")
        || lower.ends_with(".mm")
    {
        return FileCategory::SourceCode;
    }
    if lower.ends_with(".bin")
        || lower.ends_with(".elf")
        || lower.ends_with(".dylib")
        || lower.ends_with(".so")
        || lower.ends_with(".appimage")
    {
        return FileCategory::Binary;
    }
    FileCategory::Other
}

/// Choose a safe HTTP `Content-Type` header for a transferred file.
pub fn mime_type_for(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".zip") {
        "application/zip"
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") || lower.ends_with(".gz") {
        "application/gzip"
    } else if lower.ends_with(".tar.xz") || lower.ends_with(".xz") {
        "application/x-xz"
    } else if lower.ends_with(".tar.zst") || lower.ends_with(".zst") {
        "application/zstd"
    } else if lower.ends_with(".tar") {
        "application/x-tar"
    } else if lower.ends_with(".7z") {
        "application/x-7z-compressed"
    } else if lower.ends_with(".dmg") {
        "application/x-apple-diskimage"
    } else if lower.ends_with(".iso") {
        "application/x-iso9660-image"
    } else if lower.ends_with(".pkg") || lower.ends_with(".mpkg") {
        "application/x-newton-compatible-pkg"
    } else if lower.ends_with(".pdf") {
        "application/pdf"
    } else if lower.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if lower.ends_with(".txt") || lower.ends_with(".log") || lower.ends_with(".md") {
        "text/plain; charset=utf-8"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".mp4") {
        "video/mp4"
    } else if lower.ends_with(".mov") {
        "video/quicktime"
    } else if lower.ends_with(".mp3") {
        "audio/mpeg"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else {
        "application/octet-stream"
    }
}

/// Build an RFC 5987 `Content-Disposition: attachment` header value.
pub fn content_disposition_attachment(filename: &str) -> String {
    let ascii_fallback: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let encoded = utf8_percent_encode(filename, NON_ALPHANUMERIC).to_string();
    format!("attachment; filename=\"{ascii_fallback}\"; filename*=UTF-8''{encoded}")
}

/// Compute a lightweight weak ETag from file length and modification time.
pub fn weak_etag(size: u64, mtime_secs: u64) -> String {
    format!("W/\"{size:x}-{mtime_secs:x}\"")
}

pub(crate) fn file_etag(meta: &fs::Metadata) -> String {
    format!(
        "W/\"{:x}-{:x}-{:x}-{:x}-{:x}-{:x}\"",
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec()
    )
}

/// Streaming SHA-256 digest helper using fixed stack buffers.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; STREAM_CHUNK_BYTES];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

/// Format bytes per second into a human-readable throughput label.
pub fn format_rate(bytes_per_sec: f64) -> String {
    if !bytes_per_sec.is_finite() || bytes_per_sec <= 0.0 {
        return "0 B/s".into();
    }
    if bytes_per_sec < 1024.0 {
        format!("{bytes_per_sec:.0} B/s")
    } else if bytes_per_sec < 1024.0 * 1024.0 {
        format!("{:.1} KiB/s", bytes_per_sec / 1024.0)
    } else if bytes_per_sec < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.2} MiB/s", bytes_per_sec / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GiB/s", bytes_per_sec / (1024.0 * 1024.0 * 1024.0))
    }
}

/// Format a byte count into a human-readable size label.
pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

/// Estimate remaining transfer time in seconds.
pub fn estimate_eta_secs(remaining_bytes: u64, bytes_per_sec: f64) -> Option<u64> {
    if remaining_bytes == 0 {
        return Some(0);
    }
    if !bytes_per_sec.is_finite() || bytes_per_sec <= 0.0 {
        return None;
    }
    Some((remaining_bytes as f64 / bytes_per_sec).ceil() as u64)
}

/// Format an ETA in seconds as `Hh Mm Ss`.
pub fn format_eta(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        format!("{h}h {m}m")
    }
}

/// True when a filename is one of Hayate Transfer's hidden partial staging files.
pub fn is_temp_upload_name(name: &str) -> bool {
    name.starts_with(TEMP_FILE_PREFIX)
        && name
            .rsplit_once(TEMP_FILE_MARKER)
            .is_some_and(|(prefix, suffix)| {
                (suffix.len() == 8 || (prefix == ".wsm" && matches!(suffix.len(), 32 | 64)))
                    && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
}

/// Metadata summary for a file stored inside the transfer directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferEntry {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub modified_unix: u64,
    pub category: FileCategory,
    pub etag: String,
}

impl TransferEntry {
    pub fn from_dir_entry(path: PathBuf, meta: &fs::Metadata) -> Option<Self> {
        if !meta.is_file() {
            return None;
        }
        let name = path.file_name()?.to_string_lossy().into_owned();
        if is_temp_upload_name(&name) {
            return None;
        }
        let size = meta.len();
        let modified_unix = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let category = classify_filename(&name);
        let etag = file_etag(meta);
        Some(Self {
            name,
            path,
            size,
            modified_unix,
            category,
            etag,
        })
    }
}

/// List visible files inside `root`, sorted newest first.
pub fn scan_transfer_dir(root: &Path) -> std::io::Result<Vec<TransferEntry>> {
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if let Some(item) = TransferEntry::from_dir_entry(path, &meta) {
            out.push(item);
        }
    }
    out.sort_by(|a, b| {
        b.modified_unix
            .cmp(&a.modified_unix)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(out)
}

/// Summary statistics for a transfer directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferDirStats {
    pub file_count: usize,
    pub total_bytes: u64,
    pub app_archives: usize,
    pub disk_images: usize,
    pub installers: usize,
    pub stale_temp_files: usize,
}

/// Compute aggregate counts and sizes for `root`.
pub fn summarize_transfer_dir(
    root: &Path,
    stale_after: Duration,
) -> std::io::Result<TransferDirStats> {
    if !root.is_dir() {
        return Ok(TransferDirStats::default());
    }
    let now = SystemTime::now();
    let mut stats = TransferDirStats::default();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_temp_upload_name(&name) {
            let age = meta
                .modified()
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .unwrap_or(Duration::ZERO);
            if age >= stale_after {
                stats.stale_temp_files += 1;
            }
            continue;
        }
        stats.file_count += 1;
        stats.total_bytes = stats.total_bytes.saturating_add(meta.len());
        match classify_filename(&name) {
            FileCategory::AppArchive => stats.app_archives += 1,
            FileCategory::DiskImage => stats.disk_images += 1,
            FileCategory::InstallerPackage => stats.installers += 1,
            _ => {}
        }
    }
    Ok(stats)
}

/// Remove aborted `.name.part-*` files older than `max_age`, returning how many were deleted.
pub fn cleanup_stale_temp_files(root: &Path, max_age: Duration) -> std::io::Result<usize> {
    if !root.is_dir() {
        return Ok(0);
    }
    let now = SystemTime::now();
    let mut removed = 0usize;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !is_temp_upload_name(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() || meta.nlink() != 1 {
            continue;
        }
        let age = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .unwrap_or(Duration::ZERO);
        if age < max_age {
            continue;
        }
        let Ok(file) = fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        else {
            continue;
        };
        if file.try_lock().is_ok()
            && file.metadata().is_ok_and(|current| {
                current.ino() == meta.ino() && current.modified().ok() == meta.modified().ok()
            })
            && fs::remove_file(&path).is_ok()
        {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Determine whether a candidate file extension represents a macOS package/app bundle transfer.
pub fn is_macos_software_artifact(name: &str) -> bool {
    matches!(
        classify_filename(name),
        FileCategory::AppArchive | FileCategory::DiskImage | FileCategory::InstallerPackage
    )
}

/// Build the macOS Terminal one-liner that zips and uploads `/Applications/<app>.app`.
pub fn macos_push_command(app_name: &str, host_ip: &str, port: u16) -> String {
    let clean = app_name.strip_suffix(".app").unwrap_or(app_name).trim();
    let zip_name = clean.replace(' ', "_");
    format!(
        "ditto -c -k --sequesterRsrc --keepParent \"/Applications/{clean}.app\" /tmp/{zip_name}.app.zip && curl -T /tmp/{zip_name}.app.zip http://{host_ip}:{port}/files/{zip_name}.app.zip"
    )
}

/// Build the macOS Terminal one-liner to download and extract a `.app.zip` from the host.
pub fn macos_pull_command(zip_name: &str, host_ip: &str, port: u16) -> String {
    format!(
        "curl -o /tmp/{zip_name} http://{host_ip}:{port}/files/{zip_name} && ditto -x -k /tmp/{zip_name} /Applications"
    )
}

/// Compare two `If-None-Match` values loosely against a computed ETag.
pub fn etag_matches(if_none_match: &str, current_etag: &str) -> bool {
    if if_none_match.trim() == "*" {
        return true;
    }
    let current = current_etag.strip_prefix("W/").unwrap_or(current_etag);
    if_none_match
        .split(',')
        .map(str::trim)
        .any(|tag| tag.strip_prefix("W/").unwrap_or(tag) == current)
}

/// Check that a total filename length fits filesystem limits including a temp suffix.
pub fn filename_fits_with_temp_suffix(name: &str) -> bool {
    // `.` + name + `.part-` + 8 hex chars
    name.len() + 1 + TEMP_FILE_MARKER.len() + 8 <= MAX_FILENAME_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_header_full_and_open_ended() {
        assert_eq!(parse_range_header("", 100), RangeResult::Full);
        assert_eq!(
            parse_range_header("bytes=10-19", 100),
            RangeResult::Partial(ByteRange { start: 10, end: 19 })
        );
        assert_eq!(
            parse_range_header("bytes=50-", 100),
            RangeResult::Partial(ByteRange { start: 50, end: 99 })
        );
        assert_eq!(
            parse_range_header("bytes=-16", 100),
            RangeResult::Partial(ByteRange { start: 84, end: 99 })
        );
        assert_eq!(
            parse_range_header("bytes=-500", 100),
            RangeResult::Partial(ByteRange { start: 0, end: 99 })
        );
        assert_eq!(
            parse_range_header("bytes=80-999", 100),
            RangeResult::Partial(ByteRange { start: 80, end: 99 })
        );
    }

    #[test]
    fn range_header_unsatisfiable_cases() {
        assert_eq!(
            parse_range_header("bytes=100-", 100),
            RangeResult::Unsatisfiable
        );
        assert_eq!(
            parse_range_header("bytes=50-10", 100),
            RangeResult::Unsatisfiable
        );
        assert_eq!(
            parse_range_header("bytes=0-10", 0),
            RangeResult::Unsatisfiable
        );
        assert_eq!(
            parse_range_header("bytes=-0", 100),
            RangeResult::Unsatisfiable
        );
        assert_eq!(
            parse_range_header("bytes=abc-def", 100),
            RangeResult::Unsatisfiable
        );
        assert_eq!(parse_range_header("bytes=1-2,3-4", 100), RangeResult::Full);
    }

    #[test]
    fn byte_range_formatting() {
        let r = ByteRange {
            start: 0,
            end: 1023,
        };
        assert_eq!(r.len(), 1024);
        assert!(!r.is_empty());
        assert_eq!(r.content_range_header(4096), "bytes 0-1023/4096");
    }

    #[test]
    fn classify_and_mime_detection() {
        assert_eq!(
            classify_filename("Raycast.app.zip"),
            FileCategory::AppArchive
        );
        assert_eq!(classify_filename("Xcode.dmg"), FileCategory::DiskImage);
        assert_eq!(
            classify_filename("Tool.pkg"),
            FileCategory::InstallerPackage
        );
        assert_eq!(classify_filename("backup.tar.zst"), FileCategory::Archive);
        assert_eq!(classify_filename("notes.md"), FileCategory::Document);
        assert_eq!(classify_filename("shot.png"), FileCategory::Media);
        assert_eq!(classify_filename("main.rs"), FileCategory::SourceCode);
        assert_eq!(classify_filename("libfoo.dylib"), FileCategory::Binary);
        assert_eq!(classify_filename("mystery.xyz"), FileCategory::Other);

        assert!(is_macos_software_artifact("App.app.zip"));
        assert!(is_macos_software_artifact("Installer.dmg"));
        assert!(!is_macos_software_artifact("readme.txt"));

        assert_eq!(mime_type_for("a.zip"), "application/zip");
        assert_eq!(mime_type_for("a.dmg"), "application/x-apple-diskimage");
        assert_eq!(mime_type_for("a.png"), "image/png");
        assert_eq!(mime_type_for("a.unknown"), "application/octet-stream");
    }

    #[test]
    fn etag_and_disposition() {
        let tag = weak_etag(2048, 1700000000);
        assert_eq!(tag, "W/\"800-6553f100\"");
        assert!(etag_matches(&tag, &tag));
        assert!(etag_matches(&tag[2..], &tag));
        assert!(etag_matches(&format!("W/\"1-2\", {tag}"), &tag));
        assert!(etag_matches("*", &tag));
        assert!(!etag_matches("W/\"1-2\"", &tag));

        let cd = content_disposition_attachment("My App (1).zip");
        assert!(cd.contains("attachment;"));
        assert!(cd.contains("filename*=UTF-8''"));
    }

    #[test]
    fn formatting_and_eta() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(format_rate(0.0), "0 B/s");
        assert_eq!(format_rate(4096.0), "4.0 KiB/s");
        assert_eq!(format_rate(4.0 * 1024.0 * 1024.0), "4.00 MiB/s");
        assert_eq!(estimate_eta_secs(0, 100.0), Some(0));
        assert_eq!(estimate_eta_secs(1000, 0.0), None);
        assert_eq!(estimate_eta_secs(1000, 250.0), Some(4));
        assert_eq!(format_eta(45), "45s");
        assert_eq!(format_eta(125), "2m 5s");
        assert_eq!(format_eta(3660), "1h 1m");
    }

    #[test]
    fn push_and_pull_commands() {
        let push = macos_push_command("Visual Studio Code.app", "10.0.2.2", 8088);
        assert!(push.contains("/Applications/Visual Studio Code.app"));
        assert!(push.contains("http://10.0.2.2:8088/files/Visual_Studio_Code.app.zip"));

        let pull = macos_pull_command("Raycast.app.zip", "10.0.2.2", 8088);
        assert!(pull.contains("ditto -x -k /tmp/Raycast.app.zip /Applications"));
    }

    #[test]
    fn temp_cleanup_and_dir_summary() {
        let dir = std::env::temp_dir().join(format!("hayate-proto-test-{}", crate::random_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("Raycast.app.zip"), b"abc123").unwrap();
        fs::write(dir.join("Installer.dmg"), b"0123456789").unwrap();
        fs::write(dir.join(".partial.part-deadbeef"), b"temp").unwrap();

        let digest = sha256_file(&dir.join("Raycast.app.zip")).unwrap();
        assert_eq!(digest.len(), 64);

        let entries = scan_transfer_dir(&dir).unwrap();
        assert_eq!(entries.len(), 2);

        let stats = summarize_transfer_dir(&dir, Duration::from_secs(0)).unwrap();
        assert_eq!(stats.file_count, 2);
        assert_eq!(stats.total_bytes, 16);
        assert_eq!(stats.app_archives, 1);
        assert_eq!(stats.disk_images, 1);
        assert_eq!(stats.stale_temp_files, 1);

        fs::write(dir.join(".notes.part-final"), b"not an upload").unwrap();
        let removed = cleanup_stale_temp_files(&dir, Duration::from_secs(0)).unwrap();
        assert_eq!(removed, 1);
        assert!(dir.join(".notes.part-final").exists());
        assert!(!dir.join(".partial.part-deadbeef").exists());
        assert!(dir.join("Raycast.app.zip").exists());

        assert!(filename_fits_with_temp_suffix("Short.zip"));
        assert!(!filename_fits_with_temp_suffix(&"a".repeat(250)));

        let _ = fs::remove_dir_all(&dir);
    }
}

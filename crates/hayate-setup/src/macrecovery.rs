//! Port of OpenCorePkg's `macrecovery` (fetch-macOS-v2.py, BSD-3-Clause) to
//! Rust: asks Apple's recovery service for a RecoveryImage for a given board
//! id / MLB, downloads the signed chunklist and disk image, verifies the
//! chunklist signature with Apple's EFI ROM public key and every image chunk
//! with SHA-256.

use crate::apple_key::APPLE_EFI_ROM_PUBLIC_KEY_1;
use crate::http::PendingFile;
use crate::http::{host_of, parse_set_cookie_session, url_basename, Http};
use anyhow::{bail, Context, Result};
use num_bigint::BigUint;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const RECOVERY_HOST: &str = "osrecovery.apple.com";
pub const RECOVERY_BASE_URL: &str = "http://osrecovery.apple.com";
pub const USER_AGENT: &str = "InternetRecovery/1.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Product {
    pub name: &'static str,
    pub short: &'static str,
    pub board_id: &'static str,
    pub mlb: &'static str,
    /// "default" (oldest for the board) or "latest".
    pub os_type: &'static str,
    pub recommended: bool,
}

/// Product table from OpenCorePkg macrecovery. `mlb` values are the generic
/// placeholder used when no real serial is available.
pub const PRODUCTS: &[Product] = &[
    Product {
        name: "High Sierra (10.13)",
        short: "high-sierra",
        board_id: "Mac-7BA5B2D9E42DDD94",
        mlb: "00000000000J80300",
        os_type: "default",
        recommended: false,
    },
    Product {
        name: "Mojave (10.14)",
        short: "mojave",
        board_id: "Mac-7BA5B2DFE22DDD8C",
        mlb: "00000000000KXPG00",
        os_type: "default",
        recommended: false,
    },
    Product {
        name: "Catalina (10.15)",
        short: "catalina",
        board_id: "Mac-00BE6ED71E35EB86",
        mlb: "00000000000000000",
        os_type: "default",
        recommended: false,
    },
    Product {
        name: "Big Sur (11.7)",
        short: "big-sur",
        board_id: "Mac-2BD1B31983FE1663",
        mlb: "00000000000000000",
        os_type: "default",
        recommended: false,
    },
    Product {
        name: "Monterey (12.6)",
        short: "monterey",
        board_id: "Mac-B809C3757DA9BB8D",
        mlb: "00000000000000000",
        os_type: "latest",
        recommended: false,
    },
    Product {
        name: "Ventura (13)",
        short: "ventura",
        board_id: "Mac-4B682C642B45593E",
        mlb: "00000000000000000",
        os_type: "latest",
        recommended: false,
    },
    Product {
        name: "Sonoma (14)",
        short: "sonoma",
        board_id: "Mac-827FAC58A8FDFA22",
        mlb: "00000000000000000",
        os_type: "default",
        recommended: true,
    },
    Product {
        name: "Sequoia (15)",
        short: "sequoia",
        board_id: "Mac-7BA5B2D9E42DDD94",
        mlb: "00000000000000000",
        os_type: "default",
        recommended: false,
    },
    Product {
        name: "Tahoe (26)",
        short: "tahoe",
        board_id: "Mac-CFF7D910A743CAAF",
        mlb: "00000000000000000",
        os_type: "latest",
        recommended: false,
    },
];

pub fn find_product(short: &str) -> Option<&'static Product> {
    PRODUCTS.iter().find(|p| p.short == short)
}

pub fn product_mlb(mlb: &str) -> String {
    if mlb.len() >= 15 {
        format!("00000000000{}00", &mlb[11..15])
    } else {
        "00000000000000000".to_string()
    }
}

fn random_hex_upper(n: usize) -> String {
    use rand::Rng;
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut rng = rand::thread_rng();
    (0..n).map(|_| HEX[rng.gen_range(0..16)] as char).collect()
}

/// Build the `key=value` POST body for the RecoveryImage (or Diagnostics)
/// request. Key order is significant to Apple's endpoint.
pub fn build_image_info_post(
    board_id: &str,
    mlb: &str,
    os_type: &str,
    diagnostics: bool,
    cid: &str,
    k: &str,
    fg: &str,
) -> String {
    let mut lines = vec![
        format!("cid={cid}"),
        format!("sn={mlb}"),
        format!("bid={board_id}"),
        format!("k={k}"),
        format!("fg={fg}"),
    ];
    if !diagnostics {
        lines.push(format!("os={os_type}"));
    }
    lines.join("\n")
}

pub fn get_session(http: &dyn Http) -> Result<String> {
    let headers = [
        ("Host", RECOVERY_HOST),
        ("Connection", "close"),
        ("User-Agent", USER_AGENT),
    ];
    let res = http
        .request(&format!("{RECOVERY_BASE_URL}/"), &headers, None)
        .context("failed to open a session with Apple's recovery service")?;
    parse_set_cookie_session(&res)
        .context("Apple's recovery service did not return a session cookie")
}

#[derive(Debug, Clone)]
pub struct ImageInfo {
    pub product: String,
    pub image_link: String,
    pub image_hash: String,
    pub image_session: String,
    pub sign_link: String,
    pub sign_hash: String,
    pub sign_session: String,
}

pub const INFO_REQUIRED: &[&str] = &["AP", "AU", "AH", "AT", "CU", "CH", "CT"];

pub fn parse_image_info(text: &str) -> Result<ImageInfo> {
    let mut info: HashMap<&str, &str> = HashMap::new();
    for line in text.lines() {
        if let Some((key, value)) = line.split_once(": ") {
            info.insert(key.trim(), value.trim());
        }
    }
    let get = |k: &str| -> Result<String> {
        match info.get(k) {
            Some(v) if !v.is_empty() => Ok((*v).to_string()),
            _ => bail!("recovery service response is missing key {k}"),
        }
    };
    let info = ImageInfo {
        product: get("AP")?,
        image_link: get("AU")?,
        image_hash: get("AH")?,
        image_session: get("AT")?,
        sign_link: get("CU")?,
        sign_hash: get("CH")?,
        sign_session: get("CT")?,
    };
    for key in ["AU", "CU"] {
        let link = if key == "AU" {
            &info.image_link
        } else {
            &info.sign_link
        };
        if !(link.starts_with("http://") || link.starts_with("https://")) {
            bail!("recovery service returned a non-HTTP link for {key}");
        }
    }
    Ok(info)
}

pub fn get_image_info(
    http: &dyn Http,
    session: &str,
    board_id: &str,
    mlb: &str,
    os_type: &str,
    diagnostics: bool,
) -> Result<ImageInfo> {
    let cid = random_hex_upper(16);
    let k = random_hex_upper(64);
    let fg = random_hex_upper(64);
    let body = build_image_info_post(board_id, mlb, os_type, diagnostics, &cid, &k, &fg);
    let headers = [
        ("Host", RECOVERY_HOST),
        ("Connection", "close"),
        ("User-Agent", USER_AGENT),
        ("Cookie", session),
        ("Content-Type", "text/plain"),
    ];
    let endpoint = if diagnostics {
        "/InstallationPayload/Diagnostics"
    } else {
        "/InstallationPayload/RecoveryImage"
    };
    let res = http
        .request(
            &format!("{RECOVERY_BASE_URL}{endpoint}"),
            &headers,
            Some(&body),
        )
        .with_context(|| format!("recovery image info request ({endpoint}) failed"))?;
    let text = String::from_utf8_lossy(&res.body);
    parse_image_info(&text)
}

/// Download a recovery asset (chunklist or image) into `directory`, keeping
/// the file name from the URL.
pub fn save_image(
    http: &dyn Http,
    url: &str,
    asset_session: &str,
    directory: &Path,
) -> Result<PathBuf> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("refusing to download non-HTTP URL");
    }
    let name = url_basename(url).context("recovery asset URL has no usable file name")?;
    std::fs::create_dir_all(directory)
        .with_context(|| format!("cannot create {}", directory.display()))?;
    let dest = directory.join(name);
    download_asset(http, url, asset_session, &dest, None)?;
    Ok(dest)
}

fn download_asset(
    http: &dyn Http,
    url: &str,
    asset_session: &str,
    dest: &Path,
    expected: Option<u64>,
) -> Result<()> {
    let cookie = format!("AssetToken={asset_session}");
    let headers = [
        ("Host", host_of(url)),
        ("Connection", "close"),
        ("User-Agent", USER_AGENT),
        ("Cookie", cookie.as_str()),
    ];
    let size = match expected {
        Some(bytes) => http.download_image(url, &headers, dest, bytes),
        None => http.download(url, &headers, dest),
    }
    .with_context(|| format!("failed to download recovery asset from {}", host_of(url)))?;
    if size == 0 {
        let _ = std::fs::remove_file(dest);
        bail!("recovery asset from {} was empty", host_of(url));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Chunklist verification
// ---------------------------------------------------------------------------

pub const CHUNK_HEADER_SIZE: usize = 0x24;
pub const CHUNK_ENTRY_SIZE: usize = 0x24;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkInfo {
    pub size: u32,
    pub sha256: [u8; 32],
}

#[derive(Debug, Clone)]
pub struct ChunkList {
    pub chunks: Vec<ChunkInfo>,
    /// SHA-256 over header + chunk table.
    pub digest: [u8; 32],
    pub signature_method: u8,
    pub signature: Vec<u8>,
}

fn rd_u32(data: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
}

fn rd_u64(data: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        data[off],
        data[off + 1],
        data[off + 2],
        data[off + 3],
        data[off + 4],
        data[off + 5],
        data[off + 6],
        data[off + 7],
    ])
}

/// Parse and structurally validate a CNKL chunklist. Signature verification
/// is a separate step (`verify_signature`).
pub fn parse_chunklist(data: &[u8]) -> Result<ChunkList> {
    if data.len() < CHUNK_HEADER_SIZE {
        bail!("chunklist is truncated ({} bytes)", data.len());
    }
    if &data[0..4] != b"CNKL" {
        bail!("not a chunklist: bad magic");
    }
    let header_size = rd_u32(data, 4) as usize;
    let file_version = data[8];
    let chunk_method = data[9];
    let signature_method = data[10];
    let chunk_count = rd_u64(data, 12);
    let chunk_offset = rd_u64(data, 20);
    let signature_offset = rd_u64(data, 28);
    if header_size != CHUNK_HEADER_SIZE {
        bail!("unsupported chunklist header size {header_size}");
    }
    if file_version != 1 {
        bail!("unsupported chunklist version {file_version}");
    }
    if chunk_method != 1 {
        bail!("unsupported chunklist method {chunk_method}");
    }
    if signature_method != 1 && signature_method != 2 {
        bail!("unsupported chunklist signature method {signature_method}");
    }
    if chunk_count == 0 {
        bail!("chunklist contains no chunks");
    }
    if chunk_offset != CHUNK_HEADER_SIZE as u64 {
        bail!("unexpected chunk table offset {chunk_offset}");
    }
    let table_bytes = chunk_count
        .checked_mul(CHUNK_ENTRY_SIZE as u64)
        .context("chunklist chunk count overflows")?;
    let expected_sig_offset = chunk_offset
        .checked_add(table_bytes)
        .context("chunklist size overflows")?;
    if signature_offset != expected_sig_offset {
        bail!("chunklist signature offset does not follow the chunk table");
    }
    let sig_len: u64 = if signature_method == 1 { 256 } else { 32 };
    let expected_len = signature_offset
        .checked_add(sig_len)
        .context("chunklist size overflows")?;
    if data.len() as u64 != expected_len {
        bail!(
            "chunklist size mismatch: expected {expected_len} bytes, got {}",
            data.len()
        );
    }
    let count = usize::try_from(chunk_count).context("chunklist has too many chunks")?;
    let table_end = usize::try_from(signature_offset).context("chunklist too large")?;
    let mut chunks = Vec::with_capacity(count);
    for i in 0..count {
        let off = CHUNK_HEADER_SIZE + i * CHUNK_ENTRY_SIZE;
        let size = rd_u32(data, off);
        if size == 0 {
            bail!("chunk {} has zero size", i + 1);
        }
        let mut h = [0u8; 32];
        h.copy_from_slice(&data[off + 4..off + 36]);
        chunks.push(ChunkInfo { size, sha256: h });
    }
    let mut hasher = Sha256::new();
    hasher.update(&data[..table_end]);
    let digest: [u8; 32] = hasher.finalize().into();
    let signature = data[table_end..].to_vec();
    Ok(ChunkList {
        chunks,
        digest,
        signature_method,
        signature,
    })
}

/// Verify the RSA signature over the chunk table (method 1) or reject the
/// unsigned digest-only format (method 2), mirroring macrecovery.
pub fn verify_signature(cl: &ChunkList) -> Result<()> {
    match cl.signature_method {
        1 => {
            if cl.signature.len() != 256 {
                bail!("chunklist signature has wrong length");
            }
            // Python: plaintext = int('0x1' + 'f'*404 + '00303130...0420' + '0'*64, 16)
            //                   | int.from_bytes(digest, 'big');
            // verified == pow(signature_le, 65537, N).
            let prefix = format!(
                "1{}003031300d060960864801650304020105000420{}",
                "f".repeat(404),
                "0".repeat(64)
            );
            let prefix_int = BigUint::parse_bytes(prefix.as_bytes(), 16)
                .context("failed to build PKCS#1 block")?;
            let expected = prefix_int | BigUint::from_bytes_be(&cl.digest);
            let modulus = BigUint::parse_bytes(APPLE_EFI_ROM_PUBLIC_KEY_1.as_bytes(), 16)
                .context("invalid built-in Apple public key")?;
            let signature = BigUint::from_bytes_le(&cl.signature);
            let exponent = BigUint::from(65537u32);
            let recovered = signature.modpow(&exponent, &modulus);
            if recovered != expected {
                bail!("chunklist signature is invalid");
            }
            Ok(())
        }
        2 => {
            if cl.signature.as_slice() != cl.digest.as_slice() {
                bail!("chunklist digest mismatch");
            }
            bail!("chunklist is not digitally signed (signature method 2)")
        }
        other => bail!("unsupported chunklist signature method {other}"),
    }
}

/// Read and fully verify a chunklist file (structure + signature).
pub fn verify_chunklist_bytes(data: &[u8]) -> Result<ChunkList> {
    let cl = parse_chunklist(data)?;
    verify_signature(&cl)?;
    Ok(cl)
}

/// Stream `image_path` and check every chunk against `cl`. Returns the total
/// number of bytes verified. Calls `progress(chunk_index_1based, total_chunks)`
/// after each chunk.
pub fn verify_image(
    image_path: &Path,
    cl: &ChunkList,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<u64> {
    let file = File::open(image_path)
        .with_context(|| format!("cannot open recovery image {}", image_path.display()))?;
    verify_chunks(&file, cl, progress)
}

fn verify_chunks(
    mut file: &File,
    cl: &ChunkList,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<u64> {
    let mut buf = vec![0u8; 1024 * 1024];
    let mut total: u64 = 0;
    let total_chunks = cl.chunks.len();
    for (i, chunk) in cl.chunks.iter().enumerate() {
        let mut remaining = chunk.size as usize;
        let mut hasher = Sha256::new();
        while remaining > 0 {
            let want = remaining.min(buf.len());
            if let Err(e) = file.read_exact(&mut buf[..want]) {
                if e.kind() == std::io::ErrorKind::UnexpectedEof {
                    bail!(
                        "recovery image is truncated in chunk {} (expected {} bytes, missing {})",
                        i + 1,
                        chunk.size,
                        remaining
                    );
                }
                return Err(e)
                    .with_context(|| format!("failed reading recovery image chunk {}", i + 1));
            }
            hasher.update(&buf[..want]);
            remaining -= want;
        }
        let got: [u8; 32] = hasher.finalize().into();
        if got != chunk.sha256 {
            bail!("recovery image chunk {} failed its SHA-256 check", i + 1);
        }
        total += chunk.size as u64;
        progress(i + 1, total_chunks);
    }
    let mut extra = [0u8; 1];
    if file.read(&mut extra)? != 0 {
        bail!("recovery image is larger than its chunklist describes");
    }
    Ok(total)
}

fn prepare_partial(path: &Path, chunks: &ChunkList) -> Result<(File, u64)> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    file.try_lock()
        .context("another recovery download is already using the partial image")?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.mode() & 0o077 != 0 {
        bail!(
            "expected a private, regular partial download: {}",
            path.display()
        );
    }
    let mut verified = 0;
    if meta.len() > 0 {
        let result = verify_chunks(&file, chunks, &mut |done, _| {
            verified += u64::from(chunks.chunks[done - 1].size);
        });
        if let Err(error) = result {
            if error.is::<std::io::Error>() {
                return Err(error);
            }
            file.set_len(verified)?;
        }
    }
    Ok((file, verified))
}

#[derive(Debug, Clone)]
pub struct RecoveryDownload {
    pub product: String,
    pub dmg_path: PathBuf,
    pub chunklist_path: PathBuf,
    pub chunks: usize,
    pub chunks_verified: usize,
    pub bytes: u64,
}

/// Verify the signed manifest before downloading the image or replacing cached files.
pub fn download_recovery(
    http: &dyn Http,
    product: &Product,
    dest_dir: &Path,
    progress: &mut dyn FnMut(&str),
) -> Result<RecoveryDownload> {
    std::fs::create_dir_all(dest_dir)
        .with_context(|| format!("cannot create {}", dest_dir.display()))?;
    progress("Opening a session with Apple's recovery service...");
    let session = get_session(http)?;
    progress(&format!(
        "Requesting the {} recovery image (board {}, os {})...",
        product.name, product.board_id, product.os_type
    ));
    let info = get_image_info(
        http,
        &session,
        product.board_id,
        product.mlb,
        product.os_type,
        false,
    )?;
    progress(&format!(
        "Downloading signed chunklist for {}...",
        info.product
    ));
    let chunklist_path =
        dest_dir.join(url_basename(&info.sign_link).context("missing chunklist filename")?);
    let dmg_path = dest_dir.join(url_basename(&info.image_link).context("missing image filename")?);
    if chunklist_path
        .extension()
        .is_none_or(|ext| ext != "chunklist")
    {
        bail!("expected a .chunklist URL");
    }
    if dmg_path.extension().is_none_or(|ext| ext != "dmg") {
        bail!("expected a .dmg URL");
    }
    let manifest = PendingFile::new(&chunklist_path)?;
    download_asset(http, &info.sign_link, &info.sign_session, &manifest.0, None)?;
    let signed_manifest = std::fs::read(&manifest.0)?;
    let cl = verify_chunklist_bytes(&signed_manifest)?;
    let expected: u64 = cl.chunks.iter().map(|chunk| u64::from(chunk.size)).sum();
    progress(&format!(
        "Downloading recovery image for {} ({expected} bytes)...",
        info.product
    ));
    let image = dest_dir.join(format!(
        ".wsm-recovery-{:x}.part",
        Sha256::digest(&signed_manifest)
    ));
    let (mut file, offset) = prepare_partial(&image, &cl)?;
    let mut verified = file.metadata()?;
    if offset > 0 {
        progress(&format!("Reusing {offset} verified bytes of {expected}..."));
    }
    let bytes = if offset < expected {
        download_asset(
            http,
            &info.image_link,
            &info.image_session,
            &image,
            Some(expected),
        )
        .context("download interrupted; rerun setup recovery to resume from verified chunks")?;
        file.rewind()?;
        verified = file.metadata()?;
        let mut last_reported = 0usize;
        verify_chunks(&file, &cl, &mut |done, total| {
            if done == total || done - last_reported >= total.div_ceil(20).max(1) {
                last_reported = done;
                progress(&format!("Verifying image chunk {done}/{total}..."));
            }
        })?
    } else {
        offset
    };
    file.sync_all()?;
    let current = std::fs::symlink_metadata(&image)?;
    if current.dev() != verified.dev()
        || current.ino() != verified.ino()
        || current.nlink() != 1
        || current.len() != expected
        || current.ctime() != verified.ctime()
        || current.ctime_nsec() != verified.ctime_nsec()
    {
        bail!("recovery image changed during verification; run setup recovery again");
    }
    File::open(&manifest.0)?.sync_all()?;
    std::fs::rename(&image, &dmg_path)?;
    std::fs::rename(&manifest.0, &chunklist_path)?;
    File::open(dest_dir)?.sync_all()?;
    Ok(RecoveryDownload {
        product: info.product,
        dmg_path,
        chunklist_path,
        chunks: cl.chunks.len(),
        chunks_verified: cl.chunks.len(),
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::HttpResult;
    use std::cell::RefCell;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "hayate-setup-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn products_cover_recovery_table() {
        let sonoma = find_product("sonoma").unwrap();
        assert!(sonoma.recommended);
        assert_eq!(sonoma.board_id, "Mac-827FAC58A8FDFA22");
        assert_eq!(find_product("tahoe").unwrap().os_type, "latest");
        assert_eq!(PRODUCTS.len(), 9);
        assert!(find_product("nope").is_none());
        assert_eq!(product_mlb("F5K105303J9K3F71M"), "00000000000K3F700");
    }

    #[test]
    fn ids_are_uppercase_hex_of_right_length() {
        let id = random_hex_upper(64);
        assert_eq!(id.len(), 64);
        assert!(id
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()));
    }

    #[test]
    fn post_body_has_expected_order() {
        let body = build_image_info_post("Mac-1", "MLB", "latest", false, "C", "K", "F");
        assert_eq!(body, "cid=C\nsn=MLB\nbid=Mac-1\nk=K\nfg=F\nos=latest");
        let diag = build_image_info_post("Mac-1", "MLB", "latest", true, "C", "K", "F");
        assert_eq!(diag, "cid=C\nsn=MLB\nbid=Mac-1\nk=K\nfg=F");
    }

    #[test]
    fn parses_image_info_and_reports_missing_keys() {
        let body = "AP: macOS 14\nAU: http://x/a.dmg\nAH: aa\nAT: t1\nCU: http://x/a.chunklist\nCH: bb\nCT: t2\n";
        let info = parse_image_info(body).unwrap();
        assert_eq!(info.product, "macOS 14");
        assert_eq!(info.image_session, "t1");
        assert_eq!(info.sign_session, "t2");
        let err = parse_image_info("AP: x\nAU: http://x/a.dmg\n").unwrap_err();
        assert!(err.to_string().contains("missing key"), "{err}");
        let err =
            parse_image_info("AP: p\nAU: ftp://x/a\nAH: a\nAT: b\nCU: http://x/c\nCH: d\nCT: e\n")
                .unwrap_err();
        assert!(err.to_string().contains("non-HTTP"), "{err}");
    }

    #[derive(Default)]
    struct Mock {
        responses: RefCell<Vec<HttpResult>>,
        #[allow(clippy::type_complexity)]
        requests: RefCell<Vec<(String, Vec<(String, String)>, Option<String>)>>,
        #[allow(clippy::type_complexity)]
        downloads: RefCell<Vec<(String, Vec<(String, String)>)>>,
    }

    impl Http for Mock {
        fn request(
            &self,
            url: &str,
            headers: &[(&str, &str)],
            post: Option<&str>,
        ) -> Result<HttpResult> {
            self.requests.borrow_mut().push((
                url.to_string(),
                headers
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
                post.map(str::to_string),
            ));
            let mut q = self.responses.borrow_mut();
            if q.is_empty() {
                bail!("no mock response");
            }
            Ok(q.remove(0))
        }

        fn download(&self, url: &str, headers: &[(&str, &str)], dest: &Path) -> Result<u64> {
            self.downloads.borrow_mut().push((
                url.to_string(),
                headers
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            ));
            std::fs::write(dest, b"payload").unwrap();
            Ok(7)
        }
    }

    fn recovery_mock() -> Mock {
        let mock = Mock::default();
        mock.responses.borrow_mut().push(HttpResult {
            status: 200,
            headers: vec![("Set-Cookie".into(), "session=XYZ; path=/".into())],
            body: vec![],
        });
        mock.responses.borrow_mut().push(HttpResult {
            status: 200,
            headers: vec![],
            body: b"AP: macOS 14\nAU: http://cdn/RecoveryImage.dmg\nAH: a\nAT: img\nCU: http://cdn/RecoveryImage.chunklist\nCH: c\nCT: sig\n".to_vec(),
        });
        mock
    }

    #[test]
    fn bad_manifest_skips_image_and_preserves_cache() {
        let dir = tmp("manifest");
        let mock = recovery_mock();
        let manifest = dir.join("RecoveryImage.chunklist");
        let image = dir.join("RecoveryImage.dmg");
        std::fs::write(&manifest, b"old manifest").unwrap();
        std::fs::write(&image, b"old image").unwrap();
        assert!(download_recovery(&mock, &PRODUCTS[0], &dir, &mut |_| {}).is_err());
        assert_eq!(mock.downloads.borrow().len(), 1);
        assert_eq!(std::fs::read(manifest).unwrap(), b"old manifest");
        assert_eq!(std::fs::read(image).unwrap(), b"old image");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn session_and_info_requests_are_well_formed() {
        let mock = recovery_mock();
        let session = get_session(&mock).unwrap();
        assert_eq!(session, "session=XYZ");
        let info = get_image_info(&mock, &session, "Mac-1", "MLB", "latest", false).unwrap();
        assert_eq!(info.product, "macOS 14");
        let reqs = mock.requests.borrow();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].0, "http://osrecovery.apple.com/");
        assert!(reqs[0].2.is_none());
        assert_eq!(
            reqs[1].0,
            "http://osrecovery.apple.com/InstallationPayload/RecoveryImage"
        );
        let body = reqs[1].2.as_deref().unwrap();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 6);
        assert!(lines[0].starts_with("cid=") && lines[0].len() == 4 + 16);
        assert_eq!(lines[1], "sn=MLB");
        assert_eq!(lines[2], "bid=Mac-1");
        assert!(lines[3].starts_with("k=") && lines[3].len() == 2 + 64);
        assert!(lines[4].starts_with("fg=") && lines[4].len() == 3 + 64);
        assert_eq!(lines[5], "os=latest");
        assert!(reqs[1]
            .1
            .iter()
            .any(|(k, v)| k == "Cookie" && v == "session=XYZ"));
        assert!(reqs[1]
            .1
            .iter()
            .any(|(k, v)| k == "Content-Type" && v == "text/plain"));
    }

    #[test]
    fn save_image_uses_basename_and_asset_token() {
        let dir = tmp("save");
        let mock = Mock::default();
        let p = save_image(
            &mock,
            "http://cdn.example/RecoveryImage.dmg?x=1",
            "TOKEN",
            &dir,
        )
        .unwrap();
        assert_eq!(p, dir.join("RecoveryImage.dmg"));
        let d = mock.downloads.borrow();
        assert!(d[0]
            .1
            .iter()
            .any(|(k, v)| k == "Cookie" && v == "AssetToken=TOKEN"));
        assert!(d[0]
            .1
            .iter()
            .any(|(k, v)| k == "Host" && v == "cdn.example"));
        assert!(save_image(&mock, "ftp://x/f", "T", &dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_chunklist(chunks: &[(u32, [u8; 32])], method: u8) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"CNKL");
        out.extend_from_slice(&(CHUNK_HEADER_SIZE as u32).to_le_bytes());
        out.push(1); // version
        out.push(1); // chunk method
        out.push(method);
        out.push(0); // pad
        out.extend_from_slice(&(chunks.len() as u64).to_le_bytes());
        out.extend_from_slice(&(CHUNK_HEADER_SIZE as u64).to_le_bytes());
        let sig_off = CHUNK_HEADER_SIZE + chunks.len() * CHUNK_ENTRY_SIZE;
        out.extend_from_slice(&(sig_off as u64).to_le_bytes());
        for (size, hash) in chunks {
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(hash);
        }
        let digest: [u8; 32] = Sha256::digest(&out).into();
        if method == 1 {
            out.extend_from_slice(&[0xAAu8; 256]);
        } else {
            out.extend_from_slice(&digest);
        }
        out
    }

    #[test]
    fn chunklist_structure_is_validated() {
        let cl_bytes = make_chunklist(&[(4, [1u8; 32]), (8, [2u8; 32])], 1);
        let cl = parse_chunklist(&cl_bytes).unwrap();
        assert_eq!(cl.chunks.len(), 2);
        assert_eq!(cl.chunks[0].size, 4);
        assert_eq!(cl.chunks[1].sha256, [2u8; 32]);
        assert_eq!(cl.signature.len(), 256);
        // Dummy signature must not verify.
        let err = verify_signature(&cl).unwrap_err().to_string();
        assert!(err.contains("signature"), "{err}");

        let mut bad = cl_bytes.clone();
        bad[0] = b'X';
        assert!(parse_chunklist(&bad)
            .unwrap_err()
            .to_string()
            .contains("magic"));
        assert!(parse_chunklist(&cl_bytes[..10])
            .unwrap_err()
            .to_string()
            .contains("truncated"));
        assert!(parse_chunklist(&cl_bytes[..cl_bytes.len() - 1]).is_err());
        let mut trailing = cl_bytes.clone();
        trailing.push(0);
        assert!(parse_chunklist(&trailing)
            .unwrap_err()
            .to_string()
            .contains("size mismatch"));
        let mut zero = make_chunklist(&[(0, [0u8; 32])], 1);
        zero[CHUNK_HEADER_SIZE + 3] = 0;
        assert!(parse_chunklist(&zero)
            .unwrap_err()
            .to_string()
            .contains("zero size"));
    }

    #[test]
    fn unsigned_method_two_is_rejected() {
        let bytes = make_chunklist(&[(3, [9u8; 32])], 2);
        let cl = parse_chunklist(&bytes).unwrap();
        assert_eq!(cl.signature_method, 2);
        let err = verify_signature(&cl).unwrap_err().to_string();
        assert!(err.contains("not digitally signed"), "{err}");
    }

    #[test]
    fn resume_uses_only_verified_chunks_and_refuses_aliases() {
        let dir = tmp("partial");
        let path = dir.join("recovery.part");
        let chunks = [
            (4, Sha256::digest(b"good").into()),
            (4, Sha256::digest(b"data").into()),
        ];
        let list = parse_chunklist(&make_chunklist(&chunks, 1)).unwrap();
        let (file, bytes) = prepare_partial(&path, &list).unwrap();
        assert_eq!(bytes, 0);
        assert!(prepare_partial(&path, &list).is_err());
        drop(file);
        for (partial, valid) in [
            ("goodda", "good"),
            ("goodFAIL", "good"),
            ("FAILdata", ""),
            ("gooddata", "gooddata"),
            ("gooddataEXTRA", "gooddata"),
        ] {
            std::fs::write(&path, partial).unwrap();
            assert_eq!(prepare_partial(&path, &list).unwrap().1, valid.len() as u64);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), valid);
        }
        let link = dir.join("alias");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(prepare_partial(&link, &list).is_err());
        std::fs::hard_link(&path, dir.join("another")).unwrap();
        assert!(prepare_partial(&path, &list).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn image_chunks_are_verified() {
        let dir = tmp("img");
        let data = b"hello world, this is a test image".to_vec();
        let (a, b) = data.split_at(10);
        let chunks = vec![
            (a.len() as u32, <[u8; 32]>::from(Sha256::digest(a))),
            (b.len() as u32, <[u8; 32]>::from(Sha256::digest(b))),
        ];
        let cl = parse_chunklist(&make_chunklist(&chunks, 1)).unwrap();
        let img = dir.join("img.bin");
        std::fs::write(&img, &data).unwrap();
        let mut seen = Vec::new();
        let total = verify_image(&img, &cl, &mut |i, n| seen.push((i, n))).unwrap();
        assert_eq!(total, data.len() as u64);
        assert_eq!(seen, vec![(1, 2), (2, 2)]);
        // Corrupt one byte.
        let mut bad = data.clone();
        bad[12] ^= 0xff;
        std::fs::write(&img, &bad).unwrap();
        let err = verify_image(&img, &cl, &mut |_, _| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("chunk 2"), "{err}");
        // Trailing data.
        let mut long = data.clone();
        long.push(0);
        std::fs::write(&img, &long).unwrap();
        let err = verify_image(&img, &cl, &mut |_, _| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("larger than"), "{err}");
        // Truncated.
        std::fs::write(&img, &data[..12]).unwrap();
        let err = verify_image(&img, &cl, &mut |_, _| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("truncated"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chunklist_signature_verification_runs() {
        // A syntactically valid method-1 chunklist with a bogus signature must
        // be rejected; this also exercises the BigUint modpow path.
        let bytes = make_chunklist(&[(1, [0u8; 32])], 1);
        let cl = parse_chunklist(&bytes).unwrap();
        assert!(verify_signature(&cl).is_err());
    }
}

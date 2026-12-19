//! Self-update from GitHub Releases without a TLS stack or C crypto build.
//!
//! CI publishes `hba-<target>.zip|tar.gz` with the binary at the archive root; the release tag is
//! `v<Cargo.toml version>`. We shell out to the system `curl` (HTTPS) and `tar` (extraction; on
//! Windows bsdtar also reads zip), and verify the download with our own SHA-256 against the
//! per-asset `digest` GitHub publishes in the release JSON. No digest or a mismatch means no install.

use crate::err::{bail, error, Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const API_URL: &str = "https://api.github.com/repos/Decu98/HbA/releases/latest";
const NO_CURL: &str =
    "curl was not found; please update manually from https://github.com/Decu98/HbA/releases";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

/// Archive name for this platform, e.g. `hba-x86_64-pc-windows-msvc.zip`.
fn asset_name() -> Result<String> {
    let target = if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "x86_64-apple-darwin"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else {
        bail!("no prebuilt release for this platform");
    };
    let ext = if cfg!(windows) { "zip" } else { "tar.gz" };
    Ok(format!("hba-{target}.{ext}"))
}

fn bin_name() -> &'static str {
    if cfg!(windows) {
        "hba.exe"
    } else {
        "hba"
    }
}

pub(crate) fn run_curl(args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new("curl").args(args).output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            error!(NO_CURL)
        } else {
            e.into()
        }
    })?;
    if !out.status.success() {
        bail!(
            "curl failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

/// Parses `1.2.3` / `v1.2.3` into numbers (missing or non-numeric parts are an error).
fn parse_version(v: &str) -> Option<Vec<u64>> {
    v.trim()
        .trim_start_matches('v')
        .split('.')
        .map(|p| p.parse().ok())
        .collect()
}

fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(mut a), Some(mut b)) => {
            let n = a.len().max(b.len());
            a.resize(n, 0);
            b.resize(n, 0);
            a > b
        }
        _ => false,
    }
}

/// `sha256:<hex>` (any case) -> lowercase hex of 64 chars.
fn parse_digest(d: &str) -> Option<String> {
    let hex = d.trim().strip_prefix("sha256:")?.to_ascii_lowercase();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

/// (version without `v`, download url, digest) for this platform's asset in a release JSON.
fn parse_release(json: &[u8], asset: &str) -> Result<(String, String, Option<String>)> {
    let rel: Release = serde_json::from_slice(json).context("unexpected release response")?;
    let a = rel
        .assets
        .into_iter()
        .find(|a| a.name == asset)
        .ok_or_else(|| error!("release {} has no asset {asset}", rel.tag_name))?;
    Ok((
        rel.tag_name.trim_start_matches('v').to_string(),
        a.browser_download_url,
        a.digest,
    ))
}

fn fetch_latest() -> Result<(String, String, Option<String>)> {
    let json = run_curl(&[
        "-fsSL",
        "--proto",
        "=https",
        "--tlsv1.2",
        "-H",
        "Accept: application/vnd.github+json",
        "-H",
        "User-Agent: hba-updater",
        API_URL,
    ])?;
    parse_release(&json, &asset_name()?)
}

/// The newest released version if it is newer than this build.
pub fn check() -> Result<Option<String>> {
    let (version, _, _) = fetch_latest()?;
    Ok(is_newer(&version, VERSION).then_some(version))
}

/// Removes the temp directory when dropped, on success or failure.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Downloads the release for this platform, verifies it against GitHub's published digest,
/// and replaces the running binary. The caller restarts the app.
pub fn apply() -> Result<String> {
    let (version, url, digest) = fetch_latest()?;
    let want = digest
        .as_deref()
        .and_then(parse_digest)
        .ok_or_else(|| error!("release has no valid SHA-256 digest; refusing to install"))?;

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("hba-update-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let tmp = TempDir(dir);

    let archive = tmp.0.join(asset_name()?);
    let archive_s = archive
        .to_str()
        .ok_or_else(|| error!("temp path is not valid UTF-8"))?;
    run_curl(&[
        "-fL",
        "--proto",
        "=https",
        "--tlsv1.2",
        "-o",
        archive_s,
        &url,
    ])?;

    let got = hex(&sha256(&std::fs::read(&archive)?));
    if got != want {
        let _ = std::fs::remove_file(&archive);
        bail!("download failed integrity check (SHA-256 mismatch); update aborted");
    }

    let out_dir = tmp.0.join("out");
    std::fs::create_dir_all(&out_dir)?;
    let status = Command::new("tar")
        .arg("-xf")
        .arg(&archive)
        .arg("-C")
        .arg(&out_dir)
        .status()
        .map_err(|e| error!("tar was not found ({e}); please update manually from https://github.com/Decu98/HbA/releases"))?;
    if !status.success() {
        bail!("failed to extract the update archive");
    }
    let new_bin = out_dir.join(bin_name());
    if !new_bin.is_file() {
        bail!("update archive does not contain {}", bin_name());
    }
    replace_exe(&new_bin)?;
    Ok(version)
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

#[cfg(windows)]
fn replace_exe(new_bin: &Path) -> Result<()> {
    let exe = std::env::current_exe()?;
    let old = with_suffix(&exe, ".old");
    let _ = std::fs::remove_file(&old);
    // A running exe cannot be overwritten, but it can be renamed.
    std::fs::rename(&exe, &old).context("could not move the running binary aside")?;
    if let Err(e) = std::fs::copy(new_bin, &exe) {
        let _ = std::fs::remove_file(&exe);
        let _ = std::fs::rename(&old, &exe);
        return Err(e).context("could not install the new binary");
    }
    Ok(())
}

#[cfg(unix)]
fn replace_exe(new_bin: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let exe = std::env::current_exe()?;
    let staged = with_suffix(&exe, ".new");
    let res = std::fs::copy(new_bin, &staged)
        .and_then(|_| std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)))
        .and_then(|_| std::fs::rename(&staged, &exe));
    if res.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    res.context("could not install the new binary")
}

/// Deletes the `<exe>.old` left behind by a previous Windows update; silent on any failure.
pub fn cleanup_old() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(with_suffix(&exe, ".old"));
    }
}

/// Starts the (now updated) binary again; the caller exits.
pub fn restart() -> Result<()> {
    Command::new(std::env::current_exe()?).spawn()?;
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Minimal SHA-256 (FIPS 180-4); used only to check update downloads.
#[allow(clippy::chunks_exact_to_as_chunks)] // as_chunks needs a very recent toolchain
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());

    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, c) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 32];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha_hex(data: &[u8]) -> String {
        hex(&sha256(data))
    }

    #[test]
    fn sha256_standard_vectors() {
        assert_eq!(
            sha_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(
            sha_hex(&vec![b'a'; 1_000_000]),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn sha256_length_boundaries() {
        let cases = [
            (
                55,
                "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318",
            ),
            (
                56,
                "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a",
            ),
            (
                63,
                "7d3e74a05d7db15bce4ad9ec0658ea98e3f06eeecf16b4c6fff2da457ddc2f34",
            ),
            (
                64,
                "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb",
            ),
            (
                119,
                "31eba51c313a5c08226adf18d4a359cfdfd8d2e816b13f4af952f7ea6584dcfb",
            ),
            (
                120,
                "2f3d335432c70b580af0e8e1b3674a7c020d683aa5f73aaaedfdc55af904c21c",
            ),
        ];
        for (n, want) in cases {
            assert_eq!(sha_hex(&vec![b'a'; n]), want, "len {n}");
        }
    }

    #[test]
    fn version_comparison() {
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("v1.0.0", "0.9.9"));
        assert!(is_newer("0.10.0", "0.9.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.1.1"));
        assert!(is_newer("1.0.1", "1.0"));
        assert!(!is_newer("1.0.0", "1.0"));
        assert!(!is_newer("garbage", "0.1.0"));
        assert!(!is_newer("0.1.0-beta", "0.0.1"));
    }

    #[test]
    fn digest_parsing() {
        let h = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(parse_digest(&format!("sha256:{h}")).as_deref(), Some(h));
        assert_eq!(
            parse_digest(&format!("sha256:{}", h.to_uppercase())).as_deref(),
            Some(h)
        );
        assert_eq!(parse_digest(h), None);
        assert_eq!(parse_digest("sha256:abc"), None);
        assert_eq!(parse_digest("sha1:ba78"), None);
        assert_eq!(parse_digest(&format!("sha256:{}", "z".repeat(64))), None);
    }

    #[test]
    fn asset_name_for_target() {
        if let Ok(n) = asset_name() {
            assert!(n.starts_with("hba-"));
            assert!(n.ends_with(if cfg!(windows) { ".zip" } else { ".tar.gz" }));
        }
    }

    #[test]
    fn parses_release_json() {
        let json = br#"{"tag_name":"v0.3.1","assets":[
            {"name":"SHA256SUMS","browser_download_url":"https://x/sums"},
            {"name":"hba-a.zip","browser_download_url":"https://x/a.zip","digest":"sha256:AB"},
            {"name":"hba-b.zip","browser_download_url":"https://x/b.zip"}]}"#;
        let (v, url, d) = parse_release(json, "hba-a.zip").unwrap();
        assert_eq!(
            (v.as_str(), url.as_str(), d.as_deref()),
            ("0.3.1", "https://x/a.zip", Some("sha256:AB"))
        );
        assert_eq!(parse_release(json, "hba-b.zip").unwrap().2, None);
        assert!(parse_release(json, "hba-c.zip").is_err());
        assert!(parse_release(b"not json", "hba-a.zip").is_err());
    }
}

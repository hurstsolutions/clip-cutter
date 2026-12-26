//! "Update yt-dlp": the onedir builds refuse `yt-dlp -U`, so the app installs a new
//! version folder itself.
//!
//! 1. Ask GitHub for the latest release ([`crate::latest_ytdlp_version`]).
//! 2. Download `SHA2-256SUMS` and `SHA2-256SUMS.sig` of that tag and check the signature
//!    with yt-dlp's compiled-in key ([`crate::openpgp`]).
//! 3. Download this platform's zip (at most [`MAX_ZIP_BYTES`]) and check its SHA-256
//!    against the SUMS line for exactly that file name.
//! 4. Unpack it into a temp folder ([`crate::unzip`]), move it to `<root>/<version>`, and
//!    check the launcher prints that version within [`FIRST_RUN_TIMEOUT`].
//! 5. Switch the record atomically. On any failure the old version stays active.
//!
//! Downloads start at fixed `https://github.com/yt-dlp/yt-dlp/releases/download/<tag>/`
//! URLs; the only redirects followed go to GitHub's asset hosts ([`ASSET_HOSTS`]).
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use cc_core::activity::{Feed, Sink};

use crate::openpgp::{self, PublicKey};
use crate::store::{
    self, launcher_in, release_asset, Origin, Record, Slot, DOWNLOAD_PREFIX, FIRST_RUN_TIMEOUT,
    TMP_PREFIX,
};
use crate::unzip::{self, ZipLimits, YTDLP_ZIP_LIMITS};
use crate::{is_newer, looks_like_version, DlError};

/// Base of every download.
pub const RELEASE_DOWNLOAD_BASE: &str = "https://github.com/yt-dlp/yt-dlp/releases/download/";
/// Hosts GitHub redirects release downloads to; no others are followed.
pub const ASSET_HOSTS: [&str; 2] = [
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
const MAX_REDIRECTS: usize = 3;
pub const MAX_ZIP_BYTES: u64 = 200 * 1024 * 1024;
const MAX_SUMS_BYTES: u64 = 64 * 1024;
/// Whole request for the small files and for the zip.
const SMALL_TIMEOUT: Duration = Duration::from_secs(30);
pub const ZIP_TIMEOUT: Duration = Duration::from_secs(15 * 60);
pub(crate) const SUMS: &str = "SHA2-256SUMS";
pub(crate) const SUMS_SIG: &str = "SHA2-256SUMS.sig";

fn net(msg: impl Into<String>) -> DlError {
    DlError::Network(msg.into())
}

/// Where releases come from: GitHub, or a fixture in tests.
pub(crate) trait ReleaseSource {
    fn latest_version(&self) -> Result<String, DlError>;
    /// Write release file `name` of `tag` to `out`; refuse more than `max` bytes.
    fn fetch(&self, tag: &str, name: &str, max: u64, out: &mut dyn Write) -> Result<u64, DlError>;
}

pub(crate) struct GitHub;

/// Whether a redirect target may be followed: https, one of [`ASSET_HOSTS`], default
/// port, no user name or password.
pub(crate) fn allowed_redirect(location: &str) -> bool {
    let Ok(u) = url::Url::parse(location) else {
        return false;
    };
    u.scheme() == "https"
        && u.port().is_none()
        && u.username().is_empty()
        && u.password().is_none()
        && u.host_str().is_some_and(|h| ASSET_HOSTS.contains(&h))
}

impl ReleaseSource for GitHub {
    fn latest_version(&self) -> Result<String, DlError> {
        crate::latest_ytdlp_version()
    }

    fn fetch(&self, tag: &str, name: &str, max: u64, out: &mut dyn Write) -> Result<u64, DlError> {
        if !looks_like_version(tag) || ![SUMS, SUMS_SIG, release_asset()].contains(&name) {
            return Err(net("refusing to download an unexpected file"));
        }
        let timeout = if max > MAX_SUMS_BYTES {
            ZIP_TIMEOUT
        } else {
            SMALL_TIMEOUT
        };
        let agent = crate::latest::agent(timeout, "application/octet-stream");
        let mut url = format!("{RELEASE_DOWNLOAD_BASE}{tag}/{name}");
        for _ in 0..=MAX_REDIRECTS {
            let mut resp = agent
                .get(&url)
                .call()
                .map_err(|e| download_error(name, e, timeout))?;
            let status = resp.status().as_u16();
            if (300..400).contains(&status) {
                let loc = resp
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                if !allowed_redirect(&loc) {
                    return Err(net(format!(
                        "GitHub redirected the download of {name} to a host ClipCutter does not trust"
                    )));
                }
                url = loc;
                continue;
            }
            if status != 200 {
                return Err(net(format!(
                    "downloading {name}: GitHub answered HTTP {status}"
                )));
            }
            let mut reader = resp.body_mut().with_config().limit(max).reader();
            let n = std::io::copy(&mut reader, out)
                .map_err(|e| net(format!("downloading {name}: {}", short_io(&e, max))))?;
            return Ok(n);
        }
        Err(net(format!("downloading {name}: too many redirects")))
    }
}

fn short_io(e: &std::io::Error, max: u64) -> String {
    let t = e.to_string();
    if t.to_lowercase().contains("limit") {
        format!("larger than {} MB", max / 1_000_000)
    } else {
        t
    }
}

fn download_error(name: &str, e: ureq::Error, timeout: Duration) -> DlError {
    use ureq::Error as E;
    match e {
        E::Timeout(_) => net(format!(
            "downloading {name} took longer than {} s",
            timeout.as_secs()
        )),
        E::HostNotFound => net("cannot reach GitHub (offline, or the name does not resolve)"),
        E::ConnectionFailed => net("cannot connect to GitHub (offline?)"),
        e => net(format!("downloading {name}: {e}")),
    }
}

/// The SHA-256 for exactly `name` in a GNU-style SUMS file (`<64 hex>  <name>`, or
/// `<hex> *<name>` for binary mode). Missing, duplicated or malformed: an error.
pub(crate) fn sums_entry(sums: &str, name: &str) -> Result<[u8; 32], DlError> {
    let mut found: Option<[u8; 32]> = None;
    for line in sums.lines() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        let Some((hash, rest)) = line.split_once(' ') else {
            return Err(net("SHA2-256SUMS has a line that cannot be read"));
        };
        let file = rest.strip_prefix(' ').or_else(|| rest.strip_prefix('*'));
        let Some(file) = file else {
            return Err(net("SHA2-256SUMS has a line that cannot be read"));
        };
        if file != name {
            continue;
        }
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(net(format!("SHA2-256SUMS has a bad hash for {name}")));
        }
        let mut h = [0u8; 32];
        for (i, b) in h.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hash[2 * i..2 * i + 2], 16).expect("hex checked");
        }
        if found.replace(h).is_some() {
            return Err(net(format!("SHA2-256SUMS lists {name} twice")));
        }
    }
    found.ok_or_else(|| net(format!("SHA2-256SUMS has no entry for {name}")))
}

/// Hashes what goes through it.
struct HashingWriter<W: Write> {
    inner: W,
    ctx: ring::digest::Context,
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.ctx.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn mb(n: u64) -> String {
    format!("{:.1} MB", n as f64 / 1_000_000.0)
}

/// The store root and record for the launcher the app runs: a version folder named by the
/// record, or (macOS, no record) the bundled launcher itself.
fn store_of(
    ytdlp: &Path,
    data_dir: &Path,
) -> Result<(std::path::PathBuf, Option<Record>), DlError> {
    let not = || {
        DlError::Io(
            "yt-dlp can only be updated in the app data folder (it runs the bundled copy)".into(),
        )
    };
    let root = store::store_root(data_dir);
    match Record::read(&root) {
        Some(rec) if rec.launcher(&root) == ytdlp => Ok((root, Some(rec))),
        None if !ytdlp.starts_with(&root) && ytdlp.is_file() => Ok((root, None)),
        _ => Err(not()),
    }
}

/// Install the latest yt-dlp release next to the active one and switch to it. Returns the
/// version now active (the current one when nothing newer is out). Every step goes to
/// `activity`, whether it works or not.
///
/// `ytdlp` is the launcher the app runs: the active version folder's, or on macOS (no
/// update installed yet) the bundled one; `data_dir` is the app data folder.
pub fn update_ytdlp(ytdlp: &Path, data_dir: &Path, activity: Sink) -> Result<String, DlError> {
    let key = openpgp::ytdlp_signing_key().map_err(net)?;
    let mut feed = Feed::unlimited(activity);
    let r = update_with(ytdlp, data_dir, &GitHub, &key, &YTDLP_ZIP_LIMITS, &mut feed);
    if let Err(e) = &r {
        feed.app(format!("yt-dlp was not updated: {e}"));
    }
    r
}

pub(crate) fn update_with(
    ytdlp: &Path,
    data_dir: &Path,
    src: &dyn ReleaseSource,
    key: &PublicKey,
    limits: &ZipLimits,
    feed: &mut Feed,
) -> Result<String, DlError> {
    let (root, rec) = store_of(ytdlp, data_dir)?;
    std::fs::create_dir_all(&root).map_err(|e| DlError::Io(format!("yt-dlp update: {e}")))?;
    let current = match &rec {
        Some(r) => r.active.version.clone(),
        None => crate::ytdlp_version(ytdlp).unwrap_or_default(),
    };
    feed.app(format!(
        "Updating yt-dlp (you have {}; download from GitHub, gives up after {} s)",
        if current.is_empty() {
            "an unknown version"
        } else {
            &current
        },
        ZIP_TIMEOUT.as_secs()
    ));
    let latest = src.latest_version()?;
    if !looks_like_version(&latest) {
        return Err(net("GitHub named a latest release that is not a version"));
    }
    if looks_like_version(&current) && !is_newer(&latest, &current) {
        feed.app(format!("yt-dlp {current} is up to date"));
        feed.app(format!("yt-dlp is now version {current}"));
        return Ok(current);
    }

    // 2. The signed checksums.
    let mut sums = Vec::new();
    src.fetch(&latest, SUMS, MAX_SUMS_BYTES, &mut sums)?;
    let mut sig = Vec::new();
    src.fetch(
        &latest,
        SUMS_SIG,
        openpgp::MAX_SIGNATURE_BYTES as u64,
        &mut sig,
    )?;
    openpgp::verify_detached(key, &sums, &sig).map_err(net)?;
    feed.app(format!(
        "Checked the signature of yt-dlp {latest}'s checksums (key {})",
        key.fingerprint_hex()
    ));
    let sums = String::from_utf8(sums).map_err(|_| net("SHA2-256SUMS is not text"))?;
    let asset = release_asset();
    let want = sums_entry(&sums, asset)?;

    // 3. The zip, hashed while it downloads.
    let io = |e: std::io::Error| DlError::Io(format!("yt-dlp update: {e}"));
    let zip = tempfile::Builder::new()
        .prefix(DOWNLOAD_PREFIX)
        .suffix(".zip")
        .tempfile_in(&root)
        .map_err(io)?;
    feed.app(format!("Downloading {asset}"));
    let started = Instant::now();
    let (n, got) = {
        let mut file = zip.as_file();
        let mut w = HashingWriter {
            inner: std::io::BufWriter::new(&mut file),
            ctx: ring::digest::Context::new(&ring::digest::SHA256),
        };
        let n = src.fetch(&latest, asset, MAX_ZIP_BYTES, &mut w)?;
        w.flush().map_err(io)?;
        (n, w.ctx.clone().finish())
    };
    zip.as_file().sync_all().map_err(io)?;
    feed.app(format!(
        "Downloaded {asset} ({}) in {} s",
        mb(n),
        started.elapsed().as_secs()
    ));
    if got.as_ref() != want {
        return Err(net(format!(
            "the downloaded {asset} does not match its SHA-256 in SHA2-256SUMS"
        )));
    }
    feed.app(format!("{asset} matches its signed SHA-256"));

    // 4. Unpack, move into place, run it.
    let tmp = tempfile::Builder::new()
        .prefix(TMP_PREFIX)
        .tempdir_in(&root)
        .map_err(io)?;
    let build = tmp.path().join("build");
    // Through the handle the hash was computed on, not the path: a file swapped in at
    // that path after the check is never unpacked.
    let verified = zip.as_file().try_clone().map_err(io)?;
    unzip::unpack_file(verified, &build, store::launcher_name(), limits)
        .map_err(|e| net(format!("{asset}: {e}")))?;
    drop(zip);
    let _lock = store::lock_store(&root)?;
    // The record was read without the lock (the download takes minutes). If another
    // ClipCutter window switched it to another folder meanwhile (confirming it is fine),
    // writing ours would drop that folder from the record and let cleanup delete the
    // folder that window runs from.
    if Record::read(&root).map(|r| r.active.folder) != rec.as_ref().map(|r| r.active.folder.clone())
    {
        return Err(DlError::Io(
            "yt-dlp was changed by another ClipCutter window while this update downloaded; \
             restart ClipCutter and try again"
                .into(),
        ));
    }
    let name = store::free_name(&root, &latest);
    let dir = root.join(&name);
    std::fs::rename(&build, &dir).map_err(io)?;
    drop(tmp);
    let launcher = launcher_in(&dir);
    feed.app(format!("Checking that yt-dlp {latest} starts"));
    let v = match crate::ytdlp_version_within(&launcher, FIRST_RUN_TIMEOUT) {
        Ok(v) if v == latest => v,
        r => {
            let _ = crate::remove_dir_all_retry(&dir);
            return Err(match r {
                Ok(v) => DlError::Ytdlp(format!(
                    "the new yt-dlp says it is version {v}, not {latest}"
                )),
                Err(e) => DlError::Ytdlp(format!("the new yt-dlp does not start: {e}")),
            });
        }
    };

    // The files as installed (after the first run, so anything that run wrote is
    // included); checked before every later run.
    let files = match store::hash_files(&dir) {
        Ok(f) => f,
        Err(e) => {
            let _ = crate::remove_dir_all_retry(&dir);
            return Err(io(e));
        }
    };

    // 5. Switch. The old folder stays until the new one has run again (next start); on
    // macOS running the bundle itself there is no old folder.
    let new = Record {
        schema: 1,
        active: Slot {
            folder: name,
            version: v.clone(),
            origin: Origin::Update,
            bundle_id: None,
            files: Some(files.clone()),
        },
        previous: rec.map(|r| r.active),
        confirmed: false,
    };
    if let Err(e) = new.write(&root) {
        let _ = crate::remove_dir_all_retry(&dir);
        return Err(e);
    }
    crate::process::expect_files(&dir, files);
    store::cleanup(&root, Some(&new));
    feed.app(format!("yt-dlp is now version {v}"));
    Ok(v)
}

/// Read the active launcher after an update (the app swaps its path to this).
pub fn active_launcher(data_dir: &Path) -> Option<std::path::PathBuf> {
    store::active_ytdlp(data_dir).map(|a| a.launcher)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::PathBuf;

    use cc_core::activity::ActivityLine;

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/update-2027.01.05")
    }

    fn test_key() -> PublicKey {
        openpgp::parse_public_key(
            &std::fs::read_to_string(fixtures().join("test-signing-key.asc")).unwrap(),
        )
        .unwrap()
    }

    /// Serves a fixture folder as "the latest release".
    struct Fixture {
        dir: PathBuf,
        latest: String,
        tamper: Option<&'static str>,
        fetched: RefCell<Vec<String>>,
    }

    impl Fixture {
        fn new(set: &str) -> Self {
            Self {
                dir: fixtures().join(set),
                latest: "2027.01.05".into(),
                tamper: None,
                fetched: RefCell::new(vec![]),
            }
        }
    }

    impl ReleaseSource for Fixture {
        fn latest_version(&self) -> Result<String, DlError> {
            Ok(self.latest.clone())
        }
        fn fetch(
            &self,
            tag: &str,
            name: &str,
            max: u64,
            out: &mut dyn Write,
        ) -> Result<u64, DlError> {
            assert_eq!(tag, self.latest);
            self.fetched.borrow_mut().push(name.to_string());
            let mut b = std::fs::read(self.dir.join(name)).map_err(|e| net(e.to_string()))?;
            if self.tamper == Some(name) {
                let i = b.len() / 2;
                b[i] ^= 0x55;
            }
            if b.len() as u64 > max {
                return Err(net("too large"));
            }
            out.write_all(&b).unwrap();
            Ok(b.len() as u64)
        }
    }

    /// The app data folder of a launcher in `<data>/yt-dlp/<version>/`.
    fn data_of(copy: &Path) -> &Path {
        copy.ancestors().nth(3).unwrap()
    }

    /// A store with one active bundle folder whose launcher says `version`.
    fn store(version: &str) -> (tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("yt-dlp");
        let dir = root.join(version);
        std::fs::create_dir_all(dir.join("_internal")).unwrap();
        let l = launcher_in(&dir);
        std::fs::write(&l, format!("#!/bin/sh\necho {version}\n")).unwrap();
        std::fs::set_permissions(&l, std::fs::Permissions::from_mode(0o755)).unwrap();
        Record {
            schema: 1,
            active: Slot {
                folder: version.into(),
                version: version.into(),
                origin: Origin::Bundle,
                bundle_id: Some("sha256:aa".into()),
                files: None,
            },
            previous: None,
            confirmed: true,
        }
        .write(&root)
        .unwrap();
        (d, l)
    }

    fn run(copy: &Path, src: &Fixture) -> (Result<String, DlError>, Vec<String>) {
        let mut lines = Vec::new();
        let r = {
            let mut sink = |l: ActivityLine| lines.push(l.text);
            let mut feed = Feed::unlimited(&mut sink);
            update_with(
                copy,
                data_of(copy),
                src,
                &test_key(),
                &YTDLP_ZIP_LIMITS,
                &mut feed,
            )
        };
        (r, lines)
    }

    fn names(root: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn installs_a_signed_release_and_switches() {
        let (d, copy) = store("2026.12.12");
        let root = d.path().join("yt-dlp");
        let src = Fixture::new("good");
        let (r, lines) = run(&copy, &src);
        assert_eq!(r.unwrap(), "2027.01.05", "{lines:#?}");
        assert_eq!(
            *src.fetched.borrow(),
            [SUMS, SUMS_SIG, release_asset()],
            "signature first, then the zip"
        );
        let rec = Record::read(&root).unwrap();
        assert_eq!(rec.active.folder, "2027.01.05");
        assert_eq!(rec.active.origin, Origin::Update);
        assert_eq!(rec.previous.as_ref().unwrap().folder, "2026.12.12");
        assert!(!rec.confirmed);
        // The old folder stays until the new one has run again; no temp files are left.
        assert_eq!(
            names(&root),
            [".lock", "2026.12.12", "2027.01.05", "active.json"]
        );
        assert_eq!(
            active_launcher(d.path()).unwrap(),
            launcher_in(&root.join("2027.01.05"))
        );
        for want in [
            "Checked the signature",
            "matches its signed SHA-256",
            "yt-dlp is now version 2027.01.05",
        ] {
            assert!(lines.iter().any(|l| l.contains(want)), "{want}: {lines:#?}");
        }
        // Up to date now: nothing is downloaded.
        let new = launcher_in(&root.join("2027.01.05"));
        let src = Fixture::new("good");
        let (r, lines) = run(&new, &src);
        assert_eq!(r.unwrap(), "2027.01.05");
        assert!(src.fetched.borrow().is_empty());
        assert!(lines.iter().any(|l| l.contains("is up to date")));
    }

    /// macOS with no update yet: the app runs the bundled launcher and there is no record.
    /// The update installs a version folder with its file hashes and no previous folder.
    #[test]
    fn updates_from_the_bundle_itself() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        let bundle = d.path().join("res").join(store::BUNDLE_DIR);
        std::fs::create_dir_all(&bundle).unwrap();
        let l = launcher_in(&bundle);
        std::fs::write(&l, "#!/bin/sh\necho 2026.12.12\n").unwrap();
        std::fs::set_permissions(&l, std::fs::Permissions::from_mode(0o755)).unwrap();
        let src = Fixture::new("good");
        let mut lines = Vec::new();
        let r = {
            let mut sink = |l: ActivityLine| lines.push(l.text);
            let mut feed = Feed::unlimited(&mut sink);
            update_with(&l, &data, &src, &test_key(), &YTDLP_ZIP_LIMITS, &mut feed)
        };
        assert_eq!(r.unwrap(), "2027.01.05", "{lines:#?}");
        let root = store::store_root(&data);
        let rec = Record::read(&root).unwrap();
        assert_eq!(rec.active.origin, Origin::Update);
        assert!(rec.previous.is_none());
        let files = rec.active.files.clone().unwrap();
        assert!(files.contains_key(store::launcher_name()), "{files:?}");
        assert_eq!(store::check_files(&root.join("2027.01.05"), &files), Ok(()));
        // A launcher that is neither the bundle nor the record's is refused.
        let other = d.path().join("elsewhere").join("x");
        let (r, _) = {
            let mut lines = Vec::new();
            let mut sink = |l: ActivityLine| lines.push(l.text);
            let mut feed = Feed::unlimited(&mut sink);
            (
                update_with(
                    &other,
                    &data,
                    &src,
                    &test_key(),
                    &YTDLP_ZIP_LIMITS,
                    &mut feed,
                ),
                (),
            )
        };
        assert!(r.is_err());
    }

    fn assert_unchanged(d: &tempfile::TempDir, before: &Record) {
        let root = d.path().join("yt-dlp");
        assert_eq!(&Record::read(&root).unwrap(), before);
        // Only the record, the lock and the old folder.
        let left: Vec<String> = names(&root).into_iter().filter(|n| n != ".lock").collect();
        assert_eq!(left, ["2026.12.12", "active.json"]);
    }

    #[test]
    fn a_tampered_zip_or_sums_changes_nothing() {
        for (what, want) in [
            (release_asset(), "does not match its SHA-256"),
            (SUMS, "not valid"),
            (SUMS_SIG, "signature"),
        ] {
            let (d, copy) = store("2026.12.12");
            let before = Record::read(&d.path().join("yt-dlp")).unwrap();
            let mut src = Fixture::new("good");
            src.tamper = Some(what);
            let (r, _) = run(&copy, &src);
            let e = r.unwrap_err().to_string();
            assert!(e.contains(want), "{what}: {e}");
            assert_unchanged(&d, &before);
            if what != release_asset() {
                assert!(!src.fetched.borrow().contains(&release_asset().to_string()));
            }
        }
    }

    #[test]
    fn another_key_or_a_wrong_version_changes_nothing() {
        let (d, copy) = store("2026.12.12");
        let before = Record::read(&d.path().join("yt-dlp")).unwrap();
        let mut lines = Vec::new();
        let r = {
            let mut sink = |l: ActivityLine| lines.push(l.text);
            let mut feed = Feed::unlimited(&mut sink);
            let real = openpgp::ytdlp_signing_key().unwrap();
            update_with(
                &copy,
                data_of(&copy),
                &Fixture::new("good"),
                &real,
                &YTDLP_ZIP_LIMITS,
                &mut feed,
            )
        };
        assert!(r.unwrap_err().to_string().contains("another key"));
        assert_unchanged(&d, &before);

        let (r, _) = run(&copy, &Fixture::new("wrong-version"));
        let e = r.unwrap_err().to_string();
        assert!(e.contains("says it is version 2026.06.06"), "{e}");
        assert_unchanged(&d, &before);
    }

    /// Swaps the zip on disk after its bytes went through the hash, as a local process
    /// racing the update could.
    struct SwapAfterFetch(Fixture, PathBuf);

    impl ReleaseSource for SwapAfterFetch {
        fn latest_version(&self) -> Result<String, DlError> {
            self.0.latest_version()
        }
        fn fetch(&self, t: &str, n: &str, m: u64, o: &mut dyn Write) -> Result<u64, DlError> {
            let r = self.0.fetch(t, n, m, o)?;
            if n == release_asset() {
                o.flush().unwrap();
                for e in std::fs::read_dir(&self.1).unwrap() {
                    let p = e.unwrap().path();
                    if p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(DOWNLOAD_PREFIX)
                    {
                        // A new file at the same path; the open handle keeps the old one.
                        std::fs::remove_file(&p).unwrap();
                        std::fs::write(&p, b"not the verified zip").unwrap();
                    }
                }
            }
            Ok(r)
        }
    }

    #[test]
    fn the_verified_zip_is_unpacked_even_if_its_path_is_replaced() {
        let (d, copy) = store("2026.12.12");
        let root = d.path().join("yt-dlp");
        let src = SwapAfterFetch(Fixture::new("good"), root.clone());
        let mut lines = Vec::new();
        let r = {
            let mut sink = |l: ActivityLine| lines.push(l.text);
            let mut feed = Feed::unlimited(&mut sink);
            update_with(
                &copy,
                data_of(&copy),
                &src,
                &test_key(),
                &YTDLP_ZIP_LIMITS,
                &mut feed,
            )
        };
        assert_eq!(r.unwrap(), "2027.01.05", "{lines:#?}");
    }

    /// Another window switched the record while this update downloaded.
    struct OtherWindowSwitches(Fixture, PathBuf);

    impl ReleaseSource for OtherWindowSwitches {
        fn latest_version(&self) -> Result<String, DlError> {
            self.0.latest_version()
        }
        fn fetch(&self, t: &str, n: &str, m: u64, o: &mut dyn Write) -> Result<u64, DlError> {
            if n == release_asset() {
                let mut r = Record::read(&self.1).unwrap();
                r.active.folder = "2026.12.20".into();
                r.previous = None;
                std::fs::create_dir_all(self.1.join("2026.12.20")).unwrap();
                r.write(&self.1).unwrap();
            }
            self.0.fetch(t, n, m, o)
        }
    }

    #[test]
    fn a_record_switched_meanwhile_is_not_overwritten() {
        let (d, copy) = store("2026.12.12");
        let root = d.path().join("yt-dlp");
        let src = OtherWindowSwitches(Fixture::new("good"), root.clone());
        let mut lines = Vec::new();
        let r = {
            let mut sink = |l: ActivityLine| lines.push(l.text);
            let mut feed = Feed::unlimited(&mut sink);
            update_with(
                &copy,
                data_of(&copy),
                &src,
                &test_key(),
                &YTDLP_ZIP_LIMITS,
                &mut feed,
            )
        };
        assert!(r
            .unwrap_err()
            .to_string()
            .contains("another ClipCutter window"));
        let rec = Record::read(&root).unwrap();
        assert_eq!(rec.active.folder, "2026.12.20");
        assert!(root.join("2026.12.20").exists() && root.join("2026.12.12").exists());
        assert!(!root.join("2027.01.05").exists());
    }

    #[test]
    fn only_the_app_data_copy_is_updated() {
        let d = tempfile::tempdir().unwrap();
        let l = d.path().join("bundle").join(store::launcher_name());
        let (r, _) = run(&l, &Fixture::new("good"));
        assert!(r.unwrap_err().to_string().contains("app data folder"));
    }

    #[test]
    fn sums_lines() {
        let h = "37490532c844b62736f0625b355ef7af7f9006ffc7a7fcb51a4a0edd07294367";
        let s = format!("{h}  yt-dlp_linux.zip\n{h}  yt-dlp_linux\n");
        assert_eq!(
            sums_entry(&s, "yt-dlp_linux.zip").unwrap()[..2],
            [0x37, 0x49]
        );
        // Binary-mode marker and CRLF.
        let s = format!("{h} *yt-dlp_linux.zip\r\n");
        assert!(sums_entry(&s, "yt-dlp_linux.zip").is_ok());
        // Exactly that name: no prefixes, suffixes or paths.
        let s = format!("{h}  yt-dlp_linux.zip.sig\n{h}  x/yt-dlp_linux.zip\n");
        assert!(sums_entry(&s, "yt-dlp_linux.zip")
            .unwrap_err()
            .to_string()
            .contains("no entry"));
        let s = format!("{h}  yt-dlp_linux.zip\n{h}  yt-dlp_linux.zip\n");
        assert!(sums_entry(&s, "yt-dlp_linux.zip")
            .unwrap_err()
            .to_string()
            .contains("twice"));
        let s = "abc  yt-dlp_linux.zip\n";
        assert!(sums_entry(s, "yt-dlp_linux.zip")
            .unwrap_err()
            .to_string()
            .contains("bad hash"));
        assert!(sums_entry("garbage\n", "yt-dlp_linux.zip").is_err());
        // The real 2026.12.12 file.
        let real = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/release-2026.12.12/SHA2-256SUMS"),
        )
        .unwrap();
        let mac = sums_entry(&real, "yt-dlp_macos.zip").unwrap();
        assert_eq!(mac[..4], [0x29, 0x14, 0x8c, 0xe3]);
        let win = sums_entry(&real, "yt-dlp_win.zip").unwrap();
        assert_eq!(win[..4], [0x83, 0x82, 0x24, 0x68]);
    }

    #[test]
    fn redirects_only_to_github_asset_hosts() {
        assert!(allowed_redirect(
            "https://release-assets.githubusercontent.com/github-production-release-asset/1/2?sp=r&sig=x"
        ));
        assert!(allowed_redirect("https://objects.githubusercontent.com/x"));
        for bad in [
            "http://objects.githubusercontent.com/x",
            "https://evil.example/x",
            "https://objects.githubusercontent.com.evil.example/x",
            "https://github.com/yt-dlp/yt-dlp/releases/download/x",
            "https://user:pw@objects.githubusercontent.com/x",
            "https://objects.githubusercontent.com:8443/x",
            "/relative",
            "",
        ] {
            assert!(!allowed_redirect(bad), "{bad}");
        }
    }

    /// The yt-dlp builds the app bundles (pinned by SHA-256 in scripts/sidecars.lock.json)
    /// are the ones yt-dlp signed: each pinned hash is the hash for that file in the
    /// release's SHA2-256SUMS, whose signature is checked with yt-dlp's key. Bumping
    /// yt-dlp in the lock needs that release's SUMS and .sig in tests/fixtures.
    #[test]
    fn the_bundled_builds_are_the_signed_release() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let lock: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(manifest.join("../../scripts/sidecars.lock.json")).unwrap(),
        )
        .unwrap();
        let yt = &lock["tools"]["yt-dlp"];
        let version = yt["version"].as_str().unwrap();
        let dir = manifest.join(format!("tests/fixtures/release-{version}"));
        let sums = std::fs::read(dir.join(SUMS))
            .unwrap_or_else(|e| panic!("add {SUMS} of yt-dlp {version} to {dir:?}: {e}"));
        let sig = std::fs::read(dir.join(SUMS_SIG)).unwrap();
        openpgp::verify_detached(&openpgp::ytdlp_signing_key().unwrap(), &sums, &sig).unwrap();
        let sums = String::from_utf8(sums).unwrap();
        let arts = yt["artifacts"].as_object().unwrap();
        assert!(!arts.is_empty());
        for (key, a) in arts {
            let url = a["url"].as_str().unwrap();
            let want = format!("{RELEASE_DOWNLOAD_BASE}{version}/");
            let name = url
                .strip_prefix(&want)
                .unwrap_or_else(|| panic!("{key}: {url} is not a {version} release file"));
            let h = sums_entry(&sums, name).unwrap();
            let hex: String = h.iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(a["sha256"].as_str().unwrap(), hex, "{key}: {name}");
        }
    }

    /// The real thing, against github.com (needs the network; run with --ignored).
    #[test]
    #[ignore]
    fn downloads_the_real_2026_12_12_release_files() {
        let mut sums = Vec::new();
        GitHub
            .fetch("2026.12.12", SUMS, MAX_SUMS_BYTES, &mut sums)
            .unwrap();
        let mut sig = Vec::new();
        GitHub
            .fetch("2026.12.12", SUMS_SIG, 16 * 1024, &mut sig)
            .unwrap();
        openpgp::verify_detached(&openpgp::ytdlp_signing_key().unwrap(), &sums, &sig).unwrap();
        // The size cap is enforced.
        let mut out = Vec::new();
        let e = GitHub
            .fetch("2026.12.12", release_asset(), 1000, &mut out)
            .unwrap_err();
        assert!(e.to_string().contains("larger than"), "{e}");
    }

    /// A whole real update to 2026.12.12 from github.com (the latest version is given,
    /// since api.github.com may be unreachable): download, signature, unpack, run.
    #[test]
    #[ignore]
    fn real_update_to_2026_12_12() {
        struct Pinned;
        impl ReleaseSource for Pinned {
            fn latest_version(&self) -> Result<String, DlError> {
                Ok("2026.12.12".into())
            }
            fn fetch(&self, t: &str, n: &str, m: u64, o: &mut dyn Write) -> Result<u64, DlError> {
                GitHub.fetch(t, n, m, o)
            }
        }
        let (d, copy) = store("2026.11.01");
        let mut lines = Vec::new();
        let r = {
            let mut sink = |l: ActivityLine| lines.push(l.text);
            let mut feed = Feed::unlimited(&mut sink);
            let key = openpgp::ytdlp_signing_key().unwrap();
            update_with(
                &copy,
                data_of(&copy),
                &Pinned,
                &key,
                &YTDLP_ZIP_LIMITS,
                &mut feed,
            )
        };
        assert_eq!(r.unwrap(), "2026.12.12", "{lines:#?}");
        eprintln!("{lines:#?}");
        let l = active_launcher(d.path()).unwrap();
        assert_eq!(crate::ytdlp_version(&l).unwrap(), "2026.12.12");
    }
}

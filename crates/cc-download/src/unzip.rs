//! Unpacking a downloaded yt-dlp onedir zip, strictly: the same rules as
//! scripts/fetch-sidecars.mjs (see `unpack`).
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Size limits for one unpack.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ZipLimits {
    /// Largest single file (uncompressed).
    pub max_entry: u64,
    /// All files together (uncompressed).
    pub max_total: u64,
    pub max_entries: usize,
}

/// yt-dlp onedir zips: ~175 entries, ~140 MB unpacked, largest file ~41 MB.
pub(crate) const YTDLP_ZIP_LIMITS: ZipLimits = ZipLimits {
    max_entry: 200 * 1024 * 1024,
    max_total: 600 * 1024 * 1024,
    max_entries: 10_000,
};

const EOCD_SIG: u32 = 0x0605_4b50;
const CEN_SIG: u32 = 0x0201_4b50;
const LOC_SIG: u32 = 0x0403_4b50;
const S_IFMT: u32 = 0o170_000;
const S_IFLNK: u32 = 0o120_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFREG: u32 = 0o100_000;
/// Longest symlink target read from a zip.
const MAX_LINK: u64 = 4096;

#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub name: String,
    system: u8,
    flags: u16,
    method: u16,
    crc: u32,
    csize: u32,
    usize: u32,
    external: u32,
    local: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Dir,
    File,
    Link,
}

#[derive(Debug, Clone)]
pub(crate) struct Planned {
    pub entry: Entry,
    pub parts: Vec<String>,
    pub kind: Kind,
    // read only where file modes exist
    #[cfg_attr(not(unix), allow(dead_code))]
    pub exec: bool,
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// The central directory of the zip in `f`.
pub(crate) fn entries(f: &mut (impl Read + Seek)) -> Result<Vec<Entry>, String> {
    let len = f.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    let tail_len = len.min(22 + 0xffff);
    f.seek(SeekFrom::Start(len - tail_len))
        .map_err(|e| e.to_string())?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail).map_err(|e| e.to_string())?;
    let eocd = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|&i| u32_at(&tail, i) == EOCD_SIG)
        .ok_or("not a zip file")?;
    let count = u16_at(&tail, eocd + 10);
    let cd_size = u32_at(&tail, eocd + 12);
    let cd_off = u32_at(&tail, eocd + 16);
    if count == 0xffff || cd_off == 0xffff_ffff || cd_size == 0xffff_ffff {
        return Err("zip64 archives are not supported".into());
    }
    if u64::from(cd_off) + u64::from(cd_size) > len {
        return Err("corrupt zip central directory".into());
    }
    f.seek(SeekFrom::Start(cd_off.into()))
        .map_err(|e| e.to_string())?;
    let mut cd = vec![0u8; cd_size as usize];
    f.read_exact(&mut cd).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(count.into());
    let mut p = 0usize;
    for _ in 0..count {
        if p + 46 > cd.len() || u32_at(&cd, p) != CEN_SIG {
            return Err("corrupt zip central directory".into());
        }
        let name_len = usize::from(u16_at(&cd, p + 28));
        let extra_len = usize::from(u16_at(&cd, p + 30));
        let comment_len = usize::from(u16_at(&cd, p + 32));
        let end = p + 46 + name_len;
        if end > cd.len() {
            return Err("corrupt zip central directory".into());
        }
        let name = std::str::from_utf8(&cd[p + 46..end])
            .map_err(|_| "a zip entry name is not UTF-8".to_string())?
            .to_string();
        out.push(Entry {
            name,
            system: cd[p + 5],
            flags: u16_at(&cd, p + 8),
            method: u16_at(&cd, p + 10),
            crc: u32_at(&cd, p + 16),
            csize: u32_at(&cd, p + 20),
            usize: u32_at(&cd, p + 24),
            external: u32_at(&cd, p + 38),
            local: u32_at(&cd, p + 42),
        });
        p = end + extra_len + comment_len;
    }
    Ok(out)
}

/// The parts of a zip entry name, or why it could leave the folder: it must be relative,
/// use `/`, and have no empty, `.` or `..` parts, backslashes, colons (drive letters,
/// Windows streams) or control characters.
pub(crate) fn safe_parts(name: &str) -> Result<Vec<String>, String> {
    let bad = |why: &str| Err(format!("unsafe zip entry name {name:?}: {why}"));
    if name.is_empty() || name.len() > 1024 {
        return bad("empty or too long");
    }
    if name.contains(['\\', ':', '\0']) {
        return bad("backslash, NUL or colon");
    }
    if name.starts_with('/') {
        return bad("absolute path");
    }
    let trimmed = name.strip_suffix('/').unwrap_or(name);
    let mut parts = Vec::new();
    for p in trimmed.split('/') {
        if p.is_empty() || p == "." || p == ".." {
            return bad("empty, \".\" or \"..\" part");
        }
        if p.chars().any(char::is_control) {
            return bad("control character");
        }
        parts.push(p.to_string());
    }
    Ok(parts)
}

/// A symlink target that stays inside the folder: relative, without `..`.
pub(crate) fn safe_link_target(t: &str) -> bool {
    !t.is_empty()
        && !t.starts_with('/')
        && !t.contains(['\\', ':', '\0'])
        && t.split('/').all(|p| p != "..")
        && t.split('/').any(|p| !p.is_empty() && p != ".")
}

/// Check every entry and decide what it is, without writing anything.
pub(crate) fn plan(entries: &[Entry], limits: &ZipLimits) -> Result<Vec<Planned>, String> {
    if entries.len() > limits.max_entries {
        return Err(format!(
            "the zip has {} entries (limit {})",
            entries.len(),
            limits.max_entries
        ));
    }
    let mut seen = HashSet::new();
    let mut total = 0u64;
    let mut out = Vec::with_capacity(entries.len());
    for e in entries {
        let parts = safe_parts(&e.name)?;
        if !seen.insert(parts.join("/").to_lowercase()) {
            return Err(format!(
                "the zip has two entries named {:?} (ignoring case)",
                e.name
            ));
        }
        let mode = if e.system == 3 { e.external >> 16 } else { 0 };
        let kind = if e.name.ends_with('/') || mode & S_IFMT == S_IFDIR {
            Kind::Dir
        } else if mode & S_IFMT == S_IFLNK {
            Kind::Link
        } else if mode == 0 || mode & S_IFMT == S_IFREG {
            Kind::File
        } else {
            return Err(format!(
                "zip entry {:?} is not a file, folder or symlink",
                e.name
            ));
        };
        if kind != Kind::Dir {
            let size = u64::from(e.usize);
            if size > limits.max_entry {
                return Err(format!(
                    "zip entry {:?} is {size} bytes, over the {}-byte limit",
                    e.name, limits.max_entry
                ));
            }
            total += size;
            if total > limits.max_total {
                return Err(format!(
                    "the zip unpacks to more than {} bytes",
                    limits.max_total
                ));
            }
        }
        out.push(Planned {
            entry: e.clone(),
            parts,
            kind,
            exec: mode & 0o111 != 0,
        });
    }
    // Nothing may be written through a symlink: no entry below one.
    let links: HashSet<String> = out
        .iter()
        .filter(|x| x.kind == Kind::Link)
        .map(|x| x.parts.join("/").to_lowercase())
        .collect();
    for x in &out {
        for i in 1..x.parts.len() {
            if links.contains(&x.parts[..i].join("/").to_lowercase()) {
                return Err(format!("zip entry {:?} is below a symlink", x.entry.name));
            }
        }
    }
    Ok(out)
}

/// Stream one entry's bytes into `out`, checking size and CRC-32.
fn copy_entry(
    f: &mut (impl Read + Seek),
    e: &Entry,
    max: u64,
    out: &mut dyn Write,
) -> Result<(), String> {
    if e.flags & 1 != 0 {
        return Err(format!("zip entry {:?} is encrypted", e.name));
    }
    if e.csize == 0xffff_ffff || e.usize == 0xffff_ffff || e.local == 0xffff_ffff {
        return Err("zip64 entries are not supported".into());
    }
    if u64::from(e.usize) > max {
        return Err(format!("zip entry {:?} is too large", e.name));
    }
    f.seek(SeekFrom::Start(e.local.into()))
        .map_err(|x| x.to_string())?;
    let mut h = [0u8; 30];
    f.read_exact(&mut h).map_err(|x| x.to_string())?;
    if u32_at(&h, 0) != LOC_SIG {
        return Err("corrupt zip local header".into());
    }
    let skip = i64::from(u16_at(&h, 26)) + i64::from(u16_at(&h, 28));
    f.seek(SeekFrom::Current(skip)).map_err(|x| x.to_string())?;
    let raw = f.take(e.csize.into());
    // One byte past the expected size, so a lying header is caught without reading on.
    let limit = u64::from(e.usize) + 1;
    let mut reader: Box<dyn Read> = match e.method {
        0 => Box::new(raw.take(limit)),
        8 => Box::new(flate2::read::DeflateDecoder::new(raw).take(limit)),
        m => return Err(format!("zip entry {:?}: unsupported method {m}", e.name)),
    };
    let mut crc = crc32fast::Hasher::new();
    let mut n = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let k = reader
            .read(&mut buf)
            .map_err(|x| format!("zip entry {:?}: {x}", e.name))?;
        if k == 0 {
            break;
        }
        n += k as u64;
        crc.update(&buf[..k]);
        out.write_all(&buf[..k]).map_err(|x| x.to_string())?;
    }
    if n != u64::from(e.usize) {
        return Err(format!("zip entry {:?}: size mismatch", e.name));
    }
    if crc.finalize() != e.crc {
        return Err(format!("zip entry {:?}: CRC-32 mismatch", e.name));
    }
    Ok(())
}

/// Unpack the whole zip at `zip` into `dest` (which must not exist yet), checking every
/// entry first (see [`plan`]). `launcher` must be a file at the top and is made
/// executable; `_internal/` must exist. Symlinks are created last, on unix only.
#[cfg(test)]
pub(crate) fn unpack(
    zip: &Path,
    dest: &Path,
    launcher: &str,
    limits: &ZipLimits,
) -> Result<(), String> {
    let f = File::open(zip).map_err(|e| format!("cannot open the zip: {e}"))?;
    unpack_file(f, dest, launcher, limits)
}

/// Unpack the zip in the open file `f` (the handle whose bytes were hashed, so the file checked
/// is the file unpacked even if its path is replaced meanwhile).
pub(crate) fn unpack_file(
    mut f: File,
    dest: &Path,
    launcher: &str,
    limits: &ZipLimits,
) -> Result<(), String> {
    let plan = plan(&entries(&mut f)?, limits)?;
    if !plan
        .iter()
        .any(|x| x.kind == Kind::File && x.parts.len() == 1 && x.parts[0] == launcher)
    {
        return Err(format!("the zip has no {launcher} at its top"));
    }
    if !plan.iter().any(|x| x.parts[0] == "_internal") {
        return Err("the zip has no _internal folder".into());
    }
    std::fs::create_dir(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    let path_of =
        |x: &Planned| -> PathBuf { x.parts.iter().fold(dest.to_path_buf(), |p, s| p.join(s)) };
    for x in &plan {
        let target = path_of(x);
        match x.kind {
            Kind::Dir => std::fs::create_dir_all(&target).map_err(|e| e.to_string())?,
            Kind::Link => {}
            Kind::File => {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    let exec = x.exec || (x.parts.len() == 1 && x.parts[0] == launcher);
                    opts.mode(if exec { 0o755 } else { 0o644 });
                }
                let mut out = opts
                    .open(&target)
                    .map_err(|e| format!("{}: {e}", target.display()))?;
                copy_entry(&mut f, &x.entry, limits.max_entry, &mut out)?;
                out.sync_all().map_err(|e| e.to_string())?;
            }
        }
    }
    // without unix symlinks the first link is an error, so the loop ends there
    #[cfg_attr(not(unix), allow(clippy::never_loop))]
    for x in plan.iter().filter(|x| x.kind == Kind::Link) {
        let mut t = Vec::new();
        copy_entry(&mut f, &x.entry, MAX_LINK, &mut t)?;
        let t = String::from_utf8(t).map_err(|_| "a symlink target is not UTF-8".to_string())?;
        if !safe_link_target(&t) {
            return Err(format!(
                "zip symlink {:?} points outside the folder: {t:?}",
                x.entry.name
            ));
        }
        let at = path_of(x);
        if let Some(parent) = at.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&t, &at).map_err(|e| format!("{}: {e}", at.display()))?;
        #[cfg(not(unix))]
        return Err(format!(
            "zip symlink {:?} is not supported here",
            x.entry.name
        ));
    }
    Ok(())
}

/// Write a zip (stored or deflated entries) for tests: `(name, unix mode, bytes)`.
#[cfg(test)]
pub(crate) fn test_zip(entries: &[(&str, u32, &[u8])], deflate: bool) -> Vec<u8> {
    use flate2::write::DeflateEncoder;
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, mode, data) in entries {
        let crc = crc32fast::hash(data);
        let body = if deflate {
            let mut enc = DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            enc.write_all(data).unwrap();
            enc.finish().unwrap()
        } else {
            data.to_vec()
        };
        let method: u16 = if deflate { 8 } else { 0 };
        let local = out.len() as u32;
        out.extend_from_slice(&LOC_SIG.to_le_bytes());
        out.extend_from_slice(&[20, 0, 0, 0]);
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&body);
        cd.extend_from_slice(&CEN_SIG.to_le_bytes());
        cd.extend_from_slice(&[20, 3, 20, 0, 0, 0]);
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&[0; 4]);
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(body.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&[0; 8]);
        cd.extend_from_slice(&(mode << 16).to_le_bytes());
        cd.extend_from_slice(&local.to_le_bytes());
        cd.extend_from_slice(name.as_bytes());
    }
    let cd_off = out.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&EOCD_SIG.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(cd.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: u32 = 0o100_644;
    const EXE: u32 = 0o100_755;
    const DIR: u32 = 0o040_755;
    const LINK: u32 = 0o120_777;

    fn unpack_bytes(zip: &[u8], limits: &ZipLimits) -> (tempfile::TempDir, Result<(), String>) {
        let d = tempfile::tempdir().unwrap();
        let z = d.path().join("a.zip");
        std::fs::write(&z, zip).unwrap();
        let r = unpack(&z, &d.path().join("out"), "yt-dlp_linux", limits);
        (d, r)
    }

    fn good() -> Vec<(&'static str, u32, &'static [u8])> {
        vec![
            ("yt-dlp_linux", EXE, b"#!/bin/sh\necho 2026.12.12\n"),
            ("_internal/", DIR, b""),
            ("_internal/lib.so", EXE, b"\x7fELF"),
            ("_internal/base_library.zip", FILE, b"PK data"),
        ]
    }

    #[test]
    fn names_that_could_leave_the_folder_are_refused() {
        for bad in [
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a/./b",
            "a//b",
            "C:/x",
            "C:x",
            "a\\..\\x",
            "\\x",
            "a/\u{1}b",
            "",
            "..",
            ".",
        ] {
            assert!(safe_parts(bad).is_err(), "{bad:?} accepted");
        }
        assert_eq!(safe_parts("_internal/a.so").unwrap(), ["_internal", "a.so"]);
        assert_eq!(safe_parts("_internal/").unwrap(), ["_internal"]);
        assert_eq!(safe_parts("a..b/c").unwrap(), ["a..b", "c"]);
    }

    #[test]
    fn link_targets_must_stay_inside() {
        for ok in ["Versions/Current/Python", "3.15", "./x"] {
            assert!(safe_link_target(ok), "{ok:?}");
        }
        for bad in [
            "/usr/lib/x",
            "../x",
            "a/../../x",
            "..",
            "",
            ".",
            "C:\\x",
            "a\\b",
        ] {
            assert!(!safe_link_target(bad), "{bad:?}");
        }
    }

    #[test]
    fn unpacks_a_good_zip_stored_and_deflated() {
        for deflate in [false, true] {
            let (d, r) = unpack_bytes(&test_zip(&good(), deflate), &YTDLP_ZIP_LIMITS);
            r.unwrap();
            let out = d.path().join("out");
            assert_eq!(
                std::fs::read(out.join("_internal/lib.so")).unwrap(),
                b"\x7fELF"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode =
                    |p: &str| std::fs::metadata(out.join(p)).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode("yt-dlp_linux"), 0o755);
                assert_eq!(mode("_internal/lib.so"), 0o755);
                assert_eq!(mode("_internal/base_library.zip"), 0o644);
            }
        }
    }

    #[test]
    fn refuses_traversal_duplicates_and_missing_parts() {
        let mut z = good();
        z.push(("../evil", FILE, b"x"));
        let (d, r) = unpack_bytes(&test_zip(&z, true), &YTDLP_ZIP_LIMITS);
        assert!(r.unwrap_err().contains("unsafe"));
        // Nothing was written: the plan is checked before the folder is created.
        assert!(!d.path().join("out").exists());
        assert!(!d.path().join("evil").exists());

        let mut z = good();
        z.push(("_internal/LIB.so", FILE, b"x"));
        assert!(unpack_bytes(&test_zip(&z, false), &YTDLP_ZIP_LIMITS)
            .1
            .unwrap_err()
            .contains("two entries"));

        let z: Vec<_> = good().into_iter().skip(1).collect();
        assert!(unpack_bytes(&test_zip(&z, false), &YTDLP_ZIP_LIMITS)
            .1
            .unwrap_err()
            .contains("no yt-dlp_linux"));
        let z: Vec<_> = good().into_iter().take(1).collect();
        assert!(unpack_bytes(&test_zip(&z, false), &YTDLP_ZIP_LIMITS)
            .1
            .unwrap_err()
            .contains("_internal"));
    }

    #[test]
    fn refuses_symlinks_out_and_entries_below_links() {
        let mut z = good();
        z.push(("_internal/out", LINK, b"../../etc"));
        assert!(unpack_bytes(&test_zip(&z, false), &YTDLP_ZIP_LIMITS)
            .1
            .unwrap_err()
            .contains("points outside"));
        let mut z = good();
        z.push(("_internal/abs", LINK, b"/etc/passwd"));
        assert!(unpack_bytes(&test_zip(&z, false), &YTDLP_ZIP_LIMITS)
            .1
            .unwrap_err()
            .contains("points outside"));
        let mut z = good();
        z.push(("_internal/fw", LINK, b"lib.so"));
        z.push(("_internal/fw/x", FILE, b"x"));
        assert!(unpack_bytes(&test_zip(&z, false), &YTDLP_ZIP_LIMITS)
            .1
            .unwrap_err()
            .contains("below a symlink"));
        #[cfg(unix)]
        {
            let mut z = good();
            z.push(("_internal/Current", LINK, b"lib.so"));
            let (d, r) = unpack_bytes(&test_zip(&z, false), &YTDLP_ZIP_LIMITS);
            r.unwrap();
            let l = d.path().join("out/_internal/Current");
            assert_eq!(std::fs::read_link(&l).unwrap(), Path::new("lib.so"));
        }
    }

    #[test]
    fn refuses_oversized_and_corrupt_zips() {
        let small = ZipLimits {
            max_entry: 10,
            ..YTDLP_ZIP_LIMITS
        };
        assert!(unpack_bytes(&test_zip(&good(), true), &small)
            .1
            .unwrap_err()
            .contains("limit"));
        let total = ZipLimits {
            max_total: 30,
            ..YTDLP_ZIP_LIMITS
        };
        assert!(unpack_bytes(&test_zip(&good(), true), &total)
            .1
            .unwrap_err()
            .contains("more than"));
        let few = ZipLimits {
            max_entries: 2,
            ..YTDLP_ZIP_LIMITS
        };
        assert!(unpack_bytes(&test_zip(&good(), true), &few)
            .1
            .unwrap_err()
            .contains("entries"));
        // A flipped data byte fails the CRC check.
        let mut z = test_zip(&good(), false);
        let i = z.windows(4).position(|w| w == b"echo").unwrap();
        z[i] = b'E';
        assert!(unpack_bytes(&z, &YTDLP_ZIP_LIMITS)
            .1
            .unwrap_err()
            .contains("CRC"));
        assert!(
            unpack_bytes(b"not a zip at all, really not", &YTDLP_ZIP_LIMITS)
                .1
                .unwrap_err()
                .contains("not a zip")
        );
    }

    /// A header that understates the size is caught (no unbounded write).
    #[test]
    fn a_lying_size_is_caught() {
        let mut z = test_zip(&good(), false);
        // Central directory entry of the first file: uncompressed size at +24.
        let cd = z
            .windows(4)
            .position(|w| w == CEN_SIG.to_le_bytes())
            .unwrap();
        z[cd + 24..cd + 28].copy_from_slice(&3u32.to_le_bytes());
        assert!(unpack_bytes(&z, &YTDLP_ZIP_LIMITS)
            .1
            .unwrap_err()
            .contains("size mismatch"));
    }
}

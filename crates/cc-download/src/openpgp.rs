//! Checking yt-dlp's release signature (`SHA2-256SUMS.sig`, an OpenPGP signature over
//! `SHA2-256SUMS`) against yt-dlp's signing key, which is compiled in.
//!
//! Only what yt-dlp's releases use is supported, and everything else is refused: a v4
//! binary-document signature (type 0x00) made with RSA (2048-8192 bits) over SHA-256 or
//! SHA-512 by the pinned v4 primary key. The OpenPGP packets are parsed here (RFC 4880
//! sections 4.2, 5.2.3, 5.2.4, 5.5.2, 12.2); the RSA PKCS#1 v1.5 check itself is ring's,
//! the same crypto library the TLS connections use.
use base64::Engine;

/// yt-dlp's signing key, `public.key` at the root of the yt-dlp repository (tag
/// 2026.12.12, <https://github.com/yt-dlp/yt-dlp/blob/2026.12.12/public.key>), as the
/// README's "gpg --import" instructions use it. yt-dlp's own updater (yt_dlp/update.py)
/// checks only SHA-256 and embeds no key.
pub(crate) const YTDLP_SIGNING_KEY: &str = include_str!("ytdlp-signing-key.asc");

/// Fingerprint of [`YTDLP_SIGNING_KEY`] ("Simon Sawicki (yt-dlp signing key)"), checked
/// whenever the key is parsed, so an edited key file cannot slip in.
pub(crate) const YTDLP_SIGNING_FINGERPRINT: &str = "AC0CBBE6848D6A873464AF4E57CF65933B5A7581";

/// The largest signature file read.
pub(crate) const MAX_SIGNATURE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct PublicKey {
    n: Vec<u8>,
    e: Vec<u8>,
    fingerprint: [u8; 20],
}

impl PublicKey {
    pub fn fingerprint_hex(&self) -> String {
        hex(&self.fingerprint)
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

fn bad(msg: &str) -> String {
    format!("the yt-dlp release signature could not be checked: {msg}")
}

/// Reads one packet header; returns (tag, body).
fn packet(buf: &[u8]) -> Result<(u8, &[u8], &[u8]), String> {
    let b0 = *buf.first().ok_or_else(|| bad("no packet"))?;
    if b0 & 0x80 == 0 {
        return Err(bad("not an OpenPGP packet"));
    }
    let (tag, len, hdr): (u8, usize, usize) = if b0 & 0x40 != 0 {
        let tag = b0 & 0x3f;
        let l1 = usize::from(*buf.get(1).ok_or_else(|| bad("short packet"))?);
        match l1 {
            0..=191 => (tag, l1, 2),
            192..=223 => {
                let l2 = usize::from(*buf.get(2).ok_or_else(|| bad("short packet"))?);
                (tag, ((l1 - 192) << 8) + l2 + 192, 3)
            }
            255 => {
                let b = buf.get(2..6).ok_or_else(|| bad("short packet"))?;
                (
                    tag,
                    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize,
                    6,
                )
            }
            _ => return Err(bad("partial packet lengths are not supported")),
        }
    } else {
        let tag = (b0 >> 2) & 0x0f;
        match b0 & 3 {
            0 => (
                tag,
                usize::from(*buf.get(1).ok_or_else(|| bad("short packet"))?),
                2,
            ),
            1 => {
                let b = buf.get(1..3).ok_or_else(|| bad("short packet"))?;
                (tag, usize::from(u16::from_be_bytes([b[0], b[1]])), 3)
            }
            2 => {
                let b = buf.get(1..5).ok_or_else(|| bad("short packet"))?;
                (
                    tag,
                    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize,
                    5,
                )
            }
            _ => return Err(bad("indeterminate packet lengths are not supported")),
        }
    };
    let end = hdr
        .checked_add(len)
        .filter(|&e| e <= buf.len())
        .ok_or_else(|| bad("packet runs past the end"))?;
    Ok((tag, &buf[hdr..end], &buf[end..]))
}

/// An MPI: two-byte bit count, then the big-endian bytes. Returns (value without leading
/// zero bytes, rest).
fn mpi(buf: &[u8]) -> Result<(&[u8], &[u8]), String> {
    let b = buf.get(..2).ok_or_else(|| bad("short number"))?;
    let bits = usize::from(u16::from_be_bytes([b[0], b[1]]));
    let len = bits.div_ceil(8);
    let v = buf.get(2..2 + len).ok_or_else(|| bad("short number"))?;
    let start = v.iter().position(|&x| x != 0).unwrap_or(v.len());
    Ok((&v[start..], &buf[2 + len..]))
}

/// Parse an ASCII-armored public key block and return its primary key, which must be a
/// v4 RSA key.
pub(crate) fn parse_public_key(armored: &str) -> Result<PublicKey, String> {
    let mut lines = armored.lines().map(str::trim);
    lines
        .by_ref()
        .find(|l| *l == "-----BEGIN PGP PUBLIC KEY BLOCK-----")
        .ok_or_else(|| bad("no public key block"))?;
    // Armor headers end at the first empty line.
    let mut b64 = String::new();
    let mut in_body = false;
    for l in lines {
        if l.starts_with("-----END PGP PUBLIC KEY BLOCK-----") {
            break;
        }
        if !in_body {
            if l.is_empty() {
                in_body = true;
            } else if !l.contains(": ") {
                // No headers at all: this line is already the body.
                in_body = true;
                b64.push_str(l);
            }
            continue;
        }
        if l.starts_with('=') {
            continue; // CRC-24 line; the fingerprint below is the real check
        }
        b64.push_str(l);
    }
    let bin = base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .map_err(|_| bad("the key is not valid base64"))?;
    let (tag, body, _) = packet(&bin)?;
    if tag != 6 {
        return Err(bad("the key block does not start with a public key"));
    }
    if body.first() != Some(&4) {
        return Err(bad("only v4 keys are supported"));
    }
    if body.get(5) != Some(&1) {
        return Err(bad("only RSA keys are supported"));
    }
    let (n, rest) = mpi(body.get(6..).ok_or_else(|| bad("short key"))?)?;
    let (e, _) = mpi(rest)?;
    // v4 fingerprint: SHA-1 over 0x99, the two-byte body length and the body.
    let blen = u16::try_from(body.len()).map_err(|_| bad("key too long"))?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY);
    ctx.update(&[0x99]);
    ctx.update(&blen.to_be_bytes());
    ctx.update(body);
    let mut fingerprint = [0u8; 20];
    fingerprint.copy_from_slice(ctx.finish().as_ref());
    Ok(PublicKey {
        n: n.to_vec(),
        e: e.to_vec(),
        fingerprint,
    })
}

/// yt-dlp's compiled-in signing key, with its fingerprint checked.
pub(crate) fn ytdlp_signing_key() -> Result<PublicKey, String> {
    let k = parse_public_key(YTDLP_SIGNING_KEY)?;
    if k.fingerprint_hex() != YTDLP_SIGNING_FINGERPRINT {
        return Err(bad("the built-in yt-dlp key has the wrong fingerprint"));
    }
    Ok(k)
}

/// Check that `sig` (a binary OpenPGP signature packet) is `key`'s signature over `data`.
pub(crate) fn verify_detached(key: &PublicKey, data: &[u8], sig: &[u8]) -> Result<(), String> {
    if sig.len() > MAX_SIGNATURE_BYTES {
        return Err(bad("the signature file is too large"));
    }
    let (tag, body, rest) = packet(sig)?;
    if tag != 2 {
        return Err(bad("the file is not a signature"));
    }
    if !rest.is_empty() {
        return Err(bad("the file holds more than one packet"));
    }
    let head = body.get(..6).ok_or_else(|| bad("short signature"))?;
    let (version, sig_type, pk_algo, hash_algo) = (head[0], head[1], head[2], head[3]);
    if version != 4 {
        return Err(bad("only v4 signatures are supported"));
    }
    if sig_type != 0x00 {
        return Err(bad("not a signature over a binary file"));
    }
    if pk_algo != 1 {
        return Err(bad("not an RSA signature"));
    }
    let params: &ring::signature::RsaParameters = match hash_algo {
        8 => &ring::signature::RSA_PKCS1_2048_8192_SHA256,
        10 => &ring::signature::RSA_PKCS1_2048_8192_SHA512,
        _ => return Err(bad("unsupported hash algorithm")),
    };
    let hashed_len = usize::from(u16::from_be_bytes([head[4], head[5]]));
    let hashed_end = 6 + hashed_len;
    let hashed = body
        .get(6..hashed_end)
        .ok_or_else(|| bad("short signature"))?;
    let ul = body
        .get(hashed_end..hashed_end + 2)
        .ok_or_else(|| bad("short signature"))?;
    let unhashed_end = hashed_end + 2 + usize::from(u16::from_be_bytes([ul[0], ul[1]]));
    let unhashed = body
        .get(hashed_end + 2..unhashed_end)
        .ok_or_else(|| bad("short signature"))?;
    let after = body
        .get(unhashed_end..)
        .ok_or_else(|| bad("short signature"))?;
    let (s, _) = mpi(after.get(2..).ok_or_else(|| bad("short signature"))?)?;

    // Who made it, if the signature says: it must be the pinned key.
    let mut issuer_seen = false;
    for (area, is_hashed) in [(hashed, true), (unhashed, false)] {
        for (typ, critical, data) in subpackets(area)? {
            match typ {
                // Issuer fingerprint: version 4, then the 20-byte fingerprint.
                33 => {
                    if data.len() != 21 || data[0] != 4 || data[1..] != key.fingerprint {
                        return Err(bad("made by another key"));
                    }
                    issuer_seen = true;
                }
                // Issuer key ID: the fingerprint's last 8 bytes.
                16 => {
                    if data != &key.fingerprint[12..] {
                        return Err(bad("made by another key"));
                    }
                    issuer_seen = true;
                }
                // Creation time; nothing to check for a detached signature.
                2 => {}
                _ if critical && is_hashed => {
                    return Err(bad(&format!("unknown critical subpacket {typ}")))
                }
                _ => {}
            }
        }
    }
    if !issuer_seen {
        return Err(bad("the signature does not say which key made it"));
    }

    // The signed bytes (RFC 4880 5.2.4): data, then the signature's version through its
    // hashed subpackets, then 0x04 0xFF and that part's length as four bytes.
    let trailer = &body[..hashed_end];
    let mut msg = Vec::with_capacity(data.len() + trailer.len() + 6);
    msg.extend_from_slice(data);
    msg.extend_from_slice(trailer);
    msg.extend_from_slice(&[0x04, 0xff]);
    msg.extend_from_slice(&(trailer.len() as u32).to_be_bytes());
    // ring wants the signature as long as the modulus.
    if s.len() > key.n.len() {
        return Err(bad("the signature is longer than the key"));
    }
    let mut padded = vec![0u8; key.n.len() - s.len()];
    padded.extend_from_slice(s);
    ring::signature::RsaPublicKeyComponents {
        n: &key.n,
        e: &key.e,
    }
    .verify(params, &msg, &padded)
    .map_err(|_| "the yt-dlp release signature is not valid (SHA2-256SUMS.sig does not match SHA2-256SUMS and yt-dlp's key)".to_string())
}

/// One signature subpacket: (type, critical, data).
type Subpacket<'a> = (u8, bool, &'a [u8]);

/// Signature subpackets.
fn subpackets(mut area: &[u8]) -> Result<Vec<Subpacket<'_>>, String> {
    let mut out = Vec::new();
    while !area.is_empty() {
        let l1 = usize::from(area[0]);
        let (len, hdr) = match l1 {
            0..=191 => (l1, 1),
            192..=254 => {
                let l2 = usize::from(*area.get(1).ok_or_else(|| bad("short subpacket"))?);
                (((l1 - 192) << 8) + l2 + 192, 2)
            }
            _ => {
                let b = area.get(1..5).ok_or_else(|| bad("short subpacket"))?;
                (u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize, 5)
            }
        };
        if len == 0 {
            return Err(bad("empty subpacket"));
        }
        let sp = area
            .get(hdr..hdr + len)
            .ok_or_else(|| bad("short subpacket"))?;
        out.push((sp[0] & 0x7f, sp[0] & 0x80 != 0, &sp[1..]));
        area = &area[hdr + len..];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/release-2026.12.12")
                .join(name),
        )
        .unwrap()
    }

    #[test]
    fn built_in_key_has_the_pinned_fingerprint() {
        let k = ytdlp_signing_key().unwrap();
        assert_eq!(k.fingerprint_hex(), YTDLP_SIGNING_FINGERPRINT);
        assert_eq!(k.n.len(), 512, "RSA-4096");
        // The armor parser does not depend on line endings.
        let crlf = YTDLP_SIGNING_KEY.replace('\n', "\r\n");
        assert_eq!(parse_public_key(&crlf).unwrap().fingerprint, k.fingerprint);
    }

    #[test]
    fn real_release_signature_passes() {
        let k = ytdlp_signing_key().unwrap();
        verify_detached(&k, &fixture("SHA2-256SUMS"), &fixture("SHA2-256SUMS.sig")).unwrap();
    }

    #[test]
    fn tampered_sums_or_signature_fail() {
        let k = ytdlp_signing_key().unwrap();
        let sums = fixture("SHA2-256SUMS");
        let sig = fixture("SHA2-256SUMS.sig");
        // One hash digit changed.
        let mut t = sums.clone();
        let i = t.iter().position(|&b| b == b'a').unwrap();
        t[i] = b'b';
        let e = verify_detached(&k, &t, &sig).unwrap_err();
        assert!(e.contains("not valid"), "{e}");
        // A line added.
        let mut t = sums.clone();
        t.extend_from_slice(
            b"0000000000000000000000000000000000000000000000000000000000000000  evil\n",
        );
        assert!(verify_detached(&k, &t, &sig).is_err());
        // The last byte of the RSA value flipped.
        let mut s = sig.clone();
        *s.last_mut().unwrap() ^= 1;
        assert!(verify_detached(&k, &sums, &s)
            .unwrap_err()
            .contains("not valid"));
        // A hashed byte flipped (the creation time).
        let mut s = sig.clone();
        let ct = s.windows(2).position(|w| w == [5, 2]).unwrap(); // len 5, type 2
        s[ct + 5] ^= 1;
        assert!(verify_detached(&k, &sums, &s).is_err());
        // Truncated, empty, garbage.
        assert!(verify_detached(&k, &sums, &sig[..sig.len() - 10]).is_err());
        assert!(verify_detached(&k, &sums, b"").is_err());
        assert!(verify_detached(&k, &sums, b"-----BEGIN PGP SIGNATURE-----").is_err());
    }

    #[test]
    fn another_key_is_refused() {
        let mut k = ytdlp_signing_key().unwrap();
        k.fingerprint[19] ^= 1;
        let e = verify_detached(&k, &fixture("SHA2-256SUMS"), &fixture("SHA2-256SUMS.sig"))
            .unwrap_err();
        assert!(e.contains("another key"), "{e}");
        assert!(parse_public_key("not a key").is_err());
    }
}

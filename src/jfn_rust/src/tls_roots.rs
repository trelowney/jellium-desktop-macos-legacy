//! Certificate authorities for mpv's HTTPS connections.
//!
//! ffmpeg talks TLS through OpenSSL, which cannot read the macOS keychain and
//! has no CA file of its own on a user's Mac, so every HTTPS stream failed with
//! "certificate verify failed". mpv is pointed at a PEM file instead: the
//! roots macOS trusts (system, admin and user trust settings, so a CA the user
//! added in Keychain Access works too), written to the cache directory. Until
//! that file is ready, and if reading the keychain fails, macOS's own bundle of
//! public roots at `/etc/ssl/cert.pem` is used.

use std::path::Path;
use std::sync::{Arc, Weak};

use base64::Engine;
use jfn_mpv::Handle;

const SYSTEM_BUNDLE: &str = "/etc/ssl/cert.pem";
const OPTION: &str = "tls-ca-file";

/// Everything runs on a side thread: reading an mpv property can block while
/// mpv's VO still waits for the main thread at startup. The thread holds mpv
/// only for the moment of each call, so it never delays quitting.
pub fn install(mpv: &Arc<Handle>, directories: jfn_paths::Directories) {
    let mpv = Arc::downgrade(mpv);
    let spawned = std::thread::Builder::new()
        .name("tls-roots".into())
        .spawn(move || {
            if let Err(error) = run(&mpv, &directories) {
                tracing::warn!(target: "Main", "TLS roots: {error}");
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(target: "Main", "TLS roots: {error}");
    }
}

fn run(
    mpv: &Weak<Handle>,
    directories: &jfn_paths::Directories,
) -> Result<(), Box<dyn std::error::Error>> {
    // A tls-ca-file set in the user's mpv.conf wins.
    match current(mpv)? {
        None => return Ok(()),
        Some(path) if path.is_empty() => {}
        Some(_) => {
            tracing::info!(target: "Main", "TLS roots: keeping {OPTION} from mpv.conf");
            return Ok(());
        }
    }
    if Path::new(SYSTEM_BUNDLE).is_file() {
        set(mpv, SYSTEM_BUNDLE)?;
    }
    let started = std::time::Instant::now();
    let result = rustls_native_certs::load_native_certs();
    for error in &result.errors {
        tracing::warn!(target: "Main", "TLS roots: {error}");
    }
    if result.certs.is_empty() {
        return Err(format!("keychain gave no roots, using {SYSTEM_BUNDLE}").into());
    }
    let path = directories.cache_dir()?.join("tls-roots.pem");
    jfn_paths::write_atomic(&path, to_pem(&result.certs).as_bytes())?;
    set(mpv, &path.to_string_lossy())?;
    tracing::info!(
        target: "Main",
        "TLS roots: {} from the keychain in {} ms",
        result.certs.len(),
        started.elapsed().as_millis()
    );
    Ok(())
}

fn to_pem<C: AsRef<[u8]>>(certs: &[C]) -> String {
    let mut pem = String::new();
    for cert in certs {
        let b64 = base64::engine::general_purpose::STANDARD.encode(cert.as_ref());
        pem.push_str("-----BEGIN CERTIFICATE-----\n");
        for line in b64.as_bytes().chunks(64) {
            // base64 output is ASCII, so every chunk is valid UTF-8.
            pem.push_str(std::str::from_utf8(line).unwrap_or_default());
            pem.push('\n');
        }
        pem.push_str("-----END CERTIFICATE-----\n");
    }
    pem
}

/// `Ok(None)` when the app is already quitting.
fn current(mpv: &Weak<Handle>) -> Result<Option<String>, jfn_mpv::ReadError> {
    mpv.upgrade()
        .map(|mpv| mpv.get_property_string(OPTION))
        .transpose()
}

fn set(mpv: &Weak<Handle>, path: &str) -> jfn_mpv::Result<()> {
    mpv.upgrade().map_or(Ok(()), |mpv| {
        mpv.set_property_string_async(jfn_mpv::FIRE_AND_FORGET_REPLY, OPTION, path)
    })
}

#[cfg(test)]
mod tests {
    use super::to_pem;

    #[test]
    fn pem_wraps_at_64_columns() {
        let pem = to_pem(&[vec![0u8; 60]]);
        let lines: Vec<&str> = pem.lines().collect();
        assert_eq!(lines.first(), Some(&"-----BEGIN CERTIFICATE-----"));
        assert_eq!(lines.last(), Some(&"-----END CERTIFICATE-----"));
        assert_eq!(lines[1].len(), 64);
        assert_eq!(lines[2].len(), 16);
    }
}

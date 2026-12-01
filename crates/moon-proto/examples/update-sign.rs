//! Release signing for the updater (see `moon_proto::update`).
//!
//!   update-sign keygen <secret-key-file>            new key (file is created owner-only)
//!   update-sign manifest <secret-key-file> <version> <dir>
//!       writes <dir>/latest.json (the release's files for this version) and signs it.

use std::collections::BTreeMap;
use std::path::Path;

use moon_proto::update::{self, File, Manifest};
use sha2::{Digest, Sha256};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["keygen", path] => keygen(Path::new(path)),
        ["manifest", key, version, dir] => manifest(Path::new(key), version, Path::new(dir)),
        _ => Err("usage: update-sign keygen <key-file> | manifest <key-file> <version> <dir>".into()),
    };
    if let Err(e) = r {
        eprintln!("update-sign: {e}");
        std::process::exit(1);
    }
}

fn keygen(path: &Path) -> Result<(), String> {
    if path.exists() {
        return Err(format!("{} exists already: keep it, it signs every release", path.display()));
    }
    let (secret, public) = update::generate_key();
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    use std::io::Write;
    o.open(path).and_then(|mut f| f.write_all(secret.as_bytes())).map_err(|e| e.to_string())?;
    println!("{public}");
    Ok(())
}

/// Platform of a release file, from its name.
fn platform(name: &str, version: &str) -> Option<&'static str> {
    let v = version;
    [
        (format!("2moon-v{v}-macos-arm64.dmg"), "macos-arm64"),
        (format!("2moon-v{v}-windows-x86_64-setup.exe"), "windows-x86_64"),
        (format!("2moon-v{v}-linux-x86_64.tar.gz"), "linux-x86_64"),
        (format!("2moon-v{v}-linux-aarch64.tar.gz"), "linux-aarch64"),
    ]
    .into_iter()
    .find(|(n, _)| n == name)
    .map(|(_, p)| p)
}

fn manifest(key: &Path, version: &str, dir: &Path) -> Result<(), String> {
    update::parse_version(version).ok_or("version: X.Y.Z")?;
    let secret = std::fs::read_to_string(key).map_err(|e| format!("{}: {e}", key.display()))?;
    if update::public_of(&secret).map_err(|e| e.to_string())? != update::RELEASE_PUBLIC_KEY {
        return Err("this key does not match the public key built into 2moon".into());
    }
    let mut files = BTreeMap::new();
    for e in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let e = e.map_err(|e| e.to_string())?;
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some(p) = platform(&name, version) {
            let data = std::fs::read(e.path()).map_err(|e| e.to_string())?;
            files.insert(p.to_string(), File { name, size: data.len() as u64, sha256: hex::encode(Sha256::digest(&data)) });
        }
    }
    let m = Manifest { version: version.into(), notes_url: format!("https://github.com/RM4Y/2moon/releases/tag/v{version}"), files };
    let json = serde_json::to_vec_pretty(&m).map_err(|e| e.to_string())?;
    let sig = update::sign(&json, &secret).map_err(|e| e.to_string())?;
    // Check what we publish with the app's own code.
    update::verify_manifest(&json, &sig, update::RELEASE_PUBLIC_KEY).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("latest.json"), &json).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("latest.json.sig"), &sig).map_err(|e| e.to_string())?;
    println!("latest.json: {} ({} files) signed", version, m.files.len());
    Ok(())
}

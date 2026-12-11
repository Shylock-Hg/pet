//! Fetch the GPT animation packs that are kept in the Forgejo generic package
//! registry instead of the git repository.
//!
//! Set `PET_ANIMATIONS_DIR` to a directory containing the `*.petpack` files to
//! use a local copy (for example after running
//! `scripts/import_gpt_animations.py`).  Set `PET_ANIMATIONS_URL` to override
//! the registry package URL.  When neither a local copy nor the download is
//! available, empty placeholders are written so the crate still compiles and
//! the renderer falls back to its procedural artwork.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const FILES: [&str; 10] = [
    "idle.petpack",
    "sleep.petpack",
    "feed.petpack",
    "play.petpack",
    "cuddle.petpack",
    "dance.petpack",
    "clean.petpack",
    "wake.petpack",
    "grumpy.petpack",
    "alert.petpack",
];
const REGISTRY_BASES: [&str; 2] = [
    "https://forgejo.shylockhg.me/api/packages/shylock/generic/pet-gpt-animations/gpt-1",
    // Temporary mirror published by the bot account until the package is
    // uploaded under the repository owner.
    "https://forgejo.shylockhg.me/api/packages/shylock-bot/generic/pet-gpt-animations/gpt-1",
];
const MAGIC: &[u8] = b"GPTPK001";

fn main() {
    println!("cargo:rerun-if-env-changed=PET_ANIMATIONS_DIR");
    println!("cargo:rerun-if-env-changed=PET_ANIMATIONS_URL");
    println!("cargo:rerun-if-changed=assets/gpt");

    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("out dir")).join("gpt");
    fs::create_dir_all(&out_dir).expect("create animation output directory");

    let local_dir = env::var_os("PET_ANIMATIONS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("assets/gpt"));
    let bases = match env::var("PET_ANIMATIONS_URL") {
        Ok(base) => vec![base],
        Err(_) => REGISTRY_BASES
            .iter()
            .map(|base| (*base).to_owned())
            .collect(),
    };

    for file in FILES {
        let destination = out_dir.join(file);
        let source = local_dir.join(file);
        if copy_if_valid(&source, &destination) {
            continue;
        }
        if is_valid(&destination) {
            continue;
        }
        let mut fetched = false;
        for base in &bases {
            let url = format!("{}/{file}", base.trim_end_matches('/'));
            if download(&url, &destination) {
                fetched = true;
                break;
            }
            println!("cargo:warning=could not fetch {file} from {url}");
        }
        if !fetched {
            println!(
                "cargo:warning=no animation pack available for {file}; pet will use fallback artwork"
            );
            fs::write(&destination, []).expect("write empty animation placeholder");
        }
    }
}

fn is_valid(path: &Path) -> bool {
    fs::read(path)
        .map(|bytes| bytes.starts_with(MAGIC))
        .unwrap_or(false)
}

fn copy_if_valid(source: &Path, destination: &Path) -> bool {
    if !is_valid(source) {
        return false;
    }
    match fs::copy(source, destination) {
        Ok(_) => true,
        Err(error) => {
            println!("cargo:warning=could not copy {}: {error}", source.display());
            false
        }
    }
}

fn download(url: &str, destination: &Path) -> bool {
    let temporary = destination.with_extension("download");
    let _ = fs::remove_file(&temporary);
    let status = Command::new("curl")
        .args([
            "-fsSL",
            "--retry",
            "2",
            "--connect-timeout",
            "15",
            "--max-time",
            "120",
            "-o",
        ])
        .arg(&temporary)
        .arg(url)
        .status();
    let downloaded = matches!(status, Ok(status) if status.success()) && is_valid(&temporary);
    if downloaded {
        fs::rename(&temporary, destination).is_ok()
    } else {
        let _ = fs::remove_file(&temporary);
        false
    }
}

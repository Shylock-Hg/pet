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
const REGISTRY_BASE: &str =
    "https://forgejo.shylockhg.me/api/packages/shylock/generic/pet-gpt-animations/gpt-2";
// GPTPK001 packs were generated with the spritesheet axes swapped.
const MAGIC: &[u8] = b"GPTPK002";

fn main() {
    println!("cargo:rerun-if-env-changed=PET_ANIMATIONS_DIR");
    println!("cargo:rerun-if-env-changed=PET_ANIMATIONS_URL");

    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("out dir")).join("gpt");
    fs::create_dir_all(&out_dir).expect("create animation output directory");

    let local_dir = env::var_os("PET_ANIMATIONS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("assets/gpt"));
    println!("cargo:rerun-if-changed={}", local_dir.display());
    let base = env::var("PET_ANIMATIONS_URL").unwrap_or_else(|_| REGISTRY_BASE.to_owned());

    for file in FILES {
        let destination = out_dir.join(file);
        let source = local_dir.join(file);
        if copy_if_valid(&source, &destination) {
            continue;
        }
        if is_valid(&destination) {
            continue;
        }
        let url = format!("{}/{file}", base.trim_end_matches('/'));
        if !download(&url, &destination) {
            println!(
                "cargo:warning=could not fetch {file} from {url}; pet will use fallback artwork"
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

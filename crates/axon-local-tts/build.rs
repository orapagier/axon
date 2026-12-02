//! Embeds a voice model into the binary so the same executable runs with no
//! model directory installed (the standalone laptop build). Point
//! `AXON_TTS_VOICE_TAR` at an uncompressed tar of the model directory
//! (`tar -C <model-dir> -cf voice.tar .`) and rebuild; without it the binary
//! is built slim and needs `--model-dir` (the server worker build).
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=AXON_TTS_VOICE_TAR");
    let tar = std::env::var("AXON_TTS_VOICE_TAR")
        .map(PathBuf::from)
        .ok()
        .map(|p| {
            if p.is_absolute() {
                p
            } else {
                PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join(p)
            }
        })
        // Default: an `assets/voice.tar` next to the crate, if someone prefers
        // dropping the file there instead of setting the env var.
        .or_else(|| {
            let p = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
                .join("assets/voice.tar");
            p.is_file().then_some(p)
        })
        .filter(|p| p.is_file() && std::fs::metadata(p).map(|m| m.len() > 512).unwrap_or(false));
    match tar {
        Some(p) => {
            println!("cargo:rustc-cfg=embedded_voice");
            println!("cargo:rustc-env=AXON_TTS_EMBED_TAR={}", p.display());
            println!("cargo:rerun-if-changed={}", p.display());
        }
        None => {
            // Keep the cfg name known to the compiler so the disabled
            // code path still type-checks without unexpected-cfg warnings.
            println!("cargo:rustc-check-cfg=cfg(embedded_voice)");
        }
    }
    // Always known, so `cfg(embedded_voice)` in src never warns either way.
    println!("cargo:rustc-check-cfg=cfg(embedded_voice)");
}

//! Built-in skin assets embedded in the binary.
//!
//! CSS `url()` references and Pango font paths need real files, so the
//! embedded assets are staged into a content-addressed cache directory at
//! startup. That keeps the AppImage a single file while letting skins use
//! relative paths exactly as they would on disk.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};

/// Bump when the staging layout changes.
const ASSET_VERSION: &str = "1";

pub const BASE_CSS: &[u8] = include_bytes!("../assets/base.css");

struct BuiltinSkin {
    id: &'static str,
    files: &'static [(&'static str, &'static [u8])],
}

const BUILTIN_SKINS: &[BuiltinSkin] = &[
    BuiltinSkin {
        id: "deco",
        files: &[
            (
                "skin.toml",
                include_bytes!("../assets/skins/deco/skin.toml"),
            ),
            (
                "style.css",
                include_bytes!("../assets/skins/deco/style.css"),
            ),
            (
                "ui/frame-dark.png",
                include_bytes!("../assets/skins/deco/ui/frame-dark.png"),
            ),
            (
                "ui/frame-light.png",
                include_bytes!("../assets/skins/deco/ui/frame-light.png"),
            ),
            (
                "ui/grain.png",
                include_bytes!("../assets/skins/deco/ui/grain.png"),
            ),
            (
                "ui/sigil.png",
                include_bytes!("../assets/skins/deco/ui/sigil.png"),
            ),
            (
                "ui/sigil-light.png",
                include_bytes!("../assets/skins/deco/ui/sigil-light.png"),
            ),
            (
                "fonts/PlayfairDisplay.ttf",
                include_bytes!("../assets/skins/deco/fonts/PlayfairDisplay.ttf"),
            ),
            (
                "fonts/JosefinSans.ttf",
                include_bytes!("../assets/skins/deco/fonts/JosefinSans.ttf"),
            ),
            (
                "fonts/OFL-PlayfairDisplay.txt",
                include_bytes!("../assets/skins/deco/fonts/OFL-PlayfairDisplay.txt"),
            ),
            (
                "fonts/OFL-JosefinSans.txt",
                include_bytes!("../assets/skins/deco/fonts/OFL-JosefinSans.txt"),
            ),
        ],
    },
    BuiltinSkin {
        id: "glass",
        files: &[
            (
                "skin.toml",
                include_bytes!("../assets/skins/glass/skin.toml"),
            ),
            (
                "style.css",
                include_bytes!("../assets/skins/glass/style.css"),
            ),
        ],
    },
];

/// Filenames of the bundled skins, in display order.
pub fn builtin_ids() -> Vec<&'static str> {
    BUILTIN_SKINS.iter().map(|skin| skin.id).collect()
}

fn cache_root() -> Result<PathBuf> {
    let dirs = directories::ProjectDirs::from("dev", "grayson", "jellygala")
        .ok_or_else(|| anyhow!("could not determine the cache directory"))?;
    Ok(dirs.cache_dir().to_path_buf())
}

fn content_hash() -> u64 {
    let mut hasher = DefaultHasher::new();
    ASSET_VERSION.hash(&mut hasher);
    BASE_CSS.hash(&mut hasher);
    for skin in BUILTIN_SKINS {
        skin.id.hash(&mut hasher);
        for (path, bytes) in skin.files {
            path.hash(&mut hasher);
            bytes.hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// Stages the embedded stylesheets, fonts, and images and returns the root
/// directory containing `base.css` and `skins/<id>/`.
pub fn prepare() -> Result<PathBuf> {
    let root = cache_root()?
        .join("jellygala")
        .join(format!("ui-{:016x}", content_hash()));

    if root.join(".ready").exists() {
        return Ok(root);
    }

    let parent = root
        .parent()
        .ok_or_else(|| anyhow!("asset cache path has no parent"))?;
    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;

    let staging = root.with_extension(format!("tmp-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).with_context(|| format!("creating {}", staging.display()))?;

    fs::write(staging.join("base.css"), BASE_CSS).context("writing base.css")?;
    for skin in BUILTIN_SKINS {
        let skin_dir = staging.join("skins").join(skin.id);
        fs::create_dir_all(&skin_dir)
            .with_context(|| format!("creating {}", skin_dir.display()))?;
        for (relative, bytes) in skin.files {
            let path = skin_dir.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&path, bytes).with_context(|| format!("writing {}", path.display()))?;
        }
    }
    fs::write(staging.join(".ready"), b"1").context("writing asset marker")?;

    match fs::rename(&staging, &root) {
        Ok(()) => Ok(root),
        Err(_) if root.join(".ready").exists() => {
            // Another process won the race; use its copy.
            let _ = fs::remove_dir_all(&staging);
            Ok(root)
        }
        Err(err) => {
            let _ = fs::remove_dir_all(&staging);
            Err(err).with_context(|| format!("publishing assets to {}", root.display()))
        }
    }
}

pub fn base_css_path(root: &Path) -> PathBuf {
    root.join("base.css")
}

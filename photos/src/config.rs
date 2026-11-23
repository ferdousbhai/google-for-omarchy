//! Where things live, and the two preferences. The same shape as iCloud
//! Photos' (`library_dir`, `download`), so the two read alike.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const APP: &str = "google-photos";

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(fallback))
}

/// The XDG Pictures directory as `user-dirs.dirs` names it; `~/Pictures`
/// without one. iCloud Photos finds its library folder the same way, which
/// is what puts both tools' downloads in the same folders.
pub fn pictures() -> PathBuf {
    let file = xdg("XDG_CONFIG_HOME", ".config").join("user-dirs.dirs");
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                let value = line.trim().strip_prefix("XDG_PICTURES_DIR=")?.trim().trim_matches('"');
                match value.strip_prefix("$HOME") {
                    Some(rest) => Some(home().join(rest.trim_start_matches('/'))),
                    None => Some(PathBuf::from(value)).filter(|p| p.is_absolute()),
                }
            })
        })
        .filter(|p| *p != home())
        .unwrap_or_else(|| home().join("Pictures"))
}

#[derive(Debug, Clone)]
pub struct Dirs {
    /// `~/.local/share/google-photos` (catalog.db, lock).
    pub data: PathBuf,
    /// `~/.config/google-photos` (settings.json).
    pub config: PathBuf,
}

impl Dirs {
    pub fn from_env() -> Dirs {
        Dirs {
            data: icloud_app::store::data_dir(APP).unwrap_or_else(|| home().join(".local/share").join(APP)),
            config: xdg("XDG_CONFIG_HOME", ".config").join(APP),
        }
    }

    /// Everything under one directory: `--data-dir` (data/ and config/
    /// beneath it, and library/ unless a folder is named).
    pub fn under(root: &Path) -> Dirs {
        Dirs {
            data: root.join("data"),
            config: root.join("config"),
        }
    }

    pub fn catalog(&self) -> PathBuf {
        self.data.join("catalog.db")
    }

    pub fn settings(&self) -> PathBuf {
        self.config.join("settings.json")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum DownloadMode {
    /// Originals download when `download` names them.
    #[default]
    OnDemand,
    /// Every original not in the folder downloads after each sync.
    All,
}

impl DownloadMode {
    pub fn name(self) -> &'static str {
        match self {
            DownloadMode::OnDemand => "on_demand",
            DownloadMode::All => "all",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub library_dir: PathBuf,
    #[serde(default)]
    pub download: DownloadMode,
}

impl Settings {
    /// The saved settings; `default_library` and on-demand downloads when
    /// nothing was saved. A settings file that does not read is an error.
    pub fn load(dirs: &Dirs, default_library: PathBuf) -> std::io::Result<Settings> {
        Ok(icloud_app::store::read_json(&dirs.settings())?.unwrap_or(Settings {
            library_dir: default_library,
            download: DownloadMode::OnDemand,
        }))
    }

    pub fn save(&self, dirs: &Dirs) -> std::io::Result<()> {
        icloud_app::store::write_atomic(
            &dirs.settings(),
            &serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?,
        )
    }
}

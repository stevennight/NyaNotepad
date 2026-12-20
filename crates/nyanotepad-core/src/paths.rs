use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct BootstrapConfig {
    custom_data_dir: Option<PathBuf>,
}

/// Resolved data directory paths following the 4-tier priority:
/// 1. Explicit override / `NYANOTEPAD_DATA_DIR`
/// 2. Portable mode (`<exe_dir>/portable.flag` or `<exe_dir>/data/`)
/// 3. Custom data dir from `bootstrap.toml` (e.g. moving WAL/checkpoints off C:)
/// 4. OS standard application data directory
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataPaths {
    pub root: PathBuf,
    pub is_portable: bool,
}

impl DataPaths {
    pub fn resolve(cli_override: Option<&Path>, exe_dir: Option<&Path>) -> Self {
        if let Some(dir) = cli_override {
            return Self {
                root: dir.to_path_buf(),
                is_portable: false,
            };
        }

        if let Ok(env_dir) = std::env::var("NYANOTEPAD_DATA_DIR") {
            let trimmed = env_dir.trim();
            if !trimmed.is_empty() {
                return Self {
                    root: PathBuf::from(trimmed),
                    is_portable: false,
                };
            }
        }

        let resolved_exe_dir = exe_dir.map(Path::to_path_buf).or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
        });

        if let Some(dir) = resolved_exe_dir {
            let flag = dir.join("portable.flag");
            let data_dir = dir.join("data");
            if flag.exists() || data_dir.is_dir() {
                return Self {
                    root: data_dir,
                    is_portable: true,
                };
            }
        }

        let os_default = Self::os_default_root();
        let bootstrap_path = os_default.join("bootstrap.toml");
        if let Ok(raw) = std::fs::read_to_string(&bootstrap_path)
            && let Ok(cfg) = toml::from_str::<BootstrapConfig>(&raw)
            && let Some(custom) = cfg.custom_data_dir
        {
            return Self {
                root: custom,
                is_portable: false,
            };
        }

        Self {
            root: os_default,
            is_portable: false,
        }
    }

    fn os_default_root() -> PathBuf {
        if let Some(proj) = directories::ProjectDirs::from("io", "nyanotepad", "NyaNotepad") {
            proj.data_local_dir().to_path_buf()
        } else {
            PathBuf::from(".nyanotepad")
        }
    }

    /// Persist a custom data directory (e.g. `D:\NyaNotepadData`) in `bootstrap.toml`
    /// inside the OS default folder so recovery WALs and checkpoints stay off C:.
    /// Pass `None` to reset back to the OS default directory.
    pub fn save_custom_data_dir(custom: Option<&Path>) -> std::io::Result<PathBuf> {
        let os_default = Self::os_default_root();
        std::fs::create_dir_all(&os_default)?;
        let bootstrap_path = os_default.join("bootstrap.toml");
        let cfg = BootstrapConfig {
            custom_data_dir: custom.map(Path::to_path_buf),
        };
        let content =
            toml::to_string_pretty(&cfg).map_err(|e| std::io::Error::other(e.to_string()))?;
        std::fs::write(&bootstrap_path, content)?;
        Ok(bootstrap_path)
    }

    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.root.join("sessions")
    }

    pub fn wal_dir(&self) -> PathBuf {
        self.root.join("wal")
    }

    pub fn checkpoints_dir(&self) -> PathBuf {
        self.root.join("checkpoints")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn updates_dir(&self) -> PathBuf {
        self.root.join("updates")
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        std::fs::create_dir_all(self.sessions_dir())?;
        std::fs::create_dir_all(self.wal_dir())?;
        std::fs::create_dir_all(self.checkpoints_dir())?;
        std::fs::create_dir_all(self.logs_dir())?;
        Ok(())
    }
}

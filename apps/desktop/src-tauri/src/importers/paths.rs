//! Platform path resolution for the fixed, allow-listed agent configuration
//! locations. Nothing here scans a directory or searches for files: every
//! method returns one known path, or `None` when the platform variable it
//! needs is absent.

use std::path::PathBuf;

/// The fixed locations the importer may read. Construct with [`Self::from_env`]
/// in production and [`Self::new`] in tests.
#[derive(Debug, Clone, Default)]
pub struct PathResolver {
    home: Option<PathBuf>,
    config_home: Option<PathBuf>,
    data_home: Option<PathBuf>,
    app_data: Option<PathBuf>,
    /// Kept for sources that resolve a Windows-specific location later; the
    /// current allow-list reaches local app data through `data_home`.
    #[allow(dead_code)]
    local_app_data: Option<PathBuf>,
    system: System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum System {
    #[default]
    Windows,
    MacOs,
    Linux,
}

impl PathResolver {
    /// Explicit constructor used by tests and callers that already resolved
    /// the platform directories.
    pub fn new(
        home: Option<PathBuf>,
        config_home: Option<PathBuf>,
        data_home: Option<PathBuf>,
        app_data: Option<PathBuf>,
        local_app_data: Option<PathBuf>,
    ) -> Self {
        Self {
            home,
            config_home,
            data_home,
            app_data,
            local_app_data,
            system: if cfg!(target_os = "windows") {
                System::Windows
            } else if cfg!(target_os = "macos") {
                System::MacOs
            } else {
                System::Linux
            },
        }
    }

    /// Resolves the standard directories from the process environment.
    ///
    /// Debug builds honor `TOKENOWL_TEST_HOME` (the same switch the local
    /// usage scanner uses) so native tests can point at a disposable tree.
    /// Release builds ignore it. `HOME` is not assumed to exist on Windows:
    /// `USERPROFILE` wins, and a missing home simply makes every source
    /// "not found" instead of falling back to the working directory.
    pub fn from_env() -> Self {
        let home = if cfg!(debug_assertions) {
            std::env::var_os("TOKENOWL_TEST_HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .or_else(|| env_path("USERPROFILE"))
                .or_else(|| env_path("HOME"))
        } else {
            env_path("USERPROFILE").or_else(|| env_path("HOME"))
        };

        let system = if cfg!(target_os = "windows") {
            System::Windows
        } else if cfg!(target_os = "macos") {
            System::MacOs
        } else {
            System::Linux
        };

        let app_data = match system {
            System::Windows => env_path("APPDATA"),
            System::MacOs => home
                .as_ref()
                .map(|home| home.join("Library").join("Application Support")),
            System::Linux => None,
        };
        let local_app_data = match system {
            System::Windows => env_path("LOCALAPPDATA"),
            System::MacOs => app_data.clone(),
            System::Linux => None,
        };
        let config_home = match system {
            System::Windows | System::MacOs => app_data.clone(),
            System::Linux => env_path("XDG_CONFIG_HOME")
                .or_else(|| home.as_ref().map(|home| home.join(".config"))),
        };
        let data_home = match system {
            System::Windows => local_app_data.clone(),
            System::MacOs => app_data.clone(),
            System::Linux => env_path("XDG_DATA_HOME")
                .or_else(|| home.as_ref().map(|home| home.join(".local").join("share"))),
        };

        Self {
            home,
            config_home,
            data_home,
            app_data,
            local_app_data,
            system,
        }
    }

    pub fn home(&self) -> Option<&std::path::Path> {
        self.home.as_deref()
    }

    /// `~/.claude/settings.json`
    pub fn claude_settings(&self) -> Option<PathBuf> {
        self.home
            .as_ref()
            .map(|home| home.join(".claude").join("settings.json"))
    }

    /// `~/.codex/config.toml`
    pub fn codex_config(&self) -> Option<PathBuf> {
        self.home
            .as_ref()
            .map(|home| home.join(".codex").join("config.toml"))
    }

    /// `~/.cc-switch/cc-switch.db` (preferred) and the legacy JSON file.
    pub fn cc_switch_db(&self) -> Option<PathBuf> {
        self.home
            .as_ref()
            .map(|home| home.join(".cc-switch").join("cc-switch.db"))
    }

    pub fn cc_switch_json(&self) -> Option<PathBuf> {
        self.home
            .as_ref()
            .map(|home| home.join(".cc-switch").join("config.json"))
    }

    /// `$XDG_DATA_HOME/opencode/auth.json` (or `~/.local/share/...`).
    pub fn opencode_auth(&self) -> Option<PathBuf> {
        self.data_home
            .as_ref()
            .map(|data| data.join("opencode").join("auth.json"))
    }

    /// `OpenCode`'s user config (`opencode.json`/`opencode.jsonc`), used only to
    /// resolve an endpoint for a known provider id.
    pub fn opencode_configs(&self) -> Vec<PathBuf> {
        let Some(config) = self.config_home.as_ref() else {
            return Vec::new();
        };
        vec![
            config.join("opencode").join("opencode.json"),
            config.join("opencode").join("opencode.jsonc"),
        ]
    }

    /// Magpie's append-only request ledger. Magpie (Go/Bun) writes
    /// `~/.config/magpie/usage.jsonl` on every platform, so the user's home
    /// path is checked first; the platform config directory is a fallback.
    pub fn magpie_ledger_candidates(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Some(home) = self.home.as_ref() {
            paths.push(home.join(".config").join("magpie").join("usage.jsonl"));
        }
        if let Some(config) = self.config_home.as_ref() {
            let candidate = config.join("magpie").join("usage.jsonl");
            if !paths.contains(&candidate) {
                paths.push(candidate);
            }
        }
        paths
    }

    /// The existing Magpie ledger, when one is present.
    pub fn magpie_ledger(&self) -> Option<PathBuf> {
        self.magpie_ledger_candidates()
            .into_iter()
            .find(|path| path.is_file())
    }

    /// Alma's `chat_threads.db` in the OS config directory.
    pub fn alma_db(&self) -> Option<PathBuf> {
        match self.system {
            System::Windows => self
                .app_data
                .as_ref()
                .map(|dir| dir.join("alma").join("chat_threads.db")),
            System::MacOs => self
                .config_home
                .as_ref()
                .map(|dir| dir.join("alma").join("chat_threads.db")),
            System::Linux => self
                .config_home
                .as_ref()
                .map(|dir| dir.join("alma").join("chat_threads.db")),
        }
    }

    /// Gemini CLI's fixed settings file.
    pub fn gemini_cli_settings(&self) -> Option<PathBuf> {
        self.home
            .as_ref()
            .map(|home| home.join(".gemini").join("settings.json"))
    }

    /// Antigravity CLI settings (shares the Gemini CLI settings shape).
    pub fn gemini_settings(&self) -> Option<PathBuf> {
        self.home.as_ref().map(|home| {
            home.join(".gemini")
                .join("antigravity-cli")
                .join("settings.json")
        })
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolver() -> PathResolver {
        PathResolver::new(
            Some(PathBuf::from("/home/u")),
            Some(PathBuf::from("/home/u/.config")),
            Some(PathBuf::from("/home/u/.local/share")),
            None,
            None,
        )
    }

    #[test]
    fn known_locations_are_fixed_and_do_not_depend_on_the_working_directory() {
        let paths = resolver();
        assert_eq!(
            paths.claude_settings(),
            Some(PathBuf::from("/home/u/.claude/settings.json"))
        );
        assert_eq!(
            paths.codex_config(),
            Some(PathBuf::from("/home/u/.codex/config.toml"))
        );
        assert_eq!(
            paths.cc_switch_db(),
            Some(PathBuf::from("/home/u/.cc-switch/cc-switch.db"))
        );
        assert_eq!(
            paths.opencode_auth(),
            Some(PathBuf::from("/home/u/.local/share/opencode/auth.json"))
        );
        assert_eq!(
            paths.gemini_cli_settings(),
            Some(PathBuf::from("/home/u/.gemini/settings.json"))
        );
        assert_eq!(
            paths.gemini_settings(),
            Some(PathBuf::from(
                "/home/u/.gemini/antigravity-cli/settings.json"
            ))
        );
    }

    #[test]
    fn a_missing_home_makes_every_source_absent_instead_of_scanning() {
        let paths = PathResolver::new(None, None, None, None, None);
        assert!(paths.claude_settings().is_none());
        assert!(paths.codex_config().is_none());
        assert!(paths.cc_switch_db().is_none());
        assert!(paths.opencode_auth().is_none());
        assert!(paths.alma_db().is_none());
        assert!(paths.gemini_cli_settings().is_none());
        assert!(paths.gemini_settings().is_none());
    }

    #[test]
    fn opencode_config_candidates_are_bounded_to_two_known_names() {
        let paths = resolver();
        let configs = paths.opencode_configs();
        assert_eq!(configs.len(), 2);
        assert!(configs[0].ends_with("opencode.json"));
        assert!(configs[1].ends_with("opencode.jsonc"));
    }
}

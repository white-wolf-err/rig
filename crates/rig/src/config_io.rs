use std::fs;
use std::path::Path;

use rig_core::Config;

#[derive(Debug)]
pub struct ConfigLoadOutcome {
    pub config: Config,
    pub warning: Option<String>,
}

/// Loads `config.toml` if it exists; config parse errors never crash the app (Brief §9).
#[must_use]
pub fn load_config(path: Option<&Path>) -> ConfigLoadOutcome {
    let Some(path) = path else {
        return ConfigLoadOutcome {
            config: Config::default(),
            warning: None,
        };
    };

    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return ConfigLoadOutcome {
                config: Config::default(),
                warning: None,
            };
        }
        Err(err) => {
            return ConfigLoadOutcome {
                config: Config::default(),
                warning: Some(format!("Config read failed ({}): {err}", path.display())),
            };
        }
    };

    match toml::from_str::<Config>(&raw) {
        Ok(mut cfg) => {
            cfg.clamp_invariants();
            ConfigLoadOutcome {
                config: cfg,
                warning: None,
            }
        }
        Err(err) => ConfigLoadOutcome {
            config: Config::default(),
            warning: Some(format!(
                "Invalid config ({}): using defaults ({err})",
                path.display()
            )),
        },
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn invalid_config_falls_back_to_defaults_with_warning() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "this is not valid toml = [[[").unwrap();

        let outcome = load_config(Some(&path));
        assert_eq!(outcome.config, Config::default());
        assert!(outcome.warning.is_some());
    }
}

//! Settings: the `ayu` object in pi's settings, `<agentDir>/ext/rewind.json`, and
//! `<cwd>/.pi/ext/rewind.json`. A later layer wins for each key.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pi_ext_sdk::{Host, paths};
use serde_json::{Map, Value};

use crate::NAME;

const SETTINGS_KEY: &str = "ayu";
const MEGABYTE: f64 = 1024.0 * 1024.0;

/// What to do with the files when the user moves in the session tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeMode {
    Ask,
    Always,
    Never,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub restore_on_tree: TreeMode,
    pub enabled: bool,
    pub auto_checkpoint: bool,
    pub restore_on_resume: bool,
    pub restore_on_fork: bool,
    pub restore_on_clone: bool,
    pub exclude: Vec<String>,
    pub include: Vec<String>,
    pub max_file_bytes: u64,
    pub stage_budget: Duration,
    pub git_timeout: Duration,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            restore_on_tree: TreeMode::Ask,
            enabled: true,
            auto_checkpoint: true,
            restore_on_resume: false,
            restore_on_fork: false,
            restore_on_clone: false,
            exclude: Vec::new(),
            include: Vec::new(),
            max_file_bytes: 256 * 1024 * 1024,
            stage_budget: Duration::from_secs(10),
            git_timeout: Duration::from_secs(120),
        }
    }
}

/// One source of settings.
#[derive(Clone, Debug)]
pub struct Layer {
    /// For warnings.
    pub name: String,
    pub value: Value,
    pub scope: Scope,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Everything applies.
    Full,
    /// From a project that pi does not trust. It must not change files on its own.
    Untrusted,
    /// The keys that [`Scope::Untrusted`] leaves out, from the user's own file.
    OnlyRestores,
}

/// Sets one field from a JSON value, or tells what the value should be.
type Set = fn(&mut Config, &Value) -> Result<(), &'static str>;

const KEYS: [(&str, &str, Set); 11] = [
    ("rewind", "restoreOnTree", |config, value| {
        config.restore_on_tree = match value.as_str() {
            Some("ask") => TreeMode::Ask,
            Some("always") => TreeMode::Always,
            Some("never") => TreeMode::Never,
            _ => return Err("\"ask\", \"always\", or \"never\""),
        };
        Ok(())
    }),
    ("checkpoint", "enabled", |config, value| {
        flag(&mut config.enabled, value)
    }),
    ("checkpoint", "autoCheckpoint", |config, value| {
        flag(&mut config.auto_checkpoint, value)
    }),
    ("checkpoint", "restoreOnResume", |config, value| {
        flag(&mut config.restore_on_resume, value)
    }),
    ("checkpoint", "restoreOnFork", |config, value| {
        flag(&mut config.restore_on_fork, value)
    }),
    ("checkpoint", "restoreOnClone", |config, value| {
        flag(&mut config.restore_on_clone, value)
    }),
    ("checkpoint", "exclude", |config, value| {
        patterns(&mut config.exclude, value)
    }),
    ("checkpoint", "include", |config, value| {
        patterns(&mut config.include, value)
    }),
    ("checkpoint", "maxFileMB", |config, value| {
        let size = value.as_f64().filter(|size| *size > 0.0);
        config.max_file_bytes = (size.ok_or("a number above 0")? * MEGABYTE) as u64;
        Ok(())
    }),
    ("checkpoint", "stageBudgetSeconds", |config, value| {
        let budget = value
            .as_f64()
            .and_then(|n| Duration::try_from_secs_f64(n).ok());
        config.stage_budget = budget.ok_or("a number of seconds")?;
        Ok(())
    }),
    ("checkpoint", "gitTimeoutSeconds", |config, value| {
        let limit = value
            .as_f64()
            .and_then(|n| Duration::try_from_secs_f64(n).ok());
        let limit = limit.filter(|limit| !limit.is_zero());
        config.git_timeout = limit.ok_or("a number of seconds above 0")?;
        Ok(())
    }),
];

fn flag(target: &mut bool, value: &Value) -> Result<(), &'static str> {
    *target = value.as_bool().ok_or("true or false")?;
    Ok(())
}

fn patterns(target: &mut Vec<String>, value: &Value) -> Result<(), &'static str> {
    let text = |item: &Value| item.as_str().map(str::to_owned);
    let list = value.as_array();
    let list = list.and_then(|items| items.iter().map(text).collect());
    *target = list.ok_or("a list of patterns")?;
    Ok(())
}

/// Whether the setting lets a project change files without a question.
fn restores_alone(key: &str, value: &Value) -> bool {
    match key {
        "restoreOnResume" | "restoreOnFork" | "restoreOnClone" => *value != Value::Bool(false),
        "restoreOnTree" => value == "always",
        _ => false,
    }
}

/// Applies the layers in order. Returns the settings and the warnings.
pub fn merge(layers: &[Layer]) -> (Config, Vec<String>) {
    let mut config = Config::default();
    let mut warnings = Vec::new();
    for layer in layers {
        for (section, key, set) in KEYS {
            let Some(value) = layer
                .value
                .get(section)
                .and_then(|section| section.get(key))
            else {
                continue;
            };
            let name = &layer.name;
            match (layer.scope, restores_alone(key, value)) {
                (Scope::Untrusted, true) => {
                    warnings.push(format!(
                        "{name}: {section}.{key} is ignored, because you do not trust this project"
                    ));
                    continue;
                }
                (Scope::OnlyRestores, false) if !is_restore_key(key) => continue,
                _ => {}
            }
            if let Err(expected) = set(&mut config, value) {
                warnings.push(format!("{name}: {section}.{key} must be {expected}"));
            }
        }
    }
    (config, warnings)
}

fn is_restore_key(key: &str) -> bool {
    key.starts_with("restoreOn")
}

/// Reads all layers. `trusted`: pi trusts the project.
pub async fn load(host: &Host, cwd: &Path, trusted: bool) -> (Config, Vec<String>) {
    let mut warnings = Vec::new();
    let mut layers = Vec::new();
    let settings_file = host.agent_dir().join("settings.json");
    let project_settings = paths::project_path(cwd, ".pi/settings.json");
    let scope = if trusted {
        Scope::Full
    } else {
        Scope::Untrusted
    };

    match host.settings::<Value>(SETTINGS_KEY).await {
        Ok(Some(value)) => layers.push(Layer {
            name: format!("\"{SETTINGS_KEY}\" in pi's settings"),
            value: if trusted {
                value
            } else {
                without_restores(value)
            },
            scope: Scope::Full,
        }),
        Ok(None) => {}
        Err(err) => warnings.push(format!("pi's settings cannot be read: {}", err.message())),
    }
    if !trusted {
        // pi's answer can mix the project's keys with the user's, so these come from the files.
        let part = |file: &Path, scope: Scope| {
            let value = read_object(file).ok().flatten()?.remove(SETTINGS_KEY)?;
            let name = file.display().to_string();
            Some(Layer { name, value, scope })
        };
        layers.extend(part(&settings_file, Scope::OnlyRestores));
        let project = part(&project_settings, Scope::Untrusted);
        layers.extend(project.map(|layer| Layer {
            value: only_restores(layer.value),
            ..layer
        }));
    }

    let own = host.agent_dir().join("ext").join(format!("{NAME}.json"));
    let project = paths::project_ext_config(cwd, NAME);
    for (file, scope) in [(own, Scope::Full), (project, scope)] {
        match read_object(&file) {
            Ok(Some(value)) => layers.push(Layer {
                name: file.display().to_string(),
                value: Value::Object(value),
                scope,
            }),
            Ok(None) => {}
            Err(cause) => warnings.push(format!("{} is ignored: {cause}", file.display())),
        }
    }
    let (config, more) = merge(&layers);
    warnings.extend(more);
    (config, warnings)
}

fn without_restores(value: Value) -> Value {
    retain(value, |key| !is_restore_key(key))
}

fn only_restores(value: Value) -> Value {
    retain(value, is_restore_key)
}

fn retain(mut value: Value, keep: impl Fn(&str) -> bool) -> Value {
    let sections = value.as_object_mut().into_iter().flat_map(Map::values_mut);
    for section in sections.filter_map(Value::as_object_mut) {
        section.retain(|key, _| keep(key));
    }
    value
}

/// `Ok(None)` when the file does not exist.
fn read_object(file: &Path) -> Result<Option<Map<String, Value>>, String> {
    let text = match std::fs::read(file) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.to_string()),
    };
    match serde_json::from_slice(&text) {
        Ok(Value::Object(object)) => Ok(Some(object)),
        Ok(_) => Err("it is not a JSON object".to_owned()),
        Err(err) => Err(format!("it is not valid JSON ({err})")),
    }
}

/// The directories where pi can keep session files, as far as this process can know. An error
/// means that the settings can name one more.
pub fn session_dirs(agent_dir: &Path, cwd: &Path) -> io::Result<Vec<PathBuf>> {
    let settings = read_object(&agent_dir.join("settings.json")).map_err(io::Error::other)?;
    let from_settings = settings.and_then(|settings| {
        let dir = settings.get("sessionDir")?.as_str()?;
        Some(dir.to_owned())
    });
    let from_env = match std::env::var("PI_CODING_AGENT_SESSION_DIR") {
        Err(err @ std::env::VarError::NotUnicode(_)) => return Err(io::Error::other(err)),
        dir => dir.ok(),
    };
    let dirs = [from_env, from_settings].into_iter().flatten();
    let dirs = dirs.filter(|dir| !dir.is_empty());
    let dirs = dirs.map(|dir| cwd.join(paths::expand_tilde(&dir)));
    Ok([agent_dir.join("sessions")]
        .into_iter()
        .chain(dirs)
        .collect())
}

#[cfg(test)]
mod tests;

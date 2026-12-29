//! Writes the settings back to the config file, leaving its comments and layout alone.

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use toml_edit::{DocumentMut, Item, Value};

use dlna_proxy::config::Settings;

/// The folder where the user's settings belong.
pub fn config_home() -> Option<PathBuf> {
    let folder = |name: &str| env::var_os(name).map(PathBuf::from).filter(|path| path.is_absolute());

    #[cfg(windows)]
    return folder("APPDATA");
    #[cfg(target_os = "macos")]
    return folder("HOME").map(|home| home.join("Library/Application Support"));
    #[cfg(not(any(windows, target_os = "macos")))]
    return folder("XDG_CONFIG_HOME").or_else(|| folder("HOME").map(|home| home.join(".config")));
}

pub fn default_path() -> Option<PathBuf> {
    config_home().map(|folder| folder.join("dlna-proxy").join("config.toml"))
}

pub fn save(settings: &Settings, path: &Path) -> Result<()> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).context("Could not read the settings file"),
    };
    let updated = update(&text, settings)?;

    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).context("Could not create the settings folder")?;
    }
    // Replace the file in one step, so that it is never half written
    let temporary = path.with_extension("toml.new");
    fs::write(&temporary, updated).context("Could not write the settings file")?;
    fs::rename(&temporary, path).context("Could not replace the settings file")
}

fn update(text: &str, settings: &Settings) -> Result<String> {
    let mut document: DocumentMut = text.parse().context("The settings file has an error")?;

    let number = |value: Option<u64>| value.map(|n| Value::from(n as i64));
    let text = |value: &Option<String>| value.as_deref().map(Value::from);
    // Lists every setting, so that a new one can't be forgotten here
    let Settings {
        description_url,
        period,
        proxy,
        allow_path,
        verbose,
        iface,
        wait,
        connect_timeout,
        proxy_timeout,
        stream_timeout,
        name,
        name_suffix,
    } = settings;

    set(&mut document, "description_url", text(description_url));
    set(&mut document, "proxy", text(proxy));
    set(&mut document, "allow_path", text(allow_path));
    set(&mut document, "name", text(name));
    set(&mut document, "name_suffix", text(name_suffix));
    set(&mut document, "period", number(*period));
    set(&mut document, "iface", text(iface));
    set(&mut document, "wait", number(*wait));
    set(&mut document, "connect_timeout", number(*connect_timeout));
    set(&mut document, "proxy_timeout", number(*proxy_timeout));
    set(&mut document, "stream_timeout", number(*stream_timeout));
    set(&mut document, "verbose", number(verbose.map(u64::from)));

    Ok(document.to_string())
}

fn set(document: &mut DocumentMut, key: &str, value: Option<Value>) {
    let Some(mut value) = value else {
        return remove(document, key);
    };
    match document.get_mut(key).and_then(Item::as_value_mut) {
        Some(current) => {
            // Keeps a comment behind the value
            *value.decor_mut() = current.decor().clone();
            *current = value;
        }
        None => {
            document.insert(key, Item::Value(value));
        }
    }
}

/// Remove a setting, but leave the comments above it in place.
fn remove(document: &mut DocumentMut, key: &str) {
    let comments_of = |document: &DocumentMut, key: &str| {
        let decor = document.key(key).map(|k| k.leaf_decor().clone());
        decor.and_then(|d| d.prefix().and_then(|p| p.as_str().map(String::from))).unwrap_or_default()
    };

    if !document.contains_key(key) {
        return;
    }
    let comments = comments_of(document, key);
    let next = document.iter().map(|(k, _)| k.to_string()).skip_while(|k| k != key).nth(1);
    document.remove(key);
    if comments.trim().is_empty() {
        return;
    }

    match next {
        Some(next) => {
            let joined = comments + &comments_of(document, &next);
            if let Some(mut next) = document.key_mut(&next) {
                next.leaf_decor_mut().set_prefix(joined);
            }
        }
        None => {
            let trailing = document.trailing().as_str().unwrap_or_default().to_string();
            document.set_trailing(comments + &trailing);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# My relay\n\
        description_url = \"http://192.0.2.1/d.xml\" # the server\n\
        \n\
        # Where to listen\n\
        proxy = \"auto:8096\"\n\
        \n\
        # Shown on the TV\n\
        name = \"Films\"\n\
        #name_suffix = \"(home)\"\n\
        period = 10\n";

    fn settings() -> Settings {
        toml::from_str(FILE).unwrap()
    }

    #[test]
    fn changes_nothing_without_a_change() {
        assert_eq!(update(FILE, &settings()).unwrap(), FILE);
    }

    #[test]
    fn keeps_comments_when_changing_adding_and_removing() {
        let changed = Settings {
            description_url: Some("https://example.com/d.xml".into()),
            name: None,
            verbose: Some(2),
            ..settings()
        };
        let text = update(FILE, &changed).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), changed);
        for comment in ["# My relay", "# the server", "# Where to listen", "# Shown on the TV", "#name_suffix"] {
            assert!(text.contains(comment), "lost {comment}:\n{text}");
        }

        // Also when the last setting goes
        let text = update("# Every\nperiod = 10\n", &Settings::default()).unwrap();
        assert_eq!(text, "# Every\n");
    }

    #[test]
    fn writes_a_new_file_and_refuses_a_broken_one() {
        let folder = env::temp_dir().join(format!("dlna-proxy-test-{}", std::process::id()));
        let path = folder.join("sub").join("config.toml");
        save(&settings(), &path).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), settings());
        // And over an existing one
        save(&settings(), &path).unwrap();

        fs::write(&path, "period = ").unwrap();
        assert!(save(&settings(), &path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "period = ");
        fs::remove_dir_all(folder).unwrap();
    }
}

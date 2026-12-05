//! Installed themes (themes section 9): their records in the device's
//! appearance record, and their packages, stored by hash. Installing,
//! replacing, updating, and uninstalling follow the plugins' rules: only a
//! package downloaded again from a theme's recorded address updates it;
//! a package from anywhere else that claims an installed theme's identifier
//! replaces it, after the user agrees, and resets its settings.

use serde_json::{Value, json};

use super::theme_package::{PackageError, ThemePackage};

/// Where a theme came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A file the user picked.
    File,
    /// An HTTPS address, from which updates are offered.
    Address(String),
}

/// An installed theme.
#[derive(Clone, Debug, PartialEq)]
pub struct InstalledTheme {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: Option<String>,
    /// The package's SHA-384 hash in hexadecimal.
    pub hash: String,
    pub source: Source,
    /// The values of the theme's settings (themes section 6), by setting.
    pub settings: Value,
}

impl InstalledTheme {
    fn from_package(package: &ThemePackage, source: Source) -> Self {
        Self {
            id: package.manifest.id.clone(),
            name: package.manifest.name.clone(),
            version: package.manifest.version.clone(),
            author: package.manifest.author.clone(),
            hash: package.hash.clone(),
            source,
            settings: Value::Object(Default::default()),
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "version": self.version,
            "author": self.author,
            "hash": self.hash,
            "source": match &self.source {
                Source::File => Value::Null,
                Source::Address(address) => Value::String(address.clone()),
            },
            "settings": self.settings,
        })
    }

    pub(crate) fn from_json(value: &Value) -> Option<Self> {
        let text = |name: &str| value[name].as_str().map(str::to_owned);
        let hash = text("hash")?;
        if hash.len() != 96 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(Self {
            id: text("id").filter(|id| super::theme_package::valid_id(id))?,
            name: text("name")?,
            version: text("version")?,
            author: text("author"),
            hash,
            source: match text("source") {
                Some(address) => Source::Address(address),
                None => Source::File,
            },
            settings: match &value["settings"] {
                settings @ Value::Object(_) => settings.clone(),
                _ => Value::Object(Default::default()),
            },
        })
    }
}

/// The name a package is stored under.
pub fn package_name(hash: &str) -> String {
    format!("themes/{hash}.refmd-theme")
}

/// What installing a package means for the installed themes.
#[derive(Debug, PartialEq)]
pub enum Plan {
    /// A theme that is not installed.
    Install,
    /// A newer package of an installed theme, downloaded from its address:
    /// its settings are kept.
    Update,
    /// The same package as installed.
    Unchanged,
    /// A package that claims an installed theme's identifier from another
    /// source: installing it replaces that theme and resets its settings,
    /// after the user agrees.
    Replace { installed: String },
}

/// The plan for a package from `source`, given the installed themes.
pub fn plan(installed: &[InstalledTheme], package: &ThemePackage, source: &Source) -> Plan {
    let Some(theme) = installed
        .iter()
        .find(|theme| theme.id == package.manifest.id)
    else {
        return Plan::Install;
    };
    if theme.hash == package.hash && theme.source == *source {
        return Plan::Unchanged;
    }
    match (&theme.source, source) {
        (Source::Address(recorded), Source::Address(address)) if recorded == address => {
            Plan::Update
        }
        _ => Plan::Replace {
            installed: theme.name.clone(),
        },
    }
}

/// The installed themes after installing `package` by `plan`. Returns the
/// hash of a package no longer used, to be removed.
pub fn apply_plan(
    installed: &mut Vec<InstalledTheme>,
    package: &ThemePackage,
    source: Source,
    plan: &Plan,
) -> Option<String> {
    let fresh = InstalledTheme::from_package(package, source);
    match plan {
        Plan::Unchanged => None,
        Plan::Install => {
            installed.push(fresh);
            None
        }
        Plan::Update => {
            let theme = installed.iter_mut().find(|theme| theme.id == fresh.id)?;
            let previous = std::mem::replace(&mut theme.hash, fresh.hash);
            theme.name = fresh.name;
            theme.version = fresh.version;
            theme.author = fresh.author;
            Some(previous)
        }
        Plan::Replace { .. } => {
            let theme = installed.iter_mut().find(|theme| theme.id == fresh.id)?;
            let previous = theme.hash.clone();
            *theme = fresh;
            Some(previous)
        }
    }
}

/// The address a theme may be installed from: HTTPS, or plain HTTP on the
/// loopback interface for development, without user information.
pub fn theme_address(text: &str) -> Option<String> {
    let text = text.trim();
    let (scheme, rest) = text.split_once("://")?;
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..host_end];
    if authority.is_empty() || authority.contains('@') || text.chars().any(char::is_whitespace) {
        return None;
    }
    let host = authority
        .rsplit_once(':')
        .filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit()))
        .map_or(authority, |(host, _)| host);
    let loopback = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    match scheme.to_ascii_lowercase().as_str() {
        "https" => Some(text.to_owned()),
        "http" if loopback => Some(text.to_owned()),
        _ => None,
    }
}

/// A package that failed, with the catalog key and value of the message.
pub fn error_message(error: &PackageError) -> (&'static str, String) {
    let (key, value) = error.message_key();
    (key, value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::super::theme_package::parse;
    use super::super::theme_package::testing::{archive, manifest};
    use super::*;

    fn package(id: &str, extra: &str) -> ThemePackage {
        let style = format!("sidebar {{ color: #000 }} /* {extra} */");
        parse(&archive(&[
            ("theme.json", manifest(id).as_bytes(), false),
            ("style.css", style.as_bytes(), false),
        ]))
        .unwrap()
    }

    #[test]
    fn installing_updating_and_replacing_follow_the_source() {
        let address = Source::Address("https://themes.example/nord.refmd-theme".into());
        let mut installed = Vec::new();
        let first = package("org.example.nord", "1");
        let plan_first = plan(&installed, &first, &address);
        assert_eq!(plan_first, Plan::Install);
        assert_eq!(
            apply_plan(&mut installed, &first, address.clone(), &plan_first),
            None
        );
        installed[0].settings = json!({"accent": "#ff0000"});

        // The same package again changes nothing.
        assert_eq!(plan(&installed, &first, &address), Plan::Unchanged);

        // A new package from the recorded address is an update, which keeps
        // the settings.
        let second = package("org.example.nord", "2");
        let update = plan(&installed, &second, &address);
        assert_eq!(update, Plan::Update);
        assert_eq!(
            apply_plan(&mut installed, &second, address.clone(), &update),
            Some(first.hash.clone())
        );
        assert_eq!(installed[0].hash, second.hash);
        assert_eq!(installed[0].settings, json!({"accent": "#ff0000"}));

        // The same identifier from a file replaces it, and resets settings.
        let third = package("org.example.nord", "3");
        let replace = plan(&installed, &third, &Source::File);
        assert_eq!(
            replace,
            Plan::Replace {
                installed: "Nord".into()
            }
        );
        apply_plan(&mut installed, &third, Source::File, &replace);
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].source, Source::File);
        assert_eq!(installed[0].settings, json!({}));

        // From another address, it is a replacement too.
        let fourth = package("org.example.nord", "4");
        let elsewhere = Source::Address("https://elsewhere.example/nord.refmd-theme".into());
        assert!(matches!(
            plan(&installed, &fourth, &elsewhere),
            Plan::Replace { .. }
        ));
    }

    #[test]
    fn records_round_trip_and_bad_records_are_dropped() {
        let theme = InstalledTheme::from_package(
            &package("org.example.nord", "1"),
            Source::Address("https://themes.example/n".into()),
        );
        assert_eq!(
            InstalledTheme::from_json(&theme.to_json()),
            Some(theme.clone())
        );
        let mut bad = theme.to_json();
        bad["hash"] = json!("../../etc");
        assert_eq!(InstalledTheme::from_json(&bad), None);
        let mut bad = theme.to_json();
        bad["id"] = json!("not an id");
        assert_eq!(InstalledTheme::from_json(&bad), None);
    }

    #[test]
    fn addresses_are_https_or_loopback() {
        assert!(theme_address("https://themes.example/nord.refmd-theme").is_some());
        assert!(theme_address("http://localhost:4000/t.refmd-theme").is_some());
        assert!(theme_address("http://127.0.0.1/t").is_some());
        for text in [
            "http://themes.example/t",
            "https://user:pass@themes.example/t",
            "file:///etc/passwd",
            "ftp://themes.example/t",
            "https://",
            "nord.refmd-theme",
            "https://themes.example/a b",
        ] {
            assert!(theme_address(text).is_none(), "{text}");
        }
    }
}

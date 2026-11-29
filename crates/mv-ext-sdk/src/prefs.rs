//! Typed preference access with compile-time-visible secret handling.

use mv_ext_proto::v2;
use secrecy::{ExposeSecret, SecretString};
use std::collections::{HashMap, HashSet};
use std::fmt;

/// Incoming per-request preferences. Declared secret/password keys never leak through `Debug`
/// and are only readable via [`Preferences::get_secret`].
#[derive(Clone, Default)]
pub struct Preferences {
    values: HashMap<String, v2::PreferenceValue>,
    secret_keys: HashSet<String>,
}

impl fmt::Debug for Preferences {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut m = f.debug_map();
        for (k, v) in &self.values {
            if self.secret_keys.contains(k) {
                m.entry(k, &"[redacted]");
            } else {
                m.entry(k, v);
            }
        }
        m.finish()
    }
}

/// Keys of every preference declared secret (`secret = true` or type `PASSWORD`).
#[must_use]
pub fn secret_keys_of(info: &v2::SourceInfo) -> HashSet<String> {
    info.preferences
        .iter()
        .filter(|p| p.secret || p.r#type == v2::PreferenceType::Password as i32)
        .map(|p| p.key.clone())
        .collect()
}

impl Preferences {
    #[must_use]
    pub fn new(values: HashMap<String, v2::PreferenceValue>, secret_keys: HashSet<String>) -> Self {
        Self {
            values,
            secret_keys,
        }
    }

    fn raw_string(&self, key: &str) -> Option<&str> {
        match self.values.get(key)?.kind.as_ref()? {
            v2::preference_value::Kind::StringVal(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Plain string value. Returns `None` for declared secret keys.
    #[must_use]
    pub fn get_string(&self, key: &str) -> Option<&str> {
        if self.secret_keys.contains(key) {
            return None;
        }
        self.raw_string(key)
    }

    /// Secret string value. Returns `None` for keys not declared secret.
    #[must_use]
    pub fn get_secret(&self, key: &str) -> Option<SecretString> {
        if !self.secret_keys.contains(key) {
            return None;
        }
        self.raw_string(key)
            .map(|s| SecretString::from(s.to_owned()))
    }

    #[must_use]
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        match self.values.get(key)?.kind.as_ref()? {
            v2::preference_value::Kind::BoolVal(b) => Some(*b),
            _ => None,
        }
    }

    #[must_use]
    pub fn get_multi(&self, key: &str) -> Option<&[String]> {
        match self.values.get(key)?.kind.as_ref()? {
            v2::preference_value::Kind::MultiVal(m) => Some(m.values.as_slice()),
            _ => None,
        }
    }

    /// All non-empty secret values, for registering with a `Redactor`.
    #[must_use]
    pub fn extract_secret_values(&self) -> Vec<SecretString> {
        self.secret_keys
            .iter()
            .filter_map(|k| self.raw_string(k))
            .filter(|s| !s.is_empty())
            .map(|s| SecretString::from(s.to_owned()))
            .collect()
    }
}

/// Convenience to compare a secret in tests without logging it.
#[must_use]
pub fn secret_eq(secret: &SecretString, expected: &str) -> bool {
    secret.expose_secret() == expected
}

fn base_def(key: &str, ty: v2::PreferenceType, title: &str, summary: &str) -> v2::PreferenceDef {
    v2::PreferenceDef {
        key: key.to_owned(),
        r#type: ty as i32,
        title: title.to_owned(),
        summary: summary.to_owned(),
        ..Default::default()
    }
}

fn string_default(v: &str) -> Option<v2::PreferenceValue> {
    Some(v2::PreferenceValue {
        kind: Some(v2::preference_value::Kind::StringVal(v.to_owned())),
    })
}

#[must_use]
pub fn pref_string(key: &str, title: &str, summary: &str, default: &str) -> v2::PreferenceDef {
    v2::PreferenceDef {
        default_value: string_default(default),
        ..base_def(key, v2::PreferenceType::String, title, summary)
    }
}

/// Password preference: always `secret = true` so hosts mask and encrypt it.
#[must_use]
pub fn pref_password(key: &str, title: &str, summary: &str) -> v2::PreferenceDef {
    v2::PreferenceDef {
        secret: true,
        ..base_def(key, v2::PreferenceType::Password, title, summary)
    }
}

#[must_use]
pub fn pref_toggle(key: &str, title: &str, summary: &str, default: bool) -> v2::PreferenceDef {
    v2::PreferenceDef {
        default_value: Some(v2::PreferenceValue {
            kind: Some(v2::preference_value::Kind::BoolVal(default)),
        }),
        ..base_def(key, v2::PreferenceType::Toggle, title, summary)
    }
}

fn options(opts: &[(&str, &str)]) -> Vec<v2::PreferenceOption> {
    opts.iter()
        .map(|(label, value)| v2::PreferenceOption {
            label: (*label).to_owned(),
            value: (*value).to_owned(),
        })
        .collect()
}

/// `options` are `(label, value)` pairs.
#[must_use]
pub fn pref_select(
    key: &str,
    title: &str,
    summary: &str,
    opts: &[(&str, &str)],
    default: &str,
) -> v2::PreferenceDef {
    v2::PreferenceDef {
        default_value: string_default(default),
        options: options(opts),
        ..base_def(key, v2::PreferenceType::Select, title, summary)
    }
}

#[must_use]
pub fn pref_multi_select(
    key: &str,
    title: &str,
    summary: &str,
    opts: &[(&str, &str)],
) -> v2::PreferenceDef {
    v2::PreferenceDef {
        options: options(opts),
        ..base_def(key, v2::PreferenceType::MultiSelect, title, summary)
    }
}

/// Builds a string `PreferenceValue` (handy for tests and hosts).
#[must_use]
pub fn string_value(v: &str) -> v2::PreferenceValue {
    v2::PreferenceValue {
        kind: Some(v2::preference_value::Kind::StringVal(v.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefs() -> Preferences {
        let info = v2::SourceInfo {
            preferences: vec![
                pref_password("pw", "Password", ""),
                pref_string("mirror", "Mirror", "", "a"),
            ],
            ..Default::default()
        };
        Preferences::new(
            HashMap::from([
                ("pw".to_owned(), string_value("hunter2")),
                ("mirror".to_owned(), string_value("b")),
                (
                    "flag".to_owned(),
                    v2::PreferenceValue {
                        kind: Some(v2::preference_value::Kind::BoolVal(true)),
                    },
                ),
            ]),
            secret_keys_of(&info),
        )
    }

    #[test]
    fn debug_redacts_secrets() {
        let dbg = format!("{:?}", prefs());
        assert!(!dbg.contains("hunter2"), "{dbg}");
        assert!(dbg.contains("[redacted]"));
        assert!(dbg.contains('b'));
    }

    #[test]
    fn secret_access_is_separated() {
        let p = prefs();
        assert_eq!(p.get_string("pw"), None);
        assert!(secret_eq(&p.get_secret("pw").unwrap(), "hunter2"));
        assert_eq!(p.get_string("mirror"), Some("b"));
        assert!(p.get_secret("mirror").is_none());
        assert_eq!(p.get_bool("flag"), Some(true));
        assert_eq!(p.extract_secret_values().len(), 1);
    }

    #[test]
    fn password_helper_forces_secret() {
        let d = pref_password("k", "t", "s");
        assert!(d.secret);
        assert_eq!(d.r#type, v2::PreferenceType::Password as i32);
    }
}

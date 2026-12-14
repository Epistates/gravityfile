//! Serde support for paths that are not valid UTF-8.
//!
//! `PathBuf`'s own serialisation fails on such paths, and file names on Linux
//! and macOS can be arbitrary bytes. A path that is valid UTF-8 serialises as a
//! plain string, exactly as before, so existing data and wire formats are
//! unchanged. Any other path serialises as `{"raw": [bytes]}` (Unix) or
//! `{"wide": [units]}` (Windows) and reads back unchanged.

use std::path::{Path, PathBuf};

use serde::de::{Deserialize, Deserializer};
use serde::ser::{Serialize, SerializeMap, Serializer};

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Repr {
    Text(String),
    #[cfg(unix)]
    Raw {
        raw: Vec<u8>,
    },
    #[cfg(windows)]
    Wide {
        wide: Vec<u16>,
    },
}

impl From<Repr> for PathBuf {
    fn from(repr: Repr) -> Self {
        match repr {
            Repr::Text(text) => PathBuf::from(text),
            #[cfg(unix)]
            Repr::Raw { raw } => {
                use std::os::unix::ffi::OsStringExt;
                PathBuf::from(std::ffi::OsString::from_vec(raw))
            }
            #[cfg(windows)]
            Repr::Wide { wide } => {
                use std::os::windows::ffi::OsStringExt;
                PathBuf::from(std::ffi::OsString::from_wide(&wide))
            }
        }
    }
}

struct Wire<'a>(&'a Path);

impl Serialize for Wire<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some(text) = self.0.to_str() {
            return serializer.serialize_str(text);
        }
        let mut map = serializer.serialize_map(Some(1))?;
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            map.serialize_entry("raw", self.0.as_os_str().as_bytes())?;
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            let wide: Vec<u16> = self.0.as_os_str().encode_wide().collect();
            map.serialize_entry("wide", &wide)?;
        }
        map.end()
    }
}

pub(crate) fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    Wire(path).serialize(serializer)
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
    Repr::deserialize(deserializer).map(Into::into)
}

/// For `Option<PathBuf>` fields.
pub(crate) mod option {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(
        path: &Option<PathBuf>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match path {
            Some(path) => serializer.serialize_some(&Wire(path)),
            None => serializer.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<PathBuf>, D::Error> {
        Ok(Option::<Repr>::deserialize(deserializer)?.map(Into::into))
    }
}

/// For `Vec<PathBuf>` fields.
pub(crate) mod vec {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(
        paths: &[PathBuf],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(paths.iter().map(|path| Wire(path)))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<PathBuf>, D::Error> {
        Ok(Vec::<Repr>::deserialize(deserializer)?
            .into_iter()
            .map(Into::into)
            .collect())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
    struct Holder {
        #[serde(with = "super")]
        one: PathBuf,
        #[serde(with = "super::option")]
        maybe: Option<PathBuf>,
        #[serde(with = "super::vec")]
        many: Vec<PathBuf>,
    }

    #[test]
    fn utf8_paths_stay_plain_strings_and_other_paths_round_trip() {
        let odd = PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/\xff\xfe.txt".to_vec()));
        let holder = Holder {
            one: PathBuf::from("/tmp/a"),
            maybe: Some(odd.clone()),
            many: vec![odd.clone(), PathBuf::from("/b")],
        };
        let json = serde_json::to_string(&holder).unwrap();
        assert!(json.contains(r#""one":"/tmp/a""#), "{json}");
        assert_eq!(serde_json::from_str::<Holder>(&json).unwrap(), holder);
        let none = Holder {
            one: PathBuf::new(),
            maybe: None,
            many: vec![],
        };
        let json = serde_json::to_string(&none).unwrap();
        assert_eq!(serde_json::from_str::<Holder>(&json).unwrap(), none);
    }
}

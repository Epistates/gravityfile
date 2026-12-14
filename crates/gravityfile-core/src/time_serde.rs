//! Serde adapters for [`SystemTime`] that also handle times before 1970.
//!
//! Serde's own `SystemTime` support writes `{secs_since_epoch, nanos_since_epoch}`
//! with an unsigned seconds field and fails for anything before the Unix epoch,
//! which made one file with a 1959 modification time fail a whole export. These
//! adapters write the same two fields with signed seconds and non-negative
//! nanoseconds counted forward from them (so -1.5 s is `-2` and `500_000_000`).
//! Every time serde could already write is written identically, and everything
//! serde wrote still reads.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::de::Error as _;
use serde::ser::{Error as _, SerializeSeq};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Serialize, Deserialize)]
struct Repr {
    secs_since_epoch: i64,
    nanos_since_epoch: u32,
}

/// Serializes a time through its signed form.
pub struct Signed<'a>(pub &'a SystemTime);

impl Serialize for Signed<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let repr = match self.0.duration_since(UNIX_EPOCH) {
            Ok(after) => Repr {
                secs_since_epoch: i64::try_from(after.as_secs())
                    .map_err(|_| S::Error::custom("SystemTime out of range"))?,
                nanos_since_epoch: after.subsec_nanos(),
            },
            Err(error) => {
                let before = error.duration();
                let (secs, nanos) = match before.subsec_nanos() {
                    0 => (i128::from(before.as_secs()), 0),
                    nanos => (i128::from(before.as_secs()) + 1, 1_000_000_000 - nanos),
                };
                Repr {
                    secs_since_epoch: i64::try_from(-secs)
                        .map_err(|_| S::Error::custom("SystemTime out of range"))?,
                    nanos_since_epoch: nanos,
                }
            }
        };
        repr.serialize(serializer)
    }
}

/// Deserializes a time from its signed form; the owned counterpart of [`Signed`].
pub struct SignedOwned(pub SystemTime);

impl<'de> Deserialize<'de> for SignedOwned {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let repr = Repr::deserialize(deserializer)?;
        if repr.nanos_since_epoch >= 1_000_000_000 {
            return Err(D::Error::custom("nanos_since_epoch out of range"));
        }
        let nanos = Duration::new(0, repr.nanos_since_epoch);
        let time = match u64::try_from(repr.secs_since_epoch) {
            Ok(secs) => UNIX_EPOCH.checked_add(Duration::new(secs, repr.nanos_since_epoch)),
            Err(_) => UNIX_EPOCH
                .checked_sub(Duration::from_secs(repr.secs_since_epoch.unsigned_abs()))
                .and_then(|before| before.checked_add(nanos)),
        };
        time.map(Self)
            .ok_or_else(|| D::Error::custom("SystemTime out of range"))
    }
}

/// `#[serde(with = "gravityfile_core::time_serde")]` for a `SystemTime` field.
pub fn serialize<S: Serializer>(time: &SystemTime, serializer: S) -> Result<S::Ok, S::Error> {
    Signed(time).serialize(serializer)
}

/// See [`serialize`].
pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<SystemTime, D::Error> {
    SignedOwned::deserialize(deserializer).map(|time| time.0)
}

/// Adapter for an optional `(path, time)` pair, keeping its array shape.
pub mod optional_pair {
    use super::*;
    use crate::path_serde::PathRef;

    pub fn serialize<S: Serializer>(
        pair: &Option<(PathBuf, SystemTime)>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match pair {
            Some((path, time)) => serializer.serialize_some(&(PathRef(path), Signed(time))),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<(PathBuf, SystemTime)>, D::Error> {
        Ok(
            Option::<(crate::path_serde::OwnedPath, SignedOwned)>::deserialize(deserializer)?
                .map(|(path, time)| (path.0, time.0)),
        )
    }
}

/// Adapter for `(path, size, time)` lists, keeping their array shape.
pub mod triples {
    use super::*;
    use crate::path_serde::PathRef;

    pub fn serialize<S: Serializer>(
        values: &[(PathBuf, u64, SystemTime)],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(values.len()))?;
        for (path, size, time) in values {
            sequence.serialize_element(&(PathRef(path), size, Signed(time)))?;
        }
        sequence.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<(PathBuf, u64, SystemTime)>, D::Error> {
        Ok(
            Vec::<(crate::path_serde::OwnedPath, u64, SignedOwned)>::deserialize(deserializer)?
                .into_iter()
                .map(|(path, size, time)| (path.0, size, time.0))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Wrapped(#[serde(with = "super")] SystemTime);

    fn round_trip(time: SystemTime) -> SystemTime {
        let json = serde_json::to_string(&Wrapped(time)).unwrap();
        serde_json::from_str::<Wrapped>(&json).unwrap().0
    }

    #[test]
    fn times_before_and_after_the_epoch_round_trip() {
        for time in [
            UNIX_EPOCH,
            UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789),
            UNIX_EPOCH - Duration::from_secs(1),
            UNIX_EPOCH - Duration::new(1, 500_000_000),
            UNIX_EPOCH - Duration::new(378_691_200, 1),
            UNIX_EPOCH - Duration::from_nanos(1),
        ] {
            assert_eq!(round_trip(time), time, "{time:?}");
        }
    }

    #[test]
    fn the_written_form_matches_serde_for_times_serde_can_write() {
        let time = UNIX_EPOCH + Duration::new(7, 9);
        assert_eq!(
            serde_json::to_string(&Wrapped(time)).unwrap(),
            serde_json::to_string(&time).unwrap()
        );
        let before =
            serde_json::to_string(&Wrapped(UNIX_EPOCH - Duration::new(1, 500_000_000))).unwrap();
        assert_eq!(
            before,
            r#"{"secs_since_epoch":-2,"nanos_since_epoch":500000000}"#
        );
        // Files written before this adapter still read.
        let legacy: Wrapped =
            serde_json::from_str(r#"{"secs_since_epoch":5,"nanos_since_epoch":0}"#).unwrap();
        assert_eq!(legacy.0, UNIX_EPOCH + Duration::from_secs(5));
        assert!(
            serde_json::from_str::<Wrapped>(
                r#"{"secs_since_epoch":0,"nanos_since_epoch":1000000000}"#
            )
            .is_err()
        );
    }
}

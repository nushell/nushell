//! The IANA time zones dates carry, and the one place nushell looks zones up by name.
//!
//! A [`DateTime`](super::DateTime) stays `Copy` and small by holding a [`ZoneId`], a reference to
//! a zone interned for the life of the process, instead of a jiff `TimeZone`, which owns
//! reference-counted data. Only zones with an IANA name are interned, so there is one entry per
//! name the time zone database has, and the table stops growing at [`MAX_ZONES`].

use jiff::tz::{TimeZone, TimeZoneDatabase};
use std::{
    collections::HashMap,
    fmt,
    sync::{LazyLock, Mutex, PoisonError},
};

/// The most zones [`ZoneId::intern`] keeps. The time zone database has about 600 names; a
/// system's zoneinfo can add its `posix/` and `right/` copies.
const MAX_ZONES: usize = 4096;

/// The time zone an IANA name names, in any case. The system's zoneinfo is used when it has the
/// name, since it may be newer; otherwise the copy compiled into nushell, so every name jiff
/// bundles resolves on hosts with older or partial zoneinfo.
pub fn time_zone_named(name: &str) -> Option<TimeZone> {
    jiff::tz::db()
        .get(name)
        .or_else(|_| TimeZoneDatabase::bundled().get(name))
        .ok()
}

/// An interned IANA time zone and its name.
struct ZoneEntry {
    name: &'static str,
    time_zone: TimeZone,
}

/// The interned zones by name. Entries are leaked, so a [`ZoneId`] can point at one for the life
/// of the process.
static ZONES: LazyLock<Mutex<HashMap<&'static str, &'static ZoneEntry>>> =
    LazyLock::new(Default::default);

/// An IANA time zone interned for this process. Ids never leave the process: text and the
/// plugin protocol carry the zone's name.
#[derive(Clone, Copy)]
pub(super) struct ZoneId(&'static ZoneEntry);

impl ZoneId {
    /// The id of `time_zone`, or `None` when it has no IANA name (a fixed offset, a POSIX TZ
    /// string or an unknown zone) or the table is full.
    pub(super) fn intern(time_zone: &TimeZone) -> Option<Self> {
        let name = time_zone.iana_name()?;
        // A panic elsewhere while holding the lock leaves the map itself consistent.
        let mut zones = ZONES.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&entry) = zones.get(name) {
            return Some(Self(entry));
        }
        if zones.len() >= MAX_ZONES {
            return None;
        }
        let entry: &'static ZoneEntry = Box::leak(Box::new(ZoneEntry {
            name: Box::leak(name.into()),
            time_zone: time_zone.clone(),
        }));
        zones.insert(entry.name, entry);
        Some(Self(entry))
    }

    /// The zone's IANA name, as the time zone database spells it.
    pub(super) fn name(self) -> &'static str {
        self.0.name
    }

    /// The zone itself.
    pub(super) fn time_zone(self) -> &'static TimeZone {
        &self.0.time_zone
    }
}

/// Ids are interned, so two are equal exactly when they name the same zone.
impl PartialEq for ZoneId {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

impl Eq for ZoneId {}

impl fmt::Debug for ZoneId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

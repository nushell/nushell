//! Generated catalog packs (schema 1) and semantic diffing (`completion diff`).

use crate::spec::{Domain, Slot, SlotKind};
use std::collections::BTreeMap;

pub const SCHEMA: i64 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub path: Vec<String>,
    pub slots: Vec<(Slot, Option<Domain>)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Generated {
    pub routes: Vec<Route>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    RouteAdded(Vec<String>),
    RouteRemoved(Vec<String>),
    SlotAdded(Vec<String>),
    SlotRemoved(Vec<String>),
    SlotChanged {
        key: Vec<String>,
        was: String,
        now: String,
    },
}

impl Change {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::RouteAdded(_) => "route-added",
            Self::RouteRemoved(_) => "route-removed",
            Self::SlotAdded(_) => "slot-added",
            Self::SlotRemoved(_) => "slot-removed",
            Self::SlotChanged { .. } => "slot-changed",
        }
    }

    pub fn key(&self) -> &[String] {
        match self {
            Self::RouteAdded(k)
            | Self::RouteRemoved(k)
            | Self::SlotAdded(k)
            | Self::SlotRemoved(k)
            | Self::SlotChanged { key: k, .. } => k,
        }
    }
}

fn slot_shape(slot: &Slot, domain: Option<&Domain>) -> String {
    let kind = match slot.kind {
        SlotKind::Option => "option",
        SlotKind::Required => "required",
        SlotKind::Optional => "optional",
        SlotKind::Rest => "rest",
        SlotKind::Field => "field",
    };
    match domain {
        Some(d) => format!("{kind}:{d}"),
        None => format!("{kind}:switch"),
    }
}

pub fn diff(old: &Generated, new: &Generated) -> Vec<Change> {
    let old_map: BTreeMap<&[String], &Route> =
        old.routes.iter().map(|r| (r.path.as_slice(), r)).collect();
    let new_map: BTreeMap<&[String], &Route> =
        new.routes.iter().map(|r| (r.path.as_slice(), r)).collect();
    let mut changes = Vec::new();
    for (&path, route) in &old_map {
        let Some(next) = new_map.get(path) else {
            changes.push(Change::RouteRemoved(path.to_vec()));
            continue;
        };
        let old_slots: BTreeMap<&str, String> = route
            .slots
            .iter()
            .map(|(s, d)| (s.name.as_str(), slot_shape(s, d.as_ref())))
            .collect();
        let new_slots: BTreeMap<&str, String> = next
            .slots
            .iter()
            .map(|(s, d)| (s.name.as_str(), slot_shape(s, d.as_ref())))
            .collect();
        for (&name, was) in &old_slots {
            let mut key = path.to_vec();
            key.push(name.to_owned());
            match new_slots.get(name) {
                None => changes.push(Change::SlotRemoved(key)),
                Some(now) if now != was => changes.push(Change::SlotChanged {
                    key,
                    was: was.clone(),
                    now: now.clone(),
                }),
                Some(_) => {}
            }
        }
        for &name in new_slots.keys() {
            if !old_slots.contains_key(name) {
                let mut key = path.to_vec();
                key.push(name.to_owned());
                changes.push(Change::SlotAdded(key));
            }
        }
    }
    for &path in new_map.keys() {
        if !old_map.contains_key(path) {
            changes.push(Change::RouteAdded(path.to_vec()));
        }
    }
    changes
}

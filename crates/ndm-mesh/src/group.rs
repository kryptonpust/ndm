//! Who is in the group: an append-only log of signed entries.
//!
//! Every entry names the entries its author had seen last (`parents`), so the log is a graph
//! in which "before" and "at the same time" mean something without trusting anyone's clock.
//! Devices exchange entries in any order and all arrive at the same members:
//!
//! - an entry counts only if its author was allowed to make it, judged by what came before it
//!   (`Rename` and `Remove` of oneself need no admin); others are never stored;
//! - a removal always stands and is for good: no other entry, made at the same time or later,
//!   brings those keys back;
//! - what an admin does *at the same time* as another admin takes its rights away is void, so
//!   a stolen admin device cannot answer its removal with entries made to look older. The one
//!   exception are removals: two admins removing each other are both out. That fails closed;
//!   pairing again is the way back;
//! - of two role changes made at the same time the lower role wins.
//!
//! Renames carry no weight: a device may sign any number of them, so an entry that matters
//! never names one as a parent, and each device keeps only so many per author. Devices may
//! differ in which renames they hold; only names are affected.

use std::collections::{BTreeMap, HashMap, HashSet};

use ndm_proto::Role;
use serde::{Deserialize, Serialize};

use crate::MeshError;
use crate::identity::{DeviceId, DeviceKeys, Hybrid, Identity};

/// Version of the entry format.
const V: u32 = 1;
const CONTEXT: &str = "NDM-GROUP-ENTRY-V1";
/// Entries a log may have, renames not counted. A group of ten devices changes a few times
/// a year. Removals are taken beyond it: a full log must not keep a device in.
const MAX_ENTRIES: usize = if cfg!(test) { 40 } else { 2000 };
/// Renames a log takes from one device.
const MAX_RENAMES: usize = 64;
/// Removals a log takes of one device; admins apart from each other may each make one.
const MAX_REMOVES: usize = 8;
/// Entries taken from, or sent in, one message.
pub(crate) const MAX_PER_MESSAGE: usize = 4096;
/// Size of one entry as text (an `Add` carries both public keys).
const MAX_ENTRY_BYTES: usize = 16 << 10;
/// Longest device name in bytes.
const MAX_NAME: usize = 64;

/// Hash of an entry's body, hex. The first entry's is the group's id.
pub(crate) type EntryHash = String;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Op {
    /// The first entry: a group of one admin.
    Create {
        device: DeviceKeys,
        name: String,
    },
    Add {
        device: DeviceKeys,
        name: String,
        role: Role,
    },
    Rename {
        device: DeviceId,
        name: String,
    },
    SetRole {
        device: DeviceId,
        role: Role,
    },
    Remove {
        device: DeviceId,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Body {
    v: u32,
    /// The group (empty in the first entry).
    group: String,
    parents: Vec<EntryHash>,
    author: DeviceId,
    /// For people only; nothing is decided by it.
    at_ms: i64,
    /// Makes every group's first entry, and so its id, unique.
    nonce: String,
    #[serde(flatten)]
    op: Op,
}

/// An entry as stored and sent. `body` is signed as the exact text it is.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SignedEntry {
    body: String,
    sig: Hybrid,
}

/// A set of entry numbers.
#[derive(Clone, Default)]
struct Bits(Vec<u64>);

impl Bits {
    fn has(&self, i: usize) -> bool {
        self.0.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 == 1)
    }
    fn set(&mut self, i: usize) {
        if self.0.len() <= i / 64 {
            self.0.resize(i / 64 + 1, 0);
        }
        self.0[i / 64] |= 1 << (i % 64);
    }
    fn union(&mut self, o: &Bits) {
        if self.0.len() < o.0.len() {
            self.0.resize(o.0.len(), 0);
        }
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            *a |= b;
        }
    }
}

#[derive(Clone)]
struct Entry {
    hash: EntryHash,
    body: Body,
    signed: SignedEntry,
    /// One more than the deepest parent.
    depth: u32,
    /// Everything before this entry.
    before: Bits,
}

/// A device that is, or was, in the group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// Its public keys.
    pub keys: DeviceKeys,
    /// Its name.
    pub name: String,
    /// What it may do.
    pub role: Role,
    /// It was taken out, for good.
    pub removed: bool,
}

impl Device {
    /// Its id.
    pub fn id(&self) -> DeviceId {
        self.keys.id()
    }
}

/// The devices, by id. Removed ones are kept, marked.
pub(crate) type Members = BTreeMap<DeviceId, Device>;

#[derive(Clone, Default)]
pub(crate) struct GroupLog {
    entries: Vec<Entry>,
    index: HashMap<EntryHash, usize>,
    members: Members,
    /// Keys of every device an entry let in, to check a signature before anything costly.
    keys: HashMap<DeviceId, DeviceKeys>,
    /// Devices an entry ever made admin.
    admins: HashSet<DeviceId>,
    /// Entries but renames.
    weighty: usize,
    /// Renames by author.
    renames: HashMap<DeviceId, usize>,
    /// Removals by target.
    removes: HashMap<DeviceId, usize>,
}

/// Entries of one message that are not taken (yet), by hash: beyond a cap, or after one that
/// is. An entry that matters and names them as parents brings them in: a device with an older
/// NDM names renames, too, and two logs may be full of different ones.
#[derive(Default)]
pub(crate) struct Held(HashMap<EntryHash, SignedEntry>);

/// Why an entry was not taken.
enum Why {
    /// Beyond a cap.
    Full,
    /// An entry before it is not here.
    Missing,
    Bad(MeshError),
}

impl From<MeshError> for Why {
    fn from(e: MeshError) -> Self {
        Why::Bad(e)
    }
}

fn bad_entry(m: &str) -> MeshError {
    MeshError::Protocol(format!("group entry: {m}"))
}

fn hash_of(signed: &SignedEntry) -> EntryHash {
    let mut h = blake3::Hasher::new_derive_key("NDM mesh v1 group entry");
    h.update(signed.body.as_bytes());
    h.finalize().to_hex().to_string()
}

/// The first of `entries` that fit in `bytes` together; at least one.
pub(crate) fn batch_len(entries: &[SignedEntry], bytes: usize) -> usize {
    let mut used = 0;
    let fits = |e: &&SignedEntry| {
        // Quotes are escaped, and there are two signatures.
        used += e.body.len() * 5 / 4 + 4700;
        used <= bytes
    };
    let n = entries
        .iter()
        .take(MAX_PER_MESSAGE)
        .take_while(fits)
        .count();
    n.max(1).min(entries.len())
}

/// A name people can type and that cannot disturb a terminal.
pub(crate) fn clean_name(name: &str) -> Result<String, MeshError> {
    let name = name.trim();
    if name.is_empty() || name.len() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(MeshError::Input(format!(
            "a device name has 1 to {MAX_NAME} characters"
        )));
    }
    Ok(name.to_owned())
}

impl GroupLog {
    /// A new group with this device as its only member and admin.
    pub fn create(me: &Identity, name: &str) -> Result<Self, MeshError> {
        let mut log = Self::default();
        log.append(
            me,
            Op::Create {
                device: me.public().clone(),
                name: clean_name(name)?,
            },
        )?;
        Ok(log)
    }

    /// Rebuild from entries (stored, or received while pairing). `None` if there are none.
    /// Every signature is checked again. The caps do not apply: these were taken before.
    pub fn from_entries(entries: Vec<SignedEntry>) -> Result<Option<Self>, MeshError> {
        if entries.is_empty() {
            return Ok(None);
        }
        let mut log = Self::default();
        for e in entries {
            match log.insert(e, false) {
                Ok(_) => {}
                Err(Why::Bad(e)) => return Err(e),
                Err(_) => return Err(bad_entry("an entry before it is missing")),
            }
        }
        Ok(Some(log))
    }

    /// The group's id.
    pub fn id(&self) -> &str {
        self.entries.first().map_or("", |e| &e.hash)
    }

    pub fn members(&self) -> &Members {
        &self.members
    }

    /// The hashes of all entries.
    pub fn hashes(&self) -> Vec<EntryHash> {
        self.entries.iter().map(|e| e.hash.clone()).collect()
    }

    /// How many entries there are.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The entries that prove who is in the group, parents first: all but the renames that
    /// no other entry names.
    pub fn proof(&self) -> Vec<SignedEntry> {
        let mut needed = Bits::default();
        for (i, e) in self.entries.iter().enumerate() {
            if !matches!(e.body.op, Op::Rename { .. }) {
                needed.union(&e.before);
                needed.set(i);
            }
        }
        self.entries
            .iter()
            .enumerate()
            .filter(|(i, _)| needed.has(*i))
            .map(|(_, e)| e.signed.clone())
            .collect()
    }

    /// All entries but those in `have`, parents first.
    pub fn missing_from(&self, have: &[EntryHash]) -> Vec<SignedEntry> {
        let have: HashSet<_> = have.iter().collect();
        self.entries
            .iter()
            .filter(|e| !have.contains(&e.hash))
            .map(|e| e.signed.clone())
            .collect()
    }

    /// The entries with these hashes, parents first.
    pub fn pick(&self, want: &[EntryHash]) -> Vec<SignedEntry> {
        let want: HashSet<_> = want.iter().collect();
        self.entries
            .iter()
            .filter(|e| want.contains(&e.hash))
            .map(|e| e.signed.clone())
            .collect()
    }

    /// Of these hashes, the ones not in the log.
    pub fn unknown(&self, have: Vec<EntryHash>) -> Vec<EntryHash> {
        have.into_iter()
            .filter(|h| !self.index.contains_key(h))
            .take(MAX_PER_MESSAGE)
            .collect()
    }

    /// Take over the entries that are new and valid; returns those, with their hashes.
    /// Invalid ones are skipped (and logged): one bad entry must not keep the others out.
    pub fn merge(&mut self, entries: &[SignedEntry]) -> Vec<(EntryHash, SignedEntry)> {
        self.merge_part(entries, &mut Held::default())
    }

    /// [`Self::merge`] for one part of a message; `held` goes from each part to the next.
    pub fn merge_part(
        &mut self,
        entries: &[SignedEntry],
        held: &mut Held,
    ) -> Vec<(EntryHash, SignedEntry)> {
        let mut new = Vec::new();
        for e in entries {
            match self.insert(e.clone(), true) {
                Ok(Some(hash)) => new.push((hash, e.clone())),
                Ok(None) => {}
                Err(Why::Full) => {
                    held.0.insert(hash_of(e), e.clone());
                }
                Err(Why::Missing) => self.after_held(e, held, &mut new),
                Err(Why::Bad(err)) => tracing::warn!(error = %err, "ignored a group entry"),
            }
        }
        new
    }

    /// An entry whose parents are not all here. If they were held back and it matters, take
    /// them in first; if it is one more rename, hold it back as well.
    fn after_held(
        &mut self,
        e: &SignedEntry,
        held: &mut Held,
        new: &mut Vec<(EntryHash, SignedEntry)>,
    ) {
        let ignore = || tracing::warn!("ignored a group entry: an entry before it is missing");
        let Ok(body) = serde_json::from_str::<Body>(&e.body) else {
            return ignore();
        };
        let missing = |p: &&EntryHash| !self.index.contains_key(*p);
        let mut wanted: Vec<_> = body.parents.iter().filter(missing).cloned().collect();
        if !wanted.iter().all(|p| held.0.contains_key(p)) {
            return ignore();
        }
        if matches!(body.op, Op::Rename { .. }) {
            held.0.insert(hash_of(e), e.clone());
            return;
        }
        // Only for an admin, past or present: others could bring in any number this way.
        let signed_by_admin = self.admins.contains(&body.author)
            && self
                .keys
                .get(&body.author)
                .is_some_and(|k| k.verify(CONTEXT, e.body.as_bytes(), &e.sig).is_ok());
        if !signed_by_admin {
            return ignore();
        }
        // Parents first; a chain of them can be long.
        while let Some(h) = wanted.last().cloned() {
            let Some(p) = held.0.get(&h) else {
                wanted.pop();
                continue;
            };
            let more: Vec<_> = serde_json::from_str::<Body>(&p.body)
                .map(|b| b.parents)
                .unwrap_or_default()
                .into_iter()
                .filter(|h| held.0.contains_key(h))
                .collect();
            if more.is_empty() {
                wanted.pop();
                if let Some(p) = held.0.remove(&h)
                    && let Ok(Some(hash)) = self.insert(p.clone(), false)
                {
                    new.push((hash, p));
                }
            } else {
                wanted.extend(more);
            }
        }
        match self.insert(e.clone(), true) {
            Ok(Some(hash)) => new.push((hash, e.clone())),
            Err(Why::Full) => {
                held.0.insert(hash_of(e), e.clone());
            }
            _ => ignore(),
        }
    }

    pub fn add(
        &mut self,
        me: &Identity,
        device: DeviceKeys,
        name: &str,
        role: Role,
    ) -> Result<(EntryHash, SignedEntry), MeshError> {
        let name = clean_name(name)?;
        self.append(me, Op::Add { device, name, role })
    }

    pub fn rename(
        &mut self,
        me: &Identity,
        device: DeviceId,
        name: &str,
    ) -> Result<(EntryHash, SignedEntry), MeshError> {
        let name = clean_name(name)?;
        self.append(me, Op::Rename { device, name })
    }

    pub fn set_role(
        &mut self,
        me: &Identity,
        device: DeviceId,
        role: Role,
    ) -> Result<(EntryHash, SignedEntry), MeshError> {
        self.append(me, Op::SetRole { device, role })
    }

    pub fn remove(
        &mut self,
        me: &Identity,
        device: DeviceId,
    ) -> Result<(EntryHash, SignedEntry), MeshError> {
        self.append(me, Op::Remove { device })
    }

    /// Sign `op` on top of everything known that matters.
    fn append(&mut self, me: &Identity, op: Op) -> Result<(EntryHash, SignedEntry), MeshError> {
        let renaming = matches!(op, Op::Rename { .. });
        let parents = self.parents(&op);
        let signed = self.sign(me, op, parents)?;
        let hash = match self.insert(signed.clone(), true) {
            Ok(Some(hash)) => hash,
            Ok(None) => return Err(MeshError::Protocol("the entry exists".into())),
            Err(Why::Full) if renaming => {
                return Err(MeshError::Refused(format!(
                    "this device has given {MAX_RENAMES} names, the most one may"
                )));
            }
            Err(Why::Full) => return Err(MeshError::Refused("the group log is full".into())),
            Err(Why::Missing) => return Err(bad_entry("an entry before it is missing")),
            Err(Why::Bad(e)) => return Err(e),
        };
        Ok((hash, signed))
    }

    fn sign(
        &self,
        me: &Identity,
        op: Op,
        parents: Vec<EntryHash>,
    ) -> Result<SignedEntry, MeshError> {
        let body = serde_json::to_string(&Body {
            v: V,
            group: self.id().to_owned(),
            parents,
            author: me.id(),
            at_ms: ndm_store::now_ms(),
            nonce: hex::encode(crate::random::<16>()?),
            op,
        })?;
        let sig = me.sign(CONTEXT, body.as_bytes())?;
        Ok(SignedEntry { body, sig })
    }

    /// What a new entry names as seen: the entries nothing but renames come after. A rename
    /// also names the last ones of the same device, so that the later name wins.
    fn parents(&self, op: &Op) -> Vec<EntryHash> {
        let renames_of = |e: &Entry, of: Option<DeviceId>| match e.body.op {
            Op::Rename { device, .. } => of.is_none_or(|of| of == device),
            _ => false,
        };
        let mut seen = Bits::default();
        for e in self.entries.iter().filter(|e| !renames_of(e, None)) {
            seen.union(&e.before);
        }
        let mut parents: Vec<_> = (0..self.entries.len())
            .filter(|&i| !seen.has(i) && !renames_of(&self.entries[i], None))
            .collect();
        if let Op::Rename { device, .. } = op {
            let same: Vec<_> = (0..self.entries.len())
                .filter(|&i| renames_of(&self.entries[i], Some(*device)))
                .collect();
            for &i in &same {
                seen.union(&self.entries[i].before);
            }
            parents.extend(same.into_iter().filter(|&i| !seen.has(i)));
        }
        parents
            .into_iter()
            .map(|i| self.entries[i].hash.clone())
            .collect()
    }

    /// Whether a cap keeps this entry out.
    fn is_full(&self, body: &Body) -> bool {
        let count = |m: &HashMap<DeviceId, usize>, d| m.get(d).copied().unwrap_or(0);
        match &body.op {
            Op::Rename { .. } => count(&self.renames, &body.author) >= MAX_RENAMES,
            Op::Remove { device } => count(&self.removes, device) >= MAX_REMOVES,
            _ => self.weighty >= MAX_ENTRIES,
        }
    }

    /// Check an entry and take it in. `None` if it is known already. `capped`: it is new to
    /// this device, so the caps apply.
    fn insert(&mut self, signed: SignedEntry, capped: bool) -> Result<Option<EntryHash>, Why> {
        let bad = |m: &str| Err(Why::Bad(bad_entry(m)));
        if signed.body.len() > MAX_ENTRY_BYTES {
            return bad("too large");
        }
        let hash = hash_of(&signed);
        if self.index.contains_key(&hash) {
            return Ok(None);
        }
        let body: Body = serde_json::from_str(&signed.body).map_err(MeshError::from)?;
        if body.v != V {
            return bad("made by a newer version of NDM");
        }
        let (mut before, mut depth) = (Bits::default(), 0);
        for p in &body.parents {
            let Some(&i) = self.index.get(p) else {
                return Err(Why::Missing);
            };
            before.union(&self.entries[i].before);
            before.set(i);
            depth = depth.max(self.entries[i].depth + 1);
        }
        if let Op::Create { device, name } = &body.op {
            if !self.entries.is_empty() || !body.parents.is_empty() || !body.group.is_empty() {
                return bad("a second beginning");
            }
            if device.id() != body.author || clean_name(name)? != *name {
                return bad("not a valid beginning");
            }
            device.verify(CONTEXT, signed.body.as_bytes(), &signed.sig)?;
        } else {
            if body.parents.is_empty() || body.group != self.id() {
                return bad("of another group");
            }
            // The cheap checks first: working out who was in the group costs the most.
            let Some(keys) = self.keys.get(&body.author) else {
                return bad("its author was not in the group");
            };
            if capped && self.is_full(&body) {
                return Err(Why::Full);
            }
            keys.verify(CONTEXT, signed.body.as_bytes(), &signed.sig)?;
            let then = self.eval(Some(&before));
            let author = match then.get(&body.author) {
                Some(a) if !a.removed => a,
                _ => return bad("its author was not in the group"),
            };
            allowed(&then, author, &body.op)?;
        }
        self.count(&body);
        self.index.insert(hash.clone(), self.entries.len());
        self.entries.push(Entry {
            hash: hash.clone(),
            body,
            signed,
            depth,
            before,
        });
        self.members = self.eval(None);
        Ok(Some(hash))
    }

    /// Keep the counts and keys up to date with an entry that was taken.
    fn count(&mut self, body: &Body) {
        if let Op::Rename { .. } = body.op {
            *self.renames.entry(body.author).or_default() += 1;
            return;
        }
        self.weighty += 1;
        match &body.op {
            Op::Create { device, .. } => {
                self.keys.insert(device.id(), device.clone());
                self.admins.insert(device.id());
            }
            Op::Add { device, role, .. } => {
                self.keys.insert(device.id(), device.clone());
                if *role == Role::Admin {
                    self.admins.insert(device.id());
                }
            }
            Op::SetRole {
                device,
                role: Role::Admin,
            } => {
                self.admins.insert(*device);
            }
            Op::Remove { device } => *self.removes.entry(*device).or_default() += 1,
            Op::SetRole { .. } | Op::Rename { .. } => {}
        }
    }

    /// Neither came before the other.
    fn concurrent(&self, a: usize, b: usize) -> bool {
        a != b && !self.entries[a].before.has(b) && !self.entries[b].before.has(a)
    }

    /// The members according to the entries in `only` (a set that contains everything before
    /// each of its entries), or to all.
    fn eval(&self, only: Option<&Bits>) -> Members {
        let mut order: Vec<usize> = (0..self.entries.len())
            .filter(|&i| only.is_none_or(|o| o.has(i)))
            .collect();
        order.sort_by(|&a, &b| {
            let key = |i: usize| (self.entries[i].depth, &self.entries[i].hash);
            key(a).cmp(&key(b))
        });
        // Entries that lower a role or remove: they always stand.
        let lowering: Vec<(usize, DeviceId, Option<Role>)> = order
            .iter()
            .filter_map(|&i| match &self.entries[i].body.op {
                Op::Remove { device } => Some((i, *device, None)),
                Op::SetRole { device, role } => Some((i, *device, Some(*role))),
                _ => None,
            })
            .collect();
        let mut m = Members::new();
        for i in order {
            let e = &self.entries[i];
            let author = e.body.author;
            let is_removal = matches!(e.body.op, Op::Remove { .. });
            let is_demotion = matches!(&e.body.op, Op::SetRole { device, role }
                if m.get(device).is_some_and(|d| *role < d.role));
            // A device's name for itself takes no rights.
            let own_name = matches!(&e.body.op, Op::Rename { device, .. } if *device == author);
            let void = !is_removal
                && !is_demotion
                && !own_name
                && lowering.iter().any(|&(l, who, to)| {
                    who == author && to < Some(Role::Admin) && self.concurrent(i, l)
                });
            // Added by an entry that turned out void: what it did is void too.
            let unknown = !m.contains_key(&author) && !matches!(e.body.op, Op::Create { .. });
            if void || (unknown && !is_removal) {
                continue;
            }
            match &e.body.op {
                Op::Create { device, name } => {
                    m.insert(device.id(), member(device, name, Role::Admin));
                }
                Op::Add { device, name, role } => {
                    m.entry(device.id())
                        .or_insert_with(|| member(device, name, *role));
                }
                Op::Rename { device, name } => {
                    if let Some(d) = m.get_mut(device) {
                        d.name.clone_from(name);
                    }
                }
                Op::SetRole { device, role } => {
                    let outranked = lowering.iter().any(|&(l, who, to)| {
                        who == *device && to < Some(*role) && self.concurrent(i, l)
                    });
                    if !outranked && let Some(d) = m.get_mut(device) {
                        d.role = *role;
                    }
                }
                Op::Remove { .. } => {}
            }
        }
        for (_, who, to) in lowering {
            if to.is_none()
                && let Some(d) = m.get_mut(&who)
            {
                d.removed = true;
            }
        }
        m
    }
}

fn member(keys: &DeviceKeys, name: &str, role: Role) -> Device {
    Device {
        keys: keys.clone(),
        name: name.to_owned(),
        role,
        removed: false,
    }
}

/// Whether `author` may do `op` when the members are `then`.
fn allowed(then: &Members, author: &Device, op: &Op) -> Result<(), MeshError> {
    let target = match op {
        Op::Create { .. } => return Err(MeshError::Protocol("a second beginning".into())),
        Op::Add { device, name, .. } => {
            if clean_name(name)? != *name || then.contains_key(&device.id()) {
                return Err(MeshError::Protocol(
                    "that device is or was in the group already".into(),
                ));
            }
            None
        }
        Op::Rename { device, name } => {
            if clean_name(name)? != *name {
                return Err(MeshError::Protocol("not a valid name".into()));
            }
            Some(device)
        }
        Op::SetRole { device, .. } | Op::Remove { device } => Some(device),
    };
    if let Some(t) = target
        && then.get(t).is_none_or(|d| d.removed)
    {
        return Err(MeshError::Input("no such device in the group".into()));
    }
    let own = target == Some(&author.id()) && !matches!(op, Op::SetRole { .. });
    if author.role == Role::Admin || own {
        Ok(())
    } else {
        Err(MeshError::Refused(
            "only a device with the role admin may change the group".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> Identity {
        Identity::generate().expect("keys")
    }

    /// A second device's copy of a log.
    fn copy(log: &GroupLog) -> GroupLog {
        GroupLog::from_entries(log.missing_from(&[]))
            .expect("valid")
            .expect("not empty")
    }

    /// Exchange entries until both have all, in both orders, and compare.
    fn sync(a: &mut GroupLog, b: &mut GroupLog) {
        let to_b = a.missing_from(&b.hashes());
        let to_a = b.missing_from(&a.hashes());
        b.merge(&to_b);
        a.merge(&to_a);
        assert_eq!(a.members(), b.members(), "the same entries, the same group");
    }

    /// Three admins (a made the group) with a copy each.
    fn three() -> ([Identity; 3], [GroupLog; 3]) {
        let ids = [id(), id(), id()];
        let mut a = GroupLog::create(&ids[0], "a").expect("create");
        for (i, n) in [(1, "b"), (2, "c")] {
            a.add(&ids[0], ids[i].public().clone(), n, Role::Admin)
                .expect("add");
        }
        let (b, c) = (copy(&a), copy(&a));
        (ids, [a, b, c])
    }

    fn active(log: &GroupLog) -> Vec<&str> {
        let mut v: Vec<_> = log
            .members()
            .values()
            .filter(|d| !d.removed)
            .map(|d| d.name.as_str())
            .collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn roles_decide_who_may_change_the_group() {
        let (a, b, x) = (id(), id(), id());
        let mut log = GroupLog::create(&a, "pc").expect("create");
        log.add(&a, b.public().clone(), "phone", Role::Member)
            .expect("add");
        assert!(log.add(&b, x.public().clone(), "x", Role::Member).is_err());
        assert!(log.remove(&b, a.id()).is_err());
        assert!(log.set_role(&b, b.id(), Role::Admin).is_err());
        log.rename(&b, b.id(), "my phone")
            .expect("its own name is its own");
        assert!(log.rename(&b, a.id(), "yours").is_err());
        assert!(log.rename(&a, b.id(), "a\nb").is_err());
        // A stranger's entry, or one of another group, is not taken.
        assert!(log.rename(&x, x.id(), "x").is_err());
        let mut other = GroupLog::create(&a, "pc").expect("create");
        assert_ne!(other.id(), log.id());
        assert!(log.merge(&other.missing_from(&[])).is_empty());
        let e = other
            .add(&a, x.public().clone(), "x", Role::Admin)
            .expect("add");
        assert!(log.merge(&[e.1]).is_empty());
        assert_eq!(active(&log), ["my phone", "pc"]);
        log.remove(&b, b.id()).expect("may leave");
        assert_eq!(active(&log), ["pc"]);
        assert!(log.rename(&b, b.id(), "back").is_err());
        assert!(
            log.add(&a, b.public().clone(), "phone", Role::Member)
                .is_err(),
            "removed keys never come back"
        );
    }

    #[test]
    fn a_changed_entry_is_refused() {
        let (a, b) = (id(), id());
        let mut log = GroupLog::create(&a, "a").expect("create");
        let mut there = copy(&log);
        let (_, e) = log
            .add(&a, b.public().clone(), "b", Role::ReceiveOnly)
            .expect("add");
        let mut forged = e.clone();
        forged.body = e.body.replace("receive-only", "admin");
        assert_ne!(forged.body, e.body);
        assert!(there.merge(&[forged]).is_empty());
        // Signed by another device's keys in the author's name.
        let mut forged = e.clone();
        forged.sig = b.sign(CONTEXT, e.body.as_bytes()).expect("sign");
        assert!(there.merge(&[forged]).is_empty());
        assert_eq!(there.merge(&[e]).len(), 1);
    }

    #[test]
    fn removal_wins_over_what_happens_at_the_same_time() {
        let ([ia, ib, ic], [mut a, mut b, mut c]) = three();
        // While a removes c, b renames c and gives it another role.
        a.remove(&ia, ic.id()).expect("remove");
        b.rename(&ib, ic.id(), "c2").expect("rename");
        b.set_role(&ib, ic.id(), Role::Admin).expect("role");
        // And c, not knowing, lets in a friend and makes itself comfortable.
        let friend = id();
        c.add(&ic, friend.public().clone(), "friend", Role::Admin)
            .expect("add");
        c.add(&friend, id().public().clone(), "friend's", Role::Member)
            .expect("add");
        sync(&mut a, &mut b);
        sync(&mut a, &mut c);
        sync(&mut b, &mut c);
        assert_eq!(active(&a), ["a", "b"], "c and all it let in are out");
    }

    #[test]
    fn two_devices_adding_the_same_one_while_a_third_removes_it() {
        let ([ia, ib, ic], [mut a, mut b, mut c]) = three();
        let d = id();
        a.add(&ia, d.public().clone(), "d", Role::Member)
            .expect("add");
        b.add(&ib, d.public().clone(), "d too", Role::Admin)
            .expect("add at the same time");
        sync(&mut a, &mut c);
        c.remove(&ic, d.id()).expect("remove");
        sync(&mut a, &mut b);
        sync(&mut b, &mut c);
        sync(&mut a, &mut c);
        assert_eq!(active(&a), ["a", "b", "c"]);
    }

    #[test]
    fn losing_the_admin_role_voids_what_was_done_meanwhile() {
        let ([ia, _ib, ic], [mut a, _, mut c]) = three();
        a.set_role(&ia, ic.id(), Role::Member).expect("demote");
        c.add(&ic, id().public().clone(), "friend", Role::Admin)
            .expect("add");
        c.set_role(&ic, ic.id(), Role::Admin).expect("role");
        sync(&mut a, &mut c);
        assert_eq!(active(&c), ["a", "b", "c"]);
        assert_eq!(c.members()[&ic.id()].role, Role::Member);
        // Given back later, it counts again.
        a.set_role(&ia, ic.id(), Role::Admin).expect("promote");
        sync(&mut a, &mut c);
        c.add(&ic, id().public().clone(), "late", Role::Member)
            .expect("add");
        sync(&mut a, &mut c);
        assert_eq!(active(&a), ["a", "b", "c", "late"]);
    }

    #[test]
    fn admins_removing_each_other_are_both_out() {
        let ([ia, ib, _], [mut a, mut b, mut c]) = three();
        a.remove(&ia, ib.id()).expect("remove");
        b.remove(&ib, ia.id()).expect("remove");
        sync(&mut a, &mut b);
        sync(&mut c, &mut a);
        assert_eq!(active(&c), ["c"]);
    }

    #[test]
    fn a_removed_admin_cannot_backdate() {
        let ([ia, _, ic], [mut a, _, c]) = three();
        a.remove(&ia, ic.id()).expect("remove");
        // Entries that pretend not to know of the removal: only a removal gets through.
        let old = c.parents(&Op::Remove { device: ia.id() });
        let spy = Op::Add {
            device: id().public().clone(),
            name: "spy".into(),
            role: Role::Admin,
        };
        let e = c.sign(&ic, spy.clone(), old).expect("sign");
        a.merge(&[e]);
        // One that admits to knowing is not even stored.
        let parents = a.parents(&spy);
        let e = c.sign(&ic, spy, parents).expect("sign");
        assert!(a.merge(&[e]).is_empty());
        assert_eq!(active(&a), ["a", "b"]);
    }

    /// An entry as an older NDM signed it, after everything it knew, renames too. No caps.
    fn old(log: &mut GroupLog, me: &Identity, op: Op) -> SignedEntry {
        let inner: HashSet<_> = log.entries.iter().flat_map(|e| &e.body.parents).collect();
        let heads = log.entries.iter().map(|e| &e.hash);
        let heads = heads.filter(|h| !inner.contains(h)).cloned().collect();
        let e = log.sign(me, op, heads).expect("sign");
        assert!(matches!(log.insert(e.clone(), false), Ok(Some(_))));
        e
    }

    fn renamed(of: &Identity, to: usize) -> Op {
        Op::Rename {
            device: of.id(),
            name: format!("name {to}"),
        }
    }

    /// An admin and a member.
    fn two() -> (Identity, Identity, GroupLog) {
        let (a, b) = (id(), id());
        let mut log = GroupLog::create(&a, "a").expect("create");
        log.add(&a, b.public().clone(), "b", Role::Member)
            .expect("add");
        (a, b, log)
    }

    #[test]
    fn a_device_has_only_so_many_names() {
        let (a, b, mut log) = two();
        let mut there = copy(&log);
        for i in 0..MAX_RENAMES {
            log.rename(&b, b.id(), &format!("b{i}")).expect("rename");
        }
        let e = log.rename(&b, b.id(), "once more");
        assert!(matches!(e, Err(MeshError::Refused(_))), "{:?}", e.err());
        assert_eq!(there.merge(&log.missing_from(&[])).len(), MAX_RENAMES);
        // One signed anyway is not taken, neither is what names it.
        let e = log.sign(&b, renamed(&b, 0), log.parents(&renamed(&b, 0)));
        assert!(there.merge(&[e.expect("sign")]).is_empty());
        // Others still have theirs.
        there.rename(&a, b.id(), "b of a").expect("rename");
    }

    #[test]
    fn a_rename_is_never_before_an_entry_that_matters() {
        let (a, b, mut log) = two();
        let mut other = copy(&log);
        // Two copies hold different names of b, so nothing that names one gets across.
        let (_, one) = log.rename(&b, b.id(), "one").expect("rename");
        let (_, two) = other.rename(&b, b.id(), "two").expect("rename");
        let (_, gone) = log.remove(&a, b.id()).expect("remove");
        let body: Body = serde_json::from_str(&gone.body).expect("body");
        assert!(!body.parents.contains(&hash_of(&one)));
        assert!(!body.parents.contains(&hash_of(&two)));
        assert_eq!(other.merge(&[gone]).len(), 1);
        assert_eq!(active(&other), ["a"]);
    }

    #[test]
    fn a_full_log_still_lets_devices_be_removed() {
        let (a, b, mut log) = two();
        let mut there = copy(&log);
        while log.weighty < MAX_ENTRIES {
            log.add(&a, id().public().clone(), "x", Role::Member)
                .expect("add");
        }
        assert!(
            log.add(&a, id().public().clone(), "y", Role::Member)
                .is_err()
        );
        log.rename(&b, b.id(), "still").expect("not counted");
        log.remove(&a, b.id()).expect("remove");
        there.merge(&log.missing_from(&[]));
        assert_eq!(there.members(), log.members());
        assert!(there.members()[&b.id()].removed);
    }

    #[test]
    fn a_device_is_removed_only_so_often() {
        let (_, b, mut log) = two();
        // It leaves again and again, each time as if it had not before.
        let parents = log.parents(&Op::Remove { device: b.id() });
        let all: Vec<_> = (0..MAX_REMOVES + 3)
            .map(|_| {
                log.sign(&b, Op::Remove { device: b.id() }, parents.clone())
                    .expect("sign")
            })
            .collect();
        assert_eq!(log.merge(&all).len(), MAX_REMOVES);
    }

    #[test]
    fn a_log_full_of_names_can_be_used_again() {
        let (a, b, mut log) = two();
        let mut there = copy(&log);
        let mut fresh = copy(&log);
        for i in 0..MAX_RENAMES + MAX_ENTRIES {
            old(&mut log, &b, renamed(&b, i));
        }
        let mut loaded = copy(&log);
        assert_eq!(loaded.len(), log.len());
        // The names alone go no further than the cap.
        assert_eq!(there.merge(&log.missing_from(&[])).len(), MAX_RENAMES);
        // A removal made now names none of them, so it reaches every copy.
        let (_, gone) = loaded.remove(&a, b.id()).expect("remove");
        assert_eq!(there.merge(std::slice::from_ref(&gone)).len(), 1);
        assert_eq!(fresh.merge(&[gone]).len(), 1);
        assert_eq!(active(&there), ["a"]);
    }

    #[test]
    fn what_an_older_device_wrote_after_many_names_is_taken() {
        let (a, b, mut log) = two();
        let mut there = copy(&log);
        for i in 0..MAX_RENAMES + 5 {
            old(&mut log, &b, renamed(&b, i));
        }
        let add = |d: &Identity| Op::Add {
            device: d.public().clone(),
            name: "c".into(),
            role: Role::Member,
        };
        // Not for a member's entry, which would let anybody bring in any number.
        let mut tried = copy(&log);
        let leave = old(&mut tried, &b, Op::Remove { device: b.id() });
        let mut other = copy(&there);
        let mut all = log.missing_from(&[]);
        all.push(leave);
        assert_eq!(other.merge(&all).len(), MAX_RENAMES);
        // An admin's does.
        old(&mut log, &a, add(&id()));
        assert_eq!(
            there.merge(&log.missing_from(&there.hashes())).len(),
            MAX_RENAMES + 6
        );
        assert_eq!(there.members(), log.members());
    }

    #[test]
    fn a_devices_own_name_outlives_a_change_of_its_role() {
        let (a, b, mut log) = two();
        let mut there = copy(&log);
        log.rename(&b, b.id(), "mine").expect("rename");
        there.set_role(&a, b.id(), Role::ReceiveOnly).expect("role");
        sync(&mut log, &mut there);
        assert_eq!(active(&log), ["a", "mine"]);
    }
}

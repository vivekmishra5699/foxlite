//! The profile list and its rules, without WebKit or Tauri: what a profile
//! is, how the list is stored in `settings.json`, adding / renaming /
//! deleting, and what may move between profiles.

use serde::{Deserialize, Serialize};

use crate::strip::GROUP_COLORS;

/// The built-in profile: WebKit's default data store, so people who never
/// add a profile keep exactly what they had. Can't be deleted.
pub const DEFAULT: u64 = 0;

/// Names a WebKit data store (`WKWebsiteDataStore dataStoreForIdentifier:`).
pub type StoreId = [u8; 16];

const DEFAULT_NAME: &str = "Personal";
const MAX_NAME: usize = 40;

/// How many profiles there may be — a menu's worth.
pub const MAX_PROFILES: usize = 20;

#[derive(Clone, PartialEq, Debug)]
pub struct Profile {
    /// Random and never handed out again, so history or a saved window of a
    /// deleted profile can't turn up in a new one. Below 2^53 (JavaScript
    /// reads it as a number). `DEFAULT` for the built-in one.
    pub id: u64,
    pub name: String,
    /// One of `strip::GROUP_COLORS`.
    pub color: String,
    /// Its data store; `None` = WebKit's default one (the built-in profile,
    /// and only that one).
    pub store: Option<StoreId>,
}

/// A profile as pages and menus see it: never the store identifier.
#[derive(Clone, Serialize, PartialEq, Debug)]
pub struct ProfileView {
    pub id: u64,
    pub name: String,
    pub color: String,
}

/// Every profile (the built-in one first), and the data stores of deleted
/// ones that WebKit still has to remove (`profiles::init`).
///
/// Read leniently (`From<Value>`): a hand-edited mistake costs that one
/// entry, not the settings file it is in.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(from = "serde_json::Value", into = "File")]
pub struct Profiles {
    list: Vec<Profile>,
    pending: Vec<StoreId>,
}

/// As written to `settings.json`, identifiers in hex.
#[derive(Serialize)]
struct File {
    list: Vec<FileEntry>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pending_removal: Vec<String>,
}

#[derive(Serialize)]
struct FileEntry {
    id: u64,
    name: String,
    color: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    store: Option<String>,
}

impl From<Profiles> for File {
    fn from(p: Profiles) -> Self {
        File {
            list: p
                .list
                .into_iter()
                .map(|p| FileEntry {
                    id: p.id,
                    name: p.name,
                    color: p.color,
                    store: p.store.as_ref().map(hex),
                })
                .collect(),
            pending_removal: p.pending.iter().map(hex).collect(),
        }
    }
}

impl From<serde_json::Value> for Profiles {
    fn from(v: serde_json::Value) -> Self {
        let mut out = Profiles::default();
        for e in v["list"].as_array().into_iter().flatten() {
            let Some(id) = e["id"].as_u64() else {
                continue;
            };
            let name = e["name"].as_str().and_then(clean_name);
            let color = e["color"].as_str().and_then(known_color);
            if id == DEFAULT {
                let first = &mut out.list[0];
                if let Some(name) = name {
                    first.name = name;
                }
                if let Some(color) = color {
                    first.color = color;
                }
                continue;
            }
            // Without a store of its own it would use the default profile's
            // logins; with another's, that one's. Neither is a profile.
            let Some(store) = e["store"].as_str().and_then(unhex) else {
                continue;
            };
            if id >= 1 << 53 || out.exists(id) || out.list.iter().any(|p| p.store == Some(store)) {
                continue;
            }
            let name = name.unwrap_or_else(|| out.next_name());
            let color = color.unwrap_or_else(|| out.next_color());
            out.list.push(Profile {
                id,
                name,
                color,
                store: Some(store),
            });
        }
        for id in v["pending_removal"].as_array().into_iter().flatten() {
            if let Some(id) = id.as_str().and_then(unhex) {
                out.queue_removal(id);
            }
        }
        out
    }
}

impl Default for Profiles {
    fn default() -> Self {
        Profiles {
            list: vec![Profile {
                id: DEFAULT,
                name: DEFAULT_NAME.into(),
                color: GROUP_COLORS[0].into(),
                store: None,
            }],
            pending: Vec::new(),
        }
    }
}

impl Profiles {
    /// Nothing was ever changed here: the settings file leaves it out.
    pub fn is_plain(&self) -> bool {
        *self == Profiles::default()
    }

    /// More than the built-in one: windows show which profile they are.
    pub fn several(&self) -> bool {
        self.list.len() > 1
    }

    pub fn get(&self, id: u64) -> Option<&Profile> {
        self.list.iter().find(|p| p.id == id)
    }

    fn get_mut(&mut self, id: u64) -> Option<&mut Profile> {
        self.list.iter_mut().find(|p| p.id == id)
    }

    pub fn exists(&self, id: u64) -> bool {
        self.get(id).is_some()
    }

    pub fn view(&self, id: u64) -> Option<ProfileView> {
        self.get(id).map(|p| ProfileView {
            id: p.id,
            name: p.name.clone(),
            color: p.color.clone(),
        })
    }

    pub fn views(&self) -> Vec<ProfileView> {
        self.list.iter().filter_map(|p| self.view(p.id)).collect()
    }

    /// Every profile's data store (`None`: the default one).
    pub fn stores(&self) -> Vec<Option<StoreId>> {
        self.list.iter().map(|p| p.store).collect()
    }

    /// Whose data store is `store`?
    pub fn of_store(&self, store: Option<StoreId>) -> Option<u64> {
        self.list.iter().find(|p| p.store == store).map(|p| p.id)
    }

    /// Add a profile called `name` ("" = "Profile 2", …) with the random
    /// `id` and `store`. Refused when there are too many, or on the
    /// (practically impossible) clash.
    pub fn add(&mut self, name: &str, id: u64, store: StoreId) -> Option<u64> {
        let clash = self.exists(id) || self.of_store(Some(store)).is_some();
        if self.list.len() >= MAX_PROFILES || clash || self.pending.contains(&store) {
            return None;
        }
        let name = clean_name(name).unwrap_or_else(|| self.next_name());
        let color = self.next_color();
        self.list.push(Profile {
            id,
            name,
            color,
            store: Some(store),
        });
        Some(id)
    }

    /// Returns whether anything changed. An empty name is refused.
    pub fn rename(&mut self, id: u64, name: &str) -> bool {
        match (clean_name(name), self.get_mut(id)) {
            (Some(name), Some(p)) if p.name != name => {
                p.name = name;
                true
            }
            _ => false,
        }
    }

    pub fn recolor(&mut self, id: u64, color: &str) -> bool {
        match (known_color(color), self.get_mut(id)) {
            (Some(color), Some(p)) if p.color != color => {
                p.color = color;
                true
            }
            _ => false,
        }
    }

    /// Delete a profile: gone from the list at once, its data store queued
    /// for removal. Never the built-in one.
    pub fn remove(&mut self, id: u64) -> Option<Profile> {
        if id == DEFAULT {
            return None;
        }
        let i = self.list.iter().position(|p| p.id == id)?;
        let gone = self.list.remove(i);
        if let Some(store) = gone.store {
            self.queue_removal(store);
        }
        Some(gone)
    }

    /// Data stores of deleted profiles WebKit has not removed yet.
    pub fn pending(&self) -> &[StoreId] {
        &self.pending
    }

    /// WebKit removed `store`.
    pub fn removed(&mut self, store: StoreId) -> bool {
        let before = self.pending.len();
        self.pending.retain(|s| *s != store);
        self.pending.len() != before
    }

    /// Never a store some profile uses: removing it would delete that
    /// profile's logins.
    fn queue_removal(&mut self, store: StoreId) {
        if self.of_store(Some(store)).is_none() && !self.pending.contains(&store) {
            self.pending.push(store);
        }
    }

    /// The first "Profile N" not taken.
    fn next_name(&self) -> String {
        (2..)
            .map(|n| format!("Profile {n}"))
            .find(|n| self.list.iter().all(|p| p.name != *n))
            .unwrap_or_default()
    }

    /// The least used colour (the first of them).
    fn next_color(&self) -> String {
        GROUP_COLORS
            .iter()
            .min_by_key(|c| self.list.iter().filter(|p| p.color == **c).count())
            .unwrap_or(&GROUP_COLORS[0])
            .to_string()
    }
}

/// May a tab (or a group, or a split pair) of a window of profile `from` go
/// into a window of profile `to`? A web view can't change its data store:
/// moved into another profile's window, it would sit there with the wrong
/// logins.
pub fn may_move(from: u64, to: u64) -> bool {
    from == to
}

/// A name as stored: one line, single spaces, at most 40 characters. `None`
/// when nothing is left.
fn clean_name(name: &str) -> Option<String> {
    let words: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect();
    let name: String = words.join(" ").chars().take(MAX_NAME).collect();
    let name = name.trim_end().to_string();
    (!name.is_empty()).then_some(name)
}

fn known_color(color: &str) -> Option<String> {
    GROUP_COLORS.contains(&color).then(|| color.to_string())
}

fn hex(id: &StoreId) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

/// `None` for anything but 32 hex digits, and for all zeros (WebKit raises
/// on that identifier).
fn unhex(text: &str) -> Option<StoreId> {
    if text.len() != 32 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut id = [0u8; 16];
    for (i, b) in id.iter_mut().enumerate() {
        *b = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    (id != [0u8; 16]).then_some(id)
}

/// A profile id from 8 random bytes: 1 ..= 2^48.
pub fn id_from(random: [u8; 8]) -> u64 {
    (u64::from_le_bytes(random) & 0xffff_ffff_ffff) + 1
}

/// A store identifier from 16 random bytes: a random (version 4) UUID, so
/// never all zeros.
pub fn store_from(mut random: StoreId) -> StoreId {
    random[6] = (random[6] & 0x0f) | 0x40;
    random[8] = (random[8] & 0x3f) | 0x80;
    random
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: StoreId = [0xa1; 16];
    const B: StoreId = [0xb2; 16];

    fn read(text: &str) -> Profiles {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn untouched_profiles_are_just_the_built_in_one() {
        let p = Profiles::default();
        assert!(p.is_plain() && !p.several());
        assert_eq!(p.stores(), [None], "WebKit's default store");
        assert_eq!(p.view(DEFAULT).unwrap().name, "Personal");
        // Renamed: still one profile, but worth saving.
        let mut p = p;
        assert!(p.rename(DEFAULT, "Home"));
        assert!(!p.is_plain() && !p.several());
    }

    #[test]
    fn profiles_round_trip() {
        let mut p = Profiles::default();
        p.add("Work", 7, A).unwrap();
        p.add("Old", 8, B).unwrap();
        p.remove(8);
        p.rename(DEFAULT, "Home");
        p.recolor(DEFAULT, "green");
        let text = serde_json::to_string(&p).unwrap();
        assert_eq!(read(&text), p);
        assert_eq!(read(&text).get(7).unwrap().store, Some(A));
        assert_eq!(read(&text).pending(), [B]);
    }

    #[test]
    fn adding_picks_a_free_name_and_colour() {
        let mut p = Profiles::default();
        p.add("  ", 1, A).unwrap();
        p.add("", 2, B).unwrap();
        let views = p.views();
        assert_eq!(views[1].name, "Profile 2");
        assert_eq!(views[2].name, "Profile 3");
        assert_eq!(views[1].color, GROUP_COLORS[1]);
        assert_eq!(views[2].color, GROUP_COLORS[2]);
        // A clash would share an id or, worse, a data store.
        assert!(p.add("x", 1, [3; 16]).is_none());
        assert!(p.add("x", 3, A).is_none());
        for i in 3.. {
            if p.add("", i, [i as u8; 16]).is_none() {
                break;
            }
        }
        assert_eq!(p.list.len(), MAX_PROFILES);
    }

    #[test]
    fn names_are_cleaned() {
        let mut p = Profiles::default();
        p.add(" Work \n stuff\u{0} ", 7, A).unwrap();
        assert_eq!(p.get(7).unwrap().name, "Work stuff");
        assert!(!p.rename(7, " \t"), "an empty name is refused");
        assert!(!p.rename(7, "Work  stuff"), "nothing changed");
        assert!(p.rename(7, &"é".repeat(99)));
        assert_eq!(p.get(7).unwrap().name.chars().count(), MAX_NAME);
        assert!(!p.recolor(7, "chartreuse"));
        assert!(!p.rename(9, "x"), "no such profile");
    }

    #[test]
    fn deleting_queues_the_store_until_webkit_removed_it() {
        let mut p = Profiles::default();
        p.add("Work", 7, A).unwrap();
        assert!(p.remove(DEFAULT).is_none(), "not the built-in one");
        assert_eq!(p.remove(7).unwrap().name, "Work");
        assert!(p.remove(7).is_none());
        assert!(!p.exists(7) && p.pending() == [A]);
        assert!(p.add("x", 9, A).is_none(), "not a store about to go");
        assert!(!p.is_plain(), "the queue must be saved");
        assert!(p.removed(A) && !p.removed(A));
        assert!(p.is_plain());
    }

    #[test]
    fn hand_edited_nonsense_costs_only_itself() {
        let a = hex(&A);
        let b = hex(&B);
        // Not even an object.
        for text in ["7", "null", "[]", r#"{"list":"x","pending_removal":3}"#] {
            assert!(read(text).is_plain(), "{text}");
        }
        let p = read(&format!(
            r#"{{"list":[
                {{"id":7,"name":"Work","color":"red","store":"{a}"}},
                {{"id":0,"name":"","color":"mauve","store":"{b}"}},
                {{"id":7,"name":"Same id","store":"{b}"}},
                {{"id":8,"name":"Same store","store":"{a}"}},
                {{"id":9,"name":"No store"}},
                {{"id":10,"name":"Bad store","store":"zz"}},
                {{"id":11,"name":"Zero store","store":"{zero}"}},
                {{"id":12,"store":"{b}"}},
                "what"],
              "pending_removal":["{a}","{c}","{c}",5]}}"#,
            zero = "0".repeat(32),
            c = "c3".repeat(16),
        ));
        let ids: Vec<u64> = p.list.iter().map(|p| p.id).collect();
        assert_eq!(ids, [0, 7, 12], "the built-in one stays first");
        assert_eq!(p.get(0).unwrap().store, None, "always the default store");
        assert_eq!(p.get(0).unwrap().name, "Personal");
        assert_eq!(p.get(12).unwrap().name, "Profile 2");
        // A store in use is never removed, whatever the file says.
        assert_eq!(p.pending(), [[0xc3; 16]]);
    }

    #[test]
    fn tabs_stay_in_their_profile() {
        assert!(may_move(DEFAULT, DEFAULT) && may_move(7, 7));
        assert!(!may_move(DEFAULT, 7) && !may_move(7, DEFAULT) && !may_move(7, 8));
    }

    #[test]
    fn random_ids_are_usable() {
        assert_eq!(id_from([0; 8]), 1, "never the built-in id");
        assert!(id_from([0xff; 8]) < 1 << 53);
        let zero = store_from([0; 16]);
        assert_ne!(zero, [0; 16], "WebKit raises on all zeros");
        assert_eq!(unhex(&hex(&zero)), Some(zero));
    }
}

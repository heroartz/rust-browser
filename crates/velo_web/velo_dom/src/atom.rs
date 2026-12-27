//! Cache-friendly string interner (`Atom(u32)`) for HTML/SVG/MathML tag and attribute names.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Compact 32-bit interned string identifier (`O(1)` equality & hashing).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Atom(u32);

impl Atom {
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// Arena-owned string interner mapping unique tag/attribute strings to `Atom(u32)`.
#[derive(Debug, Default, Clone)]
pub struct AtomInterner {
    strings: Vec<String>,
    lookup: HashMap<String, Atom>,
}

impl AtomInterner {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Interns `s`, returning an existing `Atom` if already present.
    pub fn intern(&mut self, s: &str) -> Atom {
        if let Some(&atom) = self.lookup.get(s) {
            return atom;
        }
        let id = Atom(self.strings.len() as u32);
        let owned = s.to_owned();
        self.strings.push(owned.clone());
        self.lookup.insert(owned, id);
        id
    }

    /// Looks up an already-interned string without allocating.
    #[must_use]
    pub fn get(&self, s: &str) -> Option<Atom> {
        self.lookup.get(s).copied()
    }

    /// Resolves an `Atom` back to its `&str` slice.
    #[must_use]
    pub fn resolve(&self, atom: Atom) -> &str {
        self.strings.get(atom.0 as usize).map_or("", String::as_str)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.strings.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.strings.is_empty()
    }
}

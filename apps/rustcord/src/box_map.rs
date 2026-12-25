//! A map for large values. A `HashMap` keeps its values in its own table,
//! which is up to twice as long as what is in it: with thousands of channels
//! of nearly half a kilobyte each, that is megabytes of nothing. Here each
//! value has a place of its own, and the table only knows where.

use std::borrow::Borrow;
use std::collections::{hash_map, HashMap};
use std::hash::Hash;

/// A `HashMap` as far as its users can tell.
#[derive(Clone, Debug)]
pub struct BoxMap<K, V>(HashMap<K, Box<V>>);

impl<K, V> Default for BoxMap<K, V> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<K: Eq + Hash, V> BoxMap<K, V> {
    pub fn get(&self, key: &K) -> Option<&V> {
        self.0.get(key).map(|v| &**v)
    }

    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.0.get_mut(key).map(|v| &mut **v)
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.0.contains_key(key)
    }

    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        match self.0.entry(key) {
            hash_map::Entry::Occupied(mut there) => Some(std::mem::replace(&mut **there.get_mut(), value)),
            hash_map::Entry::Vacant(place) => {
                place.insert(Box::new(value));
                None
            }
        }
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        self.0.remove(key).map(|v| *v)
    }

    pub fn entry(&mut self, key: K) -> Entry<'_, K, V> {
        Entry(self.0.entry(key))
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.0.values().map(|v| &**v)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

impl<K: Eq + Hash + Borrow<Q>, Q: Eq + Hash + ?Sized, V> std::ops::Index<&Q> for BoxMap<K, V> {
    type Output = V;

    fn index(&self, key: &Q) -> &V {
        &self.0[key]
    }
}

pub struct Entry<'a, K, V>(hash_map::Entry<'a, K, Box<V>>);

impl<'a, K, V> Entry<'a, K, V> {
    pub fn or_insert(self, value: V) -> &'a mut V {
        self.or_insert_with(|| value)
    }

    pub fn or_insert_with(self, value: impl FnOnce() -> V) -> &'a mut V {
        self.0.or_insert_with(|| Box::new(value()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_answers_as_a_map_does() {
        let mut map = BoxMap::default();
        assert_eq!(map.insert(1, "one"), None);
        assert_eq!(map.insert(1, "uno"), Some("one"));
        *map.entry(1).or_insert("ein") = "un";
        map.entry(2).or_insert_with(|| "two");
        if let Some(two) = map.get_mut(&2) {
            *two = "deux";
        }
        assert_eq!((map[&1], map.get(&2), map.get(&3), map.len()), ("un", Some(&"deux"), None, 2));
        let mut all: Vec<_> = map.values().copied().collect();
        all.sort_unstable();
        assert_eq!(all, ["deux", "un"]);
        assert_eq!((map.remove(&1), map.remove(&1), map.contains_key(&2)), (Some("un"), None, true));
        map.clear();
        assert_eq!(map.len(), 0);
    }
}

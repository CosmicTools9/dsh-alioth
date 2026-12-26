//! 平台内部并发容器：提供本仓使用的 `DashMap` / `DashSet` 最小 API。
//!
//! 取代 `dashmap 6.2.1`：后者直接实现 `lock_api 0.4` 的 `RawRwLock`，而本仓统一到
//! `parking_lot 0.13`（`lock_api 0.5`）后不可无源改适配；这里用 `parking_lot::RwLock`
//! 提供等价语义（单锁读写、`iter()` 为锁内快照以避免调用方重入死锁）。

use parking_lot::{
    MappedRwLockReadGuard, MappedRwLockWriteGuard, RwLock, RwLockReadGuard, RwLockWriteGuard,
};
use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::Hash;
use std::ops::{Deref, DerefMut};

pub struct DashMap<K, V> {
    inner: RwLock<HashMap<K, V>>,
}

/// 只读引用守卫（`get` 返回后可直接 deref 到值，也可 `.value()`）。
pub struct Ref<'a, V: ?Sized> {
    guard: MappedRwLockReadGuard<'a, V>,
}

/// 可变引用守卫（`get_mut` / `entry().or_default()` 返回）。
pub struct RefMut<'a, V: ?Sized> {
    guard: MappedRwLockWriteGuard<'a, V>,
}

/// `iter()` 的只读条目快照。快照不持有分片/全局锁，避免迭代期间调用同图 `get` 死锁。
pub struct EntryRef<K, V> {
    key: K,
    value: V,
}

impl<K, V> EntryRef<K, V> {
    pub fn key(&self) -> &K {
        &self.key
    }

    pub fn value(&self) -> &V {
        &self.value
    }

    pub fn into_parts(self) -> (K, V) {
        (self.key, self.value)
    }
}

impl<K, V> Deref for EntryRef<K, V> {
    type Target = V;

    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

pub struct DashSet<T> {
    inner: RwLock<HashSet<T>>,
}

impl<K, V> Default for DashMap<K, V>
where
    K: Eq + Hash,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Default for DashSet<T>
where
    T: Eq + Hash,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> DashMap<K, V>
where
    K: Eq + Hash,
{
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
        }
    }

    pub fn insert(&self, key: K, value: V) -> Option<V> {
        self.inner.write().insert(key, value)
    }

    pub fn get<Q>(&self, key: &Q) -> Option<Ref<'_, V>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let guard = self.inner.read();
        RwLockReadGuard::try_map(guard, |map| map.get(key))
            .ok()
            .map(|guard| Ref { guard })
    }

    pub fn get_mut<Q>(&self, key: &Q) -> Option<RefMut<'_, V>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let guard = self.inner.write();
        RwLockWriteGuard::try_map(guard, |map| map.get_mut(key))
            .ok()
            .map(|guard| RefMut { guard })
    }

    pub fn remove<Q>(&self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.inner.write().remove_entry(key)
    }

    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.inner.read().contains_key(key)
    }

    pub fn is_empty(&self) -> bool {
        self.inner.read().is_empty()
    }

    pub fn len(&self) -> usize {
        self.inner.read().len()
    }

    pub fn clear(&self) {
        self.inner.write().clear();
    }

    pub fn entry(&self, key: K) -> Entry<'_, K, V> {
        let guard = self.inner.write();
        if guard.contains_key(&key) {
            Entry::Occupied(OccupiedEntry { guard, key })
        } else {
            Entry::Vacant(VacantEntry { guard, key })
        }
    }

    pub fn iter(&self) -> std::vec::IntoIter<EntryRef<K, V>>
    where
        K: Clone,
        V: Clone,
    {
        let guard = self.inner.read();
        let entries: Vec<EntryRef<K, V>> = guard
            .iter()
            .map(|(key, value)| EntryRef {
                key: key.clone(),
                value: value.clone(),
            })
            .collect();
        entries.into_iter()
    }
}

impl<K, V> Clone for DashMap<K, V>
where
    K: Clone + Eq + Hash,
    V: Clone,
{
    fn clone(&self) -> Self {
        let guard = self.inner.read();
        Self {
            inner: RwLock::new(guard.clone()),
        }
    }
}

impl<K, V> fmt::Debug for DashMap<K, V>
where
    K: fmt::Debug + Eq + Hash,
    V: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.inner.read();
        f.debug_map().entries(guard.iter()).finish()
    }
}

impl<'a, V: ?Sized> Deref for Ref<'a, V> {
    type Target = V;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<'a, V: ?Sized> Ref<'a, V> {
    pub fn value(&self) -> &V {
        &self.guard
    }
}

impl<'a, V: PartialEq + ?Sized> PartialEq for Ref<'a, V> {
    fn eq(&self, other: &Self) -> bool {
        self.value() == other.value()
    }
}

impl<'a, V: Eq + ?Sized> Eq for Ref<'a, V> {}

impl<'a, V: fmt::Debug + ?Sized> fmt::Debug for Ref<'a, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.value(), f)
    }
}

impl<'a, V: ?Sized> Deref for RefMut<'a, V> {
    type Target = V;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<'a, V: ?Sized> DerefMut for RefMut<'a, V> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl<'a, V: ?Sized> RefMut<'a, V> {
    pub fn value(&self) -> &V {
        &self.guard
    }

    pub fn value_mut(&mut self) -> &mut V {
        &mut self.guard
    }
}

pub enum Entry<'a, K, V> {
    Occupied(OccupiedEntry<'a, K, V>),
    Vacant(VacantEntry<'a, K, V>),
}

pub struct OccupiedEntry<'a, K, V> {
    guard: RwLockWriteGuard<'a, HashMap<K, V>>,
    key: K,
}

pub struct VacantEntry<'a, K, V> {
    guard: RwLockWriteGuard<'a, HashMap<K, V>>,
    key: K,
}

impl<'a, K, V> Entry<'a, K, V>
where
    K: Clone + Eq + Hash,
    V: Default,
{
    pub fn or_default(self) -> RefMut<'a, V> {
        self.or_insert_with(V::default)
    }
}

impl<'a, K, V> Entry<'a, K, V>
where
    K: Clone + Eq + Hash,
{
    pub fn or_insert(self, value: V) -> RefMut<'a, V> {
        self.or_insert_with(|| value)
    }

    pub fn or_insert_with<F>(self, default: F) -> RefMut<'a, V>
    where
        F: FnOnce() -> V,
    {
        match self {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(default()),
        }
    }
}

impl<'a, K, V> OccupiedEntry<'a, K, V>
where
    K: Clone + Eq + Hash,
{
    fn into_mut(self) -> RefMut<'a, V> {
        let key = self.key;
        let guard = RwLockWriteGuard::map(self.guard, |map| {
            map.get_mut(&key).expect("occupied entry must exist")
        });
        RefMut { guard }
    }
}

impl<'a, K, V> VacantEntry<'a, K, V>
where
    K: Clone + Eq + Hash,
{
    fn insert(mut self, value: V) -> RefMut<'a, V> {
        let key = self.key;
        let lookup = key.clone();
        self.guard.insert(key, value);
        let guard = RwLockWriteGuard::map(self.guard, |map| {
            map.get_mut(&lookup)
                .expect("vacant entry must exist after insert")
        });
        RefMut { guard }
    }
}

impl<T> DashSet<T>
where
    T: Eq + Hash,
{
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(HashSet::new()),
        }
    }

    pub fn insert(&self, value: T) -> bool {
        self.inner.write().insert(value)
    }

    pub fn remove<Q>(&self, value: &Q) -> bool
    where
        T: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.inner.write().remove(value)
    }

    pub fn contains<Q>(&self, value: &Q) -> bool
    where
        T: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.inner.read().contains(value)
    }

    pub fn len(&self) -> usize {
        self.inner.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.read().is_empty()
    }
}

impl<T> Clone for DashSet<T>
where
    T: Clone + Eq + Hash,
{
    fn clone(&self) -> Self {
        let guard = self.inner.read();
        Self {
            inner: RwLock::new(guard.clone()),
        }
    }
}

impl<T> fmt::Debug for DashSet<T>
where
    T: fmt::Debug + Eq + Hash,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.inner.read();
        f.debug_set().entries(guard.iter()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_basic_and_entry() {
        let map: DashMap<String, Vec<i64>> = DashMap::new();
        map.insert("a".to_string(), vec![1]);
        map.entry("a".to_string()).or_default().push(2);
        map.entry("b".to_string()).or_default().push(3);
        assert_eq!(map.get("a").unwrap().value(), &vec![1, 2]);
        assert_eq!(map.get("b").unwrap().as_slice(), &[3]);
        assert!(map.contains_key("a"));
        map.get_mut("a").unwrap().retain(|x| *x != 1);
        assert_eq!(map.remove("a").unwrap().1, vec![2]);
        assert!(map.get("a").is_none());
    }

    #[test]
    fn iter_snapshot_is_reentrant_safe() {
        let map: DashMap<i64, Vec<i64>> = DashMap::new();
        map.insert(1, vec![10]);
        map.insert(2, vec![20]);
        let snapshot: Vec<_> = map.iter().collect();
        for entry in &snapshot {
            assert_eq!(map.get(entry.key()).unwrap().value(), entry.value());
        }
        assert_eq!(snapshot.len(), 2);
    }

    #[test]
    fn set_basic() {
        let set: DashSet<u64> = DashSet::new();
        assert!(set.insert(1));
        assert!(set.contains(&1));
        assert_eq!(set.len(), 1);
        assert!(set.remove(&1));
        assert!(set.is_empty());
    }

    #[test]
    fn clone_is_independent() {
        let map: DashMap<i64, i64> = DashMap::new();
        map.insert(1, 1);
        let copy = map.clone();
        map.insert(2, 2);
        assert_eq!(copy.len(), 1);
        assert_eq!(map.len(), 2);
    }
}

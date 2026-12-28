use std::{
    collections::{HashMap, VecDeque},
    hash::Hash,
};

pub struct Bounded<K, T> {
    capacity: usize,
    entries: HashMap<K, T>,
    order: VecDeque<K>,
}

impl<K: Clone + Eq + Hash, T> Bounded<K, T> {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn insert(&mut self, id: K, value: T) {
        if self.entries.insert(id.clone(), value).is_none() {
            self.order.push_back(id);
        }

        while self.order.len() > self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
    }

    pub fn remove(&mut self, id: &K) {
        if self.entries.remove(id).is_some() {
            self.order.retain(|kept| kept != id);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    pub fn get(&self, id: &K) -> Option<&T> {
        self.entries.get(id)
    }

    pub fn get_mut(&mut self, id: &K) -> Option<&mut T> {
        self.entries.get_mut(id)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, id: &K) -> bool {
        self.entries.contains_key(id)
    }

    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.order.iter()
    }

    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.order.iter().filter_map(|id| self.entries.get(id))
    }
}

#[cfg(test)]
mod tests {
    use vibecord_plugin_api::Snowflake;

    use super::*;

    #[test]
    fn the_oldest_entries_go_first_and_order_is_kept() {
        let mut bounded = Bounded::new(2);

        bounded.insert(Snowflake(1), "one");
        bounded.insert(Snowflake(2), "two");
        bounded.insert(Snowflake(1), "uno");
        bounded.insert(Snowflake(3), "three");

        assert!(!bounded.contains(&Snowflake(1)));
        assert_eq!(bounded.values().collect::<Vec<_>>(), vec![&"two", &"three"]);

        bounded.remove(&Snowflake(2));

        assert_eq!(bounded.values().collect::<Vec<_>>(), vec![&"three"]);
    }
}

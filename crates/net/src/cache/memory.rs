//! The tables of the HTTP cache: responses by key, the least recently used ones go first, and
//! the requests in flight.
//!
//! What a change removes is returned, so that the caller drops it without the lock.

use std::collections::BTreeMap;
use std::sync::Arc;

use swb_hash::HashMap;

use super::{CacheKey, Resource, Stored, Variant};

/// The response of a variant of a resource. A resource has few.
struct Slot {
    variant: Variant,
    stored: Arc<Stored>,
    cost: usize,
    /// Its place in [`Memory::order`].
    used: u64,
}

/// The requests in flight for a resource.
#[derive(Default)]
struct Flights {
    count: usize,
    /// How often the resource changed meanwhile.
    changes: u64,
}

/// See the module comment.
pub(super) struct Memory {
    limit: usize,
    total: usize,
    slots: HashMap<Arc<Resource>, Vec<Slot>>,
    /// The keys by the time of their last use.
    order: BTreeMap<u64, CacheKey>,
    clock: u64,
    flights: HashMap<Arc<Resource>, Flights>,
}

impl Memory {
    pub(super) fn new(limit: usize) -> Memory {
        Memory {
            limit,
            total: 0,
            slots: HashMap::default(),
            order: BTreeMap::new(),
            clock: 0,
            flights: HashMap::default(),
        }
    }

    pub(super) fn get(&mut self, key: &CacheKey) -> Option<Arc<Stored>> {
        let slots = self.slots.get_mut(&key.resource)?;
        let slot = slots.iter_mut().find(|s| s.variant == key.variant)?;
        self.clock += 1;
        if let Some(key) = self.order.remove(&slot.used) {
            self.order.insert(self.clock, key);
        }
        slot.used = self.clock;
        Some(Arc::clone(&slot.stored))
    }

    /// Stores `stored`, unless the response there is of a later request; what goes for it.
    pub(super) fn insert(
        &mut self,
        key: &CacheKey,
        stored: Arc<Stored>,
        cost: usize,
    ) -> Vec<Arc<Stored>> {
        let there = self.slots.get(&key.resource).and_then(|slots| {
            let slot = slots.iter().find(|s| s.variant == key.variant)?;
            Some(slot.stored.request_time)
        });
        if there.is_some_and(|time| time > stored.request_time) {
            return vec![stored];
        }
        let mut gone: Vec<_> = self.remove(key).into_iter().collect();
        if cost > self.limit {
            gone.push(stored);
            return gone;
        }
        self.clock += 1;
        self.order.insert(self.clock, key.clone());
        let slot = Slot {
            variant: key.variant,
            stored,
            cost,
            used: self.clock,
        };
        self.slots
            .entry(Arc::clone(&key.resource))
            .or_default()
            .push(slot);
        self.total += cost;
        while self.total > self.limit
            && let Some((_, oldest)) = self.order.pop_first()
        {
            gone.extend(self.remove(&oldest));
        }
        gone
    }

    pub(super) fn remove(&mut self, key: &CacheKey) -> Option<Arc<Stored>> {
        let slots = self.slots.get_mut(&key.resource)?;
        let at = slots.iter().position(|s| s.variant == key.variant)?;
        let slot = slots.swap_remove(at);
        if slots.is_empty() {
            self.slots.remove(&key.resource);
        }
        self.order.remove(&slot.used);
        self.total -= slot.cost;
        Some(slot.stored)
    }

    /// Removes all responses of `resource`; its requests in flight store nothing.
    pub(super) fn invalidate(&mut self, resource: &Resource) -> Vec<Arc<Stored>> {
        if let Some(flights) = self.flights.get_mut(resource) {
            flights.changes += 1;
        }
        let slots = self.slots.remove(resource).unwrap_or_default();
        for slot in &slots {
            self.order.remove(&slot.used);
            self.total -= slot.cost;
        }
        slots.into_iter().map(|slot| slot.stored).collect()
    }

    /// A request for `resource` starts; the number of changes so far.
    pub(super) fn begin_flight(&mut self, resource: &Arc<Resource>) -> u64 {
        let flights = self.flights.entry(Arc::clone(resource)).or_default();
        flights.count += 1;
        flights.changes
    }

    /// The number of changes of `resource`, which has a request in flight.
    pub(super) fn changes_of(&self, resource: &Resource) -> u64 {
        self.flights.get(resource).map_or(0, |f| f.changes)
    }

    pub(super) fn end_flight(&mut self, resource: &Arc<Resource>) {
        if let Some(flights) = self.flights.get_mut(resource) {
            flights.count -= 1;
            if flights.count == 0 {
                self.flights.remove(resource);
            }
        }
    }

    /// The lengths of the tables.
    #[cfg(test)]
    pub(super) fn tables(&self) -> [usize; 3] {
        [self.slots.len(), self.order.len(), self.flights.len()]
    }

    /// The number of responses and the sum of their costs.
    pub(super) fn size(&self) -> (usize, usize) {
        (self.order.len(), self.total)
    }
}

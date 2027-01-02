//! What the bands of one raster share, and the account of what each band
//! charged to the work budgets (ADR 0082).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use swb_hash::HashMap;
use swb_layout::Rect;

use crate::display_list::{DisplayItem, DisplayList};
use crate::raster::cache::Slot;

/// What the bands of one raster share.
#[derive(Debug, Default)]
pub(in crate::raster) struct Shared {
    /// True when the result is lost: the threads stop.
    cancelled: AtomicBool,
    /// A number of this raster (not 0).
    id: u64,
    /// The pixels of the open layers of all bands: the layer budget is one
    /// for the raster, not one for each thread.
    open: AtomicU64,
    /// One lock for each composited layer that a band makes: the other
    /// bands wait for it and take it from the raster cache.
    making: Mutex<HashMap<Slot, Arc<Mutex<()>>>>,
    /// The bounds of the items of the list, which every band needs to cull
    /// them, and the address of the list.
    bounds: Vec<Option<Rect>>,
    items: usize,
}

impl Shared {
    pub(super) fn new(list: &DisplayList) -> Shared {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Shared {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            bounds: list.items.iter().map(DisplayItem::bounds).collect(),
            items: list.items.as_ptr() as usize,
            ..Shared::default()
        }
    }

    pub(in crate::raster) fn id(&self) -> u64 {
        self.id
    }

    /// The bounds of `items[i]`.
    pub(in crate::raster) fn bounds(&self, items: &[DisplayItem], i: usize) -> Option<Rect> {
        if items.as_ptr() as usize == self.items {
            return self.bounds.get(i).copied().flatten();
        }
        // The list of a frame.
        items.get(i).and_then(DisplayItem::bounds)
    }

    pub(in crate::raster) fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub(in crate::raster) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    /// Counts `pixels` of a new layer of a band. The raster starts again on
    /// one thread when the layers of all bands are more than `most`.
    pub(in crate::raster) fn open_pixels(&self, pixels: u64, most: u64) {
        let open = self.open.fetch_add(pixels, Ordering::Relaxed);
        if open.saturating_add(pixels) > most {
            self.cancel();
        }
    }

    pub(in crate::raster) fn close_pixels(&self, pixels: u64) {
        self.open.fetch_sub(pixels, Ordering::Relaxed);
    }

    /// The lock for the making of the composited layer at `key`.
    pub(in crate::raster) fn making(&self, key: Slot) -> Arc<Mutex<()>> {
        let mut making = self.making.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(making.entry(key).or_default())
    }
}

/// The charges to the work budgets of a raster: masks, filters, transform
/// layers, paths, and the items of frames.
pub(in crate::raster) type Totals = [f64; 5];

/// What a band charged to the work budgets, for each item.
#[derive(Debug, Default)]
pub(in crate::raster) struct Ledger {
    /// The charges of the items, by the address of the item in its list
    /// (the lists do not change during a raster).
    entries: Vec<(usize, Totals)>,
    /// The sum of `entries`.
    noted: Totals,
}

impl Ledger {
    /// The sum of what is noted.
    pub(in crate::raster) fn noted(&self) -> Totals {
        self.noted
    }

    /// Notes the charges of the item at `key`: `all` is the sum of all
    /// charges since `before`, of which `inner` were noted for items inside
    /// it.
    pub(in crate::raster) fn note(
        &mut self,
        key: usize,
        before: Totals,
        noted: Totals,
        all: Totals,
    ) {
        if before == all {
            return;
        }
        let mut own = Totals::default();
        for (i, own) in own.iter_mut().enumerate() {
            *own = (all[i] - before[i]) - (self.noted[i] - noted[i]);
        }
        if own.iter().any(|v| *v > 0.0) {
            self.entries.push((key, own));
            self.noted = sum(self.noted, own);
        }
    }
}

pub(super) fn sum(a: Totals, b: Totals) -> Totals {
    std::array::from_fn(|i| a[i] + b[i])
}

/// What the whole raster charged, each item once: the most that one band
/// charged for it.
pub(super) fn whole_charges(ledgers: &[&Ledger]) -> Totals {
    let mut most: HashMap<usize, Totals> = HashMap::default();
    for ledger in ledgers {
        let mut band: HashMap<usize, Totals> = HashMap::default();
        for (key, own) in &ledger.entries {
            let entry = band.entry(*key).or_default();
            *entry = sum(*entry, *own);
        }
        for (key, own) in band {
            let entry = most.entry(key).or_default();
            *entry = std::array::from_fn(|i| entry[i].max(own[i]));
        }
    }
    most.into_values().fold(Totals::default(), sum)
}

/// True if the charges of the bands, each item once, fit into the budgets
/// `max`. The sums are of `f64` in another order than on one thread, so they
/// stay a little below.
pub(super) fn charges_fit(ledgers: &[&Ledger], max: Totals) -> bool {
    let fits = |t: Totals| t.iter().zip(max).all(|(t, max)| *t <= max * (1.0 - 1e-9));
    // Most rasters fit even if every band counts.
    fits(
        ledgers
            .iter()
            .map(|l| l.noted())
            .fold(Totals::default(), sum),
    ) || fits(whole_charges(ledgers))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_in_two_bands_counts_once() {
        let charge = |v: f64| [v, 0.0, 0.0, v, 0.0];
        let mut a = Ledger::default();
        // An item with another one inside it.
        a.note(1, charge(0.0), charge(0.0), charge(5.0));
        a.note(2, charge(0.0), charge(0.0), charge(7.0));
        let mut b = Ledger::default();
        b.note(1, charge(0.0), charge(0.0), charge(5.0));
        b.note(3, charge(5.0), charge(5.0), charge(6.0));
        assert_eq!(a.noted(), charge(7.0));
        assert_eq!(whole_charges(&[&a, &b]), charge(8.0));
    }
}

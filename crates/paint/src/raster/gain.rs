//! When a raster uses several threads, and where its bands start (ADR 0082
//! section 3).
//!
//! The last rasters of a document say what the next one costs on one thread
//! ([`Costs`]). Most of the cost goes with the pixels, so bands divide it. But
//! each band draws some things whole: the layer of a rotated group, a mask, a
//! clip path, a long path ([`Repeated`]). The plan of the bands
//! ([`Expected::plan`]) moves the cuts out of these and adds up what the
//! bands would cost; without a clear gain the raster stays on one thread.
//!
//! The plan is an estimate, so each raster on threads is also measured
//! ([`Costs::note_threads`]): a document whose rasters do not get clearly
//! faster goes back to one thread for a while.

use std::collections::VecDeque;
use std::sync::Arc;

use swb_hash::HashMap;

use super::PixelRect;
use super::parallel;

/// The bands of each thread: more than one, so that the threads end at about
/// the same time although the rows of a page are not equally expensive; few,
/// because each band walks the whole list.
const BANDS_PER_THREAD: usize = 2;

/// The fewest rows of a band.
const MIN_BAND_ROWS: u32 = 64;

/// The fewest pixels that are drawn on several threads.
pub(super) const MIN_PIXELS: u64 = 128 * 1024;

/// The most threads. Each one has buffers for its layers in memory, and a
/// fourth saves only a few tenths of a millisecond (ADR 0082).
const MAX_THREADS: usize = 3;

/// The time of a raster, in ns on one thread, from which on it is drawn on
/// several threads. A shorter one leaves enough of a frame (16.7 ms) for the
/// rest, and a cheap page keeps its small memory.
const MIN_NS: f64 = 5_000_000.0;

/// The time of a raster, in ns on one thread, for each thread that draws it.
const NS_PER_THREAD: f64 = 2_000_000.0;

/// The start of a thread, and what each band does again although it is no
/// [`Repeated`] work (the walk of the list), in ns.
const THREAD_NS: f64 = 60_000.0;
const BAND_NS: f64 = 100_000.0;

/// Threads are worth it if the raster takes at most this part of its time on
/// one thread, and all threads together at most this much more of it.
const MOST_WALL: f64 = 0.75;
const MOST_WORK: f64 = 1.25;

/// The same bounds for measured times. They are higher, because a single
/// measurement is not exact and the content of a page changes with a scroll: a
/// page near the first bounds would else go to and fro. The time of all threads
/// also grows because they share the memory and, on some machines, their cores.
const MOST_MEASURED_WALL: f64 = 0.85;
const MOST_MEASURED_WORK: f64 = 1.5;

/// The bands of the last raster stay while they take at most this much more
/// than the best ones: the cache of filter results holds the part of a layer
/// that a band drew, and a cut that moves makes it useless.
const MOST_OF_BEST: f64 = 1.1;

/// The rasters whose costs are kept.
const KEPT: usize = 8;

/// The measured times on one thread that are kept. Few: the first pause
/// renews the most of them, so that they show how busy the machine is now.
const MEASURED: usize = 3;

/// The least time of a [`Repeated`] drawing that is noted, and the most
/// drawings that are kept of one raster (the most expensive ones). In tests
/// each one is noted.
pub(super) const LEAST_REPEATED_NS: f64 = if cfg!(test) { 0.0 } else { 20_000.0 };
const MOST_REPEATED: usize = 64;

/// After this many rasters in a row without a gain, the document goes back to
/// one thread: first for the few rasters that measure the cost on one thread
/// again, and if threads lose again, for longer, twice as long each time up to
/// the last number. The pauses start short, because the other programs of the
/// machine can also take the gain for a moment. After [`GAINS`] rasters with a
/// gain the few rasters come first again.
const LOSSES: u32 = 3;
const PAUSES: [u32; 3] = [2, 8, 960];
const GAINS: u32 = 4;

/// A drawing that each band with a part of it does whole.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Repeated {
    /// The address of the item in its list.
    pub(super) item: usize,
    /// Its rows: on the target, and in [`Costs`] on the page.
    pub(super) rows: (f32, f32),
    pub(super) ns: f64,
}

/// What a raster draws: the number of its pixels, the box around them, and
/// the row of the page (device px) at the first row of the target. (Content
/// that is fixed to the viewport is somewhere else after a scroll; its rows
/// are then wrong, which costs time and no pixels.)
#[derive(Clone, Copy, Debug)]
pub(super) struct Area {
    pub(super) pixels: u64,
    pub(super) bounds: PixelRect,
    pub(super) first: f32,
}

impl Area {
    /// True if `rows` (of the page) are in the box.
    fn has(&self, rows: (f32, f32)) -> bool {
        rows.0 < self.bounds.bottom() as f32 + self.first
            && rows.1 > self.bounds.y as f32 + self.first
    }
}

/// The cost of a raster on one thread.
#[derive(Clone, Debug)]
struct Cost {
    pixels: u64,
    ns: f64,
    repeated: Arc<[Repeated]>,
}

/// The costs of the last rasters of a document.
#[derive(Debug, Default)]
pub(super) struct Costs {
    /// The newest first.
    last: VecDeque<Cost>,
    /// The pixels and the time of the last ones that were measured on one
    /// thread, the newest first.
    measured: VecDeque<(u64, f64)>,
    /// The next rasters that stay on one thread.
    serial: u32,
    /// The last rasters in a row without a gain, and with one.
    losses: u32,
    gains: u32,
    /// The length of the last pause; 0 before the first.
    pause: u32,
    /// The last plan, and the box that it was for.
    plan: Option<(PixelRect, Plan)>,
}

impl Costs {
    /// Notes a raster on one thread.
    pub(super) fn note_one(&mut self, area: &Area, ns: f64, repeated: Vec<Repeated>) {
        if area.pixels == 0 {
            return;
        }
        self.measured.truncate(MEASURED - 1);
        self.measured.push_front((area.pixels, ns));
        self.push(area, ns, repeated);
    }

    /// Notes a raster on several threads, which took `wall` ns: the time and
    /// the repeated drawings of each band. What it costs on one thread is the
    /// sum with each repeated drawing once.
    pub(super) fn note_threads(&mut self, area: &Area, wall: f64, bands: &[(f64, Vec<Repeated>)]) {
        if area.pixels == 0 {
            return;
        }
        let sum: f64 = bands.iter().map(|(ns, _)| ns).sum();
        let (repeated, again) = once(bands.iter().map(|(_, repeated)| repeated.as_slice()));
        let mut one = (sum - again).max(0.0);
        self.push(area, one, repeated);
        // The threads are slower than one thread at the same work, so the
        // times on one thread count too.
        if let Some(measured) = self.measured_on_one(area) {
            one = one.min(measured);
        }
        if wall <= MOST_MEASURED_WALL * one && sum <= MOST_MEASURED_WORK * one {
            self.losses = 0;
            self.gains += 1;
            if self.gains >= GAINS {
                self.pause = 0;
            }
            return;
        }
        self.gains = 0;
        self.losses += 1;
        if self.losses >= LOSSES {
            self.losses = 0;
            let [first, second, most] = PAUSES;
            self.pause = match self.pause {
                0 => first,
                n if n < second => second,
                n => n.saturating_mul(2).min(most),
            };
            self.serial = self.pause;
        }
    }

    /// The time of a raster of `area` by the last ones on one thread that had
    /// about as many pixels: the median, or the lower one of two.
    fn measured_on_one(&self, area: &Area) -> Option<f64> {
        let like = self.measured.iter().filter(|(pixels, _)| {
            pixels.saturating_mul(2) >= area.pixels && area.pixels.saturating_mul(2) >= *pixels
        });
        let mut times: Vec<f64> = like
            .map(|&(pixels, ns)| ns * area.pixels as f64 / pixels as f64)
            .collect();
        times.sort_by(f64::total_cmp);
        times.get(times.len().saturating_sub(1) / 2).copied()
    }

    fn push(&mut self, area: &Area, ns: f64, mut repeated: Vec<Repeated>) {
        repeated.sort_by(|a, b| b.ns.total_cmp(&a.ns));
        repeated.truncate(MOST_REPEATED);
        for r in &mut repeated {
            r.rows = (r.rows.0 + area.first, r.rows.1 + area.first);
        }
        self.last.truncate(KEPT - 1);
        self.last.push_front(Cost {
            pixels: area.pixels,
            ns,
            repeated: repeated.into(),
        });
    }

    /// Keeps the next `rasters` rasters on one thread: one that ran out of a
    /// budget starts again there.
    pub(super) fn set_serial(&mut self, rasters: u32) {
        self.serial = self.serial.max(rasters);
    }

    /// Notes the plan of a raster of `area`, for the next one.
    pub(super) fn note_plan(&mut self, area: &Area, plan: &Plan) {
        self.plan = Some((area.bounds, plan.clone()));
    }

    /// What a raster of `area` costs, if it can pay for threads. Counts a
    /// raster that stays on one thread.
    pub(super) fn expect(&mut self, area: &Area) -> Option<Expected> {
        if area.pixels < MIN_PIXELS {
            return None;
        }
        if self.serial > 0 {
            self.serial -= 1;
            return None;
        }
        let mut cost = self.cost(area).filter(|cost| cost.ns >= MIN_NS)?;
        let last = self.plan.as_ref().filter(|(b, _)| *b == area.bounds);
        cost.last = last.map(|(_, plan)| plan.clone());
        Some(cost)
    }

    /// What a raster of `area` costs: as the last two that were not much
    /// smaller, and the lower of both (one can be slow because its glyphs,
    /// images and layers are new). A small one says nothing: most of its
    /// time can be the walk of the list. `None` before there are two.
    fn cost(&self, area: &Area) -> Option<Expected> {
        let mut like = self
            .last
            .iter()
            .filter(|c| c.pixels.saturating_mul(2) >= area.pixels)
            .map(|c| {
                let whole: f64 = c.repeated.iter().map(|r| r.ns).sum();
                let plain = (c.ns - whole).max(0.0) * area.pixels as f64 / c.pixels as f64;
                let here = c.repeated.iter().filter(|r| area.has(r.rows));
                Expected {
                    ns: plain + here.map(|r| r.ns).sum::<f64>(),
                    plain,
                    repeated: Arc::clone(&c.repeated),
                    last: None,
                }
            });
        let (a, b) = (like.next()?, like.next()?);
        Some(if b.ns < a.ns { b } else { a })
    }
}

/// The repeated drawings of the bands, each once with the most time that a
/// band took for it, and the time that one thread saves.
fn once<'a>(bands: impl Iterator<Item = &'a [Repeated]>) -> (Vec<Repeated>, f64) {
    let mut all: HashMap<usize, Repeated> = HashMap::default();
    let mut sum = 0.0;
    for band in bands {
        let mut here: HashMap<usize, Repeated> = HashMap::default();
        for r in band {
            sum += r.ns;
            here.entry(r.item)
                .and_modify(|h| h.ns += r.ns)
                .or_insert(*r);
        }
        for (item, r) in here {
            all.entry(item)
                .and_modify(|a| a.ns = a.ns.max(r.ns))
                .or_insert(r);
        }
    }
    let kept: f64 = all.values().map(|r| r.ns).sum();
    (all.into_values().collect(), sum - kept)
}

/// The expected cost of a raster on one thread.
#[derive(Debug)]
pub(super) struct Expected {
    ns: f64,
    /// The part of `ns` that goes with the pixels.
    plain: f64,
    repeated: Arc<[Repeated]>,
    /// The plan of the last raster of the same rows.
    last: Option<Plan>,
}

/// The threads of a raster and the rows of its bands.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Plan {
    pub(super) threads: usize,
    pub(super) bands: Vec<(u32, u32)>,
}

impl Expected {
    /// The threads and bands that draw `area` clearly faster than one thread.
    /// `boxes` are rows of the target that no band cuts, and `pixels` gives
    /// the number of pixels to draw between two rows.
    pub(super) fn plan(
        &self,
        area: &Area,
        boxes: &[(f32, f32)],
        pixels: impl Fn(u32, u32) -> f64,
    ) -> Option<Plan> {
        let most = parallel::cores().min(MAX_THREADS);
        self.plan_for(area, boxes, pixels, most)
    }

    /// [`Expected::plan`] on at most `most` threads.
    fn plan_for(
        &self,
        area: &Area,
        boxes: &[(f32, f32)],
        pixels: impl Fn(u32, u32) -> f64,
        most: usize,
    ) -> Option<Plan> {
        let pay = ((self.ns / NS_PER_THREAD) as usize).min(most);
        if pay < 2 {
            return None;
        }
        let on_target = |r: &Repeated| Repeated {
            rows: (r.rows.0 - area.first, r.rows.1 - area.first),
            ..*r
        };
        let repeated: Vec<Repeated> = self.repeated.iter().map(on_target).collect();
        // The cost of a band.
        let cost = |&(from, to): &(u32, u32)| {
            let plain = self.plain * pixels(from, to) / area.pixels as f64;
            let inside = |r: &&Repeated| r.rows.0 < to as f32 && r.rows.1 > from as f32;
            let whole: f64 = repeated.iter().filter(inside).map(|r| r.ns).sum();
            BAND_NS + plain + whole
        };
        // The time of a raster, if the threads are worth it.
        let wall = |plan: &Plan| {
            let threads = plan.threads as f64;
            let all: f64 = plan.bands.iter().map(cost).sum();
            let longest = plan.bands.iter().map(cost).fold(0.0, f64::max);
            let wall = longest.max(all / threads) + THREAD_NS * threads;
            let pays = wall <= MOST_WALL * self.ns && all <= MOST_WORK * self.ns;
            (plan.threads > 1 && pays).then_some(wall)
        };
        let weights = Weights {
            repeated: &repeated,
            per_row: self.plain / f64::from(area.bounds.height.max(1)),
        };
        let (best, plan) = [(pay, pay * BANDS_PER_THREAD), (pay, pay), (2, 2)]
            .into_iter()
            .find_map(|(threads, count)| {
                let bands = cuts(area.bounds, (count as u32, MIN_BAND_ROWS), boxes, &weights);
                let threads = threads.min(bands.len());
                let plan = Plan { threads, bands };
                Some((wall(&plan)?, plan))
            })?;
        let cuts_a_box = |plan: &Plan| {
            let inside = |row: f32| boxes.iter().any(|b| b.0 < row && b.1 > row);
            plan.bands.iter().any(|band| inside(band.0 as f32))
        };
        let last = self.last.as_ref().filter(|last| {
            last.threads <= most
                && !cuts_a_box(last)
                && wall(last).is_some_and(|wall| wall <= MOST_OF_BEST * best)
        });
        Some(last.cloned().unwrap_or(plan))
    }
}

/// The plan of `threads` threads that a test asks for, whatever it costs.
pub(super) fn forced_plan(bounds: PixelRect, boxes: &[(f32, f32)], threads: usize) -> Option<Plan> {
    let count = (threads * BANDS_PER_THREAD) as u32;
    let bands = cuts(bounds, (count, 1), boxes, &Weights::default());
    let threads = threads.min(bands.len());
    (threads > 1).then_some(Plan { threads, bands })
}

/// What a cut costs.
#[derive(Default)]
struct Weights<'a> {
    /// The drawings that are done again below the cut.
    repeated: &'a [Repeated],
    /// The cost of a row in the wrong band.
    per_row: f64,
}

/// The rows `from..to` of at most `count` bands that cover the rows of
/// `bounds` and cut none of `boxes`. They have about equal heights, but a cut
/// moves up or down by less than half a band out of a box or a repeated
/// drawing. `count` comes with the fewest rows of a band of equal height.
fn cuts(
    bounds: PixelRect,
    (count, least): (u32, u32),
    boxes: &[(f32, f32)],
    weights: &Weights<'_>,
) -> Vec<(u32, u32)> {
    let (top, bottom) = (bounds.y, bounds.bottom());
    let height = bounds.height;
    let count = count.min(height / least.max(1)).max(1);
    let reach = (height / (2 * count)).saturating_sub(1);
    let cost = |row: u32, even: u32| {
        let at = row as f32;
        if boxes.iter().any(|b| b.0 < at && b.1 > at) {
            return f64::INFINITY;
        }
        let again = weights.repeated.iter();
        let again = again.filter(|r| r.rows.0 < at && r.rows.1 > at);
        again.map(|r| r.ns).sum::<f64>() + weights.per_row * f64::from(row.abs_diff(even))
    };
    let mut out = Vec::new();
    let mut from = top;
    for k in 1..count {
        let even = top + (u64::from(height) * u64::from(k) / u64::from(count)) as u32;
        // The best place is the even one or at an edge.
        let edges = boxes
            .iter()
            .copied()
            .chain(weights.repeated.iter().map(|r| r.rows))
            .flat_map(|(a, b)| [a.floor().max(0.0) as u32, b.ceil().max(0.0) as u32])
            .filter(|row| row.abs_diff(even) <= reach);
        let best = std::iter::once(even)
            .chain(edges)
            .map(|row| (cost(row, even), row.abs_diff(even), row))
            .min_by(|a, b| a.0.total_cmp(&b.0).then((a.1, a.2).cmp(&(b.1, b.2))));
        if let Some((cost, _, row)) = best
            && cost.is_finite()
            && row > from
            && row < bottom
        {
            out.push((from, row));
            from = row;
        }
    }
    if from < bottom {
        out.push((from, bottom));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: f64 = 1_000_000.0;

    /// A target of 1000 x 1000 px at the top of the page.
    fn area() -> Area {
        Area {
            pixels: 1_000_000,
            bounds: PixelRect::from_edges(0, 0, 1000, 1000),
            first: 0.0,
        }
    }

    fn whole(item: usize, rows: (f32, f32), ms: f64) -> Repeated {
        let ns = ms * MS;
        Repeated { item, rows, ns }
    }

    /// The plan after two rasters on one thread of `ms`.
    fn plan(ms: f64, repeated: &[Repeated]) -> Option<Plan> {
        let mut costs = Costs::default();
        for _ in 0..2 {
            costs.note_one(&area(), ms * MS, repeated.to_vec());
        }
        planned(&mut costs, &area())
    }

    fn planned(costs: &mut Costs, area: &Area) -> Option<Plan> {
        let pixels = |from: u32, to: u32| f64::from(to - from) * f64::from(area.bounds.width);
        costs.expect(area)?.plan_for(area, &[], pixels, 3)
    }

    #[test]
    fn the_bands_cover_the_rows_and_cut_no_box() {
        let bounds = PixelRect::from_edges(0, 100, 50, 900);
        let bands = |count, boxes: &[(f32, f32)]| {
            cuts(bounds, (count, MIN_BAND_ROWS), boxes, &Weights::default())
        };
        let even = [(100, 300), (300, 500), (500, 700), (700, 900)];
        assert_eq!(bands(4, &[]), even);
        // A cut moves to the nearest edge of the box.
        let moved = [(100, 250), (250, 510), (510, 700), (700, 900)];
        assert_eq!(bands(4, &[(250.0, 509.5)]), moved);
        // The edges are too far away.
        assert_eq!(bands(4, &[(150.0, 660.0)]), [(100, 700), (700, 900)]);
        // A box that starts or ends at a cut is not cut.
        let boxes = [(300.0, 500.0), (650.0, 2000.0)];
        assert_eq!(
            bands(4, &boxes),
            [(100, 300), (300, 500), (500, 650), (650, 900)]
        );
        // No band is lower than the least height.
        let low = |rows| PixelRect::from_edges(0, 0, 9, rows);
        let weights = Weights::default();
        assert_eq!(cuts(low(140), (18, MIN_BAND_ROWS), &[], &weights).len(), 2);
        assert_eq!(cuts(low(1), (18, MIN_BAND_ROWS), &[], &weights).len(), 1);
    }

    #[test]
    fn expensive_rasters_get_threads() {
        let mut costs = Costs::default();
        assert_eq!(planned(&mut costs, &area()), None);
        // The first two rasters show the cost, and the lower one counts.
        costs.note_one(&area(), 50.0 * MS, Vec::new());
        assert_eq!(planned(&mut costs, &area()), None);
        costs.note_one(&area(), 20.0 * MS, Vec::new());
        let all = planned(&mut costs, &area()).expect("threads");
        assert_eq!((all.threads, all.bands.len()), (3, 6));
        // The cost of fewer pixels is lower. Few pixels have one thread, and
        // say nothing about many.
        let few = |pixels| Area { pixels, ..area() };
        assert_eq!(planned(&mut costs, &few(200_000)), None);
        assert_eq!(planned(&mut costs, &few(MIN_PIXELS - 1)), None);
        for _ in 0..2 {
            costs.note_one(&few(100_000), 0.1 * MS, Vec::new());
        }
        assert!(planned(&mut costs, &area()).is_some());
        // After one that ran out of a budget.
        costs.set_serial(2);
        let after = [(); 3].map(|()| planned(&mut costs, &area()).is_some());
        assert_eq!(after, [false, false, true]);
        costs.note_one(&area(), 3.0 * MS, Vec::new());
        assert_eq!(planned(&mut costs, &area()), None);
    }

    #[test]
    fn work_that_each_band_repeats_keeps_one_thread() {
        // All of the target in a rotated group, and half of it in a mask.
        assert_eq!(plan(15.0, &[whole(1, (-9.0, 1009.0), 14.0)]), None);
        assert_eq!(plan(15.0, &[whole(1, (0.0, 1000.0), 6.0)]), None);
        // 50 groups in each other's place.
        let groups: Vec<_> = (0..50).map(|i| whole(i, (0.0, 990.0), 1.0)).collect();
        assert_eq!(plan(60.0, &groups), None);
        // A little of it pays still.
        assert!(plan(15.0, &[whole(1, (0.0, 1000.0), 0.3)]).is_some());
        // And groups that fit between the cuts: a cut moves out of them.
        let cards = [
            whole(1, (20.0, 320.0), 3.0),
            whole(2, (340.0, 640.0), 3.0),
            whole(3, (670.0, 980.0), 3.0),
        ];
        let found = plan(12.0, &cards).expect("threads");
        let crossed = |r: &Repeated| {
            let inside = |b: &&(u32, u32)| (b.0 as f32) < r.rows.1 && b.1 as f32 > r.rows.0;
            found.bands.iter().filter(inside).count()
        };
        assert_eq!(cards.each_ref().map(crossed), [1, 1, 1], "{found:?}");
    }

    #[test]
    fn the_cuts_stay_while_they_are_good() {
        let mut costs = Costs::default();
        let note = |costs: &mut Costs, at: f32, ms: f64| {
            for _ in 0..2 {
                costs.note_one(&area(), 30.0 * MS, vec![whole(1, (at, at + 20.0), ms)]);
            }
            let plan = planned(costs, &area()).expect("threads");
            costs.note_plan(&area(), &plan);
            plan
        };
        let first = note(&mut costs, 490.0, 1.0);
        assert!(first.bands.iter().all(|b| b.0 != 500), "{first:?}");
        // Other small work would move other cuts by a few rows.
        assert_eq!(note(&mut costs, 660.0, 0.4), first);
        let mut fresh = Costs::default();
        assert_ne!(note(&mut fresh, 660.0, 0.4), first);
        // A lot of work in a cut moves it.
        let cut = first.bands[2].0 as f32;
        assert_ne!(note(&mut costs, cut - 10.0, 6.0), first);
        // The bands of other rows do not count, and no cut goes into a box.
        let other = Area {
            bounds: PixelRect::from_edges(0, 0, 1000, 990),
            ..area()
        };
        let last = |costs: &mut Costs, area: &Area| costs.expect(area).expect("a cost").last;
        assert_eq!(last(&mut costs, &other), None);
        let kept = last(&mut costs, &area()).expect("a plan");
        let row = kept.bands[1].0;
        let boxes = [(row as f32 - 5.0, row as f32 + 5.0)];
        let pixels = |from: u32, to: u32| f64::from(to - from) * 1000.0;
        let expected = costs.expect(&area()).expect("a cost");
        let plan = expected
            .plan_for(&area(), &boxes, pixels, 3)
            .expect("threads");
        assert!(plan.bands.iter().all(|b| b.0 != row), "{plan:?}");
    }

    #[test]
    fn the_rows_of_repeated_work_move_with_a_scroll() {
        let mut costs = Costs::default();
        for _ in 0..2 {
            costs.note_one(&area(), 15.0 * MS, vec![whole(1, (400.0, 1000.0), 9.0)]);
        }
        assert_eq!(planned(&mut costs, &area()), None);
        // It is above the target now, and its time too.
        let below = Area {
            first: 1000.0,
            ..area()
        };
        let cost = costs.cost(&below).expect("a cost");
        assert!((cost.ns - 6.0 * MS).abs() < 1.0);
        assert!(planned(&mut costs, &below).is_some());
    }

    #[test]
    fn the_cost_has_what_the_bands_repeat_once() {
        let mut costs = Costs::default();
        let band = |ms: f64| (ms * MS, vec![whole(1, (0.0, 1000.0), ms - 1.0)]);
        // Three bands of 5 ms, of which each spends about 4 on the same group.
        for _ in 0..2 {
            costs.note_threads(&area(), 5.0 * MS, &[band(5.0), band(4.8), band(4.9)]);
        }
        let cost = costs.cost(&area()).expect("a cost");
        assert!((cost.ns - 7.0 * MS).abs() < 1.0, "{}", cost.ns);
        assert!((cost.plain - 3.0 * MS).abs() < 1.0);
    }

    #[test]
    fn the_gain_counts_on_a_machine_that_is_busier_now() {
        let mut costs = Costs::default();
        let one = |costs: &mut Costs, ms: f64| {
            assert_eq!(planned(costs, &area()), None);
            costs.note_one(&area(), ms * MS, Vec::new());
        };
        let threads = |costs: &mut Costs| {
            assert!(planned(costs, &area()).is_some());
            costs.note_threads(&area(), 18.0 * MS, &[(); 2].map(|()| (17.0 * MS, vec![])));
        };
        for _ in 0..2 {
            one(&mut costs, 15.0);
        }
        // Threads lose against the times from before...
        for _ in 0..LOSSES {
            threads(&mut costs);
        }
        // ...and win against those of the short pause.
        for _ in 0..2 {
            one(&mut costs, 30.0);
        }
        for _ in 0..10 * LOSSES {
            threads(&mut costs);
        }
    }

    #[test]
    fn a_document_without_a_gain_goes_back_to_one_thread() {
        let mut costs = Costs::default();
        for _ in 0..2 {
            costs.note_one(&area(), 15.0 * MS, Vec::new());
        }
        // The next raster that gets threads, and the rasters before it.
        let wait = |costs: &mut Costs| {
            let more = |costs: &mut Costs| planned(costs, &area()).is_none();
            (0..10_000).take_while(|_| more(costs)).count()
        };
        let threads = |costs: &mut Costs, wall: f64, each: f64| {
            costs.note_threads(
                &area(),
                wall * MS,
                &[(); 3].map(|()| (each * MS, Vec::new())),
            );
        };
        // A gain: 6 of 15 ms, and a little more work.
        for _ in 0..3 {
            threads(&mut costs, 6.0, 5.6);
            assert_eq!(wait(&mut costs), 0);
        }
        // 13 of 15 ms: a few such rasters can be chance.
        let mut waits = Vec::new();
        for _ in 0..10 {
            for _ in 1..LOSSES {
                threads(&mut costs, 13.0, 12.0);
                assert_eq!(wait(&mut costs), 0);
            }
            threads(&mut costs, 13.0, 12.0);
            waits.push(wait(&mut costs));
        }
        assert_eq!(waits, [2, 8, 16, 32, 64, 128, 256, 512, 960, 960]);
        // Just above what the plan asks for is no loss.
        for _ in 0..2 * LOSSES {
            threads(&mut costs, 11.8, 6.0);
            assert_eq!(wait(&mut costs), 0);
        }
        // Too much work, although the time is lower.
        for _ in 0..GAINS {
            threads(&mut costs, 6.0, 5.6);
        }
        for _ in 0..LOSSES {
            threads(&mut costs, 10.0, 9.0);
        }
        assert_eq!(wait(&mut costs), 2);
    }
}

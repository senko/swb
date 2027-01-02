//! The font-relative units `ex` and `ch` (ADR 0053).
//!
//! <https://www.w3.org/TR/css-values-4/#font-relative-lengths>: `ex` is the
//! x-height and `ch` the advance of "0" in the element's first available
//! font. The style crate has no fonts, and the cascade runs where no font
//! context is at hand, so the measures come through a table that the engine
//! fills, like the sizes of query containers (ADR 0038):
//!
//! - [`FontUnits`] holds the measures ([`FontUnitRatios`], fractions of the
//!   font size) of the fonts that the engine measured, by [`FontUnitKey`]
//!   (the font properties that select a font).
//! - The cascade of an element sets the font of the element in a thread
//!   local scope ([`enter`], [`set_font`]) and a conversion of `ex` or `ch`
//!   to px reads the scope ([`current_ratios`]). A font that is not measured
//!   yet gives 0.5em, as the specification allows when a font has no
//!   measure, and goes to the table's list of pending fonts.
//! - After a style pass, the engine measures the pending fonts
//!   ([`FontUnits::take_pending`], [`FontUnits::set`]) and computes the
//!   styles again if a measure differs from what the styles used. When the
//!   faces of the document's web fonts change, [`FontUnits::invalidate`]
//!   makes the engine measure the fonts that styles used again.
//!
//! Elements that do not use the units pay for a comparison of the font
//! properties with those of the last element ([`set_font`]).

use std::cell::RefCell;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use swb_hash::{HashMap, HashSet};

use crate::ComputedStyle;
use crate::values::{FontFamily, FontStyle};

/// The font properties that select the font whose `ex` and `ch` a length
/// uses: the family list, the weight, the style and the stretch.
#[derive(Clone, Debug)]
pub struct FontUnitKey {
    /// The `font-family` list.
    pub families: Arc<[FontFamily]>,
    /// The `font-weight` value.
    pub weight: f32,
    /// The `font-style` value.
    pub style: FontStyle,
    /// The `font-stretch` value, in percent.
    pub stretch: f32,
}

impl FontUnitKey {
    fn of(style: &ComputedStyle) -> Self {
        FontUnitKey {
            families: Arc::clone(&style.font_family),
            weight: style.font_weight,
            style: style.font_style,
            stretch: style.font_stretch,
        }
    }

    /// True if `style` selects the same font as this key (cheap: the
    /// family lists are the same allocation for inherited values).
    fn is_font_of(&self, style: &ComputedStyle) -> bool {
        (Arc::ptr_eq(&self.families, &style.font_family) || self.families == style.font_family)
            && self.weight.to_bits() == style.font_weight.to_bits()
            && self.style == style.font_style
            && self.stretch.to_bits() == style.font_stretch.to_bits()
    }
}

impl PartialEq for FontUnitKey {
    fn eq(&self, other: &Self) -> bool {
        self.families == other.families
            && self.weight.to_bits() == other.weight.to_bits()
            && self.style == other.style
            && self.stretch.to_bits() == other.stretch.to_bits()
    }
}

impl Eq for FontUnitKey {}

impl std::hash::Hash for FontUnitKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.families.hash(state);
        self.weight.to_bits().hash(state);
        self.style.hash(state);
        self.stretch.to_bits().hash(state);
    }
}

/// `ex` and `ch` of a font as fractions of the font size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontUnitRatios {
    /// The x-height in em.
    pub ex: f32,
    /// The advance of "0" in em.
    pub ch: f32,
}

impl FontUnitRatios {
    /// What a font that is not measured (yet), or that has no measure,
    /// gives: 0.5em for both.
    pub const FALLBACK: FontUnitRatios = FontUnitRatios { ex: 0.5, ch: 0.5 };
}

#[derive(Default)]
struct Inner {
    /// The measured fonts.
    measured: HashMap<FontUnitKey, FontUnitRatios>,
    /// The fonts that styles used since the table was made, with the number of
    /// fonts before each.
    used: HashMap<FontUnitKey, usize>,
    /// The used fonts that the engine has to measure.
    pending: Vec<FontUnitKey>,
    /// The faces of web fonts changed since the engine measured: every used
    /// font has to be measured again ([`FontUnits::invalidate`]).
    stale: bool,
}

/// The measures of the fonts for `ex` and `ch`, shared by the cascade and
/// the engine (see the module comment). Clones share the table.
#[derive(Clone, Default)]
pub struct FontUnits {
    inner: Arc<Mutex<Inner>>,
}

impl std::fmt::Debug for FontUnits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self.lock();
        f.debug_struct("FontUnits")
            .field("measured", &inner.measured.len())
            .field("used", &inner.used.len())
            .field("pending", &inner.pending.len())
            .finish()
    }
}

/// Two handles are equal if they are the same table.
impl PartialEq for FontUnits {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl FontUnits {
    /// An empty table: every font gives the fallback.
    pub fn new() -> Self {
        FontUnits::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The measure of `key`, for a conversion of a length. A font that is
    /// not measured yet gives the fallback and becomes pending.
    fn ratios(&self, key: &FontUnitKey) -> FontUnitRatios {
        let mut inner = self.lock();
        let found = inner.measured.get(key).copied();
        if !inner.used.contains_key(key) {
            let number = inner.used.len();
            inner.used.insert(key.clone(), number);
            if found.is_none() {
                inner.pending.push(key.clone());
            }
        }
        found.unwrap_or(FontUnitRatios::FALLBACK)
    }

    /// Takes the fonts that styles used and that the engine has to
    /// measure: the fonts that were not measured, and after
    /// [`FontUnits::invalidate`] all used fonts.
    pub fn take_pending(&self) -> Vec<FontUnitKey> {
        let mut inner = self.lock();
        let mut out = std::mem::take(&mut inner.pending);
        if std::mem::take(&mut inner.stale) {
            let seen: HashSet<&FontUnitKey> = out.iter().collect();
            let mut used: Vec<_> = inner.used.iter().collect();
            used.retain(|(key, _)| !seen.contains(*key));
            // In the order of their first use: the measure can ask for files.
            used.sort_unstable_by_key(|&(_, number)| *number);
            let used: Vec<FontUnitKey> = used.into_iter().map(|(key, _)| key.clone()).collect();
            out.extend(used);
        }
        out
    }

    /// Records the measure of a font. True if it differs from what styles
    /// used until now (the measure before, or the fallback): the styles are
    /// out of date.
    pub fn set(&self, key: FontUnitKey, ratios: FontUnitRatios) -> bool {
        let mut inner = self.lock();
        let before = inner
            .measured
            .insert(key, ratios)
            .unwrap_or(FontUnitRatios::FALLBACK);
        before != ratios
    }

    /// The fonts that a face of a web font can change (a face loaded or
    /// failed, the faces changed): the engine measures the fonts that
    /// styles used again, with its next [`FontUnits::take_pending`]. Cheap,
    /// so that a page with thousands of faces can call it for each one.
    pub fn invalidate(&self) {
        let mut inner = self.lock();
        inner.stale = !inner.used.is_empty();
    }
}

/// The scope of a style pass: the table, and the font of the element that
/// the cascade computes.
struct Scope {
    units: FontUnits,
    font: Option<FontUnitKey>,
}

thread_local! {
    static SCOPE: RefCell<Option<Scope>> = const { RefCell::new(None) };
}

/// Restores the scope that was current before [`enter`].
pub(crate) struct ScopeGuard {
    previous: Option<Scope>,
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        SCOPE.with(|scope| *scope.borrow_mut() = previous);
    }
}

/// Makes `units` the table that conversions of `ex` and `ch` read, until
/// the guard drops.
pub(crate) fn enter(units: &FontUnits) -> ScopeGuard {
    let new = Scope {
        units: units.clone(),
        font: None,
    };
    let previous = SCOPE.with(|scope| scope.borrow_mut().replace(new));
    ScopeGuard { previous }
}

/// Sets the font that conversions use to the font of `style`. Free when
/// `style` has the same font as the last call.
pub(crate) fn set_font(style: &ComputedStyle) {
    SCOPE.with(|scope| {
        if let Some(scope) = scope.borrow_mut().as_mut()
            && !scope.font.as_ref().is_some_and(|key| key.is_font_of(style))
        {
            scope.font = Some(FontUnitKey::of(style));
        }
    });
}

/// The measures of the current font; the fallback without a scope or font.
pub(crate) fn current_ratios() -> FontUnitRatios {
    SCOPE.with(|scope| {
        let scope = scope.borrow();
        match scope.as_ref() {
            Some(Scope {
                units,
                font: Some(key),
            }) => units.ratios(key),
            _ => FontUnitRatios::FALLBACK,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> FontUnitKey {
        FontUnitKey {
            families: Arc::from([FontFamily::Named(name.into())]),
            weight: 400.0,
            style: FontStyle::Normal,
            stretch: 100.0,
        }
    }

    #[test]
    fn an_unmeasured_font_gives_the_fallback_and_becomes_pending() {
        let units = FontUnits::new();
        assert_eq!(units.ratios(&key("A")), FontUnitRatios::FALLBACK);
        assert_eq!(units.ratios(&key("A")), FontUnitRatios::FALLBACK);
        assert_eq!(units.take_pending(), vec![key("A")]);
        assert_eq!(units.take_pending().len(), 0);
    }

    #[test]
    fn set_tells_whether_the_styles_are_out_of_date() {
        let units = FontUnits::new();
        units.ratios(&key("A"));
        units.take_pending();
        let measured = FontUnitRatios { ex: 0.45, ch: 0.53 };
        assert!(units.set(key("A"), measured));
        assert_eq!(units.ratios(&key("A")), measured);
        assert!(!units.set(key("A"), measured));
        // The same as the fallback: the styles are right.
        assert!(!units.set(key("B"), FontUnitRatios::FALLBACK));
    }

    #[test]
    fn invalidate_makes_the_used_fonts_pending_again() {
        let units = FontUnits::new();
        // No style used a font: nothing to measure again.
        units.invalidate();
        assert_eq!(units.take_pending().len(), 0);
        units.ratios(&key("A"));
        units.take_pending();
        units.set(key("A"), FontUnitRatios { ex: 0.4, ch: 0.5 });
        units.invalidate();
        units.invalidate();
        assert_eq!(units.take_pending(), vec![key("A")]);
        assert_eq!(units.take_pending().len(), 0);
        // The old measure stays until the new one arrives.
        assert_eq!(units.ratios(&key("A")).ex, 0.4);
    }

    #[test]
    fn keys_compare_all_font_properties() {
        let a = key("A");
        let mut b = key("A");
        assert_eq!(a, b);
        b.weight = 700.0;
        assert_ne!(a, b);
        let mut c = key("A");
        c.style = FontStyle::Italic;
        assert_ne!(a, c);
        let mut d = key("A");
        d.stretch = 75.0;
        assert_ne!(a, d);
    }

    #[test]
    fn the_scope_is_restored() {
        let outer = FontUnits::new();
        let inner = FontUnits::new();
        let style = ComputedStyle::initial();
        let _outer = enter(&outer);
        set_font(&style);
        {
            let _inner = enter(&inner);
            set_font(&style);
            current_ratios();
        }
        assert_eq!(inner.take_pending().len(), 1);
        assert_eq!(outer.take_pending().len(), 0);
        // The outer scope is current again, with its font.
        current_ratios();
        assert_eq!(outer.take_pending().len(), 1);
    }
}

//! The check mode of the layout with a store (ADR 0080 section 9), for tests
//! and debug builds: when it is on (`restyle_check.rs`), a layout that used results
//! of the layout before is compared with a full layout, in every field of
//! every fragment. A difference panics with the first differing fragment.

use swb_layout::{FragmentTree, StoreStats};
use swb_text::FontContext;

use super::DocumentState;

impl DocumentState {
    /// Compares `fragments`, just laid out with the styles `styles`, with a
    /// full layout, if the layout reused results.
    pub(super) fn check_layout(
        &self,
        styles: &swb_style::StyleMap,
        fragments: &FragmentTree,
        stats: StoreStats,
        fonts: &mut FontContext,
    ) {
        if stats.reused == 0 || !super::restyle_check::layout_enabled() {
            return;
        }
        let full = self.layout_with(styles, fonts, None);
        let difference = fragments.first_layout_difference(&full);
        assert!(
            difference.is_none(),
            "the layout of {} with results of the layout before ({stats:?}) differs from a full \
             layout: {}",
            self.url.as_str(),
            difference.unwrap_or_default()
        );
        super::restyle_check::count_layout();
    }
}

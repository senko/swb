//! What the oracle tests with seeded random changes share (`layout_oracle.rs`,
//! `restyle_oracle_inherit.rs`): the random numbers of the page script and the
//! loop of one page.

use std::sync::Arc;
use std::time::Duration;

use swb_engine::{Page, Size, Url};

use super::{CASE_PAGE, OnePage, new_page, render_viewport, value};

/// The marker in a page's script that [`seeded_session`] replaces with the
/// seeded random numbers: `below(n)` and `pick(list)`, from the variable `seed`,
/// and `root`, the element with the id `root`.
const MARKER: &str = "//RANDOM\n";

const RANDOM: &str = "let seed = 1;
const below = n => { seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5; return (seed >>> 0) % n; };
const pick = list => list[below(list.length)];
const root = document.getElementById('root');
";

/// Loads `html` and makes `steps` changes with its function `change(number)`
/// and with `from_the_browser`; a frame follows each one.
pub(crate) fn seeded_session(
    html: &str,
    view: Size,
    (seed, steps): (u32, u32),
    from_the_browser: fn(&mut Page, u32),
) -> Page {
    assert!(html.contains(MARKER), "a page without the marker");
    let html = html.replace(MARKER, RANDOM);
    let mut page = new_page(Arc::new(OnePage::new(&html)), 1, view);
    page.set_javascript(true);
    page.navigate(Url::parse(CASE_PAGE).expect("the URL of a case"));
    assert!(page.wait_until_loaded(Duration::from_secs(10)));
    render_viewport(&mut page);
    for step in 0..steps {
        let number = seed * 7919 + step * 104_729 + 1;
        eprintln!("seed {seed} step {step}");
        value(&mut page, &format!("change({number})"));
        from_the_browser(&mut page, number);
        render_viewport(&mut page);
    }
    page
}
